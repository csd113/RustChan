use super::http::{validate_backup_zip_filename, validate_saved_backup_reference};
use super::listing::{BackupListKind, invalidate_backup_list_cache};
use super::{board_backup_dir, full_backup_dir, listing, saved_backup, temp_board_download_dir};
use crate::error::{AppError, Result};
use crate::handlers::admin::{
    SESSION_COOKIE, require_admin_post_origin_and_csrf, require_admin_session_sid,
};
use crate::middleware::AppState;
use anyhow::Context as _;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::IntoResponse as _;
use axum::response::{Redirect, Response};
use axum_extra::extract::cookie::CookieJar;
use serde::Deserialize;
use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio_util::io::ReaderStream;

#[cfg(test)]
#[path = "tests/downloads.rs"]
mod tests;

fn temp_board_download_token_path(filename: &str) -> PathBuf {
    temp_board_download_dir().join(format!("{filename}.token"))
}

/// The caller guards the ZIP. Reserve its token exclusively before publishing
/// the archive, and remove the token on every failure.
pub(super) fn publish_board_download(source: &Path, filename: &str) -> Result<String> {
    let dir = temp_board_download_dir();
    crate::config::ensure_private_dir(&dir)?;
    let archive = dir.join(filename);
    let token_path = temp_board_download_token_path(filename);
    let mut file = super::recovery_files::open_private_file_new(&token_path)
        .context("Create temporary board download token")?;
    let mut token_guard = super::restore_archive::TempZipCleanupGuard::new(token_path);
    let token = crate::utils::crypto::new_session_id();
    file.write_all(token.as_bytes())
        .context("Write temporary board download token")?;
    drop(file);
    crate::config::restrict_private_file_permissions(source)?;
    std::fs::rename(source, archive).context("Publish temporary board download")?;
    token_guard.disarm();
    Ok(token)
}

/// Consumes temp board download token.
fn consume_temp_board_download_token(filename: &str, token: &str) -> Result<bool> {
    let token_path = temp_board_download_token_path(filename);
    let stored = match std::fs::read_to_string(&token_path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(AppError::Internal(anyhow::anyhow!(
                "Read temp board download token: {error}"
            )));
        }
    };
    if stored.trim() != token {
        return Ok(false);
    }
    std::fs::remove_file(token_path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Remove temp board download token: {error}"))
    })?;
    Ok(true)
}

