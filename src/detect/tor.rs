//! In-process onion service, loopback proxy, and ephemeral stream identities.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

// Arti onion service

use arti_client::{TorClient, config::TorClientConfigBuilder};
use dashmap::DashMap;
use futures::StreamExt as _;
use std::sync::LazyLock;
use tokio::net::TcpStream;
use tokio::sync::RwLock;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use tor_cell::relaycell::msg::Connected;
use tor_hsservice::{HsId, StreamRequest, config::OnionServiceConfigBuilder, handle_rend_requests};

/// Explicit service lifecycle, independent of address and log text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TorPhase {
    /// No service task has been started.
    #[default]
    NotStarted,
    /// Tor support is disabled.
    Disabled,
    /// Downloading directory state and establishing circuits.
    Bootstrapping,
    /// Establishing introduction points and publishing a descriptor.
    Publishing,
    /// Arti reports satisfied introduction points and an up-to-date descriptor.
    Published,
    /// Publication is current but introduction-point health is degraded.
    DegradedIntroduction,
    /// Descriptor publication is degraded.
    DegradedPublication,
    /// Arti is recovering after an interruption.
    Recovering,
    /// Arti reports a broken service.
    Failed,
    /// A service lifecycle failed and restart is delayed.
    Retrying,
    /// Service task is stopped.
    Stopped,
    /// An unrecognized upstream state cannot establish health.
    Unknown,
}

impl TorPhase {
    /// Nonsecret label; a published descriptor does not verify client reachability.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::NotStarted => "NOT STARTED",
            Self::Disabled => "DISABLED",
            Self::Bootstrapping => "BOOTSTRAPPING",
            Self::Publishing => "PUBLISHING",
            Self::Published => "PUBLISHED",
            Self::DegradedIntroduction => "DEGRADED: INTRODUCTION POINTS",
            Self::DegradedPublication => "DEGRADED: PUBLICATION",
            Self::Recovering => "RECOVERING",
            Self::Failed => "FAILED",
            Self::Retrying => "FAILED: RETRYING",
            Self::Stopped => "STOPPED",
            Self::Unknown => "UNKNOWN ARTI STATUS",
        }
    }
    /// Whether publication/lifecycle observations currently require attention.
    #[must_use]
    pub(crate) const fn needs_attention(self) -> bool {
        matches!(
            self,
            Self::DegradedIntroduction
                | Self::DegradedPublication
                | Self::Failed
                | Self::Retrying
                | Self::Unknown
        )
    }
}

/// Observed onion-service lifecycle; address availability never establishes health.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TorStatus {
    /// Arti publication/introduction state, or bootstrap/retry/shutdown phase.
    pub phase: TorPhase,
    /// Next retry time, when the task is in failure backoff.
    pub retry_at: Option<Instant>,
    /// Last successful forwarding connection in this process.
    pub last_forwarded: Option<Instant>,
    /// Last failed forwarding connection in this process.
    pub last_forward_failure: Option<Instant>,
}

impl Default for TorStatus {
    fn default() -> Self {
        Self {
            phase: TorPhase::NotStarted,
            retry_at: None,
            last_forwarded: None,
            last_forward_failure: None,
        }
    }
}

/// Nonsecret operational observations, independent of the onion address.
static STATUS: parking_lot::Mutex<TorStatus> = parking_lot::Mutex::new(TorStatus {
    phase: TorPhase::Disabled,
    retry_at: None,
    last_forwarded: None,
    last_forward_failure: None,
});

/// Return a cheap snapshot without retaining raw errors or service keys.
#[must_use]
pub(crate) fn tor_status() -> TorStatus {
    *STATUS.lock()
}

/// Set lifecycle phase without discarding observed forwarding history.
fn set_phase(phase: TorPhase, retry_at: Option<Instant>) {
    let mut status = STATUS.lock();
    status.phase = phase;
    status.retry_at = retry_at;
}

/// Map Arti's authoritative introduction/publication state to explicit UI text.
const fn publication_phase(state: tor_hsservice::status::State) -> TorPhase {
    use tor_hsservice::status::State;
    match state {
        State::Shutdown => TorPhase::Stopped,
        State::Bootstrapping => TorPhase::Publishing,
        State::Running => TorPhase::Published,
        State::DegradedReachable => TorPhase::DegradedIntroduction,
        State::DegradedUnreachable => TorPhase::DegradedPublication,
        State::Recovering => TorPhase::Recovering,
        State::Broken => TorPhase::Failed,
        _ => TorPhase::Unknown,
    }
}

