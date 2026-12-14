//! A standalone post must work even when the quoted reply is on another page.

#[test]
fn standalone_post_links_reach_their_targets_without_javascript() -> anyhow::Result<()> {
    let post = serde_json::from_value(serde_json::json!({
        "id": 432_i64, "thread_id": 7_i64, "board_id": 1_i64, "is_op": false,
        "name": "Anonymous", "body": ">>2", "created_at": 1_i64, "deletion_token": "",
        "body_html": crate::utils::sanitize::render_post_body("&gt;&gt;2", false),
    }))?;
    let html = super::render_post_preview(&post, "lab", "", Some(1));
    anyhow::ensure!(html.contains(r#"href="/lab/thread/7?post=432#p432""#));
    anyhow::ensure!(html.contains(r#"href="/lab/post/2""#));
    anyhow::ensure!(!html.contains("append-reply"));
    Ok(())
}
