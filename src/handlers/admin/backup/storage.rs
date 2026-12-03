//! Saved backup metadata, filesystem layouts, and strict content verification.

use crate::error::{AppError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Exact on-disk format identifier; the version is part of the compatibility contract.
pub(super) const BACKUP_V4_FORMAT: &str = "rustchan-backup-v4";
/// Archive container supported for saved backup parts.
pub(super) const ARCHIVE_CONTAINER: &str = "zip";
/// Parts dir name used by this handler.
pub(super) const PARTS_DIR_NAME: &str = "parts";
/// Manifest file name used by this handler.
pub(super) const MANIFEST_FILE_NAME: &str = "manifest.json";
/// Backup metadata file name used by this handler.
pub(super) const BACKUP_METADATA_FILE_NAME: &str = "backup.json";
/// Checksums file name used by this handler.
const CHECKSUMS_FILE_NAME: &str = "checksums.sha256";
/// Readme file name used by this handler.
pub(super) const README_FILE_NAME: &str = "README.txt";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum BackupScope {
    FullSite,
    Board,
    SelectedBoards,
    PreMaintenance,
}

impl BackupScope {
    #[must_use]
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::FullSite => "full-site",
            Self::Board => "board",
            Self::SelectedBoards => "selected-boards",
            Self::PreMaintenance => "pre-maintenance",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(in crate::server) enum BackupStorageMode {
    SingleZip,
    SplitZip,
    Directory,
    LegacyZip,
}

impl BackupStorageMode {
    #[must_use]
    pub(crate) const fn display_name(self) -> &'static str {
        match self {
            Self::SingleZip => "Single ZIP",
            Self::SplitZip => "Split ZIP",
            Self::Directory => "Directory",
            Self::LegacyZip => "Legacy ZIP",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum BackupFileKind {
    Db,
    Settings,
    BoardJson,
    ThreadExport,
    PostExport,
    FileInventoryExport,
    OriginalMedia,
    Thumbnail,
    Audio,
    Banner,
    Favicon,
    TorKey,
    Maintenance,
    PendingFsOps,
    Log,
}

// The serialized manifest intentionally exposes independent inclusion bits for admin readability and compatibility.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flags are independent backup-content selections serialized in the manifest"
)]
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(super) struct BackupIncludeFlags {
    pub database: bool,
    pub settings: bool,
    pub uploads: bool,
    pub thumbnails: bool,
    pub tor_keys: bool,
    pub board_exports: bool,
    pub file_inventory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct DatabaseSnapshotInfo {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub integrity_check: Option<String>,
    pub foreign_key_check: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct BackupFileEntry {
    pub logical_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_logical_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    pub kind: BackupFileKind,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_part: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression_method: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct BackupPartInfo {
    pub filename: String,
    pub part_index: u32,
    pub total_parts: u32,
    pub backup_id: String,
    pub size: u64,
    pub sha256: String,
    pub target_part_size: u64,
    pub oversized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(super) struct MaintenanceMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_class: Option<String>,
    pub includes_uploads: bool,
    pub includes_file_inventory: bool,
    pub includes_tor_keys: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_integrity_check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_foreign_key_check: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Manifest data for backup.
pub(super) struct BackupManifest {
    pub format: String,
    pub archive_container: String,
    pub backup_id: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    pub rustchan_version: String,
    pub scope: BackupScope,
    pub storage_mode: BackupStorageMode,
    #[serde(default)]
    pub included_boards: Vec<crate::models::BackupBoardSummary>,
    pub includes: BackupIncludeFlags,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_snapshot: Option<DatabaseSnapshotInfo>,
    #[serde(default)]
    pub files: Vec<BackupFileEntry>,
    #[serde(default)]
    pub parts: Vec<BackupPartInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<MaintenanceMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct BackupMetadata {
    pub format: String,
    pub backup_id: String,
    pub scope: BackupScope,
    pub storage_mode: BackupStorageMode,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    pub total_size_bytes: u64,
    pub verified: bool,
    pub part_count: u32,
    pub includes_tor_keys: bool,
    #[serde(default)]
    pub included_boards: Vec<crate::models::BackupBoardSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectoryStats {
    pub files: u64,
    pub bytes: u64,
}

impl DirectoryStats {
    #[must_use]
    pub(crate) const fn zero() -> Self {
        Self { files: 0, bytes: 0 }
    }

    pub(crate) const fn saturating_add_assign(&mut self, other: &Self) {
        self.files = self.files.saturating_add(other.files);
        self.bytes = self.bytes.saturating_add(other.bytes);
    }
}

#[derive(Debug, Clone)]
pub(super) struct SavedBackupLayout {
    pub root_dir: PathBuf,
    pub backup_ref: String,
    pub manifest_path: PathBuf,
    pub metadata_path: PathBuf,
}

#[derive(Debug, Clone)]
pub(super) struct VerifiedFile {
    pub logical_path: String,
    pub board: Option<String>,
    pub kind: BackupFileKind,
    pub size: u64,
    pub sha256: String,
    pub source: VerifiedFileSource,
}

#[derive(Debug, Clone)]
pub(super) enum VerifiedFileSource {
    RootFile(PathBuf),
    ZipEntry {
        part_path: PathBuf,
        entry_path: String,
    },
}

#[derive(Debug, Clone)]
/// A verified point-in-time database snapshot.
pub(super) struct VerifiedDatabaseSnapshot {
    pub file: VerifiedFile,
}

#[derive(Debug, Clone)]
pub(super) struct VerifiedBoard {
    pub board_json: VerifiedFile,
    pub upload_files: Vec<VerifiedFile>,
}

#[derive(Debug, Clone)]
pub(super) struct VerifiedBackup {
    pub metadata: BackupMetadata,
    pub manifest: BackupManifest,
    pub completed_at: i64,
    pub db_snapshot: Option<VerifiedDatabaseSnapshot>,
    pub site_favicon_files: Vec<VerifiedFile>,
    pub site_banner_files: Vec<VerifiedFile>,
    pub tor_key_files: Vec<VerifiedFile>,
    pub boards: HashMap<String, VerifiedBoard>,
}

#[must_use]
/// Removes only an operation's newly allocated, unpublished backup directory.
pub(super) struct IncompleteBackup {
    path: Option<PathBuf>,
}

impl IncompleteBackup {
    pub(super) fn new(path: &Path) -> Self {
        Self {
            path: Some(path.to_path_buf()),
        }
    }
    pub(super) fn publish(&mut self) {
        self.path = None;
    }
}

impl Drop for IncompleteBackup {
    fn drop(&mut self) {
        if let Some(path) = &self.path
            && let Err(error) = std::fs::remove_dir_all(path)
        {
            tracing::warn!(path = %path.display(), %error, "Could not clean incomplete backup");
        }
    }
}

pub(super) fn backups_root_dir() -> PathBuf {
    crate::config::backups_dir()
}

#[must_use]
pub(super) fn build_backup_id(_scope: BackupScope, scope_label: &str) -> String {
    let timestamp = jiff::ZonedDateTime::now()
        .strftime("%Y-%m-%d_%H%M")
        .to_string();
    let short = uuid::Uuid::new_v4().simple().to_string();
    let short = short.get(..6).unwrap_or(&short);
    let scope_label = scope_label.replace([' ', '/'], "-");
    format!("{timestamp}_{scope_label}_{short}").replace("__", "_")
}

pub(super) fn create_backup_root(backup_id: &str) -> Result<PathBuf> {
    if let Some(path) = &crate::config::CONFIG.backup_directory {
        crate::config::prepare_backup_directory(path, &crate::config::CONFIG)
            .map_err(|error| AppError::BadRequest(format!("{error:#}")))
            .map(|_completed_value| ())?;
    }
    let root = backups_root_dir().join(backup_id);
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        let _private_builder = builder.mode(0o700);
    }
    // A collision must never reuse (or later clean up) somebody else's backup.
    builder.create(&root).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Create new backup directory {}: {error}",
            root.display()
        ))
    })?;
    Ok(root)
}

fn detect_saved_backup_layout(root: &Path) -> Option<SavedBackupLayout> {
    if !root.is_dir() {
        return None;
    }
    let manifest_path = root.join(MANIFEST_FILE_NAME);
    let metadata_path = root.join(BACKUP_METADATA_FILE_NAME);
    if !manifest_path.is_file() || !metadata_path.is_file() {
        return None;
    }
    Some(SavedBackupLayout {
        root_dir: root.to_path_buf(),
        backup_ref: root.file_name()?.to_str()?.to_owned(),
        manifest_path,
        metadata_path,
    })
}

pub(super) fn list_saved_backup_layouts() -> Vec<SavedBackupLayout> {
    let mut layouts = Vec::new();
    let Ok(entries) = std::fs::read_dir(backups_root_dir()) else {
        return layouts;
    };
    for entry in entries.flatten() {
        if let Some(layout) = detect_saved_backup_layout(&entry.path()) {
            layouts.push(layout);
        }
    }
    layouts.sort_by(|left, right| right.backup_ref.cmp(&left.backup_ref));
    layouts
}

pub(super) fn load_manifest(path: &Path) -> Result<BackupManifest> {
    let bytes = std::fs::read(path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Read manifest {}: {error}", path.display()))
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        AppError::BadRequest(format!(
            "Invalid Backup v4 manifest {}: {error}",
            path.display()
        ))
    })
}

pub(super) fn load_metadata(path: &Path) -> Result<BackupMetadata> {
    let bytes = std::fs::read(path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Read backup metadata {}: {error}",
            path.display()
        ))
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        AppError::BadRequest(format!(
            "Invalid Backup v4 metadata {}: {error}",
            path.display()
        ))
    })
}