// Per-stream identity map
// random pseudonymous token.
//
// How it works:
//   1. proxy_tor_stream() connects to 127.0.0.1:{bind_port}. The OS assigns
//      an ephemeral source port on the connecting end.
//   2. That ephemeral port is what axum's ConnectInfo sees as the peer port
//      on the accepted socket.
//   3. A random "tor:<hex>" token is inserted into this map keyed by that exact
//      source socket address.
//   4. ClientIp / extract_ip look up the peer address in this map and return the
//      token as the request's "IP address".
//   5. A RAII TokenGuard removes the entry when the proxy task ends.
//
// Result: every Tor stream gets its own isolated bucket for rate limiting, post
// cooldowns, and bans — one Tor user's actions no longer affect all others.
// The token is random per-stream so it cannot track users across reconnections.
/// Active loopback proxy peers mapped to their ephemeral Tor identity token.
static TOR_STREAM_TOKENS: LazyLock<DashMap<SocketAddr, Arc<str>>> = LazyLock::new(DashMap::new);

/// Resolves an eligible loopback peer to its per-stream Tor identity token.
#[must_use]
pub(crate) fn tor_stream_token_identity(
    peer: Option<SocketAddr>,
    enable_tor_support: bool,
) -> Option<Arc<str>> {
    if !enable_tor_support {
        return None;
    }
    let addr = peer?;
    if !addr.ip().is_loopback() {
        return None;
    }
    TOR_STREAM_TOKENS
        .get(&addr)
        .map(|token| Arc::clone(token.value()))
}

/// Removes a peer-address→token entry from `TOR_STREAM_TOKENS` when dropped.
struct TokenGuard(SocketAddr);
impl Drop for TokenGuard {
    fn drop(&mut self) {
        let _previous_value = TOR_STREAM_TOKENS.remove(&self.0);
    }
}

/// Stop accepting new streams on cancellation. Existing connections remain
/// owned until the HTTP listeners have had their normal opportunity to drain.
pub(crate) struct TorTask(JoinHandle<JoinSet<()>>);

impl TorTask {
    /// Close any remaining proxies under the server's existing shutdown deadline.
    pub(crate) async fn finish(mut self, deadline: tokio::time::Instant) -> anyhow::Result<()> {
        let mut proxies = tokio::time::timeout_at(deadline, &mut self.0)
            .await
            .map_err(|_elapsed| anyhow::anyhow!("Tor shutdown deadline reached"))?
            .map_err(|_error| anyhow::anyhow!("Tor supervisor task ended unexpectedly"))?;
        proxies.abort_all();
        while let Some(result) = tokio::time::timeout_at(deadline, proxies.join_next())
            .await
            .map_err(|_elapsed| anyhow::anyhow!("Tor proxy shutdown deadline reached"))?
        {
            if let Err(error) = result
                && !error.is_cancelled()
            {
                tracing::warn!(target: "rustchan::detect", "Tor: proxy task ended unexpectedly during shutdown");
            }
        }
        Ok(())
    }
}

impl Drop for TorTask {
    fn drop(&mut self) {
        // A listener or readiness failure can bypass normal supervision.
        self.0.abort();
    }
}

