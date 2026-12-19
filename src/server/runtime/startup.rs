//! Startup reconciliation and application initialization before workers run.

use crate::detect::WebmEncoderStatus;
use crate::media::reconcile::ReconcileCursor;
use crate::{
    config::{CONFIG, check_cookie_secret_rotation},
    db::DbPool,
    workers,
};

/// Resume periodic repair after the first bounded pass.
pub(super) struct Recovery {
    /// Managed-media filesystem scan position.
    pub media: ReconcileCursor,
    /// Last media queue and post IDs inspected.
    pub jobs: workers::MediaReconciliation,
    /// Last board inspected for retention work.
    pub retention: workers::ThreadPruneReconciliation,
}

/// Probe once and share the results with workers and HTTP state.
#[derive(Clone, Copy)]
pub(super) struct Capabilities {
    /// Whether the configured executable is usable.
    pub ffmpeg: bool,
    /// Separate video and audio encoder availability.
    pub webm: WebmEncoderStatus,
    /// First supported PDF thumbnail backend.
    pub pdf: Option<&'static str>,
}

/// Restore interrupted work before any task can observe live data.
pub(super) async fn initialize(
    pool: &DbPool,
) -> anyhow::Result<(ReconcileCursor, workers::MediaReconciliation)> {
    crate::db::first_run_check(pool)?;
    {
        let reconcile_pool = pool.clone();
        let upload_dir = CONFIG.upload_dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::handlers::admin::backup::reconcile_startup(&reconcile_pool, &upload_dir)
        })
        .await
        .map_err(|error| anyhow::anyhow!("restore reconciliation task failed: {error}"))??;
    }

    let startup_managed_media_cursor = {
        let reconcile_pool = pool.clone();
        let upload_dir = CONFIG.upload_dir.clone();
        let reconciliation = tokio::task::spawn_blocking(move || {
            crate::media::reconcile::reconcile_managed_media(
                &reconcile_pool,
                &upload_dir,
                crate::media::reconcile::configured_mode(),
                &ReconcileCursor::default(),
                crate::media::reconcile::configured_limits(),
            )
        })
        .await;
        match reconciliation {
            Ok(Ok(report)) => report.next_cursor,
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "media_reconcile",
                    error = %error,
                    "startup managed-media audit failed; periodic recovery remains enabled"
                );
                ReconcileCursor::default()
            }
            Err(error) => {
                tracing::warn!(
                    target: "media_reconcile",
                    error = %error,
                    "startup managed-media audit task failed; periodic recovery remains enabled"
                );
                ReconcileCursor::default()
            }
        }
    };
    let startup_media_reconciliation =
        match workers::reconcile_media_job_states(pool, 0, 0, workers::MEDIA_RECONCILE_BATCH) {
            Ok(report) => report,
            Err(error) => {
                tracing::error!(
                    target: "workers",
                    error = %error,
                    "startup media reconciliation failed; periodic recovery remains enabled"
                );
                workers::MediaReconciliation::default()
            }
        };
    if startup_media_reconciliation.jobs_resolved > 0
        || startup_media_reconciliation.posts_repaired > 0
        || startup_media_reconciliation.malformed_jobs > 0
    {
        tracing::warn!(
            target: "workers",
            jobs_scanned = startup_media_reconciliation.jobs_scanned,
            posts_scanned = startup_media_reconciliation.posts_scanned,
            jobs_resolved = startup_media_reconciliation.jobs_resolved,
            posts_repaired = startup_media_reconciliation.posts_repaired,
            malformed_jobs = startup_media_reconciliation.malformed_jobs,
            "startup media reconciliation repaired legacy state"
        );
    }

    // Check whether cookie_secret has changed since the last run (#19).
    // Must run after DB init so the site_settings table exists.
    {
        let conn = pool.get()?;
        check_cookie_secret_rotation(&conn)?;
    }

    initialize_site(pool)?;
    Ok((startup_managed_media_cursor, startup_media_reconciliation))
}

