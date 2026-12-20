//! Health, readiness, and Prometheus-compatible metrics endpoints.

use std::sync::atomic::Ordering;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::config::CONFIG;
use crate::handlers::admin::{BackupListKind, full_backup_dir, list_backup_files};
use crate::middleware::AppState;

use crate::server::status::{ACTIVE_IPS, ACTIVE_UPLOADS, IN_FLIGHT, REQUEST_COUNT};

#[derive(Serialize)]
/// Minimal liveness response.
struct HealthPayload {
    /// Liveness status label.
    status: &'static str,
}

#[derive(Serialize)]
// This type mirrors serialized or render state, so the boolean count is an intentional tradeoff.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the detailed readiness schema reports independent subsystem states"
)]
/// Detailed readiness response.
struct ReadyPayload {
    /// Running application package version.
    version: &'static str,
    /// Aggregate readiness label.
    status: &'static str,
    /// Whether the database accepts queries and has the expected schema.
    database_ready: bool,
    /// Expected schema version.
    database_schema_version: &'static str,
    /// Whether the schema matches the expected release baseline.
    database_schema_valid: bool,
    /// Whether Tor support is configured.
    tor_enabled: bool,
    /// Whether the onion service has published an address.
    tor_onion_ready: bool,
    /// Pending worker-queue job count.
    worker_queue_pending: i64,
    /// Failed media-processing job count.
    media_processing_failed: i64,
    /// Whether a maintenance operation is active.
    maintenance_active: bool,
    /// Active maintenance operation label.
    maintenance_label: Option<String>,
    /// Whether the newest full backup passed verification.
    latest_full_backup_verified: bool,
    /// Age of the newest full backup in hours.
    latest_full_backup_age_hours: Option<i64>,
}

#[derive(Serialize)]
/// Public readiness response without operational internals.
struct PublicReadyPayload {
    /// Running application package version; no release-discovery metadata.
    version: &'static str,
    /// Aggregate readiness label.
    status: &'static str,
}

/// Return process liveness.
pub(super) async fn healthz() -> impl IntoResponse {
    Json(HealthPayload { status: "ok" })
}

/// Return configured public or detailed readiness.
pub(super) async fn readyz(State(state): State<AppState>) -> Response {
    let mut response = readyz_response(state, CONFIG.public_readiness_details).await;
    if let Ok(value) = axum::http::HeaderValue::from_str(&crate::restart::INSTANCE.to_string()) {
        let _previous_value = response.headers_mut().insert("x-rustchan-instance", value);
    }
    response
}

/// Build a readiness response with optional operational details.
#[expect(
    clippy::too_many_lines,
    reason = "readiness computes one coherent subsystem snapshot before serializing its response"
)]
async fn readyz_response(state: AppState, include_details: bool) -> Response {
    if !include_details {
        let database_ready = tokio::task::spawn_blocking({
            let pool = state.db.clone();
            move || {
                pool.get().is_ok_and(|conn| {
                    // Public readiness stays bounded: the full integrity scan
                    // runs in the detailed response, at startup, and in the
                    // admin health view.
                    crate::db::database_ready_probe(&conn).is_ok()
                })
            }
        })
        .await
        .unwrap_or(false);

        let database_ready = database_ready && !state.job_queue.cancel.is_cancelled();
        let status_label = if database_ready { "ready" } else { "degraded" };
        let status = if database_ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        return (
            status,
            Json(PublicReadyPayload {
                version: env!("CARGO_PKG_VERSION"),
                status: status_label,
            }),
        )
            .into_response();
    }

    let (
        database_ready,
        database_schema_valid,
        media_processing_failed,
        latest_full_backup_verified,
        latest_full_backup_age_hours,
    ) = tokio::task::spawn_blocking({
        let pool = state.db.clone();
        move || -> (bool, bool, i64, bool, Option<i64>) {
            let full_backups = list_backup_files(&full_backup_dir(), BackupListKind::Full);
            let latest_backup = full_backups.first().cloned();
            let latest_full_backup_verified =
                latest_backup.as_ref().is_some_and(|backup| backup.verified);
            let latest_full_backup_age_hours = latest_backup.and_then(|backup| {
                backup
                    .modified_epoch
                    .map(|ts| jiff::Timestamp::now().as_second().saturating_sub(ts).max(0) / 3600)
            });
            pool.get().map_or(
                (
                    false,
                    false,
                    0,
                    latest_full_backup_verified,
                    latest_full_backup_age_hours,
                ),
                |conn| {
                    let ready = conn
                        .query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
                        .is_ok_and(|value| value == 1);
                    let schema_valid = crate::db::verify_database_schema(&conn).is_ok();
                    let failed = crate::db::count_posts_by_media_processing_state(
                        &conn,
                        crate::db::MEDIA_PROCESSING_FAILED,
                    )
                    .unwrap_or(0);
                    (
                        ready && schema_valid,
                        schema_valid,
                        failed,
                        latest_full_backup_verified,
                        latest_full_backup_age_hours,
                    )
                },
            )
        }
    })
    .await
    .unwrap_or((false, false, 0, false, None));

    let tor_onion_ready = if CONFIG.enable_tor_support {
        state.status.onion_address.read().await.is_some()
    } else {
        false
    };
    let database_ready = database_ready && !state.job_queue.cancel.is_cancelled();
    let status_label = if database_ready { "ready" } else { "degraded" };
    let status = if database_ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let payload = ReadyPayload {
        version: env!("CARGO_PKG_VERSION"),
        status: status_label,
        database_ready,
        database_schema_version: crate::db::baseline_schema_version(),
        database_schema_valid,
        tor_enabled: CONFIG.enable_tor_support,
        tor_onion_ready,
        worker_queue_pending: state.job_queue.pending_count(),
        media_processing_failed,
        maintenance_active: state.maintenance_gate.is_active(),
        maintenance_label: state.maintenance_gate.active_label(),
        latest_full_backup_verified,
        latest_full_backup_age_hours,
    };
    (status, Json(payload)).into_response()
}

