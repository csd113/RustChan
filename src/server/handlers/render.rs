use crate::{
    db,
    error::{AppError, Result},
    models::{Board, Pagination, PollData, Thread, ThreadSummary},
    templates,
    utils::crypto::hash_ip,
};
use sha2::{Digest as _, Sha256};

pub(super) struct BoardPageData {
    pub board: Board,
    pub pagination: Pagination,
    pub summaries: Vec<ThreadSummary>,
    pub is_admin: bool,
    pub thread_preferences: std::collections::HashMap<i64, db::UserThreadPreference>,
}

pub(super) struct ThreadPageData {
    pub window: templates::thread::ThreadWindow,
    pub board: Board,
    pub thread: Thread,
    pub posts: Vec<crate::models::Post>,
    pub poll: Option<PollData>,
    pub is_admin: bool,
    pub thread_preference: db::UserThreadPreference,
    pub owned_post_controls: std::collections::BTreeMap<i64, templates::thread::OwnedPostControls>,
}

#[must_use]
pub(super) fn board_page_etag_signature(data: &BoardPageData) -> String {
    let mut hasher = Sha256::new();
    let mut preferences = data.thread_preferences.iter().collect::<Vec<_>>();
    preferences.sort_by_key(|(id, _pref)| **id);
    for (id, pref) in preferences {
        update_sig_i64(&mut hasher, *id);
        hasher.update([u8::from(pref.pinned), u8::from(pref.hidden)]);
    }
    for summary in &data.summaries {
        update_thread_signature(&mut hasher, &summary.thread);
        update_sig_field(&mut hasher, &summary.omitted.to_string());
        for post in &summary.preview_posts {
            update_post_signature(&mut hasher, post);
        }
    }
    hex::encode(hasher.finalize())
}

/// Hash all catalog metadata that changes the rendered cards or actions.
#[must_use]
pub(super) fn threads_etag_signature(threads: &[Thread]) -> String {
    let mut hasher = Sha256::new();
    for thread in threads {
        update_thread_signature(&mut hasher, thread);
    }
    hex::encode(hasher.finalize())
}

#[must_use]
pub(super) fn thread_page_etag_signature(data: &ThreadPageData) -> String {
    let mut hasher = Sha256::new();
    update_thread_signature(&mut hasher, &data.thread);
    hasher.update([u8::from(data.window.historical)]);
    update_sig_i64(&mut hasher, data.window.older_before.unwrap_or(0));
    update_sig_i64(&mut hasher, data.window.newer_after.unwrap_or(0));
    update_sig_i64(&mut hasher, data.window.first_reply);
    update_sig_i64(&mut hasher, data.window.last_reply);
    hasher.update([
        u8::from(data.thread_preference.pinned),
        u8::from(data.thread_preference.hidden),
    ]);
    for post in &data.posts {
        update_post_signature(&mut hasher, post);
    }
    if let Some(poll) = &data.poll {
        update_poll_signature(&mut hasher, poll);
    }
    hex::encode(hasher.finalize())
}

fn update_sig_field(hasher: &mut Sha256, value: &str) {
    hasher.update(value.as_bytes());
    hasher.update([0]);
}

/// Mix an integer into the page signature without allocating a decimal string.
fn update_sig_i64(hasher: &mut Sha256, value: i64) {
    hasher.update(value.to_le_bytes());
    hasher.update([0]);
}

fn update_thread_signature(hasher: &mut Sha256, thread: &Thread) {
    update_sig_i64(hasher, thread.id);
    update_sig_i64(hasher, thread.bumped_at);
    update_sig_i64(hasher, thread.created_at);
    update_sig_i64(hasher, thread.op_id.unwrap_or(0));
    update_sig_i64(hasher, thread.last_post_at);
    update_sig_i64(hasher, thread.image_count);
    update_sig_field(hasher, thread.subject.as_deref().unwrap_or(""));
    update_sig_field(hasher, thread.op_body.as_deref().unwrap_or(""));
    update_sig_field(hasher, thread.op_name.as_deref().unwrap_or(""));
    update_sig_field(hasher, if thread.locked { "1" } else { "0" });
    update_sig_field(hasher, if thread.sticky { "1" } else { "0" });
    update_sig_field(hasher, if thread.archived { "1" } else { "0" });
    update_sig_i64(hasher, thread.reply_count);
    update_sig_field(hasher, thread.op_file.as_deref().unwrap_or(""));
    update_sig_field(hasher, thread.op_thumb.as_deref().unwrap_or(""));
}