/// Spawn the Arti in-process Tor task.
///
/// Returns a handle when Tor is enabled. Retain and await it during graceful
/// shutdown; the onion address is published asynchronously through
/// `onion_address`.
///
/// Returns `None` when `enable_tor_support` is false.
///
/// The cancellation token stops both the retry loop and backoff sleep so Tor
/// circuits can close during graceful shutdown.
pub(crate) fn detect_tor(
    enable_tor_support: bool,
    bind_port: u16,
    onion_address: Arc<RwLock<Option<String>>>,
    cancel: CancellationToken,
) -> Option<TorTask> {
    if !enable_tor_support {
        set_phase(TorPhase::Disabled, None);
        return None;
    }
    set_phase(TorPhase::Bootstrapping, None);

    // Crash loops back off from 30 to 480 seconds. Runs lasting at least one
    // minute reset the backoff before reconnecting.
    let handle = tokio::spawn(async move {
        // Keep one stream limit across reconnects. A still-open connection
        // continues to count against it even if Arti has to start again.
        let mut proxies = JoinSet::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(
            crate::config::CONFIG.tor_max_concurrent_streams,
        ));
        // Let queued startup output flush, unless shutdown has already begun.
        let mut delay = Duration::from_millis(200);
        let mut attempt = 0u32;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if attempt == 0 {
                        tracing::info!(target: "rustchan::detect", "Tor: shutdown signal — exiting");
                    } else {
                        tracing::info!(target: "rustchan::detect", "Tor: shutdown during backoff — exiting");
                    }
                    break;
                }
                () = tokio::time::sleep(delay) => {}
            }
            tracing::info!(
                target: "rustchan::detect",
                attempt = attempt.saturating_add(1),
                "Starting Tor"
            );
            set_phase(TorPhase::Bootstrapping, None);
            let run_start = Instant::now();
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => Ok(()),
                r = run_arti(bind_port, &onion_address, &mut proxies, &slots, &cancel) => r,
            };
            if cancel.is_cancelled() {
                tracing::info!(target: "rustchan::detect", "Tor: shutdown signal — exiting");
                break;
            }

            match result {
                Ok(()) => {
                    // Stable runs reconnect without inheriting an old crash-loop backoff.
                    if run_start.elapsed() >= Duration::from_mins(1) {
                        attempt = 0;
                    }
                    tracing::warn!(target: "rustchan::detect", "Tor: Arti exited cleanly");
                }
                Err(e) => {
                    tracing::error!(target: "rustchan::detect", error = %e, attempt, "Tor: fatal error");
                }
            }

            // Clear stale address so UI correctly shows Tor as offline.
            *onion_address.write().await = None;

            let backoff = Duration::from_secs(30_u64.saturating_mul(1 << attempt.min(4)));
            set_phase(TorPhase::Retrying, Instant::now().checked_add(backoff));
            tracing::warn!(target: "rustchan::detect", retry_in = ?backoff, "Tor: scheduling restart");
            delay = backoff;
            attempt = attempt.saturating_add(1);
        }
        *onion_address.write().await = None;
        set_phase(TorPhase::Stopped, None);
        proxies
    });

    tracing::info!(
        target: "rustchan::detect",
        "Tor: Arti task spawned — bootstrapping in background (first run ~30 s)"
    );
    Some(TorTask(handle))
}

