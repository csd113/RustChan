//! First-run interaction, periodic console sampling and admitted operations.

use super::{ConsoleOperations, LOG_TARGET, listeners::Plaintext};
use crate::{config::CONFIG, middleware::AppState, server::console};
use console::{ConsoleAction, ConsoleState};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinSet,
};

/// Resources needed to dispatch input after Tor startup.
pub(super) struct Terminal {
    /// Latest console measurements.
    metrics: console::SharedStats,
    /// Interactive view and form state.
    console: console::SharedConsoleState,
    /// Request an immediate statistics sample.
    force_reload: Arc<Notify>,
    /// Keyboard events from the terminal thread.
    key_rx: mpsc::Receiver<console::input::KeyEvent>,
    /// Wake the renderer after transitions.
    redraw: console::RedrawSignal,
}

/// Resolve initial credentials before starting any keyboard handler.
pub(super) fn first_run(state: &AppState, has_interactive_console: bool) {
    let pool = &state.db;
    let worker_cancel = &state.job_queue.cancel;
    if crate::db::has_no_admin(pool) {
        if has_interactive_console {
            let stdin = std::io::stdin();
            // Acquire and immediately pass the stdin lock to the wizard.
            // The lock is released when `reader` drops at the end of this block,
            // before spawn_keyboard_handler acquires its own stdin lock below.
            let mut reader = std::io::BufReader::new(stdin.lock());
            console::prompt_create_first_admin(pool, &mut reader, worker_cancel);
        } else {
            tracing::warn!(
                target: "startup",
                "No admin accounts exist — run: rustchan-cli admin create-admin <username> <password>"
            );
        }
    }
}

/// Start console sampling and enter the alternate screen before Tor logs.
pub(super) fn start(
    state: &AppState,
    background_tasks: &mut JoinSet<()>,
    plaintext_server: Option<&Plaintext>,
    bind_port: u16,
    start_time: Instant,
    has_interactive_console: bool,
) -> anyhow::Result<Option<Terminal>> {
    if !has_interactive_console && !console::capabilities::plain() {
        return Ok(None);
    }
    let http_port = match plaintext_server {
        Some((listener, _)) => listener.local_addr()?.port(),
        None => bind_port,
    };
    let shared_stats: console::SharedStats =
        Arc::new(tokio::sync::RwLock::new(console::ChanStats {
            http_port,
            ..console::ChanStats::default()
        }));
    let console_state: console::SharedConsoleState =
        Arc::new(tokio::sync::RwLock::new(ConsoleState::default()));
    let force_reload_notify = Arc::new(Notify::new());

    start_sampling(
        state,
        background_tasks,
        &shared_stats,
        &force_reload_notify,
        start_time,
        http_port,
    );
    if !has_interactive_console {
        return Ok(None);
    }
    Ok(match console::start(&shared_stats, &console_state) {
        Ok((key_rx, redraw)) => Some(Terminal {
            metrics: shared_stats,
            console: console_state,
            force_reload: force_reload_notify,
            key_rx,
            redraw,
        }),
        Err(error) => {
            tracing::warn!(target: "console", %error, "Console initialization failed; continuing with plain logs");
            None
        }
    })
}

/// Register the sampler and two independent filesystem collectors.
fn start_sampling(
    state: &AppState,
    background_tasks: &mut JoinSet<()>,
    shared_stats: &console::SharedStats,
    force_reload_notify: &Arc<Notify>,
    start_time: Instant,
    http_port: u16,
) {
    let worker_cancel = &state.job_queue.cancel;
    // Stats refresh task — polls DB every 3 s (or immediately on [R]).
    // The sampler owns monotonic request baselines, bounded history and a
    // thirty-second storage cache; collection never blocks input/rendering.
    {
        let runtime_stats = state.clone();
        let stats_w = Arc::clone(shared_stats);
        let cancel_stats = worker_cancel.clone();
        let onion_addr = Arc::clone(&state.status.onion_address);
        let force_reload = Arc::clone(force_reload_notify);
        let _task_abort_handle = background_tasks.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut sampler = console::stats::Sampler::new(start_time);
            let mut last_collection: Option<Instant> = None;
            let mut last_plain: Option<Instant> = None;
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    () = force_reload.notified() => {
                        interval.reset();
                    }
                    () = cancel_stats.cancelled() => {
                        tracing::debug!(target: LOG_TARGET, "Stats refresh task shutting down");
                        return;
                    }
                }
                // Coalesce manual refreshes: never sample faster than 1 Hz.
                if let Some(previous) = last_collection {
                    let earliest = previous
                        .checked_add(Duration::from_secs(1))
                        .unwrap_or(previous);
                    tokio::select! {
                        () = tokio::time::sleep_until(earliest.into()) => {},
                        () = cancel_stats.cancelled() => return,
                    }
                }
                last_collection = Some(Instant::now());
                let onion = onion_addr.read().await.clone();
                let mut snap = tokio::task::block_in_place(|| {
                    sampler.collect(&runtime_stats, onion, http_port)
                });
                let mut current = stats_w.write().await;
                snap.db_files = current.db_files;
                snap.db_files_sampled_at = current.db_files_sampled_at;
                snap.db_files_error.clone_from(&current.db_files_error);
                snap.upload_bytes = current.upload_bytes;
                snap.storage_sampled_at = current.storage_sampled_at;
                snap.storage_error.clone_from(&current.storage_error);
                if console::capabilities::plain()
                    && last_plain.is_none_or(|time| time.elapsed() >= Duration::from_secs(15))
                {
                    console::print_plain(&snap);
                    last_plain = Some(Instant::now());
                }
                *current = snap;
            }
        });
    }

    // Independent filesystem collectors retain their last successful samples.
    for uploads in [false, true] {
        let filesystem_metrics = Arc::clone(shared_stats);
        let cancel = worker_cancel.clone();
        let data_access = state.data_access.clone();
        let _collector_abort_handle = background_tasks.spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(if uploads { 30 } else { 3 }));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        _ = interval.tick() => {},
                        () = cancel.cancelled() => return,
                    }
                    let Some(access) = data_access.try_read() else {
                        let mut current = filesystem_metrics.write().await;
                        if uploads { current.storage_error = Some("Upload collection suspended by maintenance/recovery".to_owned()); }
                        else { current.db_files_error = Some("File collection suspended by maintenance/recovery".to_owned()); }
                        drop(current);
                        continue;
                    };
                    let result = tokio::task::spawn_blocking(move || {
                        let _access = access;
                        if uploads { console::stats::dir_size_bytes(&CONFIG.upload_dir).map(|bytes| [bytes, 0, 0]) }
                        else { console::stats::database_file_sizes() }
                    }).await;
                    let mut current = filesystem_metrics.write().await;
                    match result {
                        Ok(Ok(bytes)) => {
                            if uploads {
                                current.upload_bytes = bytes.first().copied().unwrap_or(-1);
                                current.storage_sampled_at = Some(Instant::now());
                                current.storage_error = None;
                            } else {
                                current.db_files = bytes;
                                current.db_files_sampled_at = Some(Instant::now());
                                current.db_files_error = None;
                            }
                        }
                        Ok(Err(_)) | Err(_) => {
                            if uploads { current.storage_error = Some("Upload scan unavailable or exceeded 100000 entries/2s; retaining last value".to_owned()); }
                            else { current.db_files_error = Some("Database file sizes unavailable; retaining last value".to_owned()); }
                        }
                    }
                }
            });
    }
}

