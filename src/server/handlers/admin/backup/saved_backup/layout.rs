//! Saved backup paths, metadata reads, and filesystem layout checks.

use super::super::safety;
use super::manifest::{
    ARCHIVE_CONTAINER, BACKUP_METADATA_FILE_NAME, BACKUP_V4_FORMAT, BackupFileKind, BackupManifest,
    BackupMetadata, BackupScope, BackupStorageMode, CHECKSUMS_FILE_NAME, MANIFEST_FILE_NAME,
    PARTS_DIR_NAME, README_FILE_NAME,
};
use crate::error::{AppError, Result};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::server::handlers::admin::backup) struct DirectoryStats {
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
pub(in crate::server::handlers::admin::backup) struct SavedBackupLayout {
    pub root_dir: PathBuf,
    pub backup_ref: String,
    pub manifest_path: PathBuf,
    pub metadata_path: PathBuf,
}

#[must_use]
/// Removes only an operation's newly allocated, unpublished backup directory.
pub(in crate::server::handlers::admin::backup) struct IncompleteBackup {
    path: Option<PathBuf>,
}

impl IncompleteBackup {
    pub(in crate::server::handlers::admin::backup) fn new(path: &Path) -> Self {
        Self {
            path: Some(path.to_path_buf()),
        }
    }
    pub(in crate::server::handlers::admin::backup) fn publish(&mut self) {
        self.path = None;
    }
}

impl Drop for IncompleteBackup {
    fn drop(&mut self) {
        if let Some(path) = &self.path
            && let Err(error) = std::fs::remove_dir_all(path)
        {
            tracing::warn!(target: "rustchan_cli::server::handlers::admin::backup::saved_backup::layout", path = %path.display(), %error, "Could not clean incomplete backup");
        }
    }
}

pub(in crate::server::handlers::admin::backup) fn backups_root_dir() -> PathBuf {
    crate::config::backups_dir()
}

#[must_use]
pub(in crate::server::handlers::admin::backup) fn build_backup_id(
    _scope: BackupScope,
    scope_label: &str,
) -> String {
    let timestamp = jiff::ZonedDateTime::now()
        .strftime("%Y-%m-%d_%H%M")
        .to_string();
    let short = uuid::Uuid::new_v4().simple().to_string();
    let short = short.get(..6).unwrap_or(&short);
    let scope_label = scope_label.replace([' ', '/'], "-");
    format!("{timestamp}_{scope_label}_{short}").replace("__", "_")
}

pub(in crate::server::handlers::admin::backup) fn create_backup_root(
    backup_id: &str,
) -> Result<PathBuf> {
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

pub(super) fn detect_saved_backup_layout(root: &Path) -> Option<SavedBackupLayout> {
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

pub(in crate::server::handlers::admin::backup) fn list_saved_backup_layouts()
-> Vec<SavedBackupLayout> {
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

pub(in crate::server::handlers::admin::backup) fn load_manifest(
    path: &Path,
) -> Result<BackupManifest> {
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

pub(in crate::server::handlers::admin::backup) fn load_metadata(
    path: &Path,
) -> Result<BackupMetadata> {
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
pub(in crate::server::handlers::admin::backup) fn write_json_pretty<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Serialize {}: {error}", path.display()))
    })?;
    crate::config::write_private_file(path, &bytes).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Write {}: {error}", path.display()))
    })?;
    Ok(())
}

/// Writes text.
pub(in crate::server::handlers::admin::backup) fn write_text(
    path: &Path,
    text: &str,
) -> Result<()> {
    crate::config::write_private_file(path, text.as_bytes()).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("Write {}: {error}", path.display()))
    })?;
    Ok(())
}

pub(in crate::server::handlers::admin::backup) fn sha256_hex_for_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(in crate::server::handlers::admin::backup) fn sha256_hex_for_file(
    path: &Path,
) -> Result<String> {
    let mut file = std::fs::File::open(path).map_err(|error| {
        AppError::Internal(anyhow::anyhow!(
            "Open {} for hashing: {error}",
            path.display()
        ))
    })?;
    sha256_hex_for_reader(&mut file)
}

pub(in crate::server::handlers::admin::backup) fn sha256_hex_for_reader<R: Read>(
    reader: &mut R,
) -> Result<String> {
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
pub(in crate::server::handlers::admin::backup) fn copy_file_and_hash<W: Write>(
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

pub(in crate::server::handlers::admin::backup) fn scan_dir_stats(dir: &Path) -> DirectoryStats {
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

pub(in crate::server::handlers::admin::backup) fn build_readme(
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
pub(in crate::server::handlers::admin::backup) fn write_root_checksums(
    root_dir: &Path,
    extra_paths: &[&Path],
) -> Result<()> {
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

pub(in crate::server::handlers::admin::backup) fn validate_logical_path(path: &str) -> Result<()> {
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

pub(in crate::server::handlers::admin::backup) fn runtime_upload_path_to_logical(
    board_short: &str,
    runtime_relative_path: &str,
) -> Result<(String, BackupFileKind)> {
    safety::validate_restored_media_path_for_board(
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

pub(in crate::server::handlers::admin::backup) fn logical_upload_path_to_runtime(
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
    safety::validate_board_short_name(board_short)?;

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

pub(super) fn resolve_declared_file(
    root_dir: &Path,
    declared_path: &str,
    context: &str,
) -> Result<PathBuf> {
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

/// Verifies split part path.
pub(super) fn verify_split_part_path(root_dir: &Path, filename: &str) -> Result<PathBuf> {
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
pub(super) fn verify_zip_entry_name(entry_name: &str) -> Result<()> {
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

/// Validate saved-format metadata and split-part filesystem metadata without opening payloads.
pub(in crate::server::handlers::admin::backup) fn validate_saved_backup_metadata(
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
