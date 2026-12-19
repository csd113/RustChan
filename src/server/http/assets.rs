//! Embedded static-asset handlers.

use axum::{
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse,
};

/// Embedded public stylesheet.
static STYLE_CSS: &str = include_str!("../../../static/style.css");
/// Standalone reader stylesheet, isolated from post and composer styles.
static MARKDOWN_CSS: &str = include_str!("../../../static/markdown.css");
/// Embedded public JavaScript bundle.
static MAIN_JS: &str = include_str!("../../../static/main.js");
/// Embedded administrator stylesheet.
static ADMIN_CSS: &str = include_str!("../../../static/admin.css");
/// Embedded administrator JavaScript bundle.
static ADMIN_JS: &str = include_str!("../../../static/admin.js");
/// Embedded pre-render theme initializer.
static THEME_INIT_JS: &str = include_str!("../../../static/theme-init.js");

/// Return whether a request carries the current asset-version query.
fn valid_version_query(req: &axum::extract::Request) -> bool {
    req.uri().query().is_some_and(|query| {
        query.split('&').any(|part| {
            part.strip_prefix("v=")
                .is_some_and(crate::templates::static_asset_version_matches)
        })
    })
}

/// Build a cache-aware embedded static-asset response.
fn static_asset_response(
    req: &axum::extract::Request,
    body: &'static str,
    content_type: &'static str,
) -> impl IntoResponse + use<> {
    let cache_control = if valid_version_query(req) {
        crate::cache::CACHE_CONTROL_IMMUTABLE_MEDIA
    } else {
        crate::cache::CACHE_CONTROL_STATIC_SHORT
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            ),
        ],
        body,
    )
}

/// Serve the public stylesheet.
pub(super) async fn serve_css(req: axum::extract::Request) -> impl IntoResponse {
    static_asset_response(&req, STYLE_CSS, "text/css; charset=utf-8")
}

/// Serve the script-free attachment reader's stylesheet.
pub(super) async fn serve_markdown_css(req: axum::extract::Request) -> impl IntoResponse {
    static_asset_response(&req, MARKDOWN_CSS, "text/css; charset=utf-8")
}

/// Serve the public JavaScript bundle.
pub(super) async fn serve_main_js(req: axum::extract::Request) -> impl IntoResponse {
    static_asset_response(&req, MAIN_JS, "application/javascript; charset=utf-8")
}

/// Serve the administrator stylesheet.
pub(super) async fn serve_admin_css(req: axum::extract::Request) -> impl IntoResponse {
    static_asset_response(&req, ADMIN_CSS, "text/css; charset=utf-8")
}

/// Serve the administrator JavaScript bundle.
pub(super) async fn serve_admin_js(req: axum::extract::Request) -> impl IntoResponse {
    static_asset_response(&req, ADMIN_JS, "application/javascript; charset=utf-8")
}

/// Serve the pre-render theme initializer.
pub(super) async fn serve_theme_init_js(req: axum::extract::Request) -> impl IntoResponse {
    static_asset_response(&req, THEME_INIT_JS, "application/javascript; charset=utf-8")
}
