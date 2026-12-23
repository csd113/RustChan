//! Full verification of saved backups before use or publication.

use super::super::{limits, restore_database, safety};
use super::layout::{
    detect_saved_backup_layout, load_manifest, load_metadata, logical_upload_path_to_runtime,
    resolve_declared_file, runtime_upload_path_to_logical, sha256_hex_for_file,
    sha256_hex_for_reader, validate_saved_backup_metadata, verify_split_part_path,
    verify_zip_entry_name,
};
use super::manifest::{
    BACKUP_METADATA_FILE_NAME, BackupFileEntry, BackupFileKind, BackupManifest, BackupMetadata,
    BackupScope, BackupStorageMode, CHECKSUMS_FILE_NAME, MANIFEST_FILE_NAME, README_FILE_NAME,
};
use crate::error::{AppError, Result};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(in crate::server::handlers::admin::backup) struct VerifiedFile {
    pub logical_path: String,
    pub board: Option<String>,
    pub kind: BackupFileKind,
    pub size: u64,
    pub sha256: String,
    pub source: VerifiedFileSource,
}

#[derive(Debug, Clone)]
pub(in crate::server::handlers::admin::backup) enum VerifiedFileSource {
    RootFile(PathBuf),
    ZipEntry {
        part_path: PathBuf,
        entry_path: String,
    },
}

#[derive(Debug, Clone)]
/// A verified point-in-time database snapshot.
pub(in crate::server::handlers::admin::backup) struct VerifiedDatabaseSnapshot {
    pub file: VerifiedFile,
}

#[derive(Debug, Clone)]
pub(in crate::server::handlers::admin::backup) struct VerifiedBoard {
    pub board_json: VerifiedFile,
    pub upload_files: Vec<VerifiedFile>,
}

#[derive(Debug, Clone)]
pub(in crate::server::handlers::admin::backup) struct VerifiedBackup {
    pub metadata: BackupMetadata,
    pub manifest: BackupManifest,
    pub completed_at: i64,
    pub db_snapshot: Option<VerifiedDatabaseSnapshot>,
    pub site_favicon_files: Vec<VerifiedFile>,
    pub site_banner_files: Vec<VerifiedFile>,
    pub tor_key_files: Vec<VerifiedFile>,
    pub boards: HashMap<String, VerifiedBoard>,
}

const fn scope_label(scope: BackupScope) -> &'static str {
    match scope {
        BackupScope::FullSite => "full_site",
        BackupScope::Board => "board",
        BackupScope::SelectedBoards => "selected_boards",
        BackupScope::PreMaintenance => "pre_maintenance",
    }
}

fn expected_scope_label(expected_scopes: &[BackupScope]) -> String {
    expected_scopes
        .iter()
        .map(|scope| scope_label(*scope))
        .collect::<Vec<_>>()
        .join(" or ")
}