/// Restore persisted overrides or seed missing values from configuration.
#[expect(
    clippy::too_many_lines,
    reason = "preserve the order of related live settings and defaults on one connection"
)]
fn initialize_site(pool: &DbPool) -> anyhow::Result<()> {
    if let Ok(conn) = pool.get() {
        // Site name: use DB value if an admin has set one, otherwise seed
        // from CONFIG.forum_name (settings.toml).  Using get_site_setting
        // (not get_site_name) lets us distinguish "never set" from "set to
        // the default", so that editing forum_name in settings.toml and
        // restarting takes effect when no admin override is in the DB.
        let name_in_db = crate::db::get_site_setting(&conn, "site_name")
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty());
        let name = name_in_db.unwrap_or_else(|| {
            // Seed DB from settings.toml so get_site_name is always consistent.
            drop(crate::db::set_site_setting(
                &conn,
                "site_name",
                &CONFIG.forum_name,
            ));
            CONFIG.forum_name.clone()
        });
        crate::templates::set_live_site_name(&name);
        crate::templates::set_live_hide_nsfw_default(
            crate::db::get_site_setting(&conn, "default_hide_nsfw_boards")?
                .is_some_and(|value| matches!(value.as_str(), "1" | "true")),
        );
        let saved_timeout = crate::db::get_site_setting(&conn, "ffmpeg_timeout_secs")?
            .map(|value| value.parse::<u64>())
            .transpose()
            .map_err(anyhow::Error::from)?;
        let effective_timeout = std::env::var("CHAN_FFMPEG_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .or(saved_timeout)
            .unwrap_or(CONFIG.ffmpeg_timeout_secs);
        crate::config::set_live_ffmpeg_timeout_secs(effective_timeout)?;

        // Seed subtitle from settings.toml if not yet configured in DB.
        // BUG FIX: get_site_subtitle() always returns a non-empty fallback
        // string, so we must query the DB key directly to detect "never set".
        let subtitle_in_db = crate::db::get_site_setting(&conn, "site_subtitle")
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty());
        let subtitle = subtitle_in_db.unwrap_or_else(|| {
            // Nothing in DB — seed from CONFIG (settings.toml).
            let seed = if CONFIG.initial_site_subtitle.is_empty() {
                "select board to proceed".to_owned()
            } else {
                CONFIG.initial_site_subtitle.clone()
            };
            drop(crate::db::set_site_setting(&conn, "site_subtitle", &seed));
            seed
        });
        crate::templates::set_live_site_subtitle(&subtitle);

        let legacy_new_activity =
            crate::db::get_site_setting(&conn, "new_activity_notifications_enabled")
                .ok()
                .flatten();
        if crate::db::get_site_setting(&conn, "homepage_new_thread_badges_enabled")
            .ok()
            .flatten()
            .is_none()
        {
            let value = legacy_new_activity.as_deref().unwrap_or(
                if CONFIG.initial_homepage_new_thread_badges_enabled {
                    "1"
                } else {
                    "0"
                },
            );
            drop(crate::db::set_site_setting(
                &conn,
                "homepage_new_thread_badges_enabled",
                value,
            ));
        }
        if crate::db::get_site_setting(&conn, "homepage_new_reply_badges_enabled")
            .ok()
            .flatten()
            .is_none()
        {
            let value = legacy_new_activity.as_deref().unwrap_or(
                if CONFIG.initial_homepage_new_reply_badges_enabled {
                    "1"
                } else {
                    "0"
                },
            );
            drop(crate::db::set_site_setting(
                &conn,
                "homepage_new_reply_badges_enabled",
                value,
            ));
        }
        if crate::db::get_site_setting(&conn, "thread_new_reply_badges_enabled")
            .ok()
            .flatten()
            .is_none()
        {
            let value = legacy_new_activity.as_deref().unwrap_or(
                if CONFIG.initial_thread_new_reply_badges_enabled {
                    "1"
                } else {
                    "0"
                },
            );
            drop(crate::db::set_site_setting(
                &conn,
                "thread_new_reply_badges_enabled",
                value,
            ));
        }

        seed_initial_default_theme(&conn, &CONFIG.initial_default_theme);
        if crate::db::get_site_setting(&conn, crate::db::MEDIA_AUTO_PRUNE_ENABLED_KEY)
            .ok()
            .flatten()
            .is_none()
        {
            drop(crate::db::set_site_setting(
                &conn,
                crate::db::MEDIA_AUTO_PRUNE_ENABLED_KEY,
                &CONFIG.initial_media_auto_prune_enabled.to_string(),
            ));
        }
        if crate::db::get_site_setting(&conn, crate::db::MEDIA_MAX_ACTIVE_CONTENT_SIZE_BYTES_KEY)
            .ok()
            .flatten()
            .is_none()
        {
            drop(crate::db::set_site_setting(
                &conn,
                crate::db::MEDIA_MAX_ACTIVE_CONTENT_SIZE_BYTES_KEY,
                &CONFIG
                    .initial_media_max_active_content_size_bytes
                    .to_string(),
            ));
        }
        drop(crate::db::sync_live_theme_state(&conn));

        // Seed the live board list used by error pages and ban pages.
        if let Ok(boards) = crate::db::get_all_boards(&conn) {
            crate::templates::set_live_boards(boards);
        }
    }

    Ok(())
}