fn update_post_signature(hasher: &mut Sha256, post: &crate::models::Post) {
    update_sig_i64(hasher, post.id);
    update_sig_i64(hasher, post.edited_at.unwrap_or(0));
    update_sig_field(hasher, post.file_path.as_deref().unwrap_or(""));
    update_sig_field(hasher, post.thumb_path.as_deref().unwrap_or(""));
    update_sig_field(hasher, post.mime_type.as_deref().unwrap_or(""));
    update_sig_field(hasher, post.audio_file_path.as_deref().unwrap_or(""));
    update_sig_field(hasher, post.audio_mime_type.as_deref().unwrap_or(""));
    update_sig_field(hasher, post.media_processing_state.as_deref().unwrap_or(""));
    update_sig_field(hasher, post.media_processing_error.as_deref().unwrap_or(""));
}

fn update_poll_signature(hasher: &mut Sha256, poll_data: &PollData) {
    update_sig_i64(hasher, poll_data.poll.id);
    update_sig_i64(hasher, poll_data.poll.thread_id);
    update_sig_field(hasher, &poll_data.poll.question);
    update_sig_i64(hasher, poll_data.poll.expires_at);
    update_sig_i64(hasher, poll_data.poll.created_at);
    update_sig_i64(hasher, poll_data.total_votes);
    update_sig_i64(hasher, poll_data.user_voted_option.unwrap_or_default());
    update_sig_field(hasher, if poll_data.is_expired { "1" } else { "0" });
    for option in &poll_data.options {
        update_sig_i64(hasher, option.id);
        update_sig_i64(hasher, option.poll_id);
        update_sig_field(hasher, &option.text);
        update_sig_i64(hasher, option.position);
        update_sig_i64(hasher, option.vote_count);
    }
}

/// Load the board page data using an already-resolved board and admin flag.
pub(super) fn load_board_page_data(
    conn: &rusqlite::Connection,
    board: Board,
    page: i64,
    threads_per_page: i64,
    preview_replies: i64,
    is_admin: bool,
    viewer_key: &str,
) -> Result<BoardPageData> {
    let tx = conn.unchecked_transaction()?;
    let thread_preferences = db::get_preferences_for_board(&tx, viewer_key, board.id)?;
    let total = db::count_threads_for_viewer(&tx, board.id, viewer_key, false)?;
    let pagination = Pagination::new(page, threads_per_page, total);
    let threads = db::get_threads_for_viewer(
        &tx,
        board.id,
        viewer_key,
        false,
        threads_per_page,
        pagination.offset(),
    )?;
    let thread_ids = threads.iter().map(|thread| thread.id).collect::<Vec<_>>();
    let mut previews = db::get_preview_posts_for_threads(&tx, &thread_ids, preview_replies)?;
    let summaries = threads
        .into_iter()
        .map(|thread| {
            // The preview map is consumed here, so move each list out instead
            // of cloning every preview post.
            let preview_posts = previews.remove(&thread.id).unwrap_or_default();
            let omitted = thread
                .reply_count
                .saturating_sub(i64::try_from(preview_posts.len()).unwrap_or(0))
                .max(0);
            ThreadSummary {
                thread,
                preview_posts,
                omitted,
            }
        })
        .collect();
    tx.commit()?;
    Ok(BoardPageData {
        board,
        pagination,
        summaries,
        is_admin,
        thread_preferences,
    })
}

pub(super) struct BoardPageInput<'a> {
    pub(super) data: &'a BoardPageData,
    pub(super) csrf_token: &'a str,
    pub(super) admin_csrf_token: Option<&'a str>,
    pub(super) error: Option<&'a str>,
    pub(super) new_thread_prefill: Option<&'a templates::forms::PostFormState>,
    pub(super) thread_badges: &'a std::collections::HashMap<i64, i64>,
    pub(super) new_activity_enabled: bool,
    pub(super) board_banner_html: &'a str,
    pub(super) current_theme: Option<&'a str>,
    pub(super) can_post: bool,
    pub(super) user_preferences: templates::UserPreferences,
}