#[expect(
    clippy::too_many_lines,
    reason = "the checks jointly validate one declared file against its manifest and verified source"
)]
/// Validates declared file metadata.
fn validate_declared_file_metadata(
    logical_path: &str,
    kind: BackupFileKind,
    board: Option<&str>,
    runtime_logical_path: Option<&str>,
    size: u64,
    sha256: &str,
    source: VerifiedFileSource,
) -> Result<VerifiedFile> {
    if let Some(board_short) = board {
        safety::validate_board_short_name(board_short)?;
    }

    match kind {
        BackupFileKind::OriginalMedia
        | BackupFileKind::Thumbnail
        | BackupFileKind::Banner
        | BackupFileKind::Favicon
            if board.is_some() =>
        {
            let (runtime_path, runtime_kind) = logical_upload_path_to_runtime(logical_path)?;
            let board_short = board.ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 file '{logical_path}' is missing its board owner."
                ))
            })?;
            safety::validate_restored_media_path_for_board(
                &runtime_path,
                board_short,
                "Backup v4 board media path",
            )?;
            if runtime_kind != kind {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 file '{logical_path}' kind does not match its board media path."
                )));
            }
            if let Some(runtime_logical_path) = runtime_logical_path
                && runtime_logical_path != runtime_path
            {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 file '{logical_path}' has mismatched runtime path metadata."
                )));
            }
        }
        BackupFileKind::Favicon if board.is_none() => {
            if !logical_path.starts_with("site-assets/favicon/") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 site favicon path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::Banner if board.is_none() => {
            if !logical_path.starts_with("site-assets/banner/") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 site banner path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::TorKey => {
            if kind != BackupFileKind::TorKey {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 Tor key path '{logical_path}' has the wrong kind."
                )));
            }
            if board.is_some() {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 Tor key path '{logical_path}' cannot belong to a board."
                )));
            }
            if !logical_path.starts_with("tor-keys/") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 Tor key path '{logical_path}' escapes the tor-keys/ scope."
                )));
            }
        }
        BackupFileKind::BoardJson => {
            let board_short = board.ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 board export '{logical_path}' is missing a board owner."
                ))
            })?;
            if logical_path != format!("boards/{board_short}/board.json") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 board manifest path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::ThreadExport => {
            let board_short = board.ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 thread export '{logical_path}' is missing a board owner."
                ))
            })?;
            if logical_path != format!("boards/{board_short}/threads.jsonl") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 thread export path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::PostExport => {
            let board_short = board.ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 post export '{logical_path}' is missing a board owner."
                ))
            })?;
            if logical_path != format!("boards/{board_short}/posts.jsonl") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 post export path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::FileInventoryExport => {
            let board_short = board.ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Backup v4 file inventory '{logical_path}' is missing a board owner."
                ))
            })?;
            if logical_path != format!("boards/{board_short}/files.jsonl") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 file inventory path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::Settings => {
            if !logical_path.starts_with("config/") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 settings path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::Maintenance | BackupFileKind::PendingFsOps => {
            if !logical_path.starts_with("maintenance/") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 maintenance path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::Db => {
            if !logical_path.starts_with("db/") {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 DB path '{logical_path}' is invalid."
                )));
            }
        }
        BackupFileKind::OriginalMedia
        | BackupFileKind::Thumbnail
        | BackupFileKind::Audio
        | BackupFileKind::Log
        | BackupFileKind::Banner
        | BackupFileKind::Favicon => {
            if board.is_none() {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 file '{logical_path}' is missing required board metadata."
                )));
            }
        }
    }

    Ok(VerifiedFile {
        logical_path: logical_path.to_owned(),
        board: board.map(ToOwned::to_owned),
        kind,
        size,
        sha256: sha256.to_owned(),
        source,
    })
}

/// Verifies root declared file.
fn verify_root_declared_file(
    root_dir: &Path,
    logical_path: &str,
    kind: BackupFileKind,
    board: Option<&str>,
    runtime_logical_path: Option<&str>,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<VerifiedFile> {
    let resolved_path = resolve_declared_file(root_dir, logical_path, "Backup v4 file")?;
    let metadata = std::fs::metadata(&resolved_path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Inspect verified Backup v4 file {}: {error}",
            resolved_path.display()
        ))
    })?;
    if metadata.len() != expected_size {
        return Err(AppError::BadRequest(format!(
            "Backup v4 file '{logical_path}' size mismatch: manifest={expected_size}, actual={}.",
            metadata.len()
        )));
    }
    let actual_sha256 = sha256_hex_for_file(&resolved_path)?;
    if actual_sha256 != expected_sha256 {
        return Err(AppError::BadRequest(format!(
            "Backup v4 file '{logical_path}' checksum mismatch."
        )));
    }
    validate_declared_file_metadata(
        logical_path,
        kind,
        board,
        runtime_logical_path,
        expected_size,
        expected_sha256,
        VerifiedFileSource::RootFile(resolved_path),
    )
}

/// Hash bytes as they are handed to their actual restore/archive consumer.
struct DigestWriter<'a, W> {
    inner: &'a mut W,
    hasher: Sha256,
    written: u64,
}

