//! Shared application errors and conversions at persistence and service boundaries.

mod http;
pub use http::ErrorPage;
use thiserror::Error;

#[derive(Debug, Error)]
/// Error returned by application operations and HTTP handlers.
pub enum AppError {
    /// 404 — board or thread not found.
    #[error("Not found: {0}")]
    NotFound(String),

    /// 400 — bad input from user.
    #[error("Bad request: {0}")]
    BadRequest(String),

    /// 403 — forbidden (banned, CSRF failure, etc.)
    #[error("Forbidden: {0}")]
    Forbidden(String),

    /// 403 — user is banned; carries the ban reason and CSRF token so the
    /// appeal form can be rendered with a valid token.
    #[error("You are banned. Reason: {reason}")]
    BannedUser {
        /// Moderation reason shown to the banned user.
        reason: String,
        /// Token used to protect the ban-appeal form.
        csrf_token: String,
    },

    /// 413 — upload body too large.
    #[error("Upload too large: {0}")]
    UploadTooLarge(String),

    /// 415 — MIME type not accepted.
    #[error("Invalid media type: {0}")]
    InvalidMediaType(String),

    /// 409 — resource already exists or snapshot already imported.
    #[error("Conflict: {0}")]
    Conflict(String),

    /// 503 — database write contention; client should retry.
    #[error("Database busy — please retry")]
    DbBusy,

    /// 500 — internal error (database failure, IO error, etc.)
    #[error("Internal error: {0}")]
    Internal(anyhow::Error),

    /// TLS initialisation or certificate error (startup-time only).
    #[error("TLS error: {0}")]
    Tls(String),
}

// Allow ? operator on rusqlite::Error — map SQLITE_BUSY to DbBusy (503) and
// everything else to Internal (500).
impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(fe, _) = &e
            && (fe.code == rusqlite::ErrorCode::DatabaseBusy
                || fe.code == rusqlite::ErrorCode::DatabaseLocked)
        {
            return Self::DbBusy;
        }
        Self::Internal(e.into())
    }
}

// Allow ? operator on r2d2::Error.
// Pool connection timeouts → DbBusy (503) so clients know to retry.
// Other pool errors (misconfiguration, driver failure) → Internal (500).
impl From<r2d2::Error> for AppError {
    fn from(e: r2d2::Error) -> Self {
        // r2d2 surfaces timeout as "timed out waiting for connection".
        // Match on the message rather than a private variant so this keeps
        // working across r2d2 minor versions.
        let msg = e.to_string();
        if msg.contains("timed out") || msg.contains("Timeout") {
            Self::DbBusy
        } else {
            Self::Internal(e.into())
        }
    }
}

impl From<anyhow::Error> for AppError {
    fn from(error: anyhow::Error) -> Self {
        let error = match error.downcast::<Self>() {
            Ok(error) => return error,
            Err(error) => error,
        };
        let database_busy = error.chain().any(|cause| {
            cause
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(is_sqlite_busy)
                || cause
                    .downcast_ref::<r2d2::Error>()
                    .is_some_and(|pool_error| {
                        let message = pool_error.to_string();
                        message.contains("timed out") || message.contains("Timeout")
                    })
        });
        if database_busy {
            Self::DbBusy
        } else {
            Self::Internal(error)
        }
    }
}

/// Return whether a low-level `SQLite` error represents transient contention.
const fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

// Allow ? operator on std::io::Error inside the TLS module.
// All IO errors at TLS startup are surfaced as Tls(msg) rather than Internal
// so they produce a clear message without a full anyhow backtrace.
impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        Self::Tls(e.to_string())
    }
}

/// Application result type using [`AppError`].
pub type Result<T> = std::result::Result<T, AppError>;
