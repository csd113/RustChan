//! Request lifecycle accounting and admission.

use futures::StreamExt as _;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tracing::Instrument as _;

use crate::server::status::{ACTIVE_IPS, ACTIVE_UPLOADS, IN_FLIGHT, REQUEST_COUNT};

/// Original tracing target, retained for existing `RUST_LOG` filters.
const LOG_TARGET: &str = "rustchan_cli::server::server::lifecycle";

/// Response header containing the generated request identifier.
const REQUEST_ID_HEADER: &str = "x-request-id";

/// Track request counts, active clients, uploads, tracing, and request IDs.
#[expect(
    clippy::significant_drop_tightening,
    reason = "access intentionally covers the request and streamed response, including detached blocking work"
)]
pub(super) async fn track_requests(
    axum::extract::State(state): axum::extract::State<crate::middleware::AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if state.job_queue.cancel.is_cancelled()
        || state.data_access.is_blocked()
        || (!state.status.is_ready() && req.uri().path() != "/readyz")
    {
        return recovery_unavailable();
    }
    let permit = match state.request_work_gate.try_begin() {
        Ok(permit) => permit,
        Err(error) => return axum::response::IntoResponse::into_response(error),
    };
    let _previous_request_count = REQUEST_COUNT.fetch_add(1, Ordering::Relaxed);
    let _previous_in_flight_count = IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
    let _in_flight_guard = ScopedDecrement(&IN_FLIGHT);

    let req_id = uuid::Uuid::new_v4().to_string();
    let method = req.method().clone();
    let path = req.uri().path().chars().take(256).collect::<String>();
    let mut req = req;
    let _previous_request_id = req.extensions_mut().insert(req_id.clone());
    let span = tracing::info_span!(target: LOG_TARGET,
        "request",
        req_id = %req_id,
        method = %method,
        path  = %path,
    );

    {
        use sha2::{Digest as _, Sha256};
        let real_ip = crate::middleware::extract_ip(&req);
        let mut h = Sha256::new();
        h.update(real_ip.as_bytes());
        let ip_hash = hex::encode(h.finalize());
        if ACTIVE_IPS.len() < 10_000 {
            let _previous_ip_activity = ACTIVE_IPS.insert(ip_hash, Instant::now());
        }
    }

    let is_upload = req
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("multipart/form-data"));

    let _upload_guard = is_upload.then(|| {
        let _previous_upload_count = ACTIVE_UPLOADS.fetch_add(1, Ordering::Relaxed);
        ScopedDecrement(&ACTIVE_UPLOADS)
    });

    // These handlers acquire exclusive access themselves. Every other route,
    // including GET handlers that update preferences or sessions, participates.
    let exclusive_route = matches!(
        req.uri().path(),
        "/admin/backup"
            | "/admin/backup/create"
            | "/admin/board/backup/create"
            | "/admin/restore"
            | "/admin/backup/restore-saved"
            | "/admin/board/restore"
            | "/admin/board/backup/restore-saved"
            | "/admin/backup/extract-board"
    );
    let access =
        if exclusive_route || matches!(req.uri().path(), "/readyz" | "/admin/backup/progress") {
            None
        } else {
            let Some(access) = state.data_access.try_read() else {
                return recovery_unavailable();
            };
            Some(access)
        };
    let work = next.run(req).instrument(span);
    let mut response = match &access {
        Some(access) => {
            crate::middleware::data_access::scope(std::sync::Arc::clone(access), work).await
        }
        None => work.await,
    };
    if let Ok(value) = axum::http::HeaderValue::from_str(&req_id) {
        let _previous_request_header = response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    // Retain admission through streamed media responses, including clients
    // that stop reading after the response headers have been sent.
    response.map(move |body| {
        axum::body::Body::from_stream(body.into_data_stream().map(move |chunk| {
            let _request_permit = &permit;
            let _data_access = &access;
            chunk
        }))
    })
}

// RAII counter guard
// `IN_FLIGHT` and `ACTIVE_UPLOADS` are decremented inside
// `track_requests` *after* `.await`.  If the surrounding future is cancelled
// (e.g. client disconnect, timeout, or panic in a handler), the post-await
// code never runs and the counters permanently over-count.
//
// `ScopedDecrement` ties the decrement to the guard's lifetime so it fires
// unconditionally via `Drop`, even when the future is dropped mid-flight.
// The decrement is saturating to prevent underflow on `AtomicU64`.
/// RAII guard that saturating-decrements an atomic counter when dropped.
struct ScopedDecrement<'a>(&'a AtomicU64);

impl Drop for ScopedDecrement<'_> {
    fn drop(&mut self) {
        // Saturating decrement: try_update retries on spurious failure.
        let _previous_value = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
    }
}

/// Public write admission reports availability without exposing installation/recovery state.
fn recovery_unavailable() -> axum::response::Response {
    use axum::response::IntoResponse as _;
    (
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        [("retry-after", "3")],
        "Service temporarily unavailable. Retry shortly.",
    )
        .into_response()
}
