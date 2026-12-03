//! Adapt verified saved backups to the existing restore streams.

use super::super::safety::BOARD_MANIFEST_MAX_BYTES;
use super::super::{recovery_files, safety, saved_backup, zip_file_options_for_path};
use super::{TempZipCleanupGuard, finalize_archive, temporary_archive_path};
use crate::error::{AppError, Result};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

/// Writes a verified file into a restore archive.
fn write_verified_file_to_archive<W: Write + Seek>(
    zip: &mut zip::ZipWriter<W>,
    zip_path: &str,
    source: &saved_backup::VerifiedFile,
) -> Result<()> {
    zip.start_file(zip_path, zip_file_options_for_path(Path::new(zip_path)))
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Zip {zip_path}: {error}")))?;
    saved_backup::copy_verified_file_to_writer(source, zip)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Copy {zip_path}: {error}")))
}

pub(in crate::server::handlers::admin::backup) fn prepare_saved_full_restore_archive(
    root_dir: &Path,
) -> Result<(PathBuf, u64)> {
    let verified =
        saved_backup::verify_saved_backup(root_dir, &[saved_backup::BackupScope::FullSite])?;
    let budget = verified
        .manifest
        .files
        .iter()
        .try_fold(0_u64, |sum, file| {
            sum.checked_add(file.size).ok_or_else(|| {
                AppError::BadRequest("Saved backup size overflows restore budget.".into())
            })
        })?;
    Ok((create_full_restore_archive(&verified)?, budget))
}

