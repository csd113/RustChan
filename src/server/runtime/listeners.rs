//! Pre-bind each native socket and supervise HTTP, TLS and redirects as one set.

use crate::config::CONFIG;
use crate::middleware::AppState;
use crate::server::http::{self, build_router, protect_tls_plaintext_backend};
use anyhow::Context as _;
#[cfg(feature = "tls-acme")]
use std::sync::Arc;
use std::{future::pending, net::SocketAddr, time::Duration};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

mod connections;

/// Bound before first-run prompts, served after terminal setup.
pub(super) type Plaintext = (tokio::net::TcpListener, axum::Router);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Plaintext application listener mode selected from the TLS and Tor settings.
enum PlaintextAppListener {
    /// Expose the application over the configured public plaintext listener.
    Public,
    /// Restrict plaintext application traffic to the local Tor backend.
    TorBackend,
    /// Do not start a plaintext application listener.
    Disabled,
}

/// Select the plaintext listener mode for the current TLS and Tor configuration.
const fn plaintext_app_listener(
    tls_enabled: bool,
    require_https: bool,
    tor_enabled: bool,
) -> PlaintextAppListener {
    match (tls_enabled && require_https, tor_enabled) {
        (false, _) => PlaintextAppListener::Public,
        (true, true) => PlaintextAppListener::TorBackend,
        (true, false) => PlaintextAppListener::Disabled,
    }
}

/// Select a public listener, a protected loopback backend, or HTTPS alone.
pub(super) async fn bind_plaintext(
    state: &AppState,
    bind_addr: &str,
    bind_port: u16,
) -> anyhow::Result<Option<Plaintext>> {
    let plaintext_server = match plaintext_app_listener(
        CONFIG.tls.enabled,
        CONFIG.tls.require_https,
        CONFIG.enable_tor_support,
    ) {
        PlaintextAppListener::Public => {
            let app = build_router(state.clone(), false);
            let listener = tokio::net::TcpListener::bind(bind_addr).await?;
            tracing::info!(target: "server", addr = %bind_addr, "HTTP server listening");
            tracing::info!(target: "server", url = %format!("http://{bind_addr}/admin"), "Admin panel");
            Some((listener, app))
        }
        PlaintextAppListener::TorBackend => {
            let backend_addr = CONFIG.loopback_addr_with_port(bind_port);
            let https_port = CONFIG.tls.port;
            let redirect_http = CONFIG.tls.redirect_http;
            let app = protect_tls_plaintext_backend(
                build_router(state.clone(), false),
                https_port,
                redirect_http,
            );
            let listener = tokio::net::TcpListener::bind(&backend_addr)
                .await
                .map_err(|error| {
                    anyhow::anyhow!(
                        "Failed to bind internal Tor HTTP backend on {backend_addr}: {error}"
                    )
                })?;
            tracing::info!(
                target: "server",
                addr = %backend_addr,
                "HTTPS-only mode enabled; internal Tor HTTP backend listening"
            );
            Some((listener, app))
        }
        PlaintextAppListener::Disabled => {
            tracing::info!(
                target: "server",
                "HTTPS-only mode enabled; plaintext application listener disabled"
            );
            None
        }
    };

    Ok(plaintext_server)
}

/// Bind TLS and redirects before starting plaintext request handling.
pub(super) async fn start(
    state: &AppState,
    plaintext_server: Option<Plaintext>,
    data_dir: &std::path::Path,
) -> anyhow::Result<JoinSet<ListenerTaskResult>> {
    let worker_cancel = &state.job_queue.cancel;
    let mut listener_tasks = JoinSet::new();
    if CONFIG.tls.enabled {
        start_https(state, data_dir, &mut listener_tasks).await?;
    }
    // HTTP→HTTPS redirect listener (optional)
    if CONFIG.tls.enabled && CONFIG.tls.redirect_http {
        let http_addr: SocketAddr = CONFIG
            .bind_addr_with_port(CONFIG.tls.http_port)
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid HTTP redirect bind address: {e}"))?;
        let https_port = CONFIG.tls.port;
        let cancel_redirect = worker_cancel.clone();
        let http_listener = tokio::net::TcpListener::bind(http_addr)
            .await
            .map_err(|e| {
                anyhow::anyhow!("Failed to bind HTTP→HTTPS redirect listener on {http_addr}: {e}")
            })?;
        tracing::info!(target: "server", addr = %http_addr, "HTTP→HTTPS redirect listening");
        let _task_abort_handle = listener_tasks.spawn(async move {
            (
                "HTTP redirect",
                run_plain_http(
                    http_listener,
                    http::redirect_router(https_port),
                    cancel_redirect,
                )
                .await
                .map_err(anyhow::Error::from),
            )
        });
    }

    if let Some((listener, app)) = plaintext_server {
        let serve_cancel = worker_cancel.clone();
        let _task_abort_handle = listener_tasks.spawn(async move {
            (
                "HTTP",
                run_plain_http(listener, app, serve_cancel)
                    .await
                    .map_err(anyhow::Error::from),
            )
        });
    }

    Ok(listener_tasks)
}

