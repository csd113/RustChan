use super::{
    ADMIN_SESSION_COOKIE, AppError, AppState, BoardAccessDecision, BoardAccessRequirement,
    CatalogRenderData, CookieJar, HashMap, HeaderMap, HeaderValue, Html, Pagination, Path, Query,
    Response, Result, SEARCH_QUERY_MAX_CHARS, SearchQuery, SecureCookieContext, State, StatusCode,
    THREAD_ACTIVITY_MARKER_LIMIT, admin_scoped_csrf_token, board_access_cookie_from_jar,
    board_access_denied_response, board_access_preflight, current_theme_from_jar, db,
    ensure_csrf_for_request, header, latest_visible_thread_marker_tuple,
    personal_html_cache_control, remember_board_activity, remember_visible_thread_activity,
    sha256_hex, templates, thread_activity_markers_from_jar, thread_unread_counts,
    user_preferences_from_jar, viewer_preference_key,
};
use axum::response::IntoResponse as _;
use std::fmt::Write as _;

type CatalogLoadResult = (
    CatalogRenderData,
    crate::banner::BannerSelection,
    bool,
    bool,
    bool,
    Option<(i64, i64)>,
);

#[expect(
    clippy::too_many_lines,
    reason = "access control, catalog loading, unread-state calculation, and rendering form one request"
)]
pub(in crate::server) async fn catalog(
    State(state): State<AppState>,
    Path(board_short): Path<String>,
    crate::middleware::ClientIp(client_ip): crate::middleware::ClientIp,
    jar: CookieJar,
    req_headers: HeaderMap,
    peer: SecureCookieContext,
) -> Result<Response> {
    let current_theme = current_theme_from_jar(&jar);
    let user_preferences = user_preferences_from_jar(&jar);
    let (jar, csrf) = ensure_csrf_for_request(jar, &req_headers, peer);
    let viewer_key = viewer_preference_key(&client_ip, &jar);
    let admin_session_id = jar
        .get(ADMIN_SESSION_COOKIE)
        .map(|cookie| cookie.value().to_owned());
    let access_cookie = board_access_cookie_from_jar(&jar, &board_short);
    let access_context = match board_access_preflight(
        &state,
        &board_short,
        admin_session_id.clone(),
        access_cookie.clone(),
        BoardAccessRequirement::View,
        format!("/{board_short}/catalog"),
    )
    .await?
    {
        BoardAccessDecision::Allowed(context) => context,
        BoardAccessDecision::Denied(denial) => {
            return Ok(board_access_denied_response(
                jar,
                &denial,
                &csrf,
                current_theme.as_deref(),
            ));
        }
    };

    // The most-recently-bumped thread drives the ETag, matching the board index.
    let thread_activity_markers = thread_activity_markers_from_jar(&jar);
    let catalog_data = crate::middleware::data_access::spawn_blocking({
        let pool = state.db.clone();
        let board_short = board_short.clone();
        let admin_session_id = admin_session_id.clone();
        let access_cookie = access_cookie.clone();
        let viewer_key = viewer_key.clone();
        move || -> Result<CatalogLoadResult> {
            let connection = pool.get()?;
            let conn = connection.unchecked_transaction()?;
            let access = super::load_board_access_context(
                &conn,
                &board_short,
                admin_session_id.as_deref(),
                access_cookie.as_deref(),
            )?;
            if !access.can_view {
                return Err(AppError::Forbidden(
                    "This board requires a password.".into(),
                ));
            }
            let board = access.board;
            let threads =
                db::get_threads_for_viewer(&conn, board.id, &viewer_key, false, 1_000, 0)?;
            let prefs = db::get_preferences_for_board(&conn, &viewer_key, board.id)?;
            let hidden_count = db::count_threads_for_viewer(&conn, board.id, &viewer_key, true)?;
            let pinned_ids = prefs
                .iter()
                .filter_map(|(id, pref)| pref.pinned.then_some(*id))
                .collect();
            let catalog_sig = crate::handlers::render::threads_etag_signature(&threads);
            let mut pref_sig_parts = prefs
                .iter()
                .map(|(thread_id, pref)| {
                    format!(
                        "{thread_id}:{}:{}",
                        i32::from(pref.pinned),
                        i32::from(pref.hidden)
                    )
                })
                .collect::<Vec<_>>();
            pref_sig_parts.sort();
            let pref_sig = pref_sig_parts.join("|");
            let etag_signature = format!("{catalog_sig}-{pref_sig}");
            let banner_selection = crate::banner::resolve_board_banner(
                &conn,
                &board,
                crate::models::BannerPlacement::Catalog,
                &format!("/{board_short}/catalog"),
            )?;
            let thread_badges_enabled = db::get_thread_new_reply_badges_enabled(&conn);
            let homepage_thread_badges_enabled = db::get_homepage_new_thread_badges_enabled(&conn);
            let homepage_reply_badges_enabled = db::get_homepage_new_reply_badges_enabled(&conn);
            Ok((
                (
                    board.clone(),
                    threads,
                    pinned_ids,
                    usize::try_from(hidden_count).unwrap_or(0),
                    etag_signature,
                ),
                banner_selection,
                thread_badges_enabled,
                homepage_thread_badges_enabled,
                homepage_reply_badges_enabled,
                if homepage_thread_badges_enabled {
                    db::get_latest_visible_thread_marker(&conn, board.id)?
                } else {
                    None
                },
            ))
        }
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))??;

    let can_post = access_context.can_post;
    let (
        (board, threads, pinned_ids, hidden_count, etag_signature),
        banner_selection,
        thread_badges_enabled,
        homepage_thread_badges_enabled,
        homepage_reply_badges_enabled,
        latest_thread_marker,
    ) = catalog_data;
    let thread_badges = if thread_badges_enabled && user_preferences.show_activity_badges {
        thread_unread_counts(&threads, &thread_activity_markers)
    } else {
        HashMap::new()
    };
    let admin_csrf =
        admin_scoped_csrf_token(&jar, admin_session_id.as_deref(), access_context.is_admin);
    let admin_tag = admin_csrf.as_deref().map_or_else(String::new, |token| {
        format!(
            "-a{}",
            sha256_hex(token.as_bytes())
                .chars()
                .take(12)
                .collect::<String>()
        )
    });
    let post_tag = if can_post { "-p1" } else { "-p0" };
    let greentext_tag = if board.collapse_greentext {
        "-cg1"
    } else {
        "-cg0"
    };
    let theme_tag =
        templates::page_theme_etag_fragment(current_theme.as_deref(), Some(&board.default_theme));
    let activity_tag = if thread_badges_enabled {
        let mut badge_parts = thread_badges
            .iter()
            .map(|(thread_id, count)| format!("{thread_id}:{count}"))
            .collect::<Vec<_>>();
        badge_parts.sort();
        format!("-na{}", sha256_hex(badge_parts.join("|").as_bytes()))
    } else {
        "-na0".to_owned()
    };
    let etag = format!(
        "\"{etag_signature}-catalog{admin_tag}{post_tag}{greentext_tag}-t{theme_tag}-b{}{activity_tag}-{}\"",
        banner_selection.etag_fragment,
        user_preferences.etag_fragment()
    );
    let (latest_created_at, latest_thread_id) =
        latest_visible_thread_marker_tuple(latest_thread_marker);
    let jar = if thread_badges_enabled || homepage_reply_badges_enabled {
        // Seed only the highest-priority catalog cards we can actually retain in
        // the activity cookie, so the persisted baseline matches the visible
        // ordering instead of being truncated later by cookie serialization.
        let defaults = threads
            .iter()
            .take(THREAD_ACTIVITY_MARKER_LIMIT)
            .map(|thread| (thread.id, thread.reply_count));
        remember_visible_thread_activity(jar, defaults)
    } else {
        jar
    };
    let jar = if homepage_thread_badges_enabled {
        remember_board_activity(jar, board.id, latest_created_at, latest_thread_id)
    } else {
        jar
    };

    let client_etag = req_headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let activity_markers_enabled =
        thread_badges_enabled || homepage_thread_badges_enabled || homepage_reply_badges_enabled;
    if client_etag == etag
        && !banner_selection.disable_not_modified_short_circuit
        && !activity_markers_enabled
    {
        // StatusCode::NOT_MODIFIED and Body::empty() are always valid constants;
        // this builder call is infallible.
        let mut resp = axum::http::Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .body(axum::body::Body::empty())
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        drop(resp.headers_mut().insert(
            "etag",
            HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
        ));
        drop(resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(personal_html_cache_control(activity_markers_enabled)),
        ));
        crate::cache::insert_vary_cookie(resp.headers_mut());
        return Ok((jar, resp).into_response());
    }

    let banner_html = crate::banner::render_banner_html(
        &banner_selection,
        "board-banner-slot",
        "board-banner-image",
    );
    let all_boards = templates::live_boards();
    let html = templates::catalog_page(
        &board,
        &threads,
        &pinned_ids,
        hidden_count,
        false,
        &csrf,
        all_boards.as_ref(),
        access_context.is_admin,
        admin_csrf.as_deref(),
        &thread_badges,
        thread_badges_enabled && user_preferences.show_activity_badges,
        &banner_html,
        current_theme.as_deref(),
        board.collapse_greentext,
        can_post,
        user_preferences,
    );
    let mut resp = Html(html).into_response();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        drop(resp.headers_mut().insert("etag", v));
    }
    drop(resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(personal_html_cache_control(activity_markers_enabled)),
    ));
    crate::cache::insert_vary_cookie(resp.headers_mut());
    Ok((jar, resp).into_response())
}

