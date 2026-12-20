//! Server entry point and administration commands.

/// Command-line arguments and administration operations.
pub mod cli;
/// Interactive and plain terminal console.
mod console;
/// Browser and administration HTTP handlers.
#[cfg_attr(
    not(test),
    expect(
        clippy::missing_docs_in_private_items,
        reason = "private request forms and handler details are documented where they need additional context"
    )
)]
pub(crate) mod handlers;
/// Application routing and request policy.
mod http;
/// Listener, worker and shutdown ownership.
mod runtime;
/// Service readiness and traffic counters.
pub(crate) mod status;

pub use console::{
    capabilities::{Mode as ConsoleMode, configure as configure_console},
    cleanup,
};
pub use runtime::run_server;

use std::path::{Path, PathBuf};

/// Return a path's non-empty parent or the current-directory marker.
#[must_use]
fn parent_dir_or_current(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}