/// Writes JSON pretty.
pub(super) fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Serialize {}: {error}", path.display()))
    })?;
    crate::config::write_private_file(path, &bytes).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Write {}: {error}", path.display()))
    })?;
    Ok(())
}

/// Writes text.
pub(super) fn write_text(path: &Path, text: &str) -> Result<()> {
    crate::config::write_private_file(path, text.as_bytes()).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Write {}: {error}", path.display()))
    })?;
    Ok(())
}

pub(super) fn sha256_hex_for_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(super) fn sha256_hex_for_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Open {} for hashing: {error}",
            path.display()
        ))
    })?;
    sha256_hex_for_reader(&mut file)
}

fn sha256_hex_for_reader<R: Read>(reader: &mut R) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024].into_boxed_slice();
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Read stream for hashing: {error}"))
        })?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "Invalid read size while hashing backup stream"
            ))
        })?;
        hasher.update(chunk);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Copies file and hash.
pub(super) fn copy_file_and_hash<W: Write>(
    source_path: &Path,
    writer: &mut W,
) -> Result<(u64, String)> {
    let mut source = std::fs::File::open(source_path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Open {}: {error}", source_path.display()))
    })?;
    copy_reader_and_hash(&mut source, writer)
}

/// Copies reader and hash.
fn copy_reader_and_hash<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024].into_boxed_slice();
    let mut written = 0u64;
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Read backup payload stream: {error}"))
        })?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "Invalid read size while copying backup payload stream"
            ))
        })?;
        writer.write_all(chunk).map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Write backup payload stream: {error}"))
        })?;
        let read = u64::try_from(read).map_err(|error| {
            AppError::Internal(anyhow::anyhow!(
                "Backup payload read size does not fit its byte counter: {error}"
            ))
        })?;
        written = written.saturating_add(read);
        hasher.update(chunk);
    }
    Ok((written, hex::encode(hasher.finalize())))
}

