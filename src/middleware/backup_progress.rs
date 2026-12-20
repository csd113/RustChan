/// Phase codes stored in `BackupProgress::phase`.
pub(crate) mod backup_phase {
    /// No backup operation is running.
    pub(crate) const IDLE: u64 = 0;
    /// The database snapshot is being created.
    pub(crate) const SNAPSHOT_DB: u64 = 1;
    /// Files are being counted before compression.
    pub(crate) const COUNT_FILES: u64 = 2;
    /// Backup contents are being compressed.
    pub(crate) const COMPRESS: u64 = 3;
    /// The backup operation completed.
    pub(crate) const DONE: u64 = 5;
}

/// Shared atomic progress state for backup operations.
#[derive(Debug)]
pub(crate) struct BackupProgress {
    /// Last automatic full-backup outcome and monotonic finish time in this process.
    pub automatic_outcome: parking_lot::Mutex<Option<(bool, std::time::Instant)>>,
    /// Current backup phase code.
    pub phase: std::sync::atomic::AtomicU64,
    /// Number of files processed so far.
    pub files_done: std::sync::atomic::AtomicU64,
    /// Total number of files to process.
    pub files_total: std::sync::atomic::AtomicU64,
    /// Number of bytes processed so far.
    pub bytes_done: std::sync::atomic::AtomicU64,
    /// Total number of bytes to process.
    pub bytes_total: std::sync::atomic::AtomicU64,
}

impl BackupProgress {
    /// Creates idle backup progress with all counters set to zero.
    #[must_use]
    pub(crate) const fn new() -> Self {
        use std::sync::atomic::AtomicU64;
        Self {
            automatic_outcome: parking_lot::Mutex::new(None),
            phase: AtomicU64::new(backup_phase::IDLE),
            files_done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
        }
    }

    /// Clears all counters and publishes a new backup phase.
    pub(crate) fn reset(&self, phase: u64) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        self.files_done.store(0, Relaxed);
        self.files_total.store(0, Relaxed);
        self.bytes_done.store(0, Relaxed);
        self.bytes_total.store(0, Relaxed);
        self.phase.store(phase, Release);
    }
}

impl Default for BackupProgress {
    fn default() -> Self {
        Self::new()
    }
}