/// Start the keyboard dispatcher. Keep admitted blocking work in the separate
/// operation set so shutdown cannot checkpoint while it can still write.
pub(super) fn dispatch(
    terminal: Terminal,
    state: &AppState,
    background_tasks: &mut JoinSet<()>,
    console_operations: &ConsoleOperations,
) {
    let Terminal {
        metrics,
        console,
        force_reload,
        mut key_rx,
        redraw,
    } = terminal;
    let worker_cancel = &state.job_queue.cancel;
    let cancel_d = worker_cancel.clone();
    let shutdown_tx = worker_cancel.clone();
    let operation_pool = state.db.clone();
    let admitted_operations = Arc::clone(console_operations);
    let operation_access = state.data_access.clone();
    let _task_abort_handle = background_tasks.spawn(async move {
            loop {
                let next_key = tokio::select! {
                    biased;
                    () = cancel_d.cancelled() => {
                        console::cleanup();
                        return;
                    }
                    key = key_rx.recv() => key,
                };
                let Some(key) = next_key else {
                    console::cleanup();
                    return;
                };
                if !console::is_active() || cancel_d.is_cancelled() {
                    return;
                }
                let size = crossterm::terminal::size().unwrap_or((0, 0));
                let snapshot = metrics.read().await;
                let action = {
                    let mut app = console.write().await;
                    if !console::is_active() || cancel_d.is_cancelled() {
                        return;
                    }
                    app.reconcile_data(&snapshot);
                    let count = app.board_filter.row_count;
                    app.handle_key(&key, count, size)
                };
                drop(snapshot);
                redraw.notify_one();

                match action {
                    ConsoleAction::None => {}
                    ConsoleAction::Reload => {
                        force_reload.notify_one();
                    }
                    ConsoleAction::Shutdown { forced } => {
                        if forced {
                            tracing::info!(target: "server", "Graceful shutdown initiated by Ctrl-C");
                        } else {
                            tracing::info!(target: "server", "Graceful shutdown initiated from console");
                        }
                        console::cleanup();
                        shutdown_tx.cancel();
                        return;
                    }
                    ConsoleAction::Submit(request) => {
                        let Some(access) = admit_console_operation(&operation_access, &console, &request).await else {
                            redraw.notify_one();
                            continue;
                        };
                        let request_for_work = request.clone();
                        let pool_for_work = operation_pool.clone();
                        let state_for_work = Arc::clone(&console);
                        let reload_after_work = Arc::clone(&force_reload);
                        let redraw_after_work = Arc::clone(&redraw);
                        let mut operations = admitted_operations.lock().await;
                        while let Some(result) = operations.try_join_next() {
                            if let Err(error) = result {
                                tracing::error!(target: LOG_TARGET, %error, "Console operation task failed");
                            }
                        }
                        let _operation_abort_handle = operations.spawn(async move {
                            let result = tokio::task::spawn_blocking(move || {
                                let _access = access;
                                console::wizard::execute(&request_for_work, &pool_for_work)
                            })
                            .await
                            .unwrap_or_else(|error| Err(format!("Operation task failed: {error}")));
                            state_for_work
                                .write()
                                .await
                                .finish_operation(&request, result);
                            if request.refreshes_stats() {
                                reload_after_work.notify_one();
                            }
                            redraw_after_work.notify_one();
                        });
                    }
                }
            }
        });
}

/// Couple rejected admission with operation completion so Progress cannot be stranded.
async fn admit_console_operation(
    access: &crate::middleware::data_access::DataAccess,
    console: &console::SharedConsoleState,
    request: &console::OperationRequest,
) -> Option<crate::middleware::data_access::AccessLease> {
    let lease = access.try_read();
    if lease.is_none() {
        console.write().await.finish_operation(request, Err(
            "Operation rejected: backup, maintenance or recovery owns data access. Wait for it to finish, then retry; inspect System for recovery status.".to_owned()
        ));
    }
    lease
}

#[cfg(test)]
#[path = "tests/console_admission.rs"]
mod console_admission_tests;
