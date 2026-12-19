//! Coordinate startup in dependency order and transfer task ownership to shutdown.

use super::{
    console,
    status::{ACTIVE_IPS, ACTIVE_UPLOADS, IN_FLIGHT},
};
use crate::{
    config::{
        CONFIG, data_dir, generate_settings_file_if_missing, migrate_runtime_layout_if_needed,
    },
    middleware::AppState,
};
use anyhow::Context as _;
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{sync::Mutex, task::JoinSet};

mod background;
mod listeners;
mod services;
mod shutdown;
mod startup;
mod terminal;

/// Keep CLI log filters stable across the module move.
const LOG_TARGET: &str = "rustchan_cli::server::server";

/// Admitted operations may still be running when keyboard dispatch stops.
type ConsoleOperations = Arc<Mutex<JoinSet<()>>>;

/// Return whether background maintenance can safely start at the current load.
fn should_run_background_maintenance(state: &AppState, max_in_flight: u64) -> bool {
    !state.maintenance_gate.is_active()
        && ACTIVE_UPLOADS.load(Ordering::Relaxed) == 0
        && IN_FLIGHT.load(Ordering::Relaxed) <= max_in_flight
}

/// Validates an operator-configured interval before constructing timer state.
/// Zero remains available to callers as the existing disabled-period sentinel.
fn configured_timer_interval(
    value: u64,
    seconds_per_unit: u64,
    label: &str,
) -> anyhow::Result<Duration> {
    let seconds = value
        .checked_mul(seconds_per_unit)
        .with_context(|| format!("{label} interval overflows"))?;
    let interval = Duration::from_secs(seconds);
    anyhow::ensure!(
        tokio::time::Instant::now().checked_add(interval).is_some(),
        "{label} interval exceeds the supported timer range"
    );
    Ok(interval)
}

/// Initialize and run the configured HTTP, HTTPS, Tor, and background services.
///
/// # Errors
///
/// Returns an error when configuration validation, filesystem or database
/// initialization, listener startup, or coordinated listener execution fails.
pub async fn run_server(port_override: Option<u16>) -> anyhow::Result<()> {
    crate::updates::check_legacy_state()?;
    let early_data_dir = data_dir();
    std::fs::create_dir_all(&early_data_dir)?;
    migrate_runtime_layout_if_needed()?;

    generate_settings_file_if_missing();

    // Validate critical configuration values immediately — fail fast with a
    // clear error rather than discovering misconfiguration at runtime (#8).
    CONFIG.validate()?;

    let schedule = services::Schedule::configured()?;
    let data_dir = super::parent_dir_or_current(std::path::Path::new(&CONFIG.database_path));

    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(&CONFIG.upload_dir)?;

    let bind_addr: String = port_override.map_or_else(
        || CONFIG.bind_addr.clone(),
        |p| CONFIG.bind_addr_with_port(p),
    );

    let pool = crate::db::init_pool()?;
    let (media, jobs) = startup::initialize(&pool).await?;
    let capabilities = startup::capabilities()?;
    let bind_port = backend_port(&bind_addr);
    let retention = startup::recover_jobs(&pool)?;
    let (state, worker_handles) = services::start_workers(pool, capabilities);
    let worker_cancel = state.job_queue.cancel.clone();
    // Also cancel on a bind, console, or readiness error before supervision.
    let _cancel_on_exit = worker_cancel.clone().drop_guard();
    let start_time = Instant::now();
    let mut background_tasks = JoinSet::new();
    let console_operations = ConsoleOperations::default();
    services::start_periodic(
        &mut background_tasks,
        &state,
        &schedule,
        startup::Recovery {
            media,
            jobs,
            retention,
        },
    );

    let plaintext = listeners::bind_plaintext(&state, &bind_addr, bind_port).await?;
    tracing::info!(target: "server", path = %data_dir.display(), "Data directory");

    // Install shutdown handling before raw first-run input can begin.
    let signal_cancel = worker_cancel.clone();
    let _signal_task_abort_handle = background_tasks.spawn(async move {
        tokio::select! {
            () = shutdown::shutdown_signal() => signal_cancel.cancel(),
            () = signal_cancel.cancelled() => {},
        }
        console::cleanup();
    });

    let has_interactive_console = console::capabilities::interactive();

    terminal::first_run(&state, has_interactive_console);
    if worker_cancel.is_cancelled() {
        return Ok(());
    }
    let terminal = terminal::start(
        &state,
        &mut background_tasks,
        plaintext.as_ref(),
        bind_port,
        start_time,
        has_interactive_console,
    )?;
    // Start Tor after the TUI so its logs do not disrupt terminal setup.
    let tor_handle = crate::detect::detect_tor(
        CONFIG.enable_tor_support,
        bind_port,
        &data_dir,
        Arc::clone(&state.status.onion_address),
        worker_cancel.clone(),
    );

    if let Some(terminal) = terminal {
        terminal::dispatch(terminal, &state, &mut background_tasks, &console_operations);
    }
    let listeners = listeners::start(&state, plaintext, &data_dir).await?;
    state.status.mark_ready(&state.db)?;
    shutdown::supervise(
        &state,
        listeners,
        worker_handles,
        tor_handle,
        background_tasks,
        console_operations,
    )
    .await
}

/// Use the effective plaintext port for the local Tor backend.
fn backend_port(bind_addr: &str) -> u16 {
    // Derive bind_port from `bind_addr` (which already incorporates port_override).
    // rsplit_once(':') handles both IPv4 ("0.0.0.0:9000") and IPv6 ("[::1]:9000").
    // Warn when Tor must fall back to a port that may not match the HTTP listener.
    bind_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or_else(|| {
            tracing::warn!(
                target: "server",
                bind_addr = %bind_addr,
                fallback = 8_080_i32,
                "Could not parse port from bind_addr — Tor proxy will use port 8080"
            );
            8080
        })
}
