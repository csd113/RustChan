//! HTTP routing, request boundaries and transport-specific response policy.

use crate::{config::CONFIG, middleware::AppState};
use axum::{
    http::header,
    response::{IntoResponse as _, Redirect},
};
use std::net::{IpAddr, SocketAddr};

mod assets;
mod headers;
mod lifecycle;
mod observability;
mod router;

pub(super) use headers::HTTP_MAX_HEADER_BYTES;
pub(super) use router::build_router;

/// Admit authenticated Tor backend traffic and reject or redirect other plaintext traffic.
async fn tls_plaintext_backend_gate(
    req: axum::extract::Request,
    next: axum::middleware::Next,
    https_port: u16,
    redirect_http: bool,
) -> axum::response::Response {
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|connect_info| connect_info.0);
    if crate::detect::tor_stream_token_identity(peer, true).is_some() {
        return next.run(req).await;
    }

    if redirect_http {
        return build_redirect_response(&req, https_port).unwrap_or_else(|| {
            (
                axum::http::StatusCode::BAD_REQUEST,
                "Refusing HTTP redirect for untrusted host header",
            )
                .into_response()
        });
    }

    let mut response = (
        axum::http::StatusCode::UPGRADE_REQUIRED,
        "HTTPS is required",
    )
        .into_response();
    let _previous_value = response.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );
    response
}

/// Wrap the Tor plaintext backend with its admission gate and request boundary.
pub(super) fn protect_tls_plaintext_backend(
    app: axum::Router,
    https_port: u16,
    redirect_http: bool,
) -> axum::Router {
    app.layer(axum::middleware::from_fn(move |req, next| {
        tls_plaintext_backend_gate(req, next, https_port, redirect_http)
    }))
    // build_router already has this boundary for requests that pass the gate.
    // Keep a second, outer boundary so malformed direct traffic is rejected
    // before redirect or upgrade handling as well.
    .layer(axum::middleware::from_fn(
        headers::request_boundary_middleware,
    ))
}

/// Build the dedicated redirect service with the same outer boundary.
pub(super) fn redirect_router(https_port: u16) -> axum::Router {
    use axum::{extract::Request, http::StatusCode, response::IntoResponse as _, routing::any};

    axum::Router::new()
        .route(
            "/{*path}",
            any(move |req: Request| async move {
                build_redirect_response(&req, https_port).unwrap_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        "Refusing HTTP redirect for untrusted host header",
                    )
                        .into_response()
                })
            }),
        )
        .layer(axum::middleware::from_fn(
            headers::request_boundary_middleware,
        ))
}

/// Build a trusted permanent HTTPS redirect for a request.
fn build_redirect_response(
    req: &axum::extract::Request,
    https_port: u16,
) -> Option<axum::response::Response> {
    let path = req
        .uri()
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str);
    let host = redirect_host(req)?;
    Some(
        Redirect::permanent(&format!(
            "https://{}{path}",
            format_redirect_authority(&host, https_port)
        ))
        .into_response(),
    )
}

/// Resolve a request host that is permitted as an HTTPS redirect destination.
fn redirect_host(req: &axum::extract::Request) -> Option<String> {
    let authority = req
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_authority_host);
    let trusted_hosts = redirect_trusted_hosts();

    if let Some(host) = authority.as_deref() {
        if trusted_hosts
            .iter()
            .any(|trusted| trusted.eq_ignore_ascii_case(host))
        {
            return Some(host.to_owned());
        }

        if trusted_hosts.is_empty() && is_local_redirect_host(host) {
            return Some(host.to_owned());
        }
    }

    trusted_hosts.first().cloned()
}

/// Collect normalized redirect hosts from the active configuration.
fn redirect_trusted_hosts() -> Vec<String> {
    redirect_trusted_hosts_with(
        &CONFIG.public_hosts,
        CONFIG.tls.acme.enabled,
        &CONFIG.tls.acme.domains,
        &CONFIG.bind_addr,
    )
}

/// Collect and deduplicate redirect hosts from explicit configuration values.
fn redirect_trusted_hosts_with(
    public_hosts: &[String],
    acme_enabled: bool,
    acme_domains: &[String],
    bind_addr: &str,
) -> Vec<String> {
    let mut hosts = Vec::new();

    hosts.extend(
        public_hosts
            .iter()
            .filter_map(|host| crate::config::normalize_public_host(host)),
    );

    if acme_enabled {
        hosts.extend(
            acme_domains
                .iter()
                .filter_map(|domain| crate::config::normalize_public_host(domain)),
        );
    }

    if let Some(bind_host) =
        parse_bind_host(bind_addr).filter(|host| !matches!(host.as_str(), "0.0.0.0" | "::"))
    {
        hosts.push(bind_host);
    }

    hosts.sort_unstable_by_key(|host| host.to_ascii_lowercase());
    hosts.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    hosts
}

/// Extract the host portion of a configured socket address.
fn parse_bind_host(bind_addr: &str) -> Option<String> {
    if let Some(rest) = bind_addr.strip_prefix('[') {
        let (host, _) = rest.split_once("]:")?;
        return Some(host.to_owned());
    }

    bind_addr
        .rsplit_once(':')
        .map(|(host, _port)| host.to_owned())
}

/// Parse and normalize the host component of an HTTP authority.
fn parse_authority_host(value: &str) -> Option<String> {
    let authority = value.parse::<axum::http::uri::Authority>().ok()?;
    Some(authority.host().to_owned())
}

/// Format a host and HTTPS port as a redirect authority.
fn format_redirect_authority(host: &str, https_port: u16) -> String {
    if host
        .parse::<IpAddr>()
        .is_ok_and(|address| matches!(address, IpAddr::V6(_)))
    {
        format!("[{host}]:{https_port}")
    } else {
        format!("{host}:{https_port}")
    }
}

/// Return whether a redirect host is local and safe without an allowlist.
fn is_local_redirect_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok()
}

/// Inject the `Onion-Location` response header when the Tor hidden service is
/// active and the request arrived over clearnet (not already via .onion).
///
/// Tor Browser reads this header and prompts the user to switch to the .onion
/// address automatically, improving privacy without requiring the user to know
/// the onion address in advance.
///
/// The header is suppressed when:
///   - `enable_tor_support` is false (no onion service running)
///   - The onion address is not yet known (Arti still bootstrapping)
///   - The request already came in via the onion address (no double-redirect)
///
/// Spec: <https://community.torproject.org/onion-services/advanced/onion-location/>.
async fn onion_location_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // Skip if Tor is not enabled.
    if !CONFIG.enable_tor_support {
        return next.run(req).await;
    }

    // Read the onion address under a short-lived read lock before await.
    let maybe_addr = state.status.onion_address.read().await.clone();
    let request_host = req
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_authority_host);

    let mut resp = next.run(req).await;

    if let Some(addr) = maybe_addr {
        // Only inject on HTML responses — static assets, JSON, and media do
        // not benefit from the header and it adds noise to every response.
        let is_html = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/html"));

        let already_on_onion = request_host
            .as_deref()
            .is_some_and(|host| host.eq_ignore_ascii_case(&addr));

        if is_html
            && !already_on_onion
            && let Ok(val) = header::HeaderValue::from_str(&format!("http://{addr}"))
        {
            let _previous_value = resp
                .headers_mut()
                .insert(header::HeaderName::from_static("onion-location"), val);
        }
    }

    resp
}