/// Acceptor and bind errors propagate to startup before readiness is published.
async fn start_https(
    state: &AppState,
    data_dir: &std::path::Path,
    listener_tasks: &mut JoinSet<ListenerTaskResult>,
) -> anyhow::Result<()> {
    let cancel_tls = state.job_queue.cancel.clone();
    let app_tls = build_router(state.clone(), true);

    let https_addr: SocketAddr = CONFIG
        .bind_addr_with_port(CONFIG.tls.port)
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid HTTPS bind address: {e}"))?;

    // propagate build_acceptor errors as hard failures.
    let acceptor = crate::tls::build_acceptor(&CONFIG.tls, data_dir)
        .map_err(|e| anyhow::anyhow!("TLS init failed — cannot start HTTPS listener: {e}"))?;

    match acceptor {
        Some(crate::tls::Acceptor::Static(_arc_acceptor, server_cfg)) => {
            // Acceptor::Static now carries Arc<ServerConfig> directly alongside
            // the TlsAcceptor — pass it straight to axum-server.
            let rustls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(server_cfg);

            // pre-bind on the main task so failures surface here.
            let https_tcp = tokio::net::TcpListener::bind(https_addr)
                .await
                .map_err(|e| {
                    anyhow::anyhow!("Failed to bind HTTPS listener on {https_addr}: {e}")
                })?;

            tracing::info!(target: "server", addr = %https_addr, "HTTPS server listening");
            tracing::info!(
                target: "server",
                url = %format!("https://{https_addr}/admin"),
                "Admin panel available over HTTPS"
            );

            let _task_abort_handle = listener_tasks.spawn(async move {
                (
                    "HTTPS",
                    run_https_static(https_tcp, rustls_cfg, app_tls, cancel_tls)
                        .await
                        .map_err(anyhow::Error::from),
                )
            });
        }

        #[cfg(feature = "tls-acme")]
        Some(crate::tls::Acceptor::Acme(acme_acceptor, server_cfg, renewal)) => {
            let https_tcp = tokio::net::TcpListener::bind(https_addr)
                .await
                .map_err(|e| {
                    anyhow::anyhow!("Failed to bind HTTPS/ACME listener on {https_addr}: {e}")
                })?;

            tracing::info!(target: "server", addr = %https_addr, "HTTPS/ACME server listening");
            tracing::info!(
                target: "server",
                url = %format!("https://{https_addr}/admin"),
                "Admin panel available over HTTPS (ACME)"
            );

            let _task_abort_handle = listener_tasks.spawn(async move {
                let serve =
                    run_https_acme(https_tcp, acme_acceptor, server_cfg, app_tls, cancel_tls);
                let result = tokio::select! {
                    result = serve => result.map_err(anyhow::Error::from),
                    () = renewal => Err(anyhow::anyhow!("ACME renewal stopped unexpectedly")),
                };
                ("HTTPS/ACME", result)
            });
        }

        None => {
            return Err(anyhow::anyhow!(
                "TLS is enabled but no HTTPS acceptor was constructed"
            ));
        }
    }

    Ok(())
}

/// Apply shared HTTP/1 and HTTP/2 request-head limits to a connection builder.
fn configure_http_limits(
    builder: &mut hyper_util::server::conn::auto::Builder<hyper_util::rt::TokioExecutor>,
) {
    let _configured_http1 = builder
        .http1()
        .max_buf_size(http::HTTP_MAX_HEADER_BYTES)
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15));
    let _configured_http2 = builder
        .http2()
        .max_header_list_size(u32::try_from(http::HTTP_MAX_HEADER_BYTES).unwrap_or(u32::MAX))
        .max_concurrent_streams(128);
}

