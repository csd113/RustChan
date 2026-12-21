//! Saved Backup v4 entry points for creation, indexing, and restore.

mod layout;
mod manifest;
mod verify;

pub(super) use layout::{
    IncompleteBackup, backups_root_dir, build_backup_id, build_readme, copy_file_and_hash,
    create_backup_root, list_saved_backup_layouts, load_manifest, load_metadata,
    logical_upload_path_to_runtime, runtime_upload_path_to_logical, scan_dir_stats,
    sha256_hex_for_bytes, sha256_hex_for_file, sha256_hex_for_reader, validate_logical_path,
    validate_saved_backup_metadata, write_json_pretty, write_root_checksums, write_text,
};
pub(in crate::server) use manifest::BackupStorageMode;
pub(super) use manifest::{
    ARCHIVE_CONTAINER, BACKUP_METADATA_FILE_NAME, BACKUP_V4_FORMAT, BackupFileEntry,
    BackupFileKind, BackupIncludeFlags, BackupManifest, BackupMetadata, BackupPartInfo,
    BackupScope, DatabaseSnapshotInfo, MANIFEST_FILE_NAME, MaintenanceMetadata, PARTS_DIR_NAME,
    README_FILE_NAME,
};
pub(super) use verify::{
    VerifiedBackup, VerifiedFile, copy_verified_file_to_writer, read_verified_file,
    verify_backup_candidate, verify_saved_backup,
};