/// Seed the database default theme from the initial configuration when eligible.
fn seed_initial_default_theme(conn: &rusqlite::Connection, initial_default_theme: &str) {
    let default_theme = crate::db::get_default_user_theme(conn);
    if !default_theme.is_empty()
        || initial_default_theme.is_empty()
        || initial_default_theme == crate::theme::HARD_DEFAULT_THEME
    {
        return;
    }

    match crate::db::get_theme(conn, initial_default_theme) {
        Ok(Some(theme)) if theme.enabled => {
            drop(crate::db::set_site_setting(
                conn,
                "default_theme",
                initial_default_theme,
            ));
        }
        Ok(Some(_)) => {
            tracing::warn!(
                target: "config",
                default_theme = %initial_default_theme,
                "settings.toml default_theme is disabled; falling back to the first enabled theme"
            );
        }
        Ok(None) => {
            tracing::warn!(
                target: "config",
                default_theme = %initial_default_theme,
                "settings.toml default_theme does not match any configured theme; falling back to the first enabled theme"
            );
        }
        Err(error) => {
            tracing::warn!(
                target: "config",
                default_theme = %initial_default_theme,
                %error,
                "Could not validate settings.toml default_theme"
            );
        }
    }
}

/// Probe optional tools and fail startup when a required tool is absent.
pub(super) fn capabilities() -> anyhow::Result<Capabilities> {
    // External tool detection
    // ffmpeg: required for video thumbnails (optional — graceful degradation).
    let ffmpeg_status = crate::detect::detect_ffmpeg(CONFIG.require_ffmpeg);
    let ffmpeg_available = ffmpeg_status == crate::detect::ToolStatus::Available;
    if CONFIG.require_ffmpeg && !ffmpeg_available {
        anyhow::bail!(
            "ffmpeg is required but was not detected at '{}'",
            CONFIG.ffmpeg_path
        );
    }
    // libvpx-vp9 + libopus encoders: needed for MP4→WebM transcoding and
    // WebM/AV1→VP9 re-encoding.  Checked independently so that a build missing
    // only these codecs still enables image conversion and thumbnail generation.
    let ffmpeg_webm_status = crate::detect::detect_webm_encoder(ffmpeg_available);
    let pdf_thumbnail_renderers = crate::detect::detect_pdf_thumbnail_renderers();

    Ok(Capabilities {
        ffmpeg: ffmpeg_available,
        webm: ffmpeg_webm_status,
        pdf: pdf_thumbnail_renderers
            .first()
            .map(|renderer| renderer.binary_name()),
    })
}

/// Requeue interrupted jobs and reconcile thread retention before dispatch.
pub(super) fn recover_jobs(pool: &DbPool) -> anyhow::Result<workers::ThreadPruneReconciliation> {
    {
        let conn = pool.get()?;
        let recovery = crate::db::recover_interrupted_background_jobs(&conn)?;
        workers::cleanup_recovered_waveform_placeholders(
            &conn,
            std::path::Path::new(&CONFIG.upload_dir),
        )?;
        if recovery.jobs_reset > 0 || recovery.jobs_resolved > 0 {
            tracing::warn!(
                target: "workers",
                jobs_reset = recovery.jobs_reset,
                jobs_resolved = recovery.jobs_resolved,
                media_posts_reset = recovery.media_posts_reset,
                "Recovered interrupted background jobs from previous shutdown"
            );
        }
    }
    if let Err(error) =
        workers::normalize_legacy_thread_prune_jobs(pool, workers::THREAD_PRUNE_RECONCILE_BATCH)
    {
        tracing::error!(
            target: "workers",
            error = %error,
            "startup legacy thread-prune normalization failed; periodic recovery remains enabled"
        );
    }
    let startup_prune_reconciliation = match workers::reconcile_thread_prune_intents(
        pool,
        0,
        workers::THREAD_PRUNE_RECONCILE_BATCH,
    ) {
        Ok(report) => report,
        Err(error) => {
            tracing::error!(
                target: "workers",
                error = %error,
                "startup thread-retention reconciliation failed; periodic recovery remains enabled"
            );
            workers::ThreadPruneReconciliation::default()
        }
    };
    if startup_prune_reconciliation.inserted > 0
        || startup_prune_reconciliation.coalesced > 0
        || startup_prune_reconciliation.failures > 0
    {
        tracing::info!(
            target: "workers",
            boards_scanned = startup_prune_reconciliation.scanned,
            intents_inserted = startup_prune_reconciliation.inserted,
            intents_coalesced = startup_prune_reconciliation.coalesced,
            failures = startup_prune_reconciliation.failures,
            "startup thread-retention reconciliation completed"
        );
    }

    Ok(startup_prune_reconciliation)
}
