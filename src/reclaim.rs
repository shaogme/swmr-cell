//! Scheduling is writer-local. It never decides whether a value is safe:
//! that still requires the successful barrier and slot scan in `collect_with`.

use core::num::NonZeroUsize;

use crate::AUTO_RECLAIM_THRESHOLD;

/// Writer-side counters. Scan counts saturate; no reader-side accounting.
/// See [`crate::SwmrCell::garbage_count`] for the current backlog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReclaimStats {
    /// Successful heavy barriers followed by a complete slot scan.
    pub scans: usize,
    /// Values removed from the queue, counted before running user destructors.
    /// Does not include drops at shutdown.
    pub reclaimed: usize,
    /// Consecutive successful scans with no eligible values.
    pub consecutive_stalls: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Policy {
    pub threshold: Option<usize>,
    pub max_interval: NonZeroUsize,
    pub batch: NonZeroUsize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            threshold: Some(AUTO_RECLAIM_THRESHOLD),
            max_interval: NonZeroUsize::new(64).unwrap(),
            batch: NonZeroUsize::MAX,
        }
    }
}

pub(super) struct Reclamation {
    pub policy: Policy,
    pub scans: usize,
    pub consecutive_stalls: usize,
    next_scan: usize,
    // A prefix certified by a previous scan can be drained in later batches
    // without another fence. This bound never moves backwards.
    pub before: usize,
}

impl Reclamation {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            scans: 0,
            consecutive_stalls: 0,
            next_scan: 0,
            before: 0,
        }
    }

    #[inline]
    pub fn due(&self, version: usize, retired: usize) -> bool {
        retired > self.policy.threshold.unwrap_or(usize::MAX) && version >= self.next_scan
    }

    pub fn scan_completed(&mut self, version: usize, eligible: bool, automatic: bool) {
        self.scans = self.scans.saturating_add(1);
        if eligible {
            self.consecutive_stalls = 0;
        } else {
            self.consecutive_stalls = self.consecutive_stalls.saturating_add(1);
        }
        // Manual collection is never delayed and does not delay the next
        // automatic attempt. Only a successful, stalled auto scan backs off.
        self.next_scan = if automatic && !eligible {
            let shift = self.consecutive_stalls.min(usize::BITS as usize - 1);
            version.saturating_add((1usize << shift).min(self.policy.max_interval.get()))
        } else {
            0
        };
    }
}