pub(super) fn scan_dir_stats(dir: &Path) -> DirectoryStats {
    if crate::utils::fs_security::assert_dir_no_symlink(dir).is_err() {
        return DirectoryStats::zero();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return DirectoryStats::zero();
    };
    let mut stats = DirectoryStats::zero();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.file_type().is_dir() {
            stats.saturating_add_assign(&scan_dir_stats(&path));
            continue;
        }
        if metadata.file_type().is_file()
            && crate::utils::fs_security::assert_regular_file_no_symlink(&path).is_ok()
        {
            stats.files = stats.files.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(metadata.len());
        }
    }
    stats
}

pub(super) fn build_readme(
    manifest: &BackupManifest,
    metadata: &BackupMetadata,
    has_tor_keys: bool,
) -> String {
    let mut out = String::new();
    crate::templates::append_html(&mut out, format_args!("RustChan Backup v4\n"));
    crate::templates::append_html(&mut out, format_args!("\n"));
    crate::templates::append_html(
        &mut out,
        format_args!("Backup ID: {}\n", manifest.backup_id),
    );
    crate::templates::append_html(&mut out, format_args!("Scope: {}\n", manifest.scope.slug()));
    crate::templates::append_html(
        &mut out,
        format_args!("Mode: {}\n", metadata.storage_mode.display_name()),
    );
    crate::templates::append_html(
        &mut out,
        format_args!("Archive container: {}\n", manifest.archive_container),
    );
    crate::templates::append_html(
        &mut out,
        format_args!(
            "Tor keys included: {}\n",
            if has_tor_keys { "yes" } else { "no" }
        ),
    );
    crate::templates::append_html(&mut out, format_args!("\n"));
    crate::templates::append_html(&mut out, format_args!("Important files:\n"));
    crate::templates::append_html(&mut out, format_args!("- {BACKUP_METADATA_FILE_NAME}\n"));
    crate::templates::append_html(&mut out, format_args!("- {MANIFEST_FILE_NAME}\n"));
    crate::templates::append_html(&mut out, format_args!("- {CHECKSUMS_FILE_NAME}\n"));
    if metadata.storage_mode == BackupStorageMode::SplitZip {
        crate::templates::append_html(&mut out, format_args!("- {PARTS_DIR_NAME}/\n"));
    }
    if has_tor_keys {
        crate::templates::append_html(&mut out, format_args!("- tor-keys/\n"));
    }
    crate::templates::append_html(&mut out, format_args!("\n"));
    crate::templates::append_html(
        &mut out,
        format_args!("Keep all files in this backup folder together.\n"),
    );
    crate::templates::append_html(
        &mut out,
        format_args!("Do not mix ZIP parts from different backups.\n"),
    );
    crate::templates::append_html(
        &mut out,
        format_args!(
            "Use RustChan restore for safe programmatic restore. Standard ZIP tools are useful only for manual inspection and emergency extraction.\n"
        ),
    );
    out
}

