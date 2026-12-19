//! `RustChan` domain, persistence, rendering and server services.
//!
//! The CLI configures this library once, then dispatches to the server or an
//! administration command. Internal services share the same types and statics.

/// Banner validation, storage, selection, and rendering.
pub mod banner;
/// HTTP cache-control header helpers.
pub mod cache;
/// CAPTCHA challenge generation and validation.
pub mod captcha;
/// Runtime configuration and persistent settings.
pub mod config;
/// SQLite persistence operations and models.
pub mod db;
/// Application error types and HTTP error responses.
pub mod error;
/// Favicon validation and storage.
pub mod favicon;
/// Uploaded-media inspection and conversion.
pub mod media;
/// Shared application data models.
pub mod models;
/// Durable filesystem-operation journal and recovery.
pub mod pending_fs;
/// Manual settings-restart guidance and graceful shutdown budgets.
pub mod restart;
/// Server-rendered HTML templates.
pub mod templates;
/// Built-in theme metadata.
pub mod theme;
/// Custom theme configuration and CSS generation.
pub mod theme_builder;
/// Official release version checks and manual download links.
pub mod updates;
/// Cryptographic, filesystem, sanitization, and redirect helpers.
pub mod utils;

/// External media tools and the in-process Tor service.
#[expect(
    clippy::redundant_pub_crate,
    reason = "sibling services need crate visibility, while unreachable_pub forbids public items in this private module"
)]
mod detect;
/// Process and console log sinks.
pub mod logging;
/// Request admission and shared application state.
#[expect(
    clippy::redundant_pub_crate,
    reason = "sibling services need crate visibility, while unreachable_pub forbids public items in this private module"
)]
mod middleware;
/// Server entry point and administration commands.
pub mod server;
/// TLS certificate loading and acceptor construction.
#[expect(
    clippy::redundant_pub_crate,
    reason = "sibling services need crate visibility, while unreachable_pub forbids public items in this private module"
)]
mod tls;
/// Background media and maintenance job processing.
#[expect(
    clippy::redundant_pub_crate,
    reason = "sibling services need crate visibility, while unreachable_pub forbids public items in this private module"
)]
mod workers;

use server::handlers;
