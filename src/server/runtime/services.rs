//! Construct shared state and start the worker pool and periodic services.

use super::{
    background, configured_timer_interval,
    startup::{Capabilities, Recovery},
};
use crate::{config::CONFIG, db::DbPool, middleware::AppState};
use anyhow::Context as _;
use std::{sync::Arc, time::Duration};
use tokio::task::{JoinHandle, JoinSet};

/// Checked timer values, validated before database initialization.
pub(super) struct Schedule {
    /// Interval for the bounded managed-media scan.
    media_reconcile_interval: Duration,
    /// Scheduled compaction interval.
    vacuum_interval: Duration,
    /// WAL checkpoint interval.
    wal_interval: Duration,
    /// Poll vote cleanup cadence.
    poll_cleanup_interval: Duration,
    /// Expired poll retention in timestamp units.
    poll_retention_cutoff_secs: i64,
}

impl Schedule {
    /// Validate even disabled schedules using the original timer bounds.
    pub(super) fn configured() -> anyhow::Result<Self> {
        let media_reconcile_interval = configured_timer_interval(
            CONFIG.media_reconcile_interval_hours,
            3600,
            "media reconciliation",
        )?;
        let vacuum_interval =
            configured_timer_interval(CONFIG.auto_vacuum_interval_hours, 3600, "automatic VACUUM")?;
        let wal_interval =
            configured_timer_interval(CONFIG.wal_checkpoint_interval, 1, "WAL checkpoint")?;
        let poll_cleanup_interval =
            configured_timer_interval(CONFIG.poll_cleanup_interval_hours, 3600, "poll cleanup")?;
        let _validated_backup_interval = configured_timer_interval(
            CONFIG.auto_full_backup_interval_hours,
            3600,
            "automatic full backup",
        )?;
        let poll_retention_cutoff_secs = i64::try_from(poll_cleanup_interval.as_secs())
            .context("poll retention interval exceeds supported timestamp range")?;

        Ok(Self {
            media_reconcile_interval,
            vacuum_interval,
            wal_interval,
            poll_cleanup_interval,
            poll_retention_cutoff_secs,
        })
    }
}

/// Start dispatch only after startup recovery. The supervisor owns all handles.
pub(super) fn start_workers(
    pool: DbPool,
    capabilities: Capabilities,
) -> (AppState, Vec<JoinHandle<()>>) {
    let Capabilities {
        ffmpeg: ffmpeg_available,
        webm: ffmpeg_webm_status,
        pdf,
    } = capabilities;
    let ffmpeg_vp9_available = ffmpeg_webm_status.is_available();
    let live_data_access = crate::middleware::data_access::DataAccess::default();
    let worker_queue = Arc::new(crate::workers::JobQueue::new(
        pool.clone(),
        live_data_access.clone(),
    ));
    let worker_handles =
        crate::workers::start_worker_pool(&worker_queue, ffmpeg_available, ffmpeg_vp9_available);

    let state = AppState {
        status: crate::server::status::ServiceStatus::default(),
        db: pool,
        ffmpeg_available,
        ffmpeg_av1: if ffmpeg_available {
            crate::media::ffmpeg::video_capabilities().av1.clone()
        } else {
            crate::media::ffmpeg::Av1Capabilities::default()
        },
        ffmpeg_vp9_available,
        ffmpeg_vp9_encoder_available: ffmpeg_webm_status.vp9,
        ffmpeg_opus_available: ffmpeg_webm_status.opus,
        pdf_thumbnail_renderer: pdf,
        job_queue: worker_queue,
        backup_progress: Arc::new(crate::middleware::BackupProgress::new()),
        auto_full_backup_settings: crate::middleware::AutoFullBackupSettings::new(
            CONFIG.auto_full_backup_interval_hours,
            CONFIG.auto_full_backup_copies_to_keep,
            CONFIG.auto_full_backup_include_tor_hidden_service_keys,
            CONFIG.auto_full_backup_storage_mode.clone(),
            CONFIG.auto_full_backup_split_zip_part_size_bytes,
        ),
        maintenance_gate: crate::middleware::MaintenanceGate::new(),
        version_check: Arc::new(crate::updates::CheckState::default()),
        data_access: live_data_access,
        media_upload_gate: crate::middleware::MediaUploadGate::new(),
        request_work_gate: crate::middleware::WorkGate::new(256),
        password_work_gate: crate::middleware::WorkGate::new(2),
        captcha_work_gate: crate::middleware::WorkGate::new(2),
        markdown_work_gate: crate::middleware::WorkGate::new(2),
        search_work_gate: crate::middleware::WorkGate::new(2),
        db_maintenance_jobs: crate::middleware::DbMaintenanceJobs::new(),
    };

    (state, worker_handles)
}