impl<W: Write> Write for DigestWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(bytes)?;
        let chunk = bytes
            .get(..written)
            .ok_or_else(|| std::io::Error::other("Invalid writer byte count"))?;
        self.hasher.update(chunk);
        self.written = self
            .written
            .checked_add(u64::try_from(written).map_err(std::io::Error::other)?)
            .ok_or_else(|| std::io::Error::other("Verified file size overflow"))?;
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Copies verified file to writer.
pub(in crate::server::handlers::admin::backup) fn copy_verified_file_to_writer<W: Write>(
    file: &VerifiedFile,
    writer: &mut W,
) -> Result<()> {
    let mut checked_writer = DigestWriter {
        inner: writer,
        hasher: Sha256::new(),
        written: 0,
    };
    match &file.source {
        VerifiedFileSource::RootFile(path) => {
            let mut source = std::fs::File::open(path).map_err(|error| {
                AppError::Internal(anyhow::anyhow!("Open {}: {error}", path.display()))
            })?;
            limits::copy_limited(&mut source, &mut checked_writer, file.size)
                .map_err(|error| AppError::Internal(anyhow::anyhow!("Copy verified file: {error}")))
                .map(|_completed_value| ())?;
        }
        VerifiedFileSource::ZipEntry {
            part_path,
            entry_path,
        } => {
            let part_file = std::fs::File::open(part_path).map_err(|error| {
                AppError::Internal(anyhow::anyhow!("Open {}: {error}", part_path.display()))
            })?;
            let mut archive =
                zip::ZipArchive::new(std::io::BufReader::new(part_file)).map_err(|error| {
                    AppError::BadRequest(format!("Invalid split ZIP part: {error}"))
                })?;
            let mut entry = archive.by_name(entry_path).map_err(|error| {
                AppError::BadRequest(format!(
                    "Verified Backup v4 ZIP entry '{entry_path}' is no longer readable: {error}"
                ))
            })?;
            limits::copy_limited(&mut entry, &mut checked_writer, file.size)
                .map_err(|error| {
                    AppError::Internal(anyhow::anyhow!(
                        "Copy verified Backup v4 ZIP entry '{entry_path}': {error}"
                    ))
                })
                .map(|_completed_value| ())?;
        }
    }
    if checked_writer.written != file.size
        || hex::encode(checked_writer.hasher.finalize()) != file.sha256
    {
        return Err(AppError::BadRequest(format!(
            "Verified backup file changed while reading: {}",
            file.logical_path
        )));
    }
    Ok(())
}

/// Reads verified file.
pub(in crate::server::handlers::admin::backup) fn read_verified_file(
    file: &VerifiedFile,
) -> Result<Vec<u8>> {
    let capacity = usize::try_from(file.size).unwrap_or(usize::MAX);
    let mut bytes = Vec::with_capacity(capacity.min(1024 * 1024));
    copy_verified_file_to_writer(file, &mut bytes)?;
    Ok(bytes)
}

const fn verified_file_is_root_stored(file: &VerifiedFile) -> bool {
    matches!(file.source, VerifiedFileSource::RootFile(_))
}

/// Validates board JSON identity.
fn validate_board_json_identity(
    board_json_file: &VerifiedFile,
    expected_short_name: &str,
    expected_name: &str,
) -> Result<()> {
    let bytes = read_verified_file(board_json_file)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        AppError::BadRequest(format!(
            "Invalid board.json for /{expected_short_name}/ in Backup v4: {error}"
        ))
    })?;
    let board = value
        .get("board")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            AppError::BadRequest(format!(
                "Invalid board.json for /{expected_short_name}/ in Backup v4: missing board object."
            ))
        })?;
    let actual_short_name = board
        .get("short_name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            AppError::BadRequest(format!(
                "Invalid board.json for /{expected_short_name}/ in Backup v4: missing board.short_name."
            ))
        })?;
    safety::validate_board_short_name(actual_short_name)?;
    if actual_short_name != expected_short_name {
        return Err(AppError::BadRequest(format!(
            "Backup v4 board.json identity mismatch: selected /{expected_short_name}/ contains /{actual_short_name}/."
        )));
    }
    if let Some(actual_name) = board.get("name").and_then(serde_json::Value::as_str)
        && actual_name != expected_name
    {
        return Err(AppError::BadRequest(format!(
            "Backup v4 board.json identity mismatch for /{expected_short_name}/: board name does not match manifest metadata."
        )));
    }
    Ok(())
}

