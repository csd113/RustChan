//! Download and deletion checks operate only on temporary fixtures.

use super::{BackupListKind, header, listing, temporary_zip_response};
use anyhow::ensure;
use std::io::Write as _;

#[tokio::test]
async fn temporary_download_rewinds_and_releases_on_read_or_cancel() -> anyhow::Result<()> {
    for read_body in [true, false] {
        let mut archive = tempfile::NamedTempFile::new()?;
        let path = archive.path().to_owned();
        archive.write_all(b"fixture")?;
        let response = temporary_zip_response(archive, "test.zip")?;
        ensure!(
            response
                .headers()
                .get(header::CONTENT_LENGTH)
                .is_some_and(|value| value == "7")
        );
        if read_body {
            let bytes = axum::body::to_bytes(response.into_body(), 7).await?;
            ensure!(bytes == "fixture");
        } else {
            drop(response);
        }
        ensure!(!path.try_exists()?);
    }
    Ok(())
}

#[test]
fn deletion_requires_saved_backup_identity_and_kind() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sample");
    std::fs::create_dir(&dir)?;
    let check = |kind| listing::safe_saved_backup_dir_for_delete(root.path(), &dir, kind);
    ensure!(check(BackupListKind::Full).is_err());
    std::fs::write(dir.join("manifest.json"), b"{}")?;
    let write_metadata = |id: &str| {
        let metadata = serde_json::json!({
            "format": "rustchan-backup-v4", "backup_id": id, "scope": "board",
            "storage_mode": "directory", "created_at": 1_i64, "total_size_bytes": 0_u64,
            "verified": true, "part_count": 0_u32, "includes_tor_keys": false
        });
        std::fs::write(dir.join("backup.json"), metadata.to_string())
    };
    write_metadata("other")?;
    ensure!(check(BackupListKind::Board).is_err());
    write_metadata("sample")?;
    ensure!(check(BackupListKind::Full).is_err());
    check(BackupListKind::Board)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn legacy_download_rejects_even_an_internal_symlink() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("real.zip"), b"fixture")?;
    std::os::unix::fs::symlink("real.zip", dir.path().join("alias.zip"))?;
    ensure!(super::safe_backup_file_path(dir.path(), "alias.zip").is_err());
    let _file = super::safe_backup_file_path(dir.path(), "real.zip")?;
    Ok(())
}