/// Writes root checksums.
pub(super) fn write_root_checksums(root_dir: &Path, extra_paths: &[&Path]) -> Result<()> {
    let mut lines = String::new();
    for name in [
        README_FILE_NAME,
        BACKUP_METADATA_FILE_NAME,
        MANIFEST_FILE_NAME,
    ] {
        let path = root_dir.join(name);
        if !path.is_file() {
            continue;
        }
        let sha256 = sha256_hex_for_file(&path)?;
        crate::templates::append_html(&mut lines, format_args!("{sha256}  {name}\n"));
    }
    for path in extra_paths {
        if !path.is_file() {
            continue;
        }
        let sha256 = sha256_hex_for_file(path)?;
        let rel = path.strip_prefix(root_dir).unwrap_or(path);
        crate::templates::append_html(
            &mut lines,
            format_args!("{}  {}\n", sha256, rel.to_string_lossy()),
        );
    }
    write_text(&root_dir.join(CHECKSUMS_FILE_NAME), &lines)
}

pub(super) fn validate_logical_path(path: &str) -> Result<()> {
    const SLASH_LIKE_SEPARATORS: [char; 5] =
        ['\u{2044}', '\u{2215}', '\u{29f8}', '\u{29f9}', '\u{ff0f}'];

    if path.is_empty() || path.contains('\\') || path.starts_with('/') || path.contains('\0') {
        return Err(AppError::BadRequest(format!(
            "Backup v4 contains suspicious logical path '{path}'"
        )));
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || path.chars().any(|ch| SLASH_LIKE_SEPARATORS.contains(&ch))
    {
        return Err(AppError::BadRequest(format!(
            "Backup v4 contains suspicious logical path '{path}'"
        )));
    }
    let normalized = path.trim_end_matches('/');
    if normalized.is_empty() {
        return Err(AppError::BadRequest(format!(
            "Backup v4 contains suspicious logical path '{path}'"
        )));
    }
    for part in normalized.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return Err(AppError::BadRequest(format!(
                "Backup v4 contains suspicious logical path '{path}'"
            )));
        }
    }
    Ok(())
}