pub(super) fn prune_stale_temp_board_downloads() {
    let dir = temp_board_download_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let cutoff = Duration::from_hours(1);
    for entry in entries.flatten() {
        let path = entry.path();
        let is_zip = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        if !is_zip {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(age) = modified.elapsed() else {
            continue;
        };
        if age >= cutoff {
            drop(std::fs::remove_file(path));
            if let Some(filename) = entry.file_name().to_str() {
                drop(std::fs::remove_file(temp_board_download_token_path(
                    filename,
                )));
            }
        }
    }
}

pub(super) fn safe_backup_file_path(root: &Path, filename: &str) -> Result<PathBuf> {
    let path = root.join(filename);
    if !path.try_exists().context("Locate backup file")? {
        return Err(AppError::NotFound("Backup file not found.".into()));
    }
    crate::utils::fs_security::existing_regular_file_child(root, filename)
        .map_err(|error| AppError::BadRequest(format!("Backup file path is unsafe: {error}")))
}

#[derive(Default, Deserialize)]
pub(in crate::server) struct DownloadBackupQuery {
    cleanup: Option<String>,
    token: Option<String>,
    part: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::server) struct DeleteBackupForm {
    kind: String,
    filename: String,
    #[serde(rename = "_csrf")]
    csrf: Option<String>,
}

pub(in crate::server) async fn download_backup(
    State(state): State<AppState>,
    jar: CookieJar,
    Query(query): Query<DownloadBackupQuery>,
    axum::extract::Path((kind, filename)): axum::extract::Path<(String, String)>,
) -> Result<Response> {
    let session_id = jar.get(SESSION_COOKIE).map(|c| c.value().to_owned());

    let safe_filename = if query.part.is_some() && matches!(kind.as_str(), "full" | "board") {
        validate_saved_backup_reference(&filename)?
    } else {
        validate_backup_zip_filename(&filename)?
    };

    crate::middleware::data_access::spawn_blocking(move || {
        let conn = state.db.get()?;
        let _admin_id = require_admin_session_sid(&conn, session_id.as_deref())?;
        drop(conn);
        open_download(&kind, &safe_filename, &query)
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?
}

/// Validate and open the archive on the blocking pool. Only the resulting
/// file handle is needed for asynchronous streaming.
fn open_download(kind: &str, safe_filename: &str, query: &DownloadBackupQuery) -> Result<Response> {
    if let Some(part_name) = query.part.as_deref() {
        let safe_part = validate_backup_zip_filename(part_name)?;
        let backup_root = crate::config::backups_dir().join(safe_filename);
        let expected_scopes: &[saved_backup::BackupScope] = match kind {
            "full" => &[saved_backup::BackupScope::FullSite],
            "board" => &[saved_backup::BackupScope::Board],
            _ => {
                return Err(AppError::BadRequest(
                    "Backup parts are not available for this download kind.".into(),
                ));
            }
        };
        let verified = saved_backup::verify_saved_backup(&backup_root, expected_scopes)?;
        let part_filename = format!("parts/{safe_part}");
        let part = verified
            .manifest
            .parts
            .iter()
            .find(|part| part.filename == part_filename)
            .ok_or_else(|| AppError::NotFound("Backup part not found.".into()))?;
        let resolved =
            crate::utils::fs_security::existing_regular_file_child(&backup_root, &part.filename)
                .map_err(|error| {
                    AppError::BadRequest(format!("Backup part path is unsafe: {error}"))
                })?;
        let mut file = std::fs::File::open(resolved).context("Open backup part")?;
        let file_size = file.metadata().context("Stat backup part")?.len();
        if file_size != part.size {
            return Err(AppError::BadRequest(
                "Backup part size changed since verification.".into(),
            ));
        }
        let file_sha256 = saved_backup::sha256_hex_for_reader(&mut file)?;
        if file_sha256 != part.sha256 {
            return Err(AppError::BadRequest(
                "Backup part checksum changed since verification.".into(),
            ));
        }
        file.rewind().context("Rewind verified backup part")?;
        return Ok(zip_response(file, &safe_part, file_size));
    }

    let backup_dir = match kind {
        "full" => full_backup_dir(),
        "board" => board_backup_dir(),
        "temp-board" => {
            prune_stale_temp_board_downloads();
            let token = query
                .token
                .as_deref()
                .ok_or_else(|| AppError::Forbidden("Invalid or expired download token.".into()))?;
            if !consume_temp_board_download_token(safe_filename, token)? {
                return Err(AppError::Forbidden(
                    "Invalid or expired download token.".into(),
                ));
            }
            temp_board_download_dir()
        }
        _ => return Err(AppError::BadRequest("Unknown backup kind.".into())),
    };
    let path = safe_backup_file_path(&backup_dir, safe_filename)?;
    let file = std::fs::File::open(&path).context("Open backup file")?;
    let file_size = file.metadata().context("Stat backup file")?.len();
    if kind == "temp-board" && query.cleanup.as_deref() == Some("1") {
        // A single-use download now lives exactly as long as its open handle.
        std::fs::remove_file(path).context("Unlink temporary board download")?;
    }
    Ok(zip_response(file, safe_filename, file_size))
}

pub(super) fn temporary_zip_response(
    zip: tempfile::NamedTempFile,
    filename: &str,
) -> Result<Response> {
    // The writer shared this handle's offset. Remove the temporary name
    // before handing ownership to the stream, even for slow or cancelled reads.
    let (mut file, temp_path) = zip.into_parts();
    temp_path.close().context("Unlink temporary backup ZIP")?;
    file.rewind().context("Rewind temporary backup ZIP")?;
    let size = file.metadata().context("Stat temporary backup ZIP")?.len();
    tracing::info!(target: "admin", bytes = size, "Full backup ready for download");
    Ok(zip_response(file, filename, size))
}

fn zip_response(file: std::fs::File, filename: &str, file_size: u64) -> Response {
    let stream = ReaderStream::new(tokio::fs::File::from_std(file));
    let disposition = format!("attachment; filename=\"{filename}\"");
    (
        [
            (header::CONTENT_TYPE, "application/zip".to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CONTENT_LENGTH, file_size.to_string()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

pub(in crate::server) async fn backup_progress_json(
    State(state): State<AppState>,
    jar: CookieJar,
) -> Result<Response> {
    let session_id = jar.get(SESSION_COOKIE).map(|c| c.value().to_owned());
    crate::middleware::data_access::spawn_blocking({
        let pool = state.db.clone();
        move || -> Result<()> {
            let conn = pool.get()?;
            require_admin_session_sid(&conn, session_id.as_deref()).map(|_completed_value| ())?;
            Ok(())
        }
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))??;

    let p = &state.backup_progress;
    let json = format!(
        r#"{{"phase":{},"files_done":{},"files_total":{},"bytes_done":{},"bytes_total":{}}}"#,
        p.phase.load(Ordering::Relaxed),
        p.files_done.load(Ordering::Relaxed),
        p.files_total.load(Ordering::Relaxed),
        p.bytes_done.load(Ordering::Relaxed),
        p.bytes_total.load(Ordering::Relaxed),
    );

    Ok((
        [(header::CONTENT_TYPE, "application/json".to_owned())],
        json,
    )
        .into_response())
}

pub(in crate::server) async fn delete_backup(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    secure_context: crate::middleware::SecureCookieContext,
    Form(form): Form<DeleteBackupForm>,
) -> Result<Response> {
    let session_id = jar.get(SESSION_COOKIE).map(|c| c.value().to_owned());
    require_admin_post_origin_and_csrf(&jar, &headers, secure_context, form.csrf.as_deref())?;
    let maintenance_guard = state.maintenance_gate.try_begin("Saved backup deletion")?;

    let safe_filename = validate_saved_backup_reference(&form.filename)?;

    let (backup_dir, backup_kind) = match form.kind.as_str() {
        "full" => (full_backup_dir(), BackupListKind::Full),
        "board" => (board_backup_dir(), BackupListKind::Board),
        _ => return Err(AppError::BadRequest("Unknown backup kind.".into())),
    };

    crate::middleware::data_access::spawn_blocking({
        let pool = state.db.clone();
        move || -> Result<()> {
            let _maintenance_guard = maintenance_guard;
            let conn = pool.get()?;
            require_admin_session_sid(&conn, session_id.as_deref()).map(|_completed_value| ())?;

            drop(conn);
            let root = crate::config::backups_dir();
            let saved_root = root.join(&safe_filename);
            if saved_root.try_exists().context("Locate saved backup")? {
                listing::safe_saved_backup_dir_for_delete(&root, &saved_root, backup_kind)?;
                std::fs::remove_dir_all(&saved_root)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("Delete backup: {e}")))?;
                invalidate_backup_list_cache(&backup_dir, backup_kind);
                tracing::info!(target: "admin", backup_ref = %safe_filename, "Backup directory deleted");
            } else {
                let safe_filename = validate_backup_zip_filename(&safe_filename)?;
                let validated_legacy_path = safe_backup_file_path(&backup_dir, &safe_filename)?;
                std::fs::remove_file(&validated_legacy_path)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("Delete backup: {e}")))?;
                invalidate_backup_list_cache(&backup_dir, backup_kind);
                tracing::info!(target: "admin", filename = %safe_filename, "Backup file deleted");
            }
            Ok(())
        }
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))??;

    Ok(Redirect::to("/admin/panel?backup_deleted=1").into_response())
}
