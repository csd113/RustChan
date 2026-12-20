// Request handlers.

/// Original tracing target, retained for existing `RUST_LOG` filters.
const LOG_TARGET: &str = "rustchan_cli::handlers";

pub(in crate::server) mod admin;
pub(in crate::server) mod banner;
pub(in crate::server) mod board;
pub(in crate::server) mod captcha;
pub(in crate::server) mod favicon;
pub(in crate::server) mod posting;
pub(in crate::server) mod render;
pub(in crate::server) mod setup;
pub(in crate::server) mod thread;

mod multipart;

pub(in crate::server) use multipart::{
    PUBLIC_MULTIPART_REQUEST_MAX_BYTES, PUBLIC_UPLOAD_TIMEOUT, PostFormData, PostMultipartContext,
    TempUpload, discard_unknown_multipart_field, enforce_public_multipart_envelope,
    parse_post_multipart,
};

use crate::error::AppError;
use axum::{
    body::Body,
    response::{IntoResponse as _, Response},
};

/// Classify enhanced requests; authentication and CSRF checks remain independent.
#[must_use]
pub(in crate::server) fn is_xml_http_request(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-requested-with")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("XMLHttpRequest"))
}

/// Keeps native posting failures actionable without changing their status or security checks.
pub(in crate::server) fn native_post_error_response(
    error: AppError,
    prefill: Option<&crate::templates::forms::PostFormState>,
) -> Response {
    let mut response = error.into_response();
    let Some(crate::error::ErrorPage::Message(message)) =
        response.extensions().get::<crate::error::ErrorPage>()
    else {
        // Ban pages retain their dedicated explanation and appeal form.
        return response;
    };
    let body = crate::templates::forms::post_error_recovery_body(message, prefill);
    let html = crate::templates::base_layout(
        "Posting error",
        None,
        &body,
        "",
        &crate::templates::live_boards(),
        None,
        None,
        false,
        "/",
    );
    let _previous_value = response
        .extensions_mut()
        .insert(crate::error::ErrorPage::Content {
            title: "Posting error".into(),
            body,
        });
    *response.body_mut() = Body::from(html);
    response
}

#[cfg(test)]
#[path = "tests/page_csrf.rs"]
pub(in crate::server) mod csrf_test_support;
