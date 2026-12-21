use super::saved_backup::BackupStorageMode;
use super::{board_backup_dir, full_backup_dir, safety, saved_backup};
use crate::error::{AppError, Result};
use crate::models::BackupInfo;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};

/// Backup list cache TTL used by this handler.
const BACKUP_LIST_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct BackupListCacheEntry {
    generated_at: Instant,
    source_modified: Option<SystemTime>,
    files: Vec<BackupInfo>,
}

/// Both standalone archive and saved backup roots identify a listing.
type BackupListCacheKey = (PathBuf, PathBuf, BackupListKind);

static BACKUP_LIST_CACHE: LazyLock<
    parking_lot::Mutex<HashMap<BackupListCacheKey, BackupListCacheEntry>>,
> = LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

pub(super) fn latest_board_backup_reference(board_short: &str) -> Option<String> {
    list_backup_files(&board_backup_dir(), BackupListKind::Board)
        .into_iter()
        .find(|info| {
            info.boards
                .first()
                .is_some_and(|board| board.short_name == board_short)
        })
        .map(|info| info.backup_ref)
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(in crate::server) enum BackupListKind {
    Full,
    Board,
}

fn backup_list_cache_key(dir: &Path, kind: BackupListKind) -> BackupListCacheKey {
    (dir.to_path_buf(), saved_backup::backups_root_dir(), kind)
}

fn current_dir_modified(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).ok()?.modified().ok()
}

fn current_source_modified(dir: &Path) -> Option<SystemTime> {
    let mut modified = current_dir_modified(dir);
    let root_modified = current_dir_modified(&saved_backup::backups_root_dir());
    if root_modified > modified {
        modified = root_modified;
    }
    modified
}

pub(super) fn invalidate_backup_list_cache(dir: &Path, kind: BackupListKind) {
    let _previous_value = BACKUP_LIST_CACHE
        .lock()
        .remove(&backup_list_cache_key(dir, kind));
}

fn modified_string_from_epoch(epoch: Option<i64>) -> String {
    epoch
        .and_then(|secs| {
            jiff::Timestamp::from_second(secs).ok().map(|ts| {
                ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%Y-%m-%d %H:%M")
                    .to_string()
            })
        })
        .unwrap_or_default()
}

const fn metadata_scope_matches(kind: BackupListKind, scope: saved_backup::BackupScope) -> bool {
    match kind {
        BackupListKind::Full => matches!(
            scope,
            saved_backup::BackupScope::FullSite
                | saved_backup::BackupScope::SelectedBoards
                | saved_backup::BackupScope::PreMaintenance
        ),
        BackupListKind::Board => matches!(scope, saved_backup::BackupScope::Board),
    }
}

fn scope_label(scope: saved_backup::BackupScope) -> String {
    match scope {
        saved_backup::BackupScope::FullSite => "Full site".to_owned(),
        saved_backup::BackupScope::Board => "Board".to_owned(),
        saved_backup::BackupScope::SelectedBoards => "Selected boards".to_owned(),
        saved_backup::BackupScope::PreMaintenance => "Pre-maintenance".to_owned(),
    }
}

/// Lists saved backups using their manifests and metadata.
fn list_saved_backups(kind: BackupListKind) -> Vec<BackupInfo> {
    let mut backups = Vec::new();
    for layout in saved_backup::list_saved_backup_layouts() {
        let Ok(metadata) = saved_backup::load_metadata(&layout.metadata_path) else {
            continue;
        };
        let Ok(manifest) = saved_backup::load_manifest(&layout.manifest_path) else {
            continue;
        };
        let listing_validation =
            saved_backup::validate_saved_backup_metadata(&layout, &metadata, &manifest, true);
        let (modified_epoch, verified, verified_note) = match listing_validation {
            Ok(completed_at) => (
                Some(completed_at),
                true,
                format!(
                    "indexed Backup v4 {} (full content verification runs during restore)",
                    metadata.storage_mode.display_name().to_lowercase()
                ),
            ),
            Err(error) => (
                metadata
                    .completed_at
                    .filter(|completed_at| *completed_at >= metadata.created_at),
                false,
                error.to_string(),
            ),
        };

        if !metadata_scope_matches(kind, metadata.scope) {
            continue;
        }

        backups.push(BackupInfo {
            backup_ref: layout.backup_ref.clone(),
            backup_id: metadata.backup_id.clone(),
            filename: metadata.backup_id.clone(),
            size_bytes: metadata.total_size_bytes,
            modified: modified_string_from_epoch(modified_epoch),
            modified_epoch,
            verified,
            verification_note: verified_note,
            scope: scope_label(metadata.scope),
            mode: metadata.storage_mode.display_name().to_owned(),
            part_count: metadata.part_count,
            part_filenames: manifest
                .parts
                .iter()
                .map(|part| {
                    part.filename
                        .strip_prefix("parts/")
                        .unwrap_or(&part.filename)
                        .to_owned()
                })
                .collect(),
            contains_tor_hidden_service_keys: metadata.includes_tor_keys,
            boards: metadata.included_boards.clone(),
            server_path: layout.root_dir.display().to_string(),
            manifest_path: layout.manifest_path.display().to_string(),
            downloadable_archive: metadata.storage_mode == BackupStorageMode::SingleZip,
        });

        drop(manifest);
    }
    backups
}

