//! Force commit-time failure without touching a site database.

use anyhow::ensure;

#[test]
fn failed_commit_and_rejected_edit_leave_connection_reusable() -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open_in_memory()?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER REFERENCES parent DEFERRABLE INITIALLY DEFERRED);
         BEGIN IMMEDIATE;
         INSERT INTO child VALUES (1);",
    )?;
    ensure!(super::commit_transaction(&conn, "commit fixture").is_err());
    ensure!(conn.is_autocommit());
    conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO parent VALUES (1);")?;
    let rejected: crate::error::Result<()> =
        Err(crate::error::AppError::Forbidden("fixture".into()));
    ensure!(matches!(
        super::finish_transaction(&conn, rejected, "commit edit"),
        Err(crate::error::AppError::Forbidden(_))
    ));
    ensure!(conn.is_autocommit());
    let empty: bool = conn.query_row(
        "SELECT NOT EXISTS (SELECT * FROM parent UNION ALL SELECT * FROM child)",
        [],
        |row| row.get(0),
    )?;
    ensure!(empty);
    Ok(())
}