/// Collects unexpected files.
fn collect_unexpected_files(
    root_dir: &Path,
    current: &Path,
    allowed_files: &HashSet<String>,
    unexpected: &mut Vec<String>,
) -> Result<()> {
    let entries = std::fs::read_dir(current).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Read {}: {error}", current.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            AppError::Internal(anyhow::anyhow!(
                "Read directory entry {}: {error}",
                current.display()
            ))
        })?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Inspect {}: {error}", path.display()))
        })?;
        if metadata.file_type().is_symlink() {
            return Err(AppError::BadRequest(format!(
                "Saved Backup v4 directory {} contains a symlink at {}.",
                root_dir.display(),
                path.display()
            )));
        }
        if metadata.file_type().is_dir() {
            collect_unexpected_files(root_dir, &path, allowed_files, unexpected)?;
            continue;
        }
        if !metadata.file_type().is_file() {
            return Err(AppError::BadRequest(format!(
                "Saved Backup v4 directory {} contains a non-regular file at {}.",
                root_dir.display(),
                path.display()
            )));
        }
        let relative = path.strip_prefix(root_dir).map_err(|error| {
            AppError::Internal(anyhow::anyhow!(
                "Resolve {} relative to {}: {error}",
                path.display(),
                root_dir.display()
            ))
        })?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        if !allowed_files.contains(&relative) {
            unexpected.push(relative);
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "split-part names, sizes, hashes, ZIP members, and aggregate limits are one trust boundary"
)]
/// Verifies split ZIP files.
fn verify_split_zip_files(
    root_dir: &Path,
    manifest: &BackupManifest,
    layout_ref: &str,
) -> Result<(HashMap<String, VerifiedFile>, HashSet<String>)> {
    let mut allowed_files = HashSet::new();
    let mut part_paths = HashMap::new();
    for part in &manifest.parts {
        let part_path = verify_split_part_path(root_dir, &part.filename)?;
        let actual_sha256 = sha256_hex_for_file(&part_path)?;
        if actual_sha256 != part.sha256 {
            return Err(AppError::BadRequest(format!(
                "Backup v4 split part '{}' checksum mismatch.",
                part.filename
            )));
        }
        let _completed_value = allowed_files.insert(part.filename.clone());
        let _previous_value = part_paths.insert(part.filename.clone(), part_path);
    }
    let mut declared_by_part: HashMap<String, HashMap<String, &BackupFileEntry>> = HashMap::new();
    let mut root_entries = Vec::new();
    for entry in &manifest.files {
        match entry.zip_part.as_deref() {
            Some(part_filename) => {
                let entry_path = entry
                    .zip_entry_path
                    .as_deref()
                    .unwrap_or(&entry.logical_path);
                let part_entries = declared_by_part
                    .entry(part_filename.to_owned())
                    .or_default();
                if part_entries.insert(entry_path.to_owned(), entry).is_some() {
                    return Err(AppError::BadRequest(format!(
                        "Saved backup {layout_ref} contains duplicate ZIP entry path '{entry_path}'."
                    )));
                }
            }
            None => root_entries.push(entry),
        }
    }

    let mut verified_files = HashMap::new();
    for entry in root_entries {
        let verified = verify_root_declared_file(
            root_dir,
            &entry.logical_path,
            entry.kind,
            entry.board.as_deref(),
            entry.runtime_logical_path.as_deref(),
            entry.size,
            &entry.sha256,
        )?;
        let _previous_value = verified_files.insert(entry.logical_path.clone(), verified);
    }

    let mut sorted_part_paths: Vec<_> = part_paths.iter().collect();
    sorted_part_paths.sort_by_key(|(part_filename, _)| *part_filename);
    for (part_filename, part_path) in sorted_part_paths {
        let Some(expected_entries) = declared_by_part.get(part_filename) else {
            return Err(AppError::BadRequest(format!(
                "Backup v4 split part '{part_filename}' has no declared file entries."
            )));
        };
        let part_file = std::fs::File::open(part_path).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Open {}: {error}", part_path.display()))
        })?;
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(part_file))
            .map_err(|error| AppError::BadRequest(format!("Invalid split ZIP part: {error}")))?;
        let mut seen_entries = HashSet::new();
        for index in 0..archive.len() {
            let mut zip_entry = archive.by_index(index).map_err(|error| {
                AppError::Internal(anyhow::anyhow!("Read split ZIP entry {index}: {error}"))
            })?;
            let entry_name = zip_entry
                .name()
                .map_err(|error| AppError::BadRequest(format!("Invalid ZIP entry name: {error}")))?
                .into_owned();
            verify_zip_entry_name(&entry_name)?;
            if !seen_entries.insert(entry_name.clone()) {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 split part '{part_filename}' contains duplicate ZIP entry '{entry_name}'."
                )));
            }
            let Some(manifest_entry) = expected_entries.get(&entry_name) else {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 split part '{part_filename}' contains undeclared ZIP entry '{entry_name}'."
                )));
            };
            let actual_size = zip_entry.size();
            if actual_size != manifest_entry.size {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 ZIP entry '{}' size mismatch.",
                    manifest_entry.logical_path
                )));
            }
            let actual_sha256 = sha256_hex_for_reader(&mut zip_entry)?;
            if actual_sha256 != manifest_entry.sha256 {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 ZIP entry '{}' checksum mismatch.",
                    manifest_entry.logical_path
                )));
            }
            let verified = validate_declared_file_metadata(
                &manifest_entry.logical_path,
                manifest_entry.kind,
                manifest_entry.board.as_deref(),
                manifest_entry.runtime_logical_path.as_deref(),
                manifest_entry.size,
                &manifest_entry.sha256,
                VerifiedFileSource::ZipEntry {
                    part_path: part_path.clone(),
                    entry_path: entry_name,
                },
            )?;
            let _previous_value =
                verified_files.insert(manifest_entry.logical_path.clone(), verified);
        }
        let mut expected_entry_names: Vec<_> = expected_entries.keys().collect();
        expected_entry_names.sort();
        for entry_name in expected_entry_names {
            if !seen_entries.contains(entry_name) {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 split part '{part_filename}' is missing declared ZIP entry '{entry_name}'."
                )));
            }
        }
    }

    Ok((verified_files, allowed_files))
}