/// Lists standalone ZIP archives in the requested directory.
fn list_standalone_archives(dir: &Path, kind: BackupListKind) -> Vec<BackupInfo> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("zip") {
                continue;
            }
            if let (Some(name), Ok(meta)) = (
                path.file_name().and_then(|n| n.to_str()).map(str::to_owned),
                std::fs::metadata(&path),
            ) {
                let modified_epoch = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs().cast_signed());
                let modified = modified_string_from_epoch(modified_epoch);
                let (verification, boards, contains_tor_hidden_service_keys, scope, mode) =
                    match kind {
                        BackupListKind::Full => match safety::verify_full_backup_zip(&path) {
                            Ok(manifest) => (
                                Ok(format!("verified legacy v{} backup", manifest.version)),
                                manifest.boards,
                                manifest.tor_hidden_service_keys_included,
                                "Full site".to_owned(),
                                "Legacy ZIP".to_owned(),
                            ),
                            Err(error) => (
                                Err(error),
                                Vec::new(),
                                false,
                                "Full site".to_owned(),
                                "Legacy ZIP".to_owned(),
                            ),
                        },
                        BackupListKind::Board => match safety::verify_board_backup_zip(&path) {
                            Ok(manifest) => (
                                Ok(format!(
                                    "verified legacy board /{}/ backup",
                                    manifest.board.short_name
                                )),
                                vec![crate::models::BackupBoardSummary {
                                    short_name: manifest.board.short_name,
                                    name: manifest.board.name,
                                }],
                                false,
                                "Board".to_owned(),
                                "Legacy ZIP".to_owned(),
                            ),
                            Err(error) => (
                                Err(error),
                                Vec::new(),
                                false,
                                "Board".to_owned(),
                                "Legacy ZIP".to_owned(),
                            ),
                        },
                    };
                files.push(BackupInfo {
                    backup_ref: name.clone(),
                    backup_id: name.clone(),
                    filename: name,
                    size_bytes: meta.len(),
                    modified,
                    modified_epoch,
                    verified: verification.is_ok(),
                    verification_note: verification.unwrap_or_else(|error| error.to_string()),
                    scope,
                    mode,
                    part_count: 1,
                    part_filenames: Vec::new(),
                    contains_tor_hidden_service_keys,
                    boards,
                    server_path: path.display().to_string(),
                    manifest_path: String::new(),
                    downloadable_archive: true,
                });
            }
        }
    }
    files
}

/// List saved backups for the requested kind, newest-first.
pub(in crate::server) fn list_backup_files(dir: &Path, kind: BackupListKind) -> Vec<BackupInfo> {
    let cache_key = backup_list_cache_key(dir, kind);
    let source_modified = current_source_modified(dir);
    let cached = { BACKUP_LIST_CACHE.lock().get(&cache_key).cloned() };
    if let Some(entry) = cached
        && entry.generated_at.elapsed() <= BACKUP_LIST_CACHE_TTL
        && entry.source_modified == source_modified
    {
        return entry.files;
    }

    let mut files = list_saved_backups(kind);
    files.extend(list_standalone_archives(dir, kind));
    files.sort_by(|left, right| {
        right
            .modified_epoch
            .cmp(&left.modified_epoch)
            .then_with(|| right.backup_ref.cmp(&left.backup_ref))
    });

    let _previous_value = BACKUP_LIST_CACHE.lock().insert(
        cache_key,
        BackupListCacheEntry {
            generated_at: Instant::now(),
            source_modified,
            files: files.clone(),
        },
    );
    files
}

