//! Saved full backups accept pruned originals and nothing else that is missing.

use super::{
    append_manifest_file, build_board_backup_manifest, collect_backup_board_summaries,
    copy_runtime_tree_to_backup, finalize_saved_backup, materialize_split_zip_parts, saved_backup,
    write_board_exports,
};
use crate::handlers::admin::backup::restore_archive::prepare_saved_full_restore_archive;
use anyhow::{Context as _, ensure};
use saved_backup::BackupStorageMode;
use std::path::Path;

const ORIGINALS: [&str; 2] = ["lab/image.webp", "lab/audio.mp3"];
const THUMBNAIL: &str = "lab/thumbs/image.webp";

/// Create one post whose image, audio and thumbnail all exist on disk.
fn site(uploads: &Path) -> anyhow::Result<rusqlite::Connection> {
    std::fs::create_dir_all(uploads.join("lab/thumbs"))?;
    for path in ORIGINALS.into_iter().chain([THUMBNAIL]) {
        std::fs::write(uploads.join(path), path)?;
    }
    let conn = crate::db::test_connection()?;
    conn.execute_batch(
        "INSERT INTO boards (short_name, name) VALUES ('lab', 'Lab');
         INSERT INTO threads (board_id) VALUES (1);
         INSERT INTO posts (thread_id, board_id, body, body_html, deletion_token, is_op,
                            file_path, thumb_path, audio_file_path)
         VALUES (1, 1, 'test', 'test', '', 1,
                 'lab/image.webp', 'lab/thumbs/image.webp', 'lab/audio.mp3');",
    )?;
    Ok(conn)
}

/// Remove the originals through the real pruning path.
fn prune(conn: &rusqlite::Connection, uploads: &Path) -> anyhow::Result<()> {
    let uploads_dir = uploads.to_str().context("upload path")?;
    let report = crate::media::prune::prune_to_limit(conn, uploads_dir, 0)?;
    ensure!(report.removed_files == 2);
    Ok(())
}

/// Stage and publish a full backup with the production writers and verifier.
fn publish(
    conn: &rusqlite::Connection,
    uploads: &Path,
    root: &Path,
    storage_mode: BackupStorageMode,
) -> anyhow::Result<()> {
    let snapshot = root.join("db/rustchan.sqlite3");
    std::fs::create_dir_all(root.join("db"))?;
    let _rows = conn.execute("VACUUM INTO ?1", [snapshot.to_str().context("db path")?])?;
    let size = std::fs::metadata(&snapshot)?.len();
    let sha256 = saved_backup::sha256_hex_for_file(&snapshot)?;
    let mut files = Vec::new();
    append_manifest_file(
        &mut files,
        "db/rustchan.sqlite3".to_owned(),
        None,
        None,
        saved_backup::BackupFileKind::Db,
        size,
        sha256.clone(),
    );
    write_board_exports(root, &build_board_backup_manifest(conn, "lab")?, &mut files)?;
    copy_runtime_tree_to_backup(
        uploads,
        root,
        &mut files,
        |_path, runtime| {
            let (logical, kind) = saved_backup::runtime_upload_path_to_logical("lab", runtime)?;
            Ok((logical, Some(runtime.to_owned()), Some("lab".into()), kind))
        },
        None,
    )?;
    let mut manifest = saved_backup::BackupManifest {
        format: saved_backup::BACKUP_V4_FORMAT.to_owned(),
        archive_container: saved_backup::ARCHIVE_CONTAINER.to_owned(),
        backup_id: root
            .file_name()
            .and_then(|name| name.to_str())
            .context("backup id")?
            .to_owned(),
        created_at: 1,
        completed_at: None,
        rustchan_version: env!("CARGO_PKG_VERSION").to_owned(),
        scope: saved_backup::BackupScope::FullSite,
        storage_mode,
        included_boards: collect_backup_board_summaries(conn)?,
        includes: saved_backup::BackupIncludeFlags {
            database: true,
            uploads: true,
            thumbnails: true,
            board_exports: true,
            file_inventory: true,
            ..Default::default()
        },
        db_snapshot: Some(saved_backup::DatabaseSnapshotInfo {
            path: "db/rustchan.sqlite3".to_owned(),
            size,
            sha256,
            integrity_check: None,
            foreign_key_check: None,
        }),
        files,
        parts: Vec::new(),
        maintenance: None,
    };
    if storage_mode == BackupStorageMode::SplitZip {
        materialize_split_zip_parts(root, &mut manifest, 1024)?;
    }
    let _backup_ref = finalize_saved_backup(root, manifest)?;
    Ok(())
}

#[test]
fn pruned_originals_do_not_block_publication_or_saved_restore() -> anyhow::Result<()> {
    for mode in [BackupStorageMode::Directory, BackupStorageMode::SplitZip] {
        let dir = tempfile::tempdir()?;
        let uploads = dir.path().join("uploads");
        let conn = site(&uploads)?;
        prune(&conn, &uploads)?;
        let root = dir.path().join("backup");
        publish(&conn, &uploads, &root, mode)?;

        let (path, _budget) = prepare_saved_full_restore_archive(&root)?;
        let archive = zip::ZipArchive::new(std::fs::File::open(&path)?);
        std::fs::remove_file(&path)?;
        let mut archive = archive?;
        drop(archive.by_name(&format!("uploads/{THUMBNAIL}"))?);
        let mut restored = tempfile::NamedTempFile::new()?;
        let _bytes = std::io::copy(&mut archive.by_name("chan.db")?, &mut restored)?;
        let state: String = rusqlite::Connection::open(restored.path())?.query_row(
            "SELECT media_processing_state FROM posts WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        ensure!(state == crate::db::MEDIA_ORIGINAL_PRUNED);
    }
    Ok(())
}

#[test]
fn other_missing_media_still_blocks_publication() -> anyhow::Result<()> {
    // Each case removes one required file; the last entry is the path reported.
    let cases = [
        ("active original", "", ORIGINALS[0]),
        (
            "unfinished prune",
            "UPDATE posts SET media_processing_state = 'prune_pending'",
            ORIGINALS[1],
        ),
        (
            "pruned thumbnail",
            "UPDATE posts SET media_processing_state = 'pruned'",
            THUMBNAIL,
        ),
        (
            "original shared with an active post",
            "UPDATE posts SET media_processing_state = 'pruned';
             INSERT INTO posts (thread_id, board_id, body, body_html, deletion_token, file_path)
             VALUES (1, 1, 'test', 'test', '', 'lab/image.webp')",
            ORIGINALS[0],
        ),
    ];
    for (case, sql, missing) in cases {
        let dir = tempfile::tempdir()?;
        let uploads = dir.path().join("uploads");
        let conn = site(&uploads)?;
        conn.execute_batch(sql)?;
        std::fs::remove_file(uploads.join(missing))?;
        let root = dir.path().join("backup");
        let Err(error) = publish(&conn, &uploads, &root, BackupStorageMode::Directory) else {
            anyhow::bail!("{case}: backup was published");
        };
        ensure!(error.to_string().contains(missing), "{case}: {error}");
        ensure!(!saved_backup::load_metadata(&root.join("backup.json"))?.verified);
    }
    Ok(())
}