/// Listener label paired with its task result.
pub(super) type ListenerTaskResult = (&'static str, anyhow::Result<()>);

/// Wait for the next listener task to exit and classify its result.
pub(super) async fn next_listener_exit(
    listeners: &mut JoinSet<ListenerTaskResult>,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    match listeners.join_next().await {
        Some(Ok((_, Ok(())))) if cancel.is_cancelled() => Ok(()),
        Some(Ok((listener, Ok(())))) => {
            anyhow::bail!("{listener} listener stopped unexpectedly")
        }
        Some(Ok((listener, Err(error)))) => {
            Err(error).with_context(|| format!("{listener} listener failed"))
        }
        Some(Err(error)) => Err(anyhow::anyhow!("Listener task failed: {error}")),
        None => pending().await,
    }
}

/// Drain listener tasks, forcing shutdown after the graceful timeout.
pub(super) async fn finish_listener_tasks(
    listeners: &mut JoinSet<ListenerTaskResult>,
) -> anyhow::Result<()> {
    let mut first_error = None;
    let drain = async {
        loop {
            let next_result = listeners.join_next().await;
            let Some(result) = next_result else {
                break;
            };
            let result = match result {
                Ok((_, Ok(()))) => Ok(()),
                Ok((listener, Err(error))) => {
                    Err(error).with_context(|| format!("{listener} listener failed"))
                }
                Err(error) => Err(anyhow::anyhow!("Listener task failed: {error}")),
            };
            if first_error.is_none() {
                first_error = result.err();
            }
        }
    };

    if tokio::time::timeout(
        crate::restart::HTTP_DRAIN.saturating_add(Duration::from_secs(2)),
        drain,
    )
    .await
    .is_err()
    {
        tracing::warn!(
            target: "server",
            "Forcing disconnect of active listener clients during shutdown"
        );
        listeners.shutdown().await;
    }
    first_error.map_or(Ok(()), Err)
}

/// Drive shutdown in the listener task so a failed server cannot leave behind
/// an independent task waiting for cancellation.
async fn serve_until_cancelled(
    handle: axum_server::Handle<SocketAddr>,
    cancel: CancellationToken,
    serve: impl Future<Output = std::io::Result<()>> + Send,
) -> std::io::Result<()> {
    tokio::pin!(serve);
    tokio::select! {
        result = &mut serve => result,
        () = cancel.cancelled() => {
            handle.graceful_shutdown(Some(crate::restart::HTTP_DRAIN));
            serve.await
        }
    }
}

/// Serve a pre-bound plaintext listener until cancellation.
async fn run_plain_http(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let handle = axum_server::Handle::new();
    let std_listener = listener.into_std()?;
    let mut server = axum_server::from_tcp(std_listener)?.map(connections::BoundedAcceptor::new);
    configure_http_limits(server.http_builder());
    let serve = server
        .handle(handle.clone())
        .serve(app.into_make_service_with_connect_info::<SocketAddr>());
    serve_until_cancelled(handle, cancel, serve).await
}

// HTTPS listener (static path: self-signed or manual PEM)
// Uses axum-server which preserves ConnectInfo<SocketAddr> so the IP-banning
// and rate-limiting middleware in middleware/mod.rs continues to work correctly.
//
// Accepts a pre-bound TcpListener instead of a SocketAddr so the
// actual socket bind (and any OS-level failure) happens on the main task in
// start_https() where errors propagate with `?`.  axum_server::from_tcp_rustls
// takes ownership of the already-bound std::TcpListener and does not re-bind.
// The "HTTPS server listening" log is emitted by start_https() after the pre-bind
// succeeds, so it is never printed for a socket that wasn't actually bound.
/// Serve HTTPS on a pre-bound listener with a static Rustls configuration.
///
/// # Errors
///
/// Returns an I/O error when the listener conversion, server construction, or
/// connection-serving loop fails.
async fn run_https_static(
    listener: tokio::net::TcpListener,
    tls_config: axum_server::tls_rustls::RustlsConfig,
    app: axum::Router,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let handle = axum_server::Handle::new();
    // Convert tokio TcpListener → std TcpListener for axum_server::from_tcp_rustls.
    // set_nonblocking(true) is required — axum-server expects a non-blocking socket.
    let std_listener = listener.into_std()?;
    let mut server = axum_server::from_tcp_rustls(std_listener, tls_config)?
        .map(connections::BoundedAcceptor::new);
    configure_http_limits(server.http_builder());

    let serve = server
        .handle(handle.clone())
        .serve(app.into_make_service_with_connect_info::<SocketAddr>());
    serve_until_cancelled(handle, cancel, serve).await
}

/// Keep failed connection diagnostics separate from the listener admission loop.
#[cfg(feature = "tls-acme")]
fn log_acme_connection_failure(error: &tokio::task::JoinError) {
    tracing::warn!(target: "server", %error, "ACME HTTPS connection task failed");
}

// HTTPS listener (ACME / Let's Encrypt path)
// ACME requires a manual accept loop because AcmeAcceptor::accept() must
// inspect each connection for TLS-ALPN-01 challenges before the TLS handshake
// completes. axum-server cannot intercept at that level.
//
// ConnectInfo<SocketAddr> is injected manually into each request so that the
// IP-banning and rate-limiting middleware in middleware/mod.rs continues to work.
#[cfg(feature = "tls-acme")]
/// Serve HTTPS with the ACME TLS-ALPN acceptor until cancellation.
///
/// # Errors
///
/// Returns an I/O error when accepting a TCP connection fails.
async fn run_https_acme(
    listener: tokio::net::TcpListener,
    acme_acceptor: Arc<rustls_acme::AcmeAcceptor>,
    server_cfg: Arc<rustls::ServerConfig>,
    app: axum::Router,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    use hyper_util::{
        rt::{TokioExecutor, TokioIo},
        server::conn::auto,
    };
    use tower::Service as _;

    let mut connections = JoinSet::new();
    let connection_slots = Arc::new(tokio::sync::Semaphore::new(256));
    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                tracing::info!(target: "server", "HTTPS/ACME listener shutting down");
                break;
            }
            result = listener.accept() => {
                let (tcp, peer_addr) = result?;
                let Ok(permit) = Arc::clone(&connection_slots).try_acquire_owned() else { continue; };

                let acme_acceptor = Arc::clone(&acme_acceptor);
                let server_cfg = Arc::clone(&server_cfg);
                let svc           = app.clone();

                let _task_abort_handle = connections.spawn(async move {
                    use tokio_util::compat::{TokioAsyncReadCompatExt as _, FuturesAsyncReadCompatExt as _};
                    // rustls-acme requires futures::{AsyncRead, AsyncWrite}; wrap
                    // the tokio TcpStream with the tokio-util compat shim.
                    let _connection_permit = permit;
                    let tcp = tcp.compat();
                    let Ok(accepted) = tokio::time::timeout(Duration::from_secs(15), acme_acceptor.accept(tcp)).await else { return; };
                    match accepted {
                        Ok(Some(start)) => {
                            let Ok(handshake) = tokio::time::timeout(Duration::from_secs(15), start.into_stream(server_cfg)).await else { return; };
                            match handshake {
                                Ok(tls_stream) => {
                                    // Convert the futures-io TLS stream back to a
                                    // tokio-io stream so TokioIo / hyper can use it.
                                    let io = TokioIo::new(tls_stream.compat());
                                    // hyper::service::service_fn requires Fn (not FnMut), but
                                    // Tower's Service::call takes &mut self. Clone the router
                                    // per-request — axum::Router is Arc-backed so this is cheap.
                                    let svc = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                        let (mut parts, body) = req.into_parts();
                                        let _previous_value = parts.extensions.insert(axum::extract::ConnectInfo(peer_addr));
                                        let request = axum::extract::Request::from_parts(
                                            parts,
                                            axum::body::Body::new(body),
                                        );
                                        svc.clone().call(request)
                                    });
                                    let mut builder = auto::Builder::new(TokioExecutor::new());
                                    configure_http_limits(&mut builder);
                                    let connection_result = builder.serve_connection(io, svc).await;
                                    if let Err(e) = connection_result {
                                        tracing::debug!(
                                            target: "server",
                                            peer = %peer_addr,
                                            error = %e,
                                            "ACME HTTPS connection error"
                                        );
                                    }
                                }
                                Err(e) => tracing::debug!(
                                    target: "server",
                                    peer = %peer_addr,
                                    error = %e,
                                    "TLS handshake failed"
                                ),
                            }
                        }
                        Ok(None) => { /* ACME challenge — handled internally, no action needed */ }
                        Err(e)   => tracing::debug!(
                            target: "server",
                            peer = %peer_addr,
                            error = %e,
                            "ACME acceptor error"
                        ),
                    }
                });
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result {
                    log_acme_connection_failure(&error);
                }
            }
        }
    }

    let drain_connections = async {
        loop {
            let next_result = connections.join_next().await;
            let Some(result) = next_result else {
                break;
            };
            if let Err(error) = result {
                tracing::warn!(
                    target: "server",
                    %error,
                    "ACME HTTPS connection task failed during shutdown"
                );
            }
        }
    };
    if tokio::time::timeout(crate::restart::HTTP_DRAIN, drain_connections)
        .await
        .is_err()
    {
        connections.shutdown().await;
    }
    Ok(())
}