/// Verifies the saved backup metadata, declared files, and content integrity.
pub(in crate::server::handlers::admin::backup) fn verify_saved_backup(
    root_dir: &Path,
    expected_scopes: &[BackupScope],
) -> Result<VerifiedBackup> {
    verify_saved_backup_inner(root_dir, expected_scopes, true)
}

/// Validate payloads before publishing a newly created backup as verified.
pub(in crate::server::handlers::admin::backup) fn verify_backup_candidate(
    root_dir: &Path,
    scope: BackupScope,
) -> Result<VerifiedBackup> {
    verify_saved_backup_inner(root_dir, &[scope], false)
}

#[expect(
    clippy::too_many_lines,
    reason = "one manifest verification boundary validates the complete saved backup"
)]
fn verify_saved_backup_inner(
    root_dir: &Path,
    expected_scopes: &[BackupScope],
    require_published: bool,
) -> Result<VerifiedBackup> {
    crate::utils::fs_security::assert_dir_no_symlink(root_dir).map_err(|error| {
        AppError::BadRequest(format!(
            "Saved Backup v4 root {} is unsafe: {error}",
            root_dir.display()
        ))
    })?;

    let layout = detect_saved_backup_layout(root_dir).ok_or_else(|| {
        AppError::BadRequest("Saved Backup v4 folder metadata is missing.".into())
    })?;
    let metadata = load_metadata(&layout.metadata_path)?;
    let manifest = load_manifest(&layout.manifest_path)?;

    let completed_at =
        validate_saved_backup_metadata(&layout, &metadata, &manifest, require_published)?;
    if !expected_scopes.contains(&manifest.scope) {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has scope {}, expected {}.",
            layout.backup_ref,
            scope_label(manifest.scope),
            expected_scope_label(expected_scopes)
        )));
    }

    let (verified_files, split_part_allowed_files) =
        if manifest.storage_mode == BackupStorageMode::SplitZip {
            verify_split_zip_files(root_dir, &manifest, &layout.backup_ref)?
        } else {
            let mut verified_files = HashMap::new();
            for entry in &manifest.files {
                let verified = verify_root_declared_file(
                    root_dir,
                    &entry.logical_path,
                    entry.kind,
                    entry.board.as_deref(),
                    entry.runtime_logical_path.as_deref(),
                    entry.size,
                    &entry.sha256,
                )?;
                let _previous_value = verified_files.insert(entry.logical_path.clone(), verified);
            }
            (verified_files, HashSet::new())
        };

    if verified_files.len() != manifest.files.len() {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} verified file inventory is incomplete.",
            layout.backup_ref
        )));
    }

    if manifest.storage_mode == BackupStorageMode::SplitZip {
        for entry in &manifest.files {
            if !verified_files.contains_key(&entry.logical_path) {
                return Err(AppError::BadRequest(format!(
                    "Saved backup {} did not verify declared file '{}'.",
                    layout.backup_ref, entry.logical_path
                )));
            }
        }
    }

    let db_snapshot = match &manifest.db_snapshot {
        Some(snapshot) => {
            let db_file = if let Some(existing) = verified_files.get(&snapshot.path) {
                if existing.kind != BackupFileKind::Db {
                    return Err(AppError::BadRequest(format!(
                        "Backup v4 DB snapshot path '{}' does not point to a DB entry.",
                        snapshot.path
                    )));
                }
                if existing.size != snapshot.size || existing.sha256 != snapshot.sha256 {
                    return Err(AppError::BadRequest(format!(
                        "Backup v4 DB snapshot path '{}' disagrees with the manifest file entry.",
                        snapshot.path
                    )));
                }
                existing.clone()
            } else {
                verify_root_declared_file(
                    root_dir,
                    &snapshot.path,
                    BackupFileKind::Db,
                    None,
                    None,
                    snapshot.size,
                    &snapshot.sha256,
                )?
            };
            Some(VerifiedDatabaseSnapshot { file: db_file })
        }
        None => None,
    };
    if let Some(snapshot) = &db_snapshot {
        // Pre-maintenance evidence must preserve a damaged database without
        // claiming that it is a usable full-site recovery point.
        if manifest.scope != BackupScope::PreMaintenance {
            verify_db_snapshot_schema(snapshot, &verified_files)?;
        }
    }

    match manifest.scope {
        BackupScope::FullSite | BackupScope::PreMaintenance => {
            if !manifest.includes.database || db_snapshot.is_none() {
                return Err(AppError::BadRequest(format!(
                    "Saved backup {} is missing its required DB snapshot.",
                    layout.backup_ref
                )));
            }
        }
        BackupScope::Board | BackupScope::SelectedBoards => {
            if manifest.includes.database || db_snapshot.is_some() {
                return Err(AppError::BadRequest(format!(
                    "Saved backup {} board-scoped backup must not include a DB snapshot.",
                    layout.backup_ref
                )));
            }
        }
    }

    let mut allowed_files = HashSet::from([
        README_FILE_NAME.to_owned(),
        BACKUP_METADATA_FILE_NAME.to_owned(),
        MANIFEST_FILE_NAME.to_owned(),
        CHECKSUMS_FILE_NAME.to_owned(),
    ]);
    allowed_files.extend(split_part_allowed_files);
    if let Some(snapshot) = &db_snapshot
        && verified_file_is_root_stored(&snapshot.file)
    {
        let _completed_value = allowed_files.insert(snapshot.file.logical_path.clone());
    }

    let included_boards = manifest
        .included_boards
        .iter()
        .map(|board| (board.short_name.clone(), board.clone()))
        .collect::<HashMap<_, _>>();
    let mut board_json = HashMap::new();
    let mut threads_jsonl = HashMap::new();
    let mut posts_jsonl = HashMap::new();
    let mut files_jsonl = HashMap::new();
    let mut board_uploads: HashMap<String, Vec<VerifiedFile>> = HashMap::new();
    let mut site_favicon_files = Vec::new();
    let mut site_banner_files = Vec::new();
    let mut tor_key_files = Vec::new();

    let mut sorted_verified_files: Vec<_> = verified_files.values().collect();
    sorted_verified_files.sort_by(|left, right| left.logical_path.cmp(&right.logical_path));
    for verified in sorted_verified_files {
        if verified_file_is_root_stored(verified) {
            let _completed_value = allowed_files.insert(verified.logical_path.clone());
        }
        if let Some(board_short) = verified.board.as_deref()
            && !included_boards.contains_key(board_short)
        {
            return Err(AppError::BadRequest(format!(
                "Backup v4 file '{}' references unknown board /{board_short}/.",
                verified.logical_path
            )));
        }

        match verified.kind {
            BackupFileKind::Db
            | BackupFileKind::Settings
            | BackupFileKind::Maintenance
            | BackupFileKind::PendingFsOps => {}
            BackupFileKind::Favicon if verified.board.is_none() => {
                site_favicon_files.push(verified.clone());
            }
            BackupFileKind::Banner if verified.board.is_none() => {
                site_banner_files.push(verified.clone());
            }
            BackupFileKind::TorKey => tor_key_files.push(verified.clone()),
            BackupFileKind::BoardJson => {
                let board_short = verified.board.clone().ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Backup v4 file '{}' is missing board metadata.",
                        verified.logical_path
                    ))
                })?;
                if board_json.insert(board_short, verified.clone()).is_some() {
                    return Err(AppError::BadRequest(format!(
                        "Saved backup {} contains duplicate board.json exports.",
                        layout.backup_ref
                    )));
                }
            }
            BackupFileKind::ThreadExport => {
                let board_short = verified.board.clone().ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Backup v4 file '{}' is missing board metadata.",
                        verified.logical_path
                    ))
                })?;
                if threads_jsonl
                    .insert(board_short, verified.clone())
                    .is_some()
                {
                    return Err(AppError::BadRequest(format!(
                        "Saved backup {} contains duplicate threads.jsonl exports.",
                        layout.backup_ref
                    )));
                }
            }
            BackupFileKind::PostExport => {
                let board_short = verified.board.clone().ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Backup v4 file '{}' is missing board metadata.",
                        verified.logical_path
                    ))
                })?;
                if posts_jsonl.insert(board_short, verified.clone()).is_some() {
                    return Err(AppError::BadRequest(format!(
                        "Saved backup {} contains duplicate posts.jsonl exports.",
                        layout.backup_ref
                    )));
                }
            }
            BackupFileKind::FileInventoryExport => {
                let board_short = verified.board.clone().ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Backup v4 file '{}' is missing board metadata.",
                        verified.logical_path
                    ))
                })?;
                if files_jsonl.insert(board_short, verified.clone()).is_some() {
                    return Err(AppError::BadRequest(format!(
                        "Saved backup {} contains duplicate files.jsonl exports.",
                        layout.backup_ref
                    )));
                }
            }
            BackupFileKind::OriginalMedia
            | BackupFileKind::Thumbnail
            | BackupFileKind::Banner
            | BackupFileKind::Favicon => {
                let board_short = verified.board.clone().ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Backup v4 board asset '{}' is missing board metadata.",
                        verified.logical_path
                    ))
                })?;
                board_uploads
                    .entry(board_short)
                    .or_default()
                    .push(verified.clone());
            }
            BackupFileKind::Audio | BackupFileKind::Log => {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 file '{}' uses unsupported kind {:?} in saved-v4 restore.",
                    verified.logical_path, verified.kind
                )));
            }
        }
    }

    let mut boards = HashMap::new();
    let mut sorted_included_boards: Vec<_> = included_boards.iter().collect();
    sorted_included_boards.sort_by_key(|(board_short, _)| *board_short);
    for (board_short, board_summary) in sorted_included_boards {
        let board_json_file = board_json.remove(board_short).ok_or_else(|| {
            AppError::BadRequest(format!(
                "Saved backup {} is missing board.json for /{board_short}/.",
                layout.backup_ref
            ))
        })?;
        let threads_jsonl_file = threads_jsonl.remove(board_short).ok_or_else(|| {
            AppError::BadRequest(format!(
                "Saved backup {} is missing threads.jsonl for /{board_short}/.",
                layout.backup_ref
            ))
        })?;
        let posts_jsonl_file = posts_jsonl.remove(board_short).ok_or_else(|| {
            AppError::BadRequest(format!(
                "Saved backup {} is missing posts.jsonl for /{board_short}/.",
                layout.backup_ref
            ))
        })?;
        let files_jsonl_file = files_jsonl.remove(board_short).ok_or_else(|| {
            AppError::BadRequest(format!(
                "Saved backup {} is missing files.jsonl for /{board_short}/.",
                layout.backup_ref
            ))
        })?;
        validate_board_json_identity(&board_json_file, board_short, &board_summary.name)?;
        let _previous_value = boards.insert(
            board_short.clone(),
            VerifiedBoard {
                board_json: board_json_file,
                upload_files: board_uploads.remove(board_short).unwrap_or_default(),
            },
        );
        drop((
            threads_jsonl_file,
            posts_jsonl_file,
            files_jsonl_file,
            board_summary,
        ));
    }

    if !board_json.is_empty()
        || !threads_jsonl.is_empty()
        || !posts_jsonl.is_empty()
        || !files_jsonl.is_empty()
        || !board_uploads.is_empty()
    {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} contains board-scoped files for boards not declared in included_boards.",
            layout.backup_ref
        )));
    }

    if manifest.scope == BackupScope::Board && boards.len() != 1 {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} board backup must contain exactly one board.",
            layout.backup_ref
        )));
    }
    if manifest.scope == BackupScope::SelectedBoards && boards.is_empty() {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} selected-boards backup must contain at least one board.",
            layout.backup_ref
        )));
    }
    if manifest.scope == BackupScope::PreMaintenance
        && (!boards.is_empty() || manifest.includes.board_exports)
    {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} pre-maintenance backup must not contain board exports.",
            layout.backup_ref
        )));
    }

    let mut unexpected_files = Vec::new();
    collect_unexpected_files(root_dir, root_dir, &allowed_files, &mut unexpected_files)?;
    if !unexpected_files.is_empty() {
        unexpected_files.sort();
        return Err(AppError::BadRequest(format!(
            "Saved backup {} contains unexpected files: {}.",
            layout.backup_ref,
            unexpected_files.join(", ")
        )));
    }

    Ok(VerifiedBackup {
        metadata,
        manifest,
        completed_at,
        db_snapshot,
        site_favicon_files,
        site_banner_files,
        tor_key_files,
        boards,
    })
}