pub(super) fn runtime_upload_path_to_logical(
    board_short: &str,
    runtime_relative_path: &str,
) -> Result<(String, BackupFileKind)> {
    super::safety::validate_restored_media_path_for_board(
        runtime_relative_path,
        board_short,
        "Backup v4 runtime media path",
    )?;
    let prefix = format!("{board_short}/");
    let suffix = runtime_relative_path.strip_prefix(&prefix).ok_or_else(|| {
        AppError::BadRequest(format!(
            "Backup v4 runtime media path '{runtime_relative_path}' is outside /{board_short}/."
        ))
    })?;

    if let Some(favicon_rel) = suffix.strip_prefix("_favicon/") {
        validate_logical_path(favicon_rel)?;
        return Ok((
            format!("boards/{board_short}/favicon/{favicon_rel}"),
            BackupFileKind::Favicon,
        ));
    }
    if let Some(banner_rel) = suffix.strip_prefix("_banner/") {
        validate_logical_path(banner_rel)?;
        return Ok((
            format!("boards/{board_short}/banner/{banner_rel}"),
            BackupFileKind::Banner,
        ));
    }
    if let Some(thumb_rel) = suffix.strip_prefix("thumbs/") {
        validate_logical_path(thumb_rel)?;
        return Ok((
            format!("boards/{board_short}/media/thumbs/{thumb_rel}"),
            BackupFileKind::Thumbnail,
        ));
    }
    validate_logical_path(suffix)?;
    Ok((
        format!("boards/{board_short}/media/src/{suffix}"),
        BackupFileKind::OriginalMedia,
    ))
}

