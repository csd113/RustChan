//! Saved Backup v4 on-disk identifiers and wire types.

use serde::{Deserialize, Serialize};

/// Exact on-disk format identifier; the version is part of the compatibility contract.
pub(in crate::server::handlers::admin::backup) const BACKUP_V4_FORMAT: &str = "rustchan-backup-v4";
/// Archive container supported for saved backup parts.
pub(in crate::server::handlers::admin::backup) const ARCHIVE_CONTAINER: &str = "zip";
/// Parts dir name used by this handler.
pub(in crate::server::handlers::admin::backup) const PARTS_DIR_NAME: &str = "parts";
/// Manifest file name used by this handler.
pub(in crate::server::handlers::admin::backup) const MANIFEST_FILE_NAME: &str = "manifest.json";
/// Backup metadata file name used by this handler.
pub(in crate::server::handlers::admin::backup) const BACKUP_METADATA_FILE_NAME: &str =
    "backup.json";
/// Checksums file name used by this handler.
pub(super) const CHECKSUMS_FILE_NAME: &str = "checksums.sha256";
/// Readme file name used by this handler.
pub(in crate::server::handlers::admin::backup) const README_FILE_NAME: &str = "README.txt";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(in crate::server::handlers::admin::backup) enum BackupScope {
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
pub(in crate::server::handlers::admin::backup) enum BackupFileKind {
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
pub(in crate::server::handlers::admin::backup) struct BackupIncludeFlags {
    pub database: bool,
    pub settings: bool,
    pub uploads: bool,
    pub thumbnails: bool,
    pub tor_keys: bool,
    pub board_exports: bool,
    pub file_inventory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::server::handlers::admin::backup) struct DatabaseSnapshotInfo {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub integrity_check: Option<String>,
    pub foreign_key_check: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::server::handlers::admin::backup) struct BackupFileEntry {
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
pub(in crate::server::handlers::admin::backup) struct BackupPartInfo {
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
pub(in crate::server::handlers::admin::backup) struct MaintenanceMetadata {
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
pub(in crate::server::handlers::admin::backup) struct BackupManifest {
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
pub(in crate::server::handlers::admin::backup) struct BackupMetadata {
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