/// Verifies database snapshot schema.
fn verify_db_snapshot_schema(
    snapshot: &VerifiedDatabaseSnapshot,
    files: &HashMap<String, VerifiedFile>,
) -> Result<()> {
    let mut temp_db = tempfile::NamedTempFile::new().map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Create temporary Backup v4 DB validation file: {error}"
        ))
    })?;
    copy_verified_file_to_writer(&snapshot.file, temp_db.as_file_mut())?;
    let conn = rusqlite::Connection::open(temp_db.path()).map_err(|error| {
        AppError::BadRequest(format!(
            "Backup v4 DB snapshot could not be opened as SQLite: {error}"
        ))
    })?;
    crate::db::normalize_database_schema_version(&conn).map_err(|error| {
        AppError::BadRequest(format!(
            "Backup v4 DB snapshot does not match the RustChan {} database baseline: {error}",
            crate::db::baseline_schema_version()
        ))
    })?;
    restore_database::validate_full_restore_db_trust_boundary(&conn)?;
    restore_database::recompute_restored_post_body_html(&conn)?;
    let mut statement = conn.prepare(
        "SELECT file_path, audio_file_path, thumb_path, media_processing_state FROM posts",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            [row.get::<_, Option<String>>(0)?, row.get(1)?],
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (originals, thumbnail, state) = row?;
        // Finished pruning keeps the original paths but removes their files.
        // Thumbnails and unfinished prunes still need every referenced file.
        let originals_required = state != crate::db::MEDIA_ORIGINAL_PRUNED;
        let references = originals
            .into_iter()
            .map(|path| (path, originals_required))
            .chain([(thumbnail, true)]);
        for (path, required) in references {
            let Some(path) = path.filter(|path| !path.is_empty()) else {
                continue;
            };
            let board = safety::validate_restored_media_path(&path, "Backup database media")?;
            let (logical, _) = runtime_upload_path_to_logical(&board, &path)?;
            if required && !files.contains_key(&logical) {
                return Err(AppError::BadRequest(format!(
                    "Backup is missing media referenced by its database: {path}"
                )));
            }
        }
    }
    Ok(())
}