pub(super) fn logical_upload_path_to_runtime(
    logical_path: &str,
) -> Result<(String, BackupFileKind)> {
    validate_logical_path(logical_path)?;
    let parts = logical_path.split('/').collect::<Vec<_>>();
    if parts.len() < 4 || parts.first() != Some(&"boards") {
        return Err(AppError::BadRequest(format!(
            "Backup v4 logical media path '{logical_path}' is invalid."
        )));
    }
    let Some(board_short) = parts.get(1).copied() else {
        return Err(AppError::BadRequest(format!(
            "Backup v4 logical media path '{logical_path}' is invalid."
        )));
    };
    super::safety::validate_board_short_name(board_short)?;

    match (parts.get(2).copied(), parts.get(3).copied()) {
        (Some("media"), Some("src")) => {
            let suffix = parts
                .get(4..)
                .map_or_else(String::new, |rest| rest.join("/"));
            validate_logical_path(&suffix)?;
            Ok((
                format!("{board_short}/{suffix}"),
                BackupFileKind::OriginalMedia,
            ))
        }
        (Some("media"), Some("thumbs")) => {
            let suffix = parts
                .get(4..)
                .map_or_else(String::new, |rest| rest.join("/"));
            validate_logical_path(&suffix)?;
            Ok((
                format!("{board_short}/thumbs/{suffix}"),
                BackupFileKind::Thumbnail,
            ))
        }
        (Some("favicon"), Some(file_name)) => {
            validate_logical_path(file_name)?;
            Ok((
                format!("{board_short}/_favicon/{file_name}"),
                BackupFileKind::Favicon,
            ))
        }
        (Some("banner"), Some(file_name)) => {
            validate_logical_path(file_name)?;
            Ok((
                format!("{board_short}/_banner/{file_name}"),
                BackupFileKind::Banner,
            ))
        }
        _ => Err(AppError::BadRequest(format!(
            "Backup v4 logical media path '{logical_path}' is invalid."
        ))),
    }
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

fn resolve_declared_file(root_dir: &Path, declared_path: &str, context: &str) -> Result<PathBuf> {
    validate_logical_path(declared_path)?;
    let candidate = root_dir.join(declared_path);
    if !candidate.exists() {
        return Err(AppError::BadRequest(format!(
            "{context} is missing declared file '{declared_path}'."
        )));
    }
    let resolved =
        crate::utils::fs_security::canonical_child_of(root_dir, &candidate).map_err(|error| {
            AppError::BadRequest(format!(
                "{context} path '{declared_path}' is unsafe: {error}"
            ))
        })?;
    crate::utils::fs_security::assert_regular_file_no_symlink(&resolved).map_err(|error| {
        AppError::BadRequest(format!(
            "{context} path '{declared_path}' is unsafe: {error}"
        ))
    })?;
    Ok(resolved)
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
        super::safety::validate_board_short_name(board_short)?;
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
            super::safety::validate_restored_media_path_for_board(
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
pub(super) fn copy_verified_file_to_writer<W: Write>(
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
            super::limits::copy_limited(&mut source, &mut checked_writer, file.size)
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
            super::limits::copy_limited(&mut entry, &mut checked_writer, file.size)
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
pub(super) fn read_verified_file(file: &VerifiedFile) -> Result<Vec<u8>> {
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
    super::safety::validate_board_short_name(actual_short_name)?;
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

/// Verifies split part path.
fn verify_split_part_path(root_dir: &Path, filename: &str) -> Result<PathBuf> {
    validate_logical_path(filename)?;
    let parts = filename.split('/').collect::<Vec<_>>();
    if parts.len() != 2 || parts.first() != Some(&PARTS_DIR_NAME) {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' must be an immediate file under parts/."
        )));
    }
    parse_split_part_index(filename).map(|_completed_value| ())?;
    resolve_declared_file(root_dir, filename, "Backup v4 split ZIP part")
}

fn parse_split_part_index(filename: &str) -> Result<u32> {
    let Some(name) = filename.strip_prefix("parts/") else {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' must stay under parts/."
        )));
    };
    let Some(digits) = name
        .strip_prefix("part-")
        .and_then(|rest| rest.strip_suffix(".zip"))
    else {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' must match parts/part-0001.zip."
        )));
    };
    if digits.len() < 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' must match parts/part-0001.zip."
        )));
    }
    let index = digits.parse::<u32>().map_err(|_error| {
        AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' has an invalid part index."
        ))
    })?;
    if index == 0 {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' uses invalid part index 0."
        )));
    }
    let expected = format!("parts/part-{index:04}.zip");
    if filename != expected {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split part path '{filename}' does not match declared index {index}."
        )));
    }
    Ok(index)
}

