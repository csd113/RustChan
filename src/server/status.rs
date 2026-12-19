//! Runtime state shared by the service supervisor, HTTP layer and console.

use crate::db::DbPool;
use dashmap::DashMap;
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Instant;

/// Application admission and independently advertised onion endpoint.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "middleware stores this internal status without publishing the server's counters"
)]
pub(crate) struct ServiceStatus {
    /// Published only after listener setup and the database probe.
    ready: Arc<AtomicBool>,
    /// An address is not evidence of external reachability.
    pub(crate) onion_address: Arc<tokio::sync::RwLock<Option<String>>>,
}

impl ServiceStatus {
    /// Open request admission after a successful startup probe.
    pub(super) fn mark_ready(&self, pool: &DbPool) -> anyhow::Result<()> {
        {
            let conn = pool.get()?;
            crate::db::database_ready_probe(&conn)?;
        }
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Read the startup latch. Shutdown and maintenance use separate gates.
    pub(super) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

/// Total HTTP requests handled since startup.
pub(super) static REQUEST_COUNT: AtomicU64 = AtomicU64::new(0);
/// Requests currently being processed (in-flight).
///
/// `ScopedDecrement` guards prevent leaks when request futures are cancelled.
pub(super) static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
/// Multipart file uploads currently in progress.
pub(super) static ACTIVE_UPLOADS: AtomicU64 = AtomicU64::new(0);
/// Recently active client IPs (last ~5 min); maps SHA-256(IP) → last-seen Instant.
/// Only hashed addresses are retained for the online count.
pub(super) static ACTIVE_IPS: LazyLock<DashMap<String, Instant>> = LazyLock::new(DashMap::new);
