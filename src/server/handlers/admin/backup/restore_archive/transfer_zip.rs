//! Convert a single uploaded transfer ZIP into a full-restore stream.

use super::super::limits::copy_limited_with_total_budget;
use super::super::safety::{ZIP_ENTRY_MAX_BYTES, validate_restore_safe_entry_name};
use super::super::{recovery_files, safety, saved_backup, zip_file_options_for_path};
use super::{TempZipCleanupGuard, finalize_archive, temporary_archive_path};
use crate::error::{AppError, Result};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

#[expect(
    clippy::too_many_lines,
    reason = "transfer validation, entry mapping, extraction limits, and archive finalization are one pipeline"
)]
pub(in crate::server::handlers::admin::backup) fn convert_transfer_zip_to_full_restore_archive<
    R: std::io::Read + Seek,
>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<PathBuf> {
    let mut declared_bytes = 0_u64;
    let mut db_index = None;
    let mut db_bytes = 0_u64;
    let mut mapped_files = Vec::new();
    let mut upload_file_count = 0_u64;
    let mut favicon_file_count = 0_u64;
    let mut banner_file_count = 0_u64;
    let mut tor_hidden_service_key_file_count = 0_u64;

    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|error| {
            AppError::Internal(anyhow::anyhow!(
                "Read Backup v4 transfer entry #{index}: {error}"
            ))
        })?;
        let name = entry
            .name()
            .map_err(|error| AppError::BadRequest(format!("Invalid ZIP entry name: {error}")))?
            .into_owned();
        validate_restore_safe_entry_name(&name)?;
        if entry.is_dir() {
            continue;
        }

        declared_bytes = declared_bytes
            .checked_add(entry.size())
            .ok_or_else(|| AppError::BadRequest("Transfer archive size overflow.".into()))?;
        if declared_bytes > safety::RESTORE_TOTAL_EXTRACTED_MAX_BYTES {
            return Err(AppError::BadRequest(
                "Transfer archive exceeds the extracted restore budget.".into(),
            ));
        }
        if name == "db/rustchan.sqlite3" {
            db_index = Some(index);
            db_bytes = entry.size();
        } else if name.starts_with("boards/") {
            let runtime_mapping = saved_backup::logical_upload_path_to_runtime(&name);
            if let Ok((runtime_path, kind)) = runtime_mapping {
                mapped_files.push((index, format!("uploads/{runtime_path}")));
                match kind {
                    saved_backup::BackupFileKind::OriginalMedia
                    | saved_backup::BackupFileKind::Thumbnail
                    | saved_backup::BackupFileKind::Banner
                    | saved_backup::BackupFileKind::Favicon => {
                        upload_file_count = upload_file_count.saturating_add(1);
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
        } else if let Some(rel) = name.strip_prefix("site-assets/favicon/") {
            validate_restore_safe_entry_name(rel)?;
            mapped_files.push((index, format!("favicon/{rel}")));
            favicon_file_count = favicon_file_count.saturating_add(1);
        } else if let Some(rel) = name.strip_prefix("site-assets/banner/") {
            validate_restore_safe_entry_name(rel)?;
            mapped_files.push((index, format!("banner/{rel}")));
            banner_file_count = banner_file_count.saturating_add(1);
        } else if let Some(rel) = name.strip_prefix("tor-keys/") {
            validate_restore_safe_entry_name(rel)?;
            mapped_files.push((
                index,
                format!("{}/{}", safety::FULL_BACKUP_TOR_KEYS_PREFIX, rel),
            ));
            tor_hidden_service_key_file_count = tor_hidden_service_key_file_count.saturating_add(1);
        }
    }

    let db_index = db_index.ok_or_else(|| {
        AppError::BadRequest(
            "Invalid Backup v4 transfer archive: missing db/rustchan.sqlite3.".into(),
        )
    })?;
    let temp_zip = temporary_archive_path("rustchan_v4_transfer_full_restore");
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
    let manifest = serde_json::json!({
        "version": 3_i32,
        "generated_at": jiff::Timestamp::now().as_second(),
        "rustchan_version": env!("CARGO_PKG_VERSION"),
        "db_bytes": db_bytes,
        "upload_file_count": upload_file_count,
        "favicon_file_count": favicon_file_count,
        "banner_file_count": banner_file_count,
        "tor_hidden_service_keys_included": tor_hidden_service_key_file_count > 0,
        "tor_hidden_service_key_file_count": tor_hidden_service_key_file_count,
        "boards": [],
    });
    zip.start_file(safety::FULL_BACKUP_MANIFEST_NAME, options)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Zip backup.json: {error}")))?;
    zip.write_all(
        &serde_json::to_vec_pretty(&manifest).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Serialize backup.json: {error}"))
        })?,
    )
    .map_err(|error| AppError::Internal(anyhow::anyhow!("Write backup.json: {error}")))?;

    let mut converted_bytes = 0_u64;
    zip.start_file("chan.db", options)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Zip chan.db: {error}")))?;
    {
        let mut entry = archive.by_index(db_index).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Read Backup v4 DB entry: {error}"))
        })?;
        copy_limited_with_total_budget(
            &mut entry,
            &mut zip,
            ZIP_ENTRY_MAX_BYTES,
            &mut converted_bytes,
            safety::RESTORE_TOTAL_EXTRACTED_MAX_BYTES,
            "Transfer conversion",
        )
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Copy chan.db: {error}")))
        .map(|_completed_value| ())?;
    }

    for (index, zip_path) in mapped_files {
        zip.start_file(&zip_path, zip_file_options_for_path(Path::new(&zip_path)))
            .map_err(|error| AppError::Internal(anyhow::anyhow!("Zip {zip_path}: {error}")))?;
        let mut entry = archive.by_index(index).map_err(|error| {
            AppError::Internal(anyhow::anyhow!(
                "Read Backup v4 transfer entry #{index}: {error}"
            ))
        })?;
        copy_limited_with_total_budget(
            &mut entry,
            &mut zip,
            ZIP_ENTRY_MAX_BYTES,
            &mut converted_bytes,
            safety::RESTORE_TOTAL_EXTRACTED_MAX_BYTES,
            "Transfer conversion",
        )
        .map_err(|error| AppError::Internal(anyhow::anyhow!("Copy {zip_path}: {error}")))
        .map(|_completed_value| ())?;
    }

    finalize_archive(zip, &temp_zip)?;
    output_cleanup.disarm();
    Ok(temp_zip)
}
