//! Regression for periodic filesystem replay closing request admission without work.
use super::{pending_fs_replay_tick, DataAccess, MaintenanceGate};
use anyhow::{ensure, Context as _, Result};
use std::{fs, time::Duration};

#[tokio::test]
async fn replay_skips_empty_and_transient_work_but_drains_for_persistent_work() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let pool = r2d2::Pool::new(r2d2_sqlite::SqliteConnectionManager::file(
        scratch.path().join("test.sqlite"),
    ))?;
    {
        let conn = pool.get()?;
        crate::db::ensure_pending_fs_ops_table(&conn)?;
    }
    let uploads = scratch.path().join("uploads");
    let staging = uploads.join(".pending");
    fs::create_dir_all(&staging)?;
    let uploads_text = uploads.to_str().context("Non-UTF-8 test upload root")?;
    let access = DataAccess::default();
    let maintenance = MaintenanceGate::new();
    let mut deferred = false;
    let upload_reader = access.try_read().context("Initial admission failed")?;
    let tick = async |deferred_state: &mut bool| {
        pending_fs_replay_tick(&pool, uploads_text, &access, &maintenance, deferred_state).await;
    };

    tokio::time::timeout(Duration::from_secs(5), tick(&mut deferred)).await?;
    ensure!(!deferred && access.try_read().is_some());

    let active_stage = crate::pending_fs::create_stage_root(uploads_text, "upload")?;
    tokio::time::timeout(Duration::from_secs(5), tick(&mut deferred)).await?;
    ensure!(deferred && active_stage.is_dir() && access.try_read().is_some());
    fs::remove_dir(&active_stage)?;
    tokio::time::timeout(Duration::from_secs(5), tick(&mut deferred)).await?;
    ensure!(!deferred && access.try_read().is_some());
    drop(upload_reader);

    let orphan = crate::pending_fs::create_stage_root(uploads_text, "upload")?;
    fs::write(orphan.join("artifact"), b"abandoned upload")?;
    tick(&mut deferred).await;
    ensure!(!orphan.exists(), "an unjournaled stage must be recovered");

    let held_read = access.try_read().context("Admission did not reopen")?;
    let op = crate::pending_fs::PendingFsOpInsert {
        id: "replay-test".to_owned(),
        kind: crate::pending_fs::DELETE_FILES_KIND,
        payload_json: r#"{"paths":["test/fixture.png"]}"#.to_owned(),
    };
    fs::create_dir(uploads.join("test"))?;
    let journaled_file = uploads.join("test/fixture.png");
    fs::write(&journaled_file, b"journaled deletion")?;
    {
        let conn = pool.get()?;
        crate::db::insert_pending_fs_op(&conn, &op)?;
    }

    tokio::time::timeout(Duration::from_secs(5), tick(&mut deferred)).await?;
    ensure!(deferred && journaled_file.is_file() && access.try_read().is_some());
    let finish_reader = async {
        while access.try_read().is_some() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        ensure!(journaled_file.is_file(), "replay must wait for live work");
        drop(held_read);
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let ((), drained) = tokio::join!(tick(&mut deferred), finish_reader);
        drained
    })
    .await??;
    let conn = pool.get()?;
    ensure!(crate::db::list_pending_fs_ops(&conn)?.is_empty());
    ensure!(!journaled_file.exists() && access.try_read().is_some());
    Ok(())
}
