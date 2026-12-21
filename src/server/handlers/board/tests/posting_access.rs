//! A busy upload can outlive the permission that admitted it.

use super::{AppError, admin, require_posting_access};
use anyhow::ensure;

#[test]
fn post_and_error_page_require_current_access() -> anyhow::Result<()> {
    let conn = crate::db::test_connection()?;
    conn.execute_batch(
        "INSERT INTO boards (short_name, name) VALUES ('lab', 'Lab');
         INSERT INTO admin_users (username, password_hash) VALUES ('operator', 'fixture');
         INSERT INTO admin_sessions (id, admin_id, expires_at) VALUES ('active', 1, unixepoch() + 600);",
    )?;
    let check = |session| require_posting_access(&conn, "lab", session, None);
    ensure!(!check(None)?.is_admin);
    ensure!(!check(Some("stale"))?.is_admin);

    conn.execute_batch(
        "UPDATE boards SET access_mode = 'view_password', access_password_hash = 'fixture';",
    )?;
    ensure!(matches!(check(None), Err(AppError::Forbidden(_))));
    ensure!(check(Some("active"))?.is_admin);
    conn.execute_batch("UPDATE admin_sessions SET expires_at = 0;")?;
    ensure!(matches!(check(Some("active")), Err(AppError::Forbidden(_))));
    Ok(())
}

#[test]
fn failed_session_query_is_distinct_from_anonymous_access() -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open_in_memory()?;
    ensure!(!admin::has_admin_session(&conn, None)?);
    ensure!(admin::has_admin_session(&conn, Some("fixture")).is_err());
    Ok(())
}