pub(in crate::server) async fn hidden_threads(
    State(state): State<AppState>,
    Path(board_short): Path<String>,
    crate::middleware::ClientIp(client_ip): crate::middleware::ClientIp,
    jar: CookieJar,
    req_headers: HeaderMap,
    peer: SecureCookieContext,
) -> Result<Response> {
    let current_theme = current_theme_from_jar(&jar);
    let user_preferences = user_preferences_from_jar(&jar);
    let (jar, csrf) = ensure_csrf_for_request(jar, &req_headers, peer);
    let viewer_key = viewer_preference_key(&client_ip, &jar);
    let admin_session_id = jar
        .get(ADMIN_SESSION_COOKIE)
        .map(|cookie| cookie.value().to_owned());
    let access_cookie = board_access_cookie_from_jar(&jar, &board_short);
    let access_context = match board_access_preflight(
        &state,
        &board_short,
        admin_session_id.clone(),
        access_cookie.clone(),
        BoardAccessRequirement::View,
        format!("/{board_short}/hidden"),
    )
    .await?
    {
        BoardAccessDecision::Allowed(context) => context,
        BoardAccessDecision::Denied(denial) => {
            return Ok(board_access_denied_response(
                jar,
                &denial,
                &csrf,
                current_theme.as_deref(),
            ));
        }
    };

    let admin_csrf =
        admin_scoped_csrf_token(&jar, admin_session_id.as_deref(), access_context.is_admin);
    let html = crate::middleware::data_access::spawn_blocking({
        let pool = state.db.clone();
        let board_short = board_short.clone();
        let admin_session_id = admin_session_id.clone();
        let access_cookie = access_cookie.clone();
        let admin_csrf = admin_csrf.clone();
        move || -> Result<String> {
            let connection = pool.get()?;
            let conn = connection.unchecked_transaction()?;
            let access = super::load_board_access_context(
                &conn,
                &board_short,
                admin_session_id.as_deref(),
                access_cookie.as_deref(),
            )?;
            if !access.can_view {
                return Err(AppError::Forbidden(
                    "This board requires a password.".into(),
                ));
            }
            let board = access.board;
            let prefs = db::get_preferences_for_board(&conn, &viewer_key, board.id)?;
            let hidden_threads =
                db::get_threads_for_viewer(&conn, board.id, &viewer_key, true, 1_000, 0)?;
            let pinned_ids = prefs
                .iter()
                .filter_map(|(id, pref)| pref.pinned.then_some(*id))
                .collect();

            let all_boards = templates::live_boards();
            Ok(templates::catalog_page(
                &board,
                &hidden_threads,
                &pinned_ids,
                hidden_threads.len(),
                true,
                &csrf,
                all_boards.as_ref(),
                access_context.is_admin,
                admin_csrf.as_deref(),
                &HashMap::new(),
                false,
                "",
                current_theme.as_deref(),
                board.collapse_greentext,
                access_context.can_post,
                user_preferences,
            ))
        }
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))??;

    let mut response = (jar, Html(html)).into_response();
    drop(response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(crate::cache::CACHE_CONTROL_PRIVATE_NO_STORE),
    ));
    crate::cache::insert_vary_cookie(response.headers_mut());
    Ok(response)
}