/// Verifies ZIP entry name.
fn verify_zip_entry_name(entry_name: &str) -> Result<()> {
    validate_logical_path(entry_name)?;
    if entry_name.starts_with("parts/")
        || entry_name == MANIFEST_FILE_NAME
        || entry_name == BACKUP_METADATA_FILE_NAME
        || entry_name == CHECKSUMS_FILE_NAME
        || entry_name == README_FILE_NAME
    {
        return Err(AppError::BadRequest(format!(
            "Backup v4 split ZIP contains reserved entry '{entry_name}'."
        )));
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

/// Validate saved-format metadata and split-part filesystem metadata without opening payloads.
pub(super) fn validate_saved_backup_metadata(
    layout: &SavedBackupLayout,
    metadata: &BackupMetadata,
    manifest: &BackupManifest,
    require_published: bool,
) -> Result<i64> {
    if metadata.format != BACKUP_V4_FORMAT || manifest.format != BACKUP_V4_FORMAT {
        return Err(AppError::BadRequest(
            "Saved backup does not use RustChan Backup v4 metadata.".into(),
        ));
    }
    if metadata.backup_id != manifest.backup_id {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched backup_id metadata.",
            layout.backup_ref
        )));
    }
    if layout.backup_ref != metadata.backup_id {
        return Err(AppError::BadRequest(format!(
            "Saved backup root '{}' does not match backup_id '{}'.",
            layout.backup_ref, metadata.backup_id
        )));
    }
    if metadata.scope != manifest.scope {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched scope metadata.",
            layout.backup_ref
        )));
    }
    if metadata.storage_mode != manifest.storage_mode {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched storage_mode metadata.",
            layout.backup_ref
        )));
    }
    if !matches!(
        manifest.storage_mode,
        BackupStorageMode::Directory | BackupStorageMode::SplitZip
    ) {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} uses unsupported saved-v4 storage mode '{}'.",
            layout.backup_ref,
            manifest.storage_mode.display_name()
        )));
    }
    if manifest.archive_container != ARCHIVE_CONTAINER {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} uses unsupported archive container '{}'.",
            layout.backup_ref, manifest.archive_container
        )));
    }
    if require_published && !metadata.verified {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} is not marked complete.",
            layout.backup_ref
        )));
    }
    let completed_at = metadata
        .completed_at
        .zip(manifest.completed_at)
        .ok_or_else(|| {
            AppError::BadRequest(format!(
                "Saved backup {} is missing completed_at metadata.",
                layout.backup_ref
            ))
        })?;
    if completed_at.0 != completed_at.1 {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched completed_at metadata.",
            layout.backup_ref
        )));
    }
    if completed_at.0 < metadata.created_at || completed_at.1 < manifest.created_at {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has invalid completion timestamps.",
            layout.backup_ref
        )));
    }
    if metadata.part_count != u32::try_from(manifest.parts.len()).unwrap_or(u32::MAX) {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched part count metadata.",
            layout.backup_ref
        )));
    }
    if metadata.includes_tor_keys != manifest.includes.tor_keys {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched Tor key metadata.",
            layout.backup_ref
        )));
    }
    if metadata.included_boards != manifest.included_boards {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} has mismatched included board metadata.",
            layout.backup_ref
        )));
    }

    validate_saved_inventory_metadata(layout, manifest)?;
    Ok(completed_at.0)
}

fn validate_saved_inventory_metadata(
    layout: &SavedBackupLayout,
    manifest: &BackupManifest,
) -> Result<()> {
    if manifest.storage_mode == BackupStorageMode::Directory && !manifest.parts.is_empty() {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} is directory mode but contains split ZIP metadata.",
            layout.backup_ref
        )));
    }
    if manifest.storage_mode == BackupStorageMode::SplitZip && manifest.parts.is_empty() {
        return Err(AppError::BadRequest(format!(
            "Saved backup {} is split ZIP mode but contains no parts.",
            layout.backup_ref
        )));
    }

    let part_filenames =
        validate_split_part_metadata(&layout.root_dir, &layout.backup_ref, manifest)?;
    let mut declared_logical_paths = HashSet::new();
    for entry in &manifest.files {
        if !declared_logical_paths.insert(entry.logical_path.as_str()) {
            return Err(AppError::BadRequest(format!(
                "Saved backup {} contains duplicate logical path '{}'.",
                layout.backup_ref, entry.logical_path
            )));
        }
        validate_logical_path(&entry.logical_path)?;
        if manifest.storage_mode == BackupStorageMode::Directory
            && (entry.zip_part.is_some() || entry.zip_entry_path.is_some())
        {
            return Err(AppError::BadRequest(format!(
                "Saved backup {} directory-mode file '{}' contains split ZIP metadata.",
                layout.backup_ref, entry.logical_path
            )));
        }
        if let Some(part_filename) = entry.zip_part.as_deref() {
            if !part_filenames.contains(part_filename) {
                return Err(AppError::BadRequest(format!(
                    "Backup v4 file '{}' references unknown split ZIP part '{}'.",
                    entry.logical_path, part_filename
                )));
            }
            verify_zip_entry_name(
                entry
                    .zip_entry_path
                    .as_deref()
                    .unwrap_or(&entry.logical_path),
            )?;
        }
    }
    Ok(())
}

