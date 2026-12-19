//! Convert application errors into HTTP responses and request-aware error pages.

use super::AppError;
use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};

/// Safe error content retained until request-aware rendering, before compression.
#[derive(Clone, Debug)]
pub enum ErrorPage {
    /// Navigation rate-limit notice with its history-return hook.
    RateLimit,
    /// Escaped by the shared error template.
    Message(String),
    /// A trusted application template awaiting request-aware layout.
    Content {
        /// Page title, escaped by the layout.
        title: String,
        /// Trusted HTML produced by application templates.
        body: String,
    },
    /// Ban notice and its appeal token.
    Ban {
        /// Ban explanation.
        reason: String,
        /// Appeal CSRF token.
        csrf_token: String,
    },
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let retry_after = matches!(&self, Self::DbBusy);
        let (status, message) = match &self {
            Self::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
            Self::Conflict(msg) => (StatusCode::CONFLICT, msg.clone()),
            Self::BannedUser { reason, csrf_token } => {
                let html = crate::templates::ban_page(reason, csrf_token);
                return (
                    StatusCode::FORBIDDEN,
                    axum::Extension(ErrorPage::Ban {
                        reason: reason.clone(),
                        csrf_token: csrf_token.clone(),
                    }),
                    Html(html),
                )
                    .into_response();
            }
            Self::UploadTooLarge(msg) => (StatusCode::PAYLOAD_TOO_LARGE, msg.clone()),
            Self::InvalidMediaType(msg) => (StatusCode::UNSUPPORTED_MEDIA_TYPE, msg.clone()),
            Self::DbBusy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The server is temporarily busy. Please try again in a moment.".to_owned(),
            ),
            Self::Internal(e) => {
                crate::logging::core_event!(error, "error", "Internal error: {:?}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "An internal error occurred.".to_owned(),
                )
            }
            Self::Tls(msg) => {
                crate::logging::core_event!(error, "error", "TLS error: {msg}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "A TLS configuration error occurred.".to_owned(),
                )
            }
        };

        let html = crate::templates::error_page(status.as_u16(), &message);
        let mut response = (
            status,
            axum::Extension(ErrorPage::Message(message)),
            Html(html),
        )
            .into_response();
        if retry_after {
            let _previous_value = response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}