// GET /:board/archive
pub(in crate::server) async fn board_archive(
    State(state): State<AppState>,
    Path(board_short): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    jar: CookieJar,
    req_headers: HeaderMap,
    peer: SecureCookieContext,
) -> Result<Response> {
    const ARCHIVE_PER_PAGE: i64 = 20;
    let current_theme = current_theme_from_jar(&jar);
    let user_preferences = user_preferences_from_jar(&jar);
    let (jar, csrf) = ensure_csrf_for_request(jar, &req_headers, peer);
    let admin_session_id = jar
        .get(ADMIN_SESSION_COOKIE)
        .map(|cookie| cookie.value().to_owned());
    let access_cookie = board_access_cookie_from_jar(&jar, &board_short);

    let page: i64 = params
        .get("page")
        .and_then(|p| p.parse().ok())
        .unwrap_or(1)
        .max(1);
    let return_to = if page > 1 {
        format!("/{board_short}/archive?page={page}")
    } else {
        format!("/{board_short}/archive")
    };
    if let BoardAccessDecision::Denied(denial) = board_access_preflight(
        &state,
        &board_short,
        admin_session_id.clone(),
        access_cookie.clone(),
        BoardAccessRequirement::View,
        return_to,
    )
    .await?
    {
        return Ok(board_access_denied_response(
            jar,
            &denial,
            &csrf,
            current_theme.as_deref(),
        ));
    }

    let html = crate::middleware::data_access::spawn_blocking({
        let pool = state.db.clone();
        let csrf_clone = csrf.clone();
        move || -> Result<String> {
            let conn = pool.get()?;
            let tx = conn.unchecked_transaction()?;
            // Recheck access in the same snapshot as content, so a concurrent
            // password change cannot expose newly protected archived posts.
            let access = super::load_board_access_context(
                &tx,
                &board_short,
                admin_session_id.as_deref(),
                access_cookie.as_deref(),
            )?;
            if !access.can_view {
                return Err(AppError::Forbidden(
                    "Board access changed. Unlock this board and retry.".into(),
                ));
            }
            let board = access.board;

            let total = db::count_archived_threads_for_board(&tx, board.id)?;
            let pagination = Pagination::new(page, ARCHIVE_PER_PAGE, total);
            let threads = db::get_archived_threads_for_board(
                &tx,
                board.id,
                ARCHIVE_PER_PAGE,
                pagination.offset(),
            )?;

            tx.commit()?;
            let all_boards = templates::live_boards();
            Ok(templates::archive_page(
                &board,
                &threads,
                &pagination,
                &csrf_clone,
                all_boards.as_ref(),
                current_theme.as_deref(),
                user_preferences,
            ))
        }
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))??;

    let mut response = (jar, Html(html)).into_response();
    crate::cache::insert_vary_cookie(response.headers_mut());
    Ok(response)
}