/// Return public metrics when explicitly enabled.
pub(super) async fn metrics(State(state): State<AppState>) -> Response {
    if !CONFIG.public_metrics_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    metrics_response(state).await
}

/// Build the Prometheus text exposition.
#[expect(
    clippy::too_many_lines,
    reason = "keeping metric declarations and values together prevents exposition-order drift"
)]
async fn metrics_response(state: AppState) -> Response {
    let backup = &state.backup_progress;
    let media_reconcile = crate::media::reconcile::metrics_snapshot();
    let tor_onion_ready = if CONFIG.enable_tor_support {
        state.status.onion_address.read().await.is_some()
    } else {
        false
    };
    let (
        media_processing_pending,
        media_processing_failed,
        database_schema_valid,
        full_backup_count,
        latest_full_backup_verified,
        latest_full_backup_age_seconds,
    ) = tokio::task::spawn_blocking({
        let pool = state.db.clone();
        move || -> (i64, i64, bool, i64, bool, i64) {
            let full_backups = list_backup_files(&full_backup_dir(), BackupListKind::Full);
            let full_backup_count = i64::try_from(full_backups.len()).unwrap_or(i64::MAX);
            let latest_full_backup_verified = full_backups
                .first()
                .is_some_and(|backup_file| backup_file.verified);
            let latest_full_backup_age_seconds = full_backups
                .first()
                .and_then(|backup_file| backup_file.modified_epoch)
                .map_or(-1, |ts| {
                    jiff::Timestamp::now().as_second().saturating_sub(ts).max(0)
                });
            pool.get().map_or(
                (
                    0,
                    0,
                    false,
                    full_backup_count,
                    latest_full_backup_verified,
                    latest_full_backup_age_seconds,
                ),
                |conn| {
                    let database_schema_valid = crate::db::verify_database_schema(&conn).is_ok();
                    (
                        crate::db::count_posts_by_media_processing_state(
                            &conn,
                            crate::db::MEDIA_PROCESSING_PENDING,
                        )
                        .unwrap_or(0),
                        crate::db::count_posts_by_media_processing_state(
                            &conn,
                            crate::db::MEDIA_PROCESSING_FAILED,
                        )
                        .unwrap_or(0),
                        database_schema_valid,
                        full_backup_count,
                        latest_full_backup_verified,
                        latest_full_backup_age_seconds,
                    )
                },
            )
        }
    })
    .await
    .unwrap_or((0, 0, false, 0, false, -1));

    let pool_state = state.db.state();
    let database_bytes = tokio::fs::metadata(&CONFIG.database_path)
        .await
        .map_or(-1, |metadata| {
            i64::try_from(metadata.len()).unwrap_or(i64::MAX)
        });
    let wal_bytes = tokio::fs::metadata(format!("{}-wal", CONFIG.database_path))
        .await
        .map_or(-1, |metadata| {
            i64::try_from(metadata.len()).unwrap_or(i64::MAX)
        });

    let body = format!(
        concat!(
            "# TYPE rustchan_requests_total counter\n",
            "rustchan_requests_total {}\n",
            "# TYPE rustchan_requests_in_flight gauge\n",
            "rustchan_requests_in_flight {}\n",
            "# TYPE rustchan_active_uploads gauge\n",
            "rustchan_active_uploads {}\n",
            "# TYPE rustchan_active_clients gauge\n",
            "rustchan_active_clients {}\n",
            "# TYPE rustchan_job_queue_pending gauge\n",
            "rustchan_job_queue_pending {}\n",
            "# TYPE rustchan_job_queue_dropped_total counter\n",
            "rustchan_job_queue_dropped_total {}\n",
            "# TYPE rustchan_media_processing_pending gauge\n",
            "rustchan_media_processing_pending {}\n",
            "# TYPE rustchan_media_processing_failed gauge\n",
            "rustchan_media_processing_failed {}\n",
            "# TYPE rustchan_media_reconcile_files_scanned_total counter\n",
            "rustchan_media_reconcile_files_scanned_total {}\n",
            "# TYPE rustchan_media_reconcile_references_scanned_total counter\n",
            "rustchan_media_reconcile_references_scanned_total {}\n",
            "# TYPE rustchan_media_reconcile_missing_references_total counter\n",
            "rustchan_media_reconcile_missing_references_total {}\n",
            "# TYPE rustchan_media_reconcile_safe_orphan_bytes_total counter\n",
            "rustchan_media_reconcile_safe_orphan_bytes_total {}\n",
            "# TYPE rustchan_media_reconcile_ambiguous_files_total counter\n",
            "rustchan_media_reconcile_ambiguous_files_total {}\n",
            "# TYPE rustchan_media_reconcile_repairs_total counter\n",
            "rustchan_media_reconcile_repairs_total {}\n",
            "# TYPE rustchan_media_reconcile_repair_conflicts_total counter\n",
            "rustchan_media_reconcile_repair_conflicts_total {}\n",
            "# TYPE rustchan_media_reconcile_scan_incomplete_total counter\n",
            "rustchan_media_reconcile_scan_incomplete_total {}\n",
            "# TYPE rustchan_database_schema_valid gauge\n",
            "rustchan_database_schema_valid{{version=\"{}\"}} {}\n",
            "# TYPE rustchan_database_pool_connections gauge\n",
            "rustchan_database_pool_connections {}\n",
            "# TYPE rustchan_database_pool_idle gauge\n",
            "rustchan_database_pool_idle {}\n",
            "# TYPE rustchan_database_file_bytes gauge\n",
            "rustchan_database_file_bytes {}\n",
            "# TYPE rustchan_database_wal_file_bytes gauge\n",
            "rustchan_database_wal_file_bytes {}\n",
            "# TYPE rustchan_full_backups_saved gauge\n",
            "rustchan_full_backups_saved {}\n",
            "# TYPE rustchan_latest_full_backup_verified gauge\n",
            "rustchan_latest_full_backup_verified {}\n",
            "# TYPE rustchan_latest_full_backup_age_seconds gauge\n",
            "rustchan_latest_full_backup_age_seconds {}\n",
            "# TYPE rustchan_maintenance_active gauge\n",
            "rustchan_maintenance_active {}\n",
            "# TYPE rustchan_backup_phase gauge\n",
            "rustchan_backup_phase {}\n",
            "# TYPE rustchan_backup_files_done gauge\n",
            "rustchan_backup_files_done {}\n",
            "# TYPE rustchan_backup_files_total gauge\n",
            "rustchan_backup_files_total {}\n",
            "# TYPE rustchan_backup_bytes_done gauge\n",
            "rustchan_backup_bytes_done {}\n",
            "# TYPE rustchan_backup_bytes_total gauge\n",
            "rustchan_backup_bytes_total {}\n",
            "# TYPE rustchan_tor_enabled gauge\n",
            "rustchan_tor_enabled {}\n",
            "# TYPE rustchan_tor_onion_ready gauge\n",
            "rustchan_tor_onion_ready {}\n"
        ),
        REQUEST_COUNT.load(Ordering::Relaxed),
        IN_FLIGHT.load(Ordering::Relaxed),
        ACTIVE_UPLOADS.load(Ordering::Relaxed),
        ACTIVE_IPS.len(),
        state.job_queue.pending_count(),
        state.job_queue.dropped_count(),
        media_processing_pending,
        media_processing_failed,
        media_reconcile.files_scanned_total,
        media_reconcile.references_scanned_total,
        media_reconcile.missing_references_total,
        media_reconcile.safe_orphan_bytes_total,
        media_reconcile.ambiguous_files_total,
        media_reconcile.repairs_total,
        media_reconcile.repair_conflicts_total,
        media_reconcile.incomplete_scans_total,
        crate::db::baseline_schema_version(),
        u8::from(database_schema_valid),
        pool_state.connections,
        pool_state.idle_connections,
        database_bytes,
        wal_bytes,
        full_backup_count,
        u8::from(latest_full_backup_verified),
        latest_full_backup_age_seconds,
        u8::from(state.maintenance_gate.is_active()),
        backup.phase.load(Ordering::Relaxed),
        backup.files_done.load(Ordering::Relaxed),
        backup.files_total.load(Ordering::Relaxed),
        backup.bytes_done.load(Ordering::Relaxed),
        backup.bytes_total.load(Ordering::Relaxed),
        u8::from(CONFIG.enable_tor_support),
        u8::from(tor_onion_ready),
    );

    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}