// Core Arti task
#[expect(
    clippy::too_many_lines,
    reason = "the Tor bootstrap and onion-service lifecycle is a single fail-closed state machine"
)]
/// Runs one complete Arti client and onion-service lifecycle.
async fn run_arti(
    bind_port: u16,
    onion_address: &RwLock<Option<String>>,
    proxies: &mut JoinSet<()>,
    slots: &Arc<tokio::sync::Semaphore>,
    cancel: &CancellationToken,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Resolve the same private paths for configuration and diagnostics.
    let cache_dir = crate::config::runtime_tor_cache_dir();
    let state_dir = crate::config::runtime_tor_state_dir();
    let config = TorClientConfigBuilder::from_directories(&state_dir, &cache_dir).build()?;
    let service_key_dir = crate::config::runtime_tor_hidden_service_keys_dir();
    tracing::info!(
        target: "rustchan::detect",
        cache_dir  = %cache_dir.display(),
        state_dir  = %state_dir.display(),
        key_dir    = %service_key_dir.display(),
        "Tor: bootstrapping — first run downloads ~2 MB of directory data"
    );

    // Bound captive-portal, firewall, and directory-outage stalls. Operators on
    // censored networks can raise the timeout in settings.toml.
    let bootstrap_timeout = Duration::from_secs(crate::config::CONFIG.tor_bootstrap_timeout_secs);
    // This handle owns the Tor circuits and must outlive the onion service.
    let tor_client: Arc<TorClient<_>> =
        tokio::time::timeout(bootstrap_timeout, TorClient::create_bootstrapped(config))
            .await
            .map_err(|_error| {
                format!(
                    "Tor bootstrap timed out after {} s — check network connectivity \
             (increase tor_bootstrap_timeout_secs in settings.toml for censored networks)",
                    crate::config::CONFIG.tor_bootstrap_timeout_secs,
                )
            })?
            .map_err(|e| format!("Tor bootstrap failed: {e}"))?;

    // A warm directory can load synchronously within one poll of bootstrap.
    // The outer select cannot see cancellation again until this future yields.
    if cancel.is_cancelled() {
        return Ok(());
    }
    tracing::info!(target: "rustchan::detect", "Tor: connected to the Tor network");
    set_phase(TorPhase::Publishing, None);

    // Configurable nicknames distinguish instances that share Arti state.
    tracing::info!(
        target: "rustchan::detect",
        nickname = %crate::config::CONFIG.tor_service_nickname,
        key_dir = %service_key_dir.display(),
        "Tor: launching onion service"
    );
    let svc_config = OnionServiceConfigBuilder::default()
        .nickname(crate::config::CONFIG.tor_service_nickname.parse()?)
        .build()?;

    // This handle keeps the onion service registered with the Tor network.
    let (onion_service, rend_requests) = tor_client
        .launch_onion_service(svc_config)?
        .ok_or("launch_onion_service returned None — unexpected with code-only config")?;

    // Arti may expose the service before its address is synchronously readable.
    let hsid = {
        let mut found = None;
        for i in 0..10u32 {
            found = onion_service.onion_address();
            if found.is_some() {
                break;
            }
            tracing::debug!(target: "rustchan::detect", attempt = i, "Tor: waiting for HsId availability");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        found.ok_or("onion_address() still None after 5 s — service key unavailable")?
    };
    // Launch can also complete synchronously. Never advertise a service
    // that finished starting while the HTTP backend was draining.
    if cancel.is_cancelled() {
        return Ok(());
    }
    let onion_name = hsid_to_onion_address(hsid);

    let max_streams = crate::config::CONFIG.tor_max_concurrent_streams;
    // The configured backend is always a numeric IPv4 or IPv6 loopback.
    let local_addr: SocketAddr = crate::config::CONFIG
        .loopback_addr_with_port(bind_port)
        .parse()?;

    tracing::info!(
        target: "rustchan::detect",
        local_target = %local_addr,
        max_streams,
        "Tor: onion address available; publication is monitored separately"
    );
    publish_onion_address(&onion_name, onion_address).await;

    let mut stream_requests = handle_rend_requests(rend_requests);
    let mut status_events = onion_service.status_events();
    set_phase(publication_phase(onion_service.status().state()), None);
    loop {
        let next_request = tokio::select! {
            // Reap finished tasks before admitting more. An empty set is
            // immediately ready, so it must never participate while idle.
            biased;
            result = proxies.join_next(), if !proxies.is_empty() => {
                if let Some(Err(_)) = result {
                    tracing::warn!(target: "rustchan::detect", "Tor: proxy task ended unexpectedly");
                }
                continue;
            }
            status = status_events.next() => {
                if let Some(status) = status {
                    set_phase(publication_phase(status.state()), None);
                } else { break; }
                continue;
            }
            request = stream_requests.next() => request,
        };
        let Some(stream_req) = next_request else {
            break;
        };
        let permit_result = Arc::clone(slots).try_acquire_owned();
        match permit_result {
            Ok(permit) => {
                spawn_tor_stream_proxy(proxies, stream_req, permit, local_addr);
            }
            Err(_) => {
                tracing::warn!(
                    target: "rustchan::detect",
                    limit = max_streams,
                    "Tor: stream limit reached — dropping connection"
                );
                // Dropping stream_req causes Arti to send a RELAY_END cell.
            }
        }
    }
    // Explicitly drop both keep-alive handles only after the request stream
    // ends; dropping either earlier would tear down the onion service.
    drop(onion_service);
    drop(tor_client);

    tracing::warn!(
        target: "rustchan::detect",
        "Tor: rendezvous stream ended — onion service offline"
    );
    Ok(())
}

// Onion address publication
/// Announce service activation, write the onion address to shared state, and
/// print the TTY banner when the full-screen TUI is inactive.
///
/// Activation logs omit the address at every level. The terminal dashboard,
/// eligible TTY banner and admin panel display the full address from shared state.
async fn publish_onion_address(onion_name: &str, onion_address: &RwLock<Option<String>>) {
    tracing::debug!(target: "rustchan::detect", "Tor: onion address available");
    tracing::info!(target: "rustchan::detect", "Tor: onion address available; external reachability unverified");

    *onion_address.write().await = Some(onion_name.to_owned());

    // When the full-screen TUI is active the dashboard shows the onion address
    // on its next render tick.  Printing the banner box here would corrupt the
    // alternate screen, so we skip it.  In non-TUI mode (piped/systemd) or when
    // the user is on a plain TTY without the TUI, print the full box as before.
    if crate::logging::is_tty() && !crate::logging::is_tui_active() {
        crate::logging::console_print_raw(&format!(
            "\nOnion address: http://{onion_name}\nPublication pending; external reachability is unverified.\n\n"
        ));
    }
}

/// Spawns one bounded proxy task for an accepted Tor stream.
fn spawn_tor_stream_proxy(
    proxies: &mut JoinSet<()>,
    stream_req: StreamRequest,
    permit: tokio::sync::OwnedSemaphorePermit,
    local_addr: SocketAddr,
) {
    let _abort_handle = proxies.spawn(async move {
        let result = proxy_tor_stream(stream_req, local_addr).await;
        drop(permit);
        if let Err(e) = result {
            let msg = e.to_string();
            if msg.contains("local TCP connect failed")
                || msg.contains("timed out connecting to local HTTP server")
            {
                STATUS.lock().last_forward_failure = Some(Instant::now());
                tracing::error!(
                    target: "rustchan::detect",
                    error = %e,
                    "Tor: cannot reach local HTTP server — is axum running?"
                );
            } else {
                tracing::debug!(
                    target: "rustchan::detect",
                    error = %e,
                    "Tor: stream closed"
                );
            }
        }
    });
}

// Connection proxy
/// Proxies one accepted Tor stream to the local HTTP listener.
async fn proxy_tor_stream(
    stream_req: StreamRequest,
    local_addr: SocketAddr,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut tor_stream = stream_req.accept(Connected::new_empty()).await?;
    // queue can fill and connect() can legitimately take several seconds.
    let mut local = tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(local_addr))
        .await
        .map_err(|_error| "timed out connecting to local HTTP server")?
        .map_err(|e| format!("local TCP connect failed: {e}"))?;
    STATUS.lock().last_forwarded = Some(Instant::now());
    // local address. axum's ConnectInfo sees this exact socket address as the
    // peer on the accepted connection, so a different loopback address cannot
    // impersonate the Tor proxy merely by reusing its source port.
    let local_peer = local
        .local_addr()
        .map_err(|error| format!("could not determine local Tor proxy address: {error}"))?;
    let token: Arc<str> = {
        let mut bytes = [0u8; 16];
        crate::utils::crypto::fill_os_random_or_exit(
            &mut bytes,
            "generating a Tor stream isolation token",
        );
        Arc::from(format!("tor:{}", hex::encode(bytes)).as_str())
    };
    // _guard removes the map entry when this task ends (connection closed or error).
    let _previous_value = TOR_STREAM_TOKENS.insert(local_peer, token);
    let _guard = TokenGuard(local_peer);

    tokio::io::copy_bidirectional(&mut tor_stream, &mut local)
        .await
        .map(|_completed_value| ())?;
    Ok(())
}

// Onion address encoding
/// Encode an [`HsId`] (Ed25519 public key) as a v3 `.onion` address string.
///
/// [`HsId`] does not implement `std::fmt::Display` in arti-client.
/// Encoded manually using `HsId: AsRef<[u8; 32]>`.
///
/// Format: `base32( pubkey || sha3_256(".onion checksum" || pubkey || version)[..2] || version )`.
fn hsid_to_onion_address(hsid: HsId) -> String {
    use sha3::{Digest as _, Sha3_256};

    let pubkey: &[u8; 32] = hsid.as_ref();
    let version: u8 = 3;

    let mut hasher = Sha3_256::new();
    hasher.update(b".onion checksum");
    hasher.update(pubkey);
    hasher.update([version]);
    let hash: [u8; 32] = hasher.finalize().into();
    let [checksum_first, checksum_second, ..] = hash;

    let mut address_bytes = Vec::with_capacity(35);
    address_bytes.extend_from_slice(pubkey);
    address_bytes.extend_from_slice(&[checksum_first, checksum_second]);
    address_bytes.push(version);

    let encoded = data_encoding::BASE32_NOPAD
        .encode(&address_bytes)
        .to_ascii_lowercase();

    format!("{encoded}.onion")
}