// GET /:board/search
pub(in crate::server) async fn search(
    State(state): State<AppState>,
    Path(board_short): Path<String>,
    Query(q): Query<SearchQuery>,
    jar: CookieJar,
    req_headers: HeaderMap,
    peer: SecureCookieContext,
) -> Result<Response> {
    const SEARCH_PER_PAGE: i64 = 20;
    let search_permit = state.search_work_gate.try_begin()?;
    if q.page > 500 {
        return Err(AppError::BadRequest(
            "Search is limited to 500 pages. Please refine the query.".into(),
        ));
    }
    if q.q.chars().count() > SEARCH_QUERY_MAX_CHARS {
        return Err(AppError::BadRequest(
            "Search queries must be 256 characters or fewer.".into(),
        ));
    }
    let current_theme = current_theme_from_jar(&jar);
    let user_preferences = user_preferences_from_jar(&jar);
    let (jar, csrf) = ensure_csrf_for_request(jar, &req_headers, peer);
    let admin_session_id = jar
        .get(ADMIN_SESSION_COOKIE)
        .map(|cookie| cookie.value().to_owned());
    let access_cookie = board_access_cookie_from_jar(&jar, &board_short);

    // The validated scalar bound also bounds UTF-8 bytes and FTS term parsing.
    let query_str = q.q.trim().to_owned();
    let page = q.page.max(1);
    let mut return_to = format!(
        "/{board_short}/search?q={}",
        templates::urlencoding_simple(&query_str)
    );
    if page > 1 {
        write!(return_to, "&page={page}").map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Build search return URL: {error}"))
        })?;
    }
    if let BoardAccessDecision::Denied(denial) = board_access_preflight(
        &state,
        &board_short,
        admin_session_id.clone(),
        access_cookie,
        BoardAccessRequirement::View,
        return_to,
    )
    .await?
    {
        return Ok(board_access_denied_response(
            jar,
            &denial,
            &csrf,
            current_theme.as_deref(),
        ));
    }

    let html = crate::middleware::data_access::spawn_blocking({
        let pool = state.db.clone();
        let csrf_clone = csrf.clone();
        move || -> Result<String> {
            let _search_permit = search_permit;
            let mut conn = pool.get()?;
            let board = db::get_board_by_short(&conn, &board_short)?
                .ok_or_else(|| AppError::NotFound(format!("Board /{board_short}/ not found")))?;

            let total = db::count_search_results(&mut conn, board.id, &query_str)?;
            let pagination = Pagination::new(page, SEARCH_PER_PAGE, total);
            let posts = db::search_posts(
                &mut conn,
                board.id,
                &query_str,
                SEARCH_PER_PAGE,
                pagination.offset(),
            )?;

            let all_boards = templates::live_boards();
            Ok(templates::search_page(
                &board,
                &query_str,
                &posts,
                &pagination,
                &csrf_clone,
                all_boards.as_ref(),
                current_theme.as_deref(),
                board.collapse_greentext,
                user_preferences,
            ))
        }
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))??;

    let mut response = Html(html).into_response();
    crate::cache::insert_vary_cookie(response.headers_mut());
    Ok((jar, response).into_response())
}