pub(super) fn safe_saved_backup_dir_for_delete(
    backup_root: &Path,
    path: &Path,
    kind: BackupListKind,
) -> Result<()> {
    crate::utils::fs_security::assert_dir_no_symlink(path).map_err(|error| {
        AppError::BadRequest(format!(
            "Saved backup directory {} is unsafe to delete: {error}",
            path.display()
        ))
    })?;
    let canonical_root = backup_root.canonicalize().map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Canonicalize backup root {}: {error}",
            backup_root.display()
        ))
    })?;
    let canonical_path =
        crate::utils::fs_security::canonical_child_of(backup_root, path).map_err(|error| {
            AppError::BadRequest(format!(
                "Saved backup directory {} is outside the backup root: {error}",
                path.display()
            ))
        })?;
    if canonical_path.parent() != Some(canonical_root.as_path()) {
        return Err(AppError::BadRequest(format!(
            "Saved backup directory {} is not a direct child of the backup root.",
            path.display()
        )));
    }
    // A direct child may be a legacy ZIP container or an unrelated directory.
    // Check identity without requiring that every archived payload is intact.
    let _manifest = crate::utils::fs_security::existing_regular_file_child(
        path,
        saved_backup::MANIFEST_FILE_NAME,
    )?;
    let metadata_path = crate::utils::fs_security::existing_regular_file_child(
        path,
        saved_backup::BACKUP_METADATA_FILE_NAME,
    )?;
    let metadata = saved_backup::load_metadata(&metadata_path)?;
    if metadata.format != saved_backup::BACKUP_V4_FORMAT
        || path.file_name().and_then(|name| name.to_str()) != Some(&metadata.backup_id)
        || !metadata_scope_matches(kind, metadata.scope)
    {
        return Err(AppError::BadRequest(
            "Saved backup identity or scope mismatch.".into(),
        ));
    }
    Ok(())
}

pub(super) fn prune_full_backup_dir_to_limit(dir: &Path, keep_limit: usize) -> Result<Vec<String>> {
    let to_remove = super::retention::removals(
        list_backup_files(dir, BackupListKind::Full),
        keep_limit,
        |backup| {
            let path = Path::new(&backup.server_path);
            let result = if path.is_dir() {
                saved_backup::verify_saved_backup(path, &[saved_backup::BackupScope::FullSite])
                    .map(|_verified| ())
            } else {
                safety::verify_full_backup_zip(path).map(|_manifest| ())
            };
            if let Err(error) = &result {
                tracing::warn!(target: "rustchan_cli::server::handlers::admin::backup::listing", backup = %backup.backup_ref, %error, "Excluding unusable backup from retention");
            }
            result.is_ok()
        },
    );
    let mut removed = Vec::with_capacity(to_remove.len());
    for backup in to_remove {
        let path = PathBuf::from(&backup.server_path);
        if !path.exists() {
            continue;
        }
        if path.is_dir() {
            safe_saved_backup_dir_for_delete(
                &saved_backup::backups_root_dir(),
                &path,
                BackupListKind::Full,
            )?;
            std::fs::remove_dir_all(&path).map_err(|error| {
                AppError::Internal(anyhow::anyhow!(
                    "Delete retained saved backup '{}': {error}",
                    backup.backup_ref
                ))
            })?;
        } else {
            std::fs::remove_file(&path).map_err(|error| {
                AppError::Internal(anyhow::anyhow!(
                    "Delete retained full backup '{}': {error}",
                    backup.backup_ref
                ))
            })?;
        }
        removed.push(backup.backup_ref);
    }

    if !removed.is_empty() {
        invalidate_backup_list_cache(dir, BackupListKind::Full);
    }

    Ok(removed)
}

pub(super) fn enforce_full_backup_retention(copies_to_keep: u64) -> Result<Vec<String>> {
    let keep_limit = usize::try_from(copies_to_keep.max(1)).unwrap_or(usize::MAX);
    prune_full_backup_dir_to_limit(&full_backup_dir(), keep_limit)
}

pub(super) fn latest_verified_full_backup_modified_time_in_dir(dir: &Path) -> Option<SystemTime> {
    let mut latest = None;
    let backups = if dir == full_backup_dir().as_path() {
        list_backup_files(dir, BackupListKind::Full)
    } else {
        list_standalone_archives(dir, BackupListKind::Full)
    };
    for backup in backups {
        if !backup.verified || backup.scope != "Full site" {
            continue;
        }
        let candidate = backup.modified_epoch.and_then(|epoch| {
            std::time::UNIX_EPOCH.checked_add(Duration::from_secs(epoch.cast_unsigned()))
        })?;
        if latest.is_none_or(|current| candidate > current) {
            latest = Some(candidate);
        }
    }
    latest
}

pub(in crate::server) fn latest_verified_full_backup_modified_time() -> Option<SystemTime> {
    latest_verified_full_backup_modified_time_in_dir(&full_backup_dir())
}