pub(super) fn render_board_page(input: &BoardPageInput<'_>) -> String {
    let BoardPageInput {
        data,
        csrf_token,
        admin_csrf_token,
        error,
        new_thread_prefill,
        thread_badges,
        new_activity_enabled,
        board_banner_html,
        current_theme,
        can_post,
        user_preferences,
    } = *input;
    let boards = templates::live_boards();
    templates::board_page(
        &data.board,
        &data.summaries,
        &data.pagination,
        csrf_token,
        boards.as_ref(),
        data.is_admin,
        admin_csrf_token,
        error,
        new_thread_prefill,
        thread_badges,
        new_activity_enabled,
        board_banner_html,
        current_theme,
        data.board.collapse_greentext,
        can_post,
        &data.thread_preferences,
        user_preferences,
    )
}

/// Load the thread page data using an already-resolved board and admin flag.
pub(super) fn load_thread_page_data(
    conn: &rusqlite::Connection,
    board: Board,
    thread_id: i64,
    client_ip: &str,
    cookie_secret: &str,
    is_admin: bool,
) -> Result<ThreadPageData> {
    load_thread_page_data_window(
        conn,
        board,
        thread_id,
        client_ip,
        cookie_secret,
        is_admin,
        None,
    )
}

/// Load a bounded historical or current thread window.
pub(super) fn load_thread_page_data_window(
    conn: &rusqlite::Connection,
    board: Board,
    thread_id: i64,
    client_ip: &str,
    cookie_secret: &str,
    is_admin: bool,
    cursor: Option<db::ReplyWindowCursor>,
) -> Result<ThreadPageData> {
    let tx = conn.unchecked_transaction()?;
    let board_id = board.id;
    let thread = db::get_thread(&tx, thread_id)?
        .ok_or_else(|| AppError::NotFound(format!("Thread {thread_id} not found")))?;
    if thread.board_id != board_id {
        return Err(AppError::NotFound("Thread not found in this board.".into()));
    }
    let posts = db::get_thread_post_window_with_cursor(&tx, thread_id, cursor)?;
    let historical = cursor.is_some();
    let mut window = templates::thread::ThreadWindow {
        historical,
        ..Default::default()
    };
    if let Some(first) = posts.iter().find(|post| !post.is_op) {
        let reply_count = i64::try_from(posts.iter().filter(|post| !post.is_op).count())
            .map_err(|error| AppError::Internal(error.into()))?;
        let preceding = if historical {
            db::count_replies_before(&tx, thread_id, first.id)?
        } else {
            thread.reply_count.saturating_sub(reply_count).max(0)
        };
        window.first_reply = preceding.saturating_add(1);
        window.last_reply = preceding.saturating_add(reply_count);
        window.older_before = (preceding > 0).then_some(first.id);
        if window.last_reply < thread.reply_count {
            window.newer_after = posts.last().map(|post| post.id);
        }
    }
    let ip_hash = hash_ip(client_ip, cookie_secret);
    let poll = db::get_poll_for_thread(&tx, thread_id, &ip_hash)?;
    let thread_preference =
        db::get_thread_preference(&tx, &ip_hash, thread_id)?.unwrap_or_default();
    tx.commit()?;
    Ok(ThreadPageData {
        window,
        board,
        thread,
        posts,
        poll,
        is_admin,
        thread_preference,
        owned_post_controls: std::collections::BTreeMap::new(),
    })
}

pub(super) struct ThreadPageInput<'a> {
    pub(super) data: &'a ThreadPageData,
    pub(super) csrf_token: &'a str,
    pub(super) admin_csrf_token: Option<&'a str>,
    pub(super) error: Option<&'a str>,
    pub(super) success: Option<(&'a str, Option<i64>)>,
    pub(super) reply_prefill: Option<&'a templates::forms::PostFormState>,
    pub(super) edit_overlay_state: Option<&'a templates::thread::EditOverlayState>,
    pub(super) current_theme: Option<&'a str>,
    pub(super) can_post: bool,
    pub(super) user_preferences: templates::UserPreferences,
}

pub(super) fn render_thread_page(input: &ThreadPageInput<'_>) -> String {
    let ThreadPageInput {
        data,
        csrf_token,
        admin_csrf_token,
        error,
        success,
        reply_prefill,
        edit_overlay_state,
        current_theme,
        can_post,
        user_preferences,
    } = *input;
    let boards = templates::live_boards();
    templates::thread::thread_page_window(
        &data.board,
        &data.thread,
        &data.posts,
        &data.owned_post_controls,
        csrf_token,
        boards.as_ref(),
        data.is_admin,
        admin_csrf_token,
        data.poll.as_ref(),
        error,
        success,
        reply_prefill,
        edit_overlay_state,
        current_theme,
        data.board.collapse_greentext,
        can_post,
        data.thread_preference,
        user_preferences,
        data.window,
    )
}