fn validate_split_part_metadata<'a>(
    root_dir: &Path,
    layout_ref: &str,
    manifest: &'a BackupManifest,
) -> Result<HashSet<&'a str>> {
    let mut part_indexes = HashSet::new();
    let mut part_filenames = HashSet::new();
    let expected_total = u32::try_from(manifest.parts.len()).unwrap_or(u32::MAX);
    for part in &manifest.parts {
        if part.backup_id != manifest.backup_id {
            return Err(AppError::BadRequest(format!(
                "Backup v4 part {} belongs to backup_id {}, expected {}.",
                part.filename, part.backup_id, manifest.backup_id
            )));
        }
        if !part_filenames.insert(part.filename.as_str()) {
            return Err(AppError::BadRequest(format!(
                "Saved backup {layout_ref} contains duplicate split ZIP part filename '{}'.",
                part.filename
            )));
        }
        if !part_indexes.insert(part.part_index) {
            return Err(AppError::BadRequest(format!(
                "Saved backup {layout_ref} contains duplicate split ZIP part index {}.",
                part.part_index
            )));
        }
        if part.part_index == 0 || part.part_index > expected_total {
            return Err(AppError::BadRequest(format!(
                "Saved backup {layout_ref} has split ZIP part index {} outside 1..={expected_total}.",
                part.part_index
            )));
        }
        if part.total_parts != expected_total {
            return Err(AppError::BadRequest(format!(
                "Saved backup {layout_ref} has inconsistent split ZIP total_parts metadata."
            )));
        }
        let filename_index = parse_split_part_index(&part.filename)?;
        if filename_index != part.part_index {
            return Err(AppError::BadRequest(format!(
                "Saved backup {layout_ref} split ZIP filename '{}' does not match part index {}.",
                part.filename, part.part_index
            )));
        }
        let part_path = verify_split_part_path(root_dir, &part.filename)?;
        let metadata = std::fs::metadata(&part_path).map_err(|error| {
            AppError::Internal(anyhow::anyhow!(
                "Inspect split ZIP part {}: {error}",
                part_path.display()
            ))
        })?;
        if metadata.len() != part.size {
            return Err(AppError::BadRequest(format!(
                "Backup v4 split part '{}' size mismatch.",
                part.filename
            )));
        }
    }
    Ok(part_filenames)
}

/// Verifies the saved backup metadata, declared files, and content integrity.
pub(super) fn verify_saved_backup(
    root_dir: &Path,
    expected_scopes: &[BackupScope],
) -> Result<VerifiedBackup> {
    verify_saved_backup_inner(root_dir, expected_scopes, true)
}

/// Validate payloads before publishing a newly created backup as verified.
pub(super) fn verify_backup_candidate(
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
    super::database::validate_full_restore_db_trust_boundary(&conn)?;
    super::database::recompute_restored_post_body_html(&conn)?;
    let mut statement = conn.prepare("SELECT file_path, thumb_path, audio_file_path FROM posts")?;
    let rows = statement.query_map([], |row| {
        Ok([row.get::<_, Option<String>>(0)?, row.get(1)?, row.get(2)?])
    })?;
    for row in rows {
        for path in row?.into_iter().flatten().filter(|path| !path.is_empty()) {
            let board =
                super::safety::validate_restored_media_path(&path, "Backup database media")?;
            let (logical, _) = runtime_upload_path_to_logical(&board, &path)?;
            if !files.contains_key(&logical) {
                return Err(AppError::BadRequest(format!(
                    "Backup is missing media referenced by its database: {path}"
                )));
            }
        }
    }
    Ok(())
}
