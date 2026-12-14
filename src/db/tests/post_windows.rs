//! Direct links must land on the same page as adjacent reply navigation.

use super::{ReplyWindowCursor, get_thread_post_window_with_cursor};
use anyhow::{Context as _, ensure};

#[test]
fn direct_links_keep_the_opening_post_and_page_boundaries() -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open_in_memory()?;
    crate::db::schema::install_or_migrate_schema(&conn)?;
    conn.execute_batch(
        "INSERT INTO boards (short_name, name) VALUES ('lab', 'Lab');
         INSERT INTO threads (board_id, reply_count) VALUES (1, 202);
         WITH RECURSIVE seq(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM seq WHERE n < 202)
         INSERT INTO posts (id, thread_id, board_id, body, body_html, deletion_token, is_op)
         SELECT 1 + 2*n, 1, 1, 'test', 'test', '', n = 0 FROM seq;",
    )?;
    let thread = crate::db::get_thread(&conn, 1)?.context("thread missing")?;
    for id in [1, 7, 405] {
        ensure!(ReplyWindowCursor::for_post(&conn, &thread, id)?.is_none());
    }
    for id in [3, 5] {
        let cursor = ReplyWindowCursor::for_post(&conn, &thread, id)?;
        let posts = get_thread_post_window_with_cursor(&conn, 1, cursor)?;
        ensure!(posts.iter().map(|post| post.id).eq([1, 3, 5]));
    }
    Ok(())
}