/// Resume the three periodic scans at their startup cursors.
fn start_reconciliation(
    background_tasks: &mut JoinSet<()>,
    state: &AppState,
    media_reconcile_interval: Duration,
    recovery: Recovery,
) {
    let Recovery {
        media,
        jobs,
        retention,
    } = recovery;
    let pool = &state.db;
    let cancel = &state.job_queue.cancel;
    let access = &state.data_access;
    // Media reconciliation is deliberately paged and periodic: workers poll
    // durable pending rows independently, while this pass repairs only bounded
    // legacy inconsistencies without scanning the whole table on each loop.
    {
        let _task_abort_handle =
            background_tasks.spawn(background::run_worker_media_reconciliation(
                pool.clone(),
                Arc::clone(&state.job_queue),
                cancel.clone(),
                access.clone(),
                jobs.next_job_id,
                jobs.next_post_id,
            ));
    }

    // Managed-media auditing advances one bounded filesystem page per interval.
    // Audit mode is the default; the internal repair switch only enables the
    // reconciler's transactionally revalidated, journal-first repair subset.
    if CONFIG.media_reconcile_interval_hours > 0 {
        let _task_abort_handle = background_tasks.spawn(background::run_managed_media_audit(
            pool.clone(),
            cancel.clone(),
            access.clone(),
            media_reconcile_interval,
            media,
        ));
    }

    // Required thread-retention work is repaired independently of new posts.
    // Each pass inspects one bounded board-id page and carries its cursor into
    // the next pass, wrapping only after reaching the end.
    {
        let _task_abort_handle =
            background_tasks.spawn(background::run_thread_retention_reconciliation(
                pool.clone(),
                Arc::clone(&state.job_queue),
                cancel.clone(),
                access.clone(),
                retention.next_board_id,
            ));
    }
}

/// Register maintenance tasks on the supervisor's set, sharing its cancellation token.
pub(super) fn start_periodic(
    background_tasks: &mut JoinSet<()>,
    state: &AppState,
    schedule: &Schedule,
    recovery: Recovery,
) {
    start_reconciliation(
        background_tasks,
        state,
        schedule.media_reconcile_interval,
        recovery,
    );
    let pool = &state.db;
    let cancel = &state.job_queue.cancel;
    let access = &state.data_access;
    // Background: purge expired sessions hourly
    {
        let _task_abort_handle = background_tasks.spawn(background::run_session_purge(
            pool.clone(),
            cancel.clone(),
            access.clone(),
        ));
    }

    // Background: WAL checkpoint — prevent WAL files growing unbounded.
    // Runs PRAGMA wal_checkpoint(TRUNCATE) at the configured interval, plus
    // PRAGMA optimize to keep query-planner statistics current (#18).
    if CONFIG.wal_checkpoint_interval > 0 {
        let interval_secs = schedule.wal_interval.as_secs();
        let _task_abort_handle = background_tasks.spawn(background::run_wal_maintenance(
            pool.clone(),
            state.clone(),
            schedule.wal_interval,
            interval_secs,
            cancel.clone(),
            access.clone(),
        ));
    }

    // Background: prune stale IPs from ACTIVE_IPS every 5 min
    {
        let _task_abort_handle =
            background_tasks.spawn(background::run_active_ip_prune(cancel.clone()));
    }

    // Background: prune expired entries from ADMIN_LOGIN_FAILS every 5 min.
    // Prevents unbounded growth under a sustained brute-force attack that
    // never produces a successful login (which would trigger the existing
    // opportunistic prune path inside clear_login_fails).
    {
        let _task_abort_handle =
            background_tasks.spawn(background::run_login_fail_prune(cancel.clone()));
    }

    // Scheduled VACUUM reclaims disk space from deleted posts
    // and threads without requiring manual admin intervention.
    if CONFIG.auto_vacuum_interval_hours > 0 {
        let interval_secs = schedule.vacuum_interval.as_secs();
        let _task_abort_handle = background_tasks.spawn(background::run_scheduled_vacuum(
            pool.clone(),
            state.clone(),
            schedule.vacuum_interval,
            interval_secs,
            cancel.clone(),
            access.clone(),
        ));
    }

    // Automatic saved full backups — creates a server-side full backup on the
    // configured cadence and trims older saved full backups to the configured
    // retention limit after each successful save.
    {
        let _task_abort_handle = background_tasks.spawn(background::run_scheduled_full_backups(
            pool.clone(),
            state.clone(),
            cancel.clone(),
            access.clone(),
        ));
    }

    // Purge per-IP vote rows for expired polls whose
    // expiry is older than poll_cleanup_interval_hours, preventing the
    // poll_votes table from growing indefinitely.
    if CONFIG.poll_cleanup_interval_hours > 0 {
        let _task_abort_handle = background_tasks.spawn(background::run_poll_vote_cleanup(
            pool.clone(),
            cancel.clone(),
            access.clone(),
            schedule.poll_cleanup_interval,
            schedule.poll_retention_cutoff_secs,
        ));
    }

    // Retry durable filesystem operations independently of request traffic.
    // Each pass is bounded by the finite queue snapshot loaded by the reconciler.
    {
        let _task_abort_handle = background_tasks.spawn(background::run_pending_fs_replay(
            pool.clone(),
            cancel.clone(),
            access.clone(),
            state.maintenance_gate.clone(),
        ));
    }

    // Keep the waveform and thumbnail cache
    // directories under CONFIG.waveform_cache_max_bytes by deleting only the
    // oldest files that have no post reference. Uses 1-hour intervals.
    if CONFIG.waveform_cache_max_bytes > 0 {
        let max_bytes = CONFIG.waveform_cache_max_bytes;
        let _task_abort_handle = background_tasks.spawn(background::run_thumb_cache_eviction(
            max_bytes,
            cancel.clone(),
            pool.clone(),
            access.clone(),
        ));
    }
}
