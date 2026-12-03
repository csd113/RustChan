//! Site-wide settings and compatibility fallback policy.

use anyhow::{Context as _, Result};
use rusqlite::{OptionalExtension as _, params};

/// Read a site-wide setting by key. Returns `None` if the key has never been set.
///
/// The statement is cached because convenience helpers call this on every page render.
///
/// # Errors
/// Returns an error if the database operation fails.
pub fn get_site_setting(conn: &rusqlite::Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached("SELECT value FROM site_settings WHERE key = ?1")?;
    let result = stmt
        .query_row(params![key], |r| r.get::<_, String>(0))
        .optional()?;
    Ok(result)
}

/// Write (upsert) a site-wide setting.
///
/// # Errors
/// Returns an error if the database operation fails.
pub fn set_site_setting(conn: &rusqlite::Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO site_settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .context("Failed to upsert site setting")
    .map(|_affected_rows| ())?;
    Ok(())
}

/// Site-setting key controlling automatic media pruning.
pub const MEDIA_AUTO_PRUNE_ENABLED_KEY: &str = "media_auto_prune_enabled";
/// Site-setting key containing the active-media byte limit.
pub const MEDIA_MAX_ACTIVE_CONTENT_SIZE_BYTES_KEY: &str = "media_max_active_content_size_bytes";

/// Return whether automatic media pruning is enabled.
#[must_use]
pub fn get_media_auto_prune_enabled(conn: &rusqlite::Connection) -> bool {
    parse_site_bool(
        get_site_setting(conn, MEDIA_AUTO_PRUNE_ENABLED_KEY)
            .ok()
            .flatten(),
    )
    .unwrap_or(crate::config::CONFIG.initial_media_auto_prune_enabled)
}

/// Return the configured maximum active-media size in bytes.
#[must_use]
pub fn get_media_max_active_content_size_bytes(conn: &rusqlite::Connection) -> u64 {
    get_site_setting(conn, MEDIA_MAX_ACTIVE_CONTENT_SIZE_BYTES_KEY)
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(crate::config::CONFIG.initial_media_max_active_content_size_bytes)
}

/// # Errors
/// Returns an error if the database write fails.
pub fn set_media_prune_settings(
    conn: &rusqlite::Connection,
    enabled: bool,
    max_size_bytes: u64,
) -> Result<()> {
    conn.execute_batch("SAVEPOINT set_media_prune_settings")
        .context("Begin media-prune settings savepoint")?;
    let result = (|| {
        set_site_setting(conn, MEDIA_AUTO_PRUNE_ENABLED_KEY, &enabled.to_string())?;
        set_site_setting(
            conn,
            MEDIA_MAX_ACTIVE_CONTENT_SIZE_BYTES_KEY,
            &max_size_bytes.to_string(),
        )
    })();
    match result {
        Ok(()) => {
            if let Err(error) = conn.execute_batch("RELEASE SAVEPOINT set_media_prune_settings") {
                drop(conn.execute_batch(
                    "ROLLBACK TO SAVEPOINT set_media_prune_settings;
                     RELEASE SAVEPOINT set_media_prune_settings",
                ));
                return Err(error).context("Commit media-prune settings");
            }
            Ok(())
        }
        Err(error) => {
            drop(conn.execute_batch(
                "ROLLBACK TO SAVEPOINT set_media_prune_settings;
                 RELEASE SAVEPOINT set_media_prune_settings",
            ));
            Err(error)
        }
    }
}

/// Returns the admin-configured site name, or falls back to `CONFIG.forum_name`.
pub fn get_site_name(conn: &rusqlite::Connection) -> String {
    get_site_setting(conn, "site_name")
        .unwrap_or_else(|error| {
            tracing::warn!(target: "db", %error, "Failed to read site_name setting");
            None
        })
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| crate::config::CONFIG.forum_name.clone())
}

/// Return the configured site subtitle or its default.
#[must_use]
pub fn get_site_subtitle(conn: &rusqlite::Connection) -> String {
    get_site_setting(conn, "site_subtitle")
        .unwrap_or_else(|error| {
            tracing::warn!(target: "db", %error, "Failed to read site_subtitle setting");
            None
        })
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "select board to proceed".to_owned())
}

/// Convenience: read the admin-configured default UI theme.
pub fn get_default_user_theme(conn: &rusqlite::Connection) -> String {
    get_site_setting(conn, "default_theme")
        .unwrap_or_else(|error| {
            tracing::warn!(target: "db", %error, "Failed to read default_theme setting");
            None
        })
        .unwrap_or_default()
}

/// Parse the accepted textual site-setting boolean forms.
fn parse_site_bool(value: Option<String>) -> Option<bool> {
    let value = value?;
    let trimmed = value.trim();
    match trimmed {
        "1" | "true" | "TRUE" | "True" => Some(true),
        "0" | "false" | "FALSE" | "False" => Some(false),
        _ => None,
    }
}

/// Read a boolean setting, falling back through its legacy key and a default.
fn get_site_bool_with_legacy_fallback(
    conn: &rusqlite::Connection,
    key: &str,
    legacy_key: &str,
    default: bool,
) -> bool {
    parse_site_bool(get_site_setting(conn, key).unwrap_or_else(|error| {
        tracing::warn!(target: "db", %error, setting = key, "Failed to read site setting");
        None
    }))
    .or_else(|| {
        parse_site_bool(get_site_setting(conn, legacy_key).unwrap_or_else(|error| {
            tracing::warn!(
                target: "db",
                %error,
                setting = legacy_key,
                "Failed to read legacy site setting"
            );
            None
        }))
    })
    .unwrap_or(default)
}

/// Return whether new-thread badges are enabled on the homepage.
#[must_use]
pub fn get_homepage_new_thread_badges_enabled(conn: &rusqlite::Connection) -> bool {
    get_site_bool_with_legacy_fallback(
        conn,
        "homepage_new_thread_badges_enabled",
        "new_activity_notifications_enabled",
        crate::config::CONFIG.initial_homepage_new_thread_badges_enabled,
    )
}

/// Return whether new-reply badges are enabled on the homepage.
#[must_use]
pub fn get_homepage_new_reply_badges_enabled(conn: &rusqlite::Connection) -> bool {
    get_site_bool_with_legacy_fallback(
        conn,
        "homepage_new_reply_badges_enabled",
        "new_activity_notifications_enabled",
        crate::config::CONFIG.initial_homepage_new_reply_badges_enabled,
    )
}

/// Return whether new-reply badges are enabled on thread pages.
#[must_use]
pub fn get_thread_new_reply_badges_enabled(conn: &rusqlite::Connection) -> bool {
    get_site_bool_with_legacy_fallback(
        conn,
        "thread_new_reply_badges_enabled",
        "new_activity_notifications_enabled",
        crate::config::CONFIG.initial_thread_new_reply_badges_enabled,
    )
}