#[expect(
    clippy::too_many_lines,
    reason = "verified manifest entries and legacy metadata must be emitted in one deterministic archive pass"
)]
fn create_full_restore_archive(verified: &saved_backup::VerifiedBackup) -> Result<PathBuf> {
    debug_assert_eq!(
        verified.metadata.backup_id, verified.manifest.backup_id,
        "verified metadata backup_id must match manifest backup_id"
    );
    debug_assert_eq!(
        Some(verified.completed_at),
        verified.manifest.completed_at,
        "verified completion time must match manifest completion time"
    );

    let manifest = &verified.manifest;
    let temp_zip = temporary_archive_path("rustchan_v4_full_restore");
    let output = recovery_files::open_private_file_new(&temp_zip).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Create {}: {error}", temp_zip.display()))
    })?;
    let mut output_cleanup = TempZipCleanupGuard::new(temp_zip.clone());
    crate::config::restrict_private_file_permissions(&temp_zip).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Set private permissions on {}: {error}",
            temp_zip.display()
        ))
    })?;
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(output));
    let options = zip::write::SimpleFileOptions::default()
        .large_file(true)
        .compression_method(zip::CompressionMethod::Deflated);

    let upload_file_count = u64::try_from(
        manifest
            .files
            .iter()
            .filter(|entry| {
                matches!(
                    entry.kind,
                    saved_backup::BackupFileKind::OriginalMedia
                        | saved_backup::BackupFileKind::Thumbnail
                        | saved_backup::BackupFileKind::Banner
                        | saved_backup::BackupFileKind::Favicon
                ) && entry.board.is_some()
            })
            .count(),
    )
    .map_err(|error| AppError::Internal(anyhow::anyhow!("Count uploaded files: {error}")))?;
    let favicon_file_count = u64::try_from(
        manifest
            .files
            .iter()
            .filter(|entry| {
                entry.kind == saved_backup::BackupFileKind::Favicon && entry.board.is_none()
            })
            .count(),
    )
    .map_err(|error| AppError::Internal(anyhow::anyhow!("Count favicon files: {error}")))?;
    let banner_file_count = u64::try_from(
        manifest
            .files
            .iter()
            .filter(|entry| {
                entry.kind == saved_backup::BackupFileKind::Banner && entry.board.is_none()
            })
            .count(),
    )
    .map_err(|error| AppError::Internal(anyhow::anyhow!("Count banner files: {error}")))?;
    let tor_hidden_service_key_file_count = u64::try_from(
        manifest
            .files
            .iter()
            .filter(|entry| entry.kind == saved_backup::BackupFileKind::TorKey)
            .count(),
    )
    .map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Count Tor hidden-service key files: {error}"
        ))
    })?;
    let db_bytes = manifest
        .db_snapshot
        .as_ref()
        .map_or(0, |snapshot| snapshot.size);

    let legacy_manifest = serde_json::json!({
        "version": 3_i32,
        "generated_at": manifest.created_at,
        "rustchan_version": manifest.rustchan_version,
        "db_bytes": db_bytes,
        "upload_file_count": upload_file_count,
        "favicon_file_count": favicon_file_count,
        "banner_file_count": banner_file_count,
        "tor_hidden_service_keys_included": manifest.includes.tor_keys,
        "tor_hidden_service_key_file_count": tor_hidden_service_key_file_count,
        "boards": manifest.included_boards,
    });
    zip.start_file(safety::FULL_BACKUP_MANIFEST_NAME, options)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Zip backup.json: {error}")))?;
    zip.write_all(
        &serde_json::to_vec_pretty(&legacy_manifest).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Serialize backup.json: {error}"))
        })?,
    )
    .map_err(|error| AppError::Internal(anyhow::anyhow!("Write backup.json: {error}")))?;

    let db_entry = manifest.db_snapshot.as_ref().ok_or_else(|| {
        AppError::BadRequest("Backup v4 full restore is missing a DB snapshot.".into())
    })?;
    let verified_db = verified.db_snapshot.as_ref().ok_or_else(|| {
        AppError::BadRequest("Backup v4 full restore is missing a verified DB snapshot.".into())
    })?;
    if verified_db.file.logical_path != db_entry.path {
        return Err(AppError::BadRequest(
            "Backup v4 full restore DB snapshot metadata is inconsistent.".into(),
        ));
    }
    write_verified_file_to_archive(&mut zip, "chan.db", &verified_db.file)?;

    let mut boards: Vec<_> = verified.boards.iter().collect();
    boards.sort_by_key(|(board_short, _)| *board_short);
    for (_, board) in boards {
        for entry in &board.upload_files {
            match entry.kind {
                saved_backup::BackupFileKind::OriginalMedia
                | saved_backup::BackupFileKind::Thumbnail
                | saved_backup::BackupFileKind::Banner
                | saved_backup::BackupFileKind::Favicon => {
                    let (runtime_path, _) =
                        saved_backup::logical_upload_path_to_runtime(&entry.logical_path)?;
                    write_verified_file_to_archive(
                        &mut zip,
                        &format!("uploads/{runtime_path}"),
                        entry,
                    )?;
                }
                saved_backup::BackupFileKind::Db
                | saved_backup::BackupFileKind::Settings
                | saved_backup::BackupFileKind::BoardJson
                | saved_backup::BackupFileKind::ThreadExport
                | saved_backup::BackupFileKind::PostExport
                | saved_backup::BackupFileKind::FileInventoryExport
                | saved_backup::BackupFileKind::Audio
                | saved_backup::BackupFileKind::TorKey
                | saved_backup::BackupFileKind::Maintenance
                | saved_backup::BackupFileKind::PendingFsOps
                | saved_backup::BackupFileKind::Log => {}
            }
        }
    }

    for entry in &verified.site_favicon_files {
        let rel = entry
            .logical_path
            .strip_prefix("site-assets/favicon/")
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 favicon path {} is invalid.",
                    entry.logical_path
                ))
            })?;
        write_verified_file_to_archive(&mut zip, &format!("favicon/{rel}"), entry)?;
    }

    for entry in &verified.site_banner_files {
        let rel = entry
            .logical_path
            .strip_prefix("site-assets/banner/")
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 banner path {} is invalid.",
                    entry.logical_path
                ))
            })?;
        write_verified_file_to_archive(&mut zip, &format!("banner/{rel}"), entry)?;
    }

    for entry in &verified.tor_key_files {
        let rel = entry
            .logical_path
            .strip_prefix("tor-keys/")
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 Tor key path {} is invalid.",
                    entry.logical_path
                ))
            })?;
        write_verified_file_to_archive(
            &mut zip,
            &format!("{}/{}", safety::FULL_BACKUP_TOR_KEYS_PREFIX, rel),
            entry,
        )?;
    }

    finalize_archive(zip, &temp_zip)?;
    output_cleanup.disarm();
    Ok(temp_zip)
}

