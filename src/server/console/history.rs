//! Bounded, monotonic runtime request history, independent of presentation.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Number of measured intervals retained; each spans at least ten seconds.
const HISTORY_CAPACITY: usize = 120;
/// Minimum spacing between observations, including manual refreshes.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);

/// One measured request interval.
#[derive(Clone, Debug)]
pub(in crate::server) struct TrafficSample {
    /// Requests observed in this interval.
    pub requests: u64,
    /// Actual interval duration; refresh delays must not distort rates.
    pub seconds: f64,
}

impl TrafficSample {
    /// Measured request count for one sparkline interval.
    #[must_use]
    pub(in crate::server) const fn spark_value(&self) -> u64 {
        // Integer counts retain exact observations; sparkline heights use
        // requests in the interval rather than fabricated interpolation.
        self.requests
    }
}

/// Fixed-capacity history collected only while the interactive console runs.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::partial_pub_fields,
    reason = "preserve the existing sample snapshot API while keeping the observation baseline private so rate collection retains monotonic interval bookkeeping"
)]
pub(in crate::server) struct TrafficHistory {
    /// Oldest-to-newest measured intervals.
    pub samples: VecDeque<TrafficSample>,
    /// Last counter/time pair used as an interval baseline.
    baseline: Option<(Instant, u64)>,
}

impl TrafficHistory {
    /// Observe a cumulative counter, ignoring rapid manual refreshes.
    pub(in crate::server) fn observe(&mut self, now: Instant, requests: u64) {
        let Some((previous_time, previous_count)) = self.baseline else {
            self.baseline = Some((now, requests));
            return;
        };
        let elapsed = now.saturating_duration_since(previous_time);
        if elapsed < SAMPLE_INTERVAL {
            return;
        }
        if self.samples.len() == HISTORY_CAPACITY {
            let _evicted_sample = self.samples.pop_front();
        }
        self.samples.push_back(TrafficSample {
            requests: requests.saturating_sub(previous_count),
            seconds: elapsed.as_secs_f64(),
        });
        self.baseline = Some((now, requests));
    }

    /// Return measured average and peak requests per second.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "display rates intentionally convert bounded counter sums to floating point"
    )]
    pub(in crate::server) fn rates(&self) -> (f64, f64) {
        let requests = self
            .samples
            .iter()
            .map(|sample| sample.requests)
            .fold(0_u64, u64::saturating_add);
        let seconds: f64 = self.samples.iter().map(|sample| sample.seconds).sum();
        let peak = self
            .samples
            .iter()
            .map(|sample| sample.requests as f64 / sample.seconds)
            .fold(0.0_f64, f64::max);
        (requests as f64 / seconds.max(1.0), peak)
    }
}