pub(in crate::server::handlers::admin::backup) fn prepare_saved_board_restore_archive(
    root_dir: &Path,
    board_short: Option<&str>,
) -> Result<(PathBuf, String, u64)> {
    let verified = saved_backup::verify_saved_backup(
        root_dir,
        &[
            saved_backup::BackupScope::Board,
            saved_backup::BackupScope::SelectedBoards,
        ],
    )?;
    create_board_restore_archive(&verified, board_short)
}

fn create_board_restore_archive(
    verified: &saved_backup::VerifiedBackup,
    board_short: Option<&str>,
) -> Result<(PathBuf, String, u64)> {
    let board_short = match board_short {
        Some(board_short) => board_short.to_owned(),
        None => verified
            .manifest
            .included_boards
            .first()
            .map(|board| board.short_name.clone())
            .ok_or_else(|| {
                AppError::BadRequest(
                    "Saved Backup v4 board backup does not describe an included board.".into(),
                )
            })?,
    };
    let board_layout = verified.boards.get(&board_short).ok_or_else(|| {
        AppError::NotFound(format!("Board /{board_short}/ not found in this backup."))
    })?;
    if board_layout.board_json.size > BOARD_MANIFEST_MAX_BYTES {
        return Err(AppError::BadRequest("Board export exceeds the 64 MiB manifest restore limit; restore the full site instead.".into()));
    }
    let board_json = saved_backup::read_verified_file(&board_layout.board_json)?;
    let budget =
        board_layout
            .upload_files
            .iter()
            .try_fold(board_layout.board_json.size, |sum, file| {
                sum.checked_add(file.size)
                    .ok_or_else(|| AppError::BadRequest("Board restore budget overflow.".into()))
            })?;

    let temp_zip = temporary_archive_path("rustchan_v4_board_restore");
    let filename = format!(
        "rustchan-board-{board_short}-{}.zip",
        uuid::Uuid::new_v4().simple()
    );
    let output = recovery_files::open_private_file_new(&temp_zip).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Create {}: {error}", temp_zip.display()))
    })?;
    let mut output_cleanup = TempZipCleanupGuard::new(temp_zip.clone());
    crate::config::restrict_private_file_permissions(&temp_zip).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Set private permissions on {}: {error}",
            temp_zip.display()
        ))
    })?;
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(output));
    let options = zip::write::SimpleFileOptions::default()
        .large_file(true)
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("board.json", options)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Zip board.json: {error}")))?;
    zip.write_all(&board_json)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Write board.json: {error}")))?;

    for entry in &board_layout.upload_files {
        let (runtime_path, _) = saved_backup::logical_upload_path_to_runtime(&entry.logical_path)?;
        write_verified_file_to_archive(&mut zip, &format!("uploads/{runtime_path}"), entry)?;
    }

    finalize_archive(zip, &temp_zip)?;
    output_cleanup.disarm();
    Ok((temp_zip, filename, budget))
}

pub(in crate::server::handlers::admin::backup) fn extract_board_archive_from_saved_full_backup(
    root_dir: &Path,
    board_short: &str,
) -> Result<(PathBuf, String, u64)> {
    let verified =
        saved_backup::verify_saved_backup(root_dir, &[saved_backup::BackupScope::FullSite])?;
    create_board_restore_archive(&verified, Some(board_short))
}
