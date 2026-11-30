//! Bounded counters for fuel decisions and settled consumption across one Host's Cells.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crossbeam_utils::CachePadded;

// Bound unpublished settlement events, not elapsed time or fuel units.
const SETTLEMENT_BATCH: u16 = 256;

/// Shared production collector. Clones retain counts after Cells terminate.
/// Independent collectors have independent lifetimes; there is no global owner.
#[derive(Clone, Default)]
pub struct FuelMetrics {
    counters: Arc<FuelCounters>,
}

#[derive(Default)]
struct FuelCounters {
    decisions: CachePadded<[[AtomicU64; 3]; 4]>,
    // CachePadded uses target-dependent alignment estimates. Counting correctness
    // does not depend on those estimates matching every CPU's cache geometry.
    settled: CachePadded<[AtomicU64; 4]>,
}

#[derive(Clone, Copy)]
pub(crate) enum FuelLimitsShape {
    None,
    Lifetime,
    Epoch,
    Both,
}

/// Counts of applied Store decisions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FuelDecisionSnapshot {
    pub grant: u64,
    pub suspend: u64,
    pub exhausted: u64,
}

/// Independently loaded published counters, not a transaction across series.
/// Settled totals can lag live Stores, including idle Stores. They are exact
/// after all relevant writers flush or complete destruction, modulo 2^64.
/// Unsettled termination tails are excluded. Exits without Rust destruction
/// can lose pending values.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FuelSnapshot {
    /// Decisions in Stores with no finite ceiling.
    pub scheduled: FuelDecisionSnapshot,
    /// Decisions in Stores with at least one finite ceiling.
    pub oneshot: FuelDecisionSnapshot,
    /// Physical fuel accounted for at authoritative scheduled settlement boundaries.
    /// Excludes consumption left unsettled at termination.
    pub scheduled_settled_units: u64,
    /// Exact physical spend for Stores with any finite ceiling.
    /// Includes reserve overshoot. Saturating ledger debits can be smaller.
    pub oneshot_settled_units: u64,
}

/// Published activity for Stores with the same finite dimensions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FuelLimitBucket {
    pub decisions: FuelDecisionSnapshot,
    pub settled_units: u64,
}

/// One sample of the four effective Store authority shapes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FuelSnapshotByLimits {
    pub none: FuelLimitBucket,
    pub lifetime: FuelLimitBucket,
    pub epoch: FuelLimitBucket,
    pub both: FuelLimitBucket,
}

impl FuelSnapshotByLimits {
    /// Fold finite shapes into the historical oneshot bucket, modulo 2^64.
    pub fn by_policy(&self) -> FuelSnapshot {
        let mut snapshot = FuelSnapshot {
            scheduled: self.none.decisions,
            scheduled_settled_units: self.none.settled_units,
            ..FuelSnapshot::default()
        };
        for bucket in [self.lifetime, self.epoch, self.both] {
            let counts = &mut snapshot.oneshot;
            counts.grant = counts.grant.wrapping_add(bucket.decisions.grant);
            counts.suspend = counts.suspend.wrapping_add(bucket.decisions.suspend);
            counts.exhausted = counts.exhausted.wrapping_add(bucket.decisions.exhausted);
            snapshot.oneshot_settled_units = snapshot
                .oneshot_settled_units
                .wrapping_add(bucket.settled_units);
        }
        snapshot
    }
}

impl FuelMetrics {
    /// Create a unique pending-counter owner for one Store. Moving the owner
    /// transfers its pending values; cloning the collector never copies them.
    pub(crate) fn writer(&self) -> FuelMetricsWriter {
        FuelMetricsWriter {
            metrics: self.clone(),
            pending: [0; 4],
            settlements: 0,
        }
    }

    pub fn snapshot(&self) -> FuelSnapshot {
        self.snapshot_by_limits().by_policy()
    }

    /// Sample each counter once. Call `by_policy` on this sample for the legacy totals.
    pub fn snapshot_by_limits(&self) -> FuelSnapshotByLimits {
        let bucket = |shape: FuelLimitsShape| {
            let index = shape as usize;
            FuelLimitBucket {
                decisions: FuelDecisionSnapshot {
                    grant: self.counters.decisions[index][0].load(Ordering::Relaxed),
                    suspend: self.counters.decisions[index][1].load(Ordering::Relaxed),
                    exhausted: self.counters.decisions[index][2].load(Ordering::Relaxed),
                },
                settled_units: self.counters.settled[index].load(Ordering::Relaxed),
            }
        };
        FuelSnapshotByLimits {
            none: bucket(FuelLimitsShape::None),
            lifetime: bucket(FuelLimitsShape::Lifetime),
            epoch: bucket(FuelLimitsShape::Epoch),
            both: bucket(FuelLimitsShape::Both),
        }
    }
}

/// Exclusive Store-owned pending values. Deliberately neither Clone nor Copy.
/// Drop publishes committed settlements but never settles remaining guest fuel.
pub(crate) struct FuelMetricsWriter {
    metrics: FuelMetrics,
    pending: [u64; 4],
    settlements: u16,
}

impl FuelMetricsWriter {
    pub(crate) fn record_grant(&self, shape: FuelLimitsShape) {
        self.metrics.counters.decisions[shape as usize][0].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_suspend(&self, shape: FuelLimitsShape) {
        self.metrics.counters.decisions[shape as usize][1].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_exhausted(&self, shape: FuelLimitsShape) {
        self.metrics.counters.decisions[shape as usize][2].fetch_add(1, Ordering::Relaxed);
    }

    /// Record every authoritative settlement, including zero deltas. Between
    /// publications this touches only ordinary integers owned by the Store.
    #[inline]
    pub(crate) fn record_settled(&mut self, shape: FuelLimitsShape, consumed: u64) {
        let pending = &mut self.pending[shape as usize];
        *pending = pending.wrapping_add(consumed);
        self.settlements += 1;
        if self.settlements == SETTLEMENT_BATCH {
            self.flush();
        }
    }

    /// Publish under exclusive ownership, without awaits or fallible work.
    /// Clearing first makes subsequent explicit flushes and Drop no-ops.
    #[cold]
    pub(crate) fn flush(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.settlements = 0;
        for (counter, amount) in self.metrics.counters.settled.iter().zip(pending) {
            if amount != 0 {
                counter.fetch_add(amount, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for FuelMetricsWriter {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn store_local_settlement_waits_for_publication_and_drop_flushes() {
        let metrics = FuelMetrics::default();
        let mut writer = metrics.writer();
        writer.record_settled(FuelLimitsShape::None, 7);
        assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
        drop(writer);
        assert_eq!(metrics.snapshot().scheduled_settled_units, 7);
    }

    #[test]
    fn threshold_publishes_exact_policy_totals_and_counts_zero_deltas() {
        let metrics = FuelMetrics::default();
        let mut writer = metrics.writer();
        writer.record_settled(FuelLimitsShape::None, 7);
        writer.record_settled(FuelLimitsShape::Both, 11);
        for _ in 2..255 {
            writer.record_settled(FuelLimitsShape::None, 0);
        }
        assert_eq!(metrics.snapshot(), FuelSnapshot::default());
        writer.record_settled(FuelLimitsShape::Both, 0);
        let published = metrics.snapshot();
        assert_eq!(published.scheduled_settled_units, 7);
        assert_eq!(published.oneshot_settled_units, 11);
        writer.record_settled(FuelLimitsShape::None, 13);
        assert_eq!(metrics.snapshot(), published);
        drop(writer);
        assert_eq!(metrics.snapshot().scheduled_settled_units, 20);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 11);
    }

    #[test]
    fn explicit_flush_resets_threshold_and_drop_does_not_duplicate() {
        let metrics = FuelMetrics::default();
        let mut writer = metrics.writer();
        for _ in 0..255 {
            writer.record_settled(FuelLimitsShape::None, 1);
        }
        writer.flush();
        writer.flush();
        assert_eq!(metrics.snapshot().scheduled_settled_units, 255);
        for _ in 0..255 {
            writer.record_settled(FuelLimitsShape::Both, 1);
        }
        assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
        writer.record_settled(FuelLimitsShape::Both, 1);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 256);
        let published = metrics.snapshot();
        drop(writer);
        assert_eq!(metrics.snapshot(), published);
    }

    #[test]
    fn moved_writer_retains_pending_ownership_and_collector_lifetime() {
        let metrics = FuelMetrics::default();
        let retained = metrics.clone();
        let independent = FuelMetrics::default();
        let mut writer = metrics.writer();
        writer.record_settled(FuelLimitsShape::None, 17);
        drop(metrics);
        let mut writer = std::thread::spawn(move || {
            writer.record_settled(FuelLimitsShape::Both, 23);
            writer
        })
        .join()
        .unwrap();
        assert_eq!(retained.snapshot(), FuelSnapshot::default());
        writer.record_settled(FuelLimitsShape::None, 5);
        std::thread::spawn(move || drop(writer)).join().unwrap();
        assert_eq!(retained.snapshot().scheduled_settled_units, 22);
        assert_eq!(retained.snapshot().oneshot_settled_units, 23);
        assert_eq!(independent.snapshot(), FuelSnapshot::default());
    }

    #[test]
    fn colliding_publications_and_concurrent_snapshots_retain_exact_totals() {
        let metrics = FuelMetrics::default();
        let barrier = Barrier::new(5);
        let mut snapshots = Vec::new();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let mut writer = metrics.writer();
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..1001 {
                        writer.record_settled(FuelLimitsShape::None, 7);
                        writer.record_settled(FuelLimitsShape::Both, 11);
                        writer.record_grant(FuelLimitsShape::None);
                    }
                    // Scope join establishes actual destruction, not only quiescence.
                });
            }
            barrier.wait();
            for _ in 0..128 {
                snapshots.push(metrics.snapshot());
            }
        });
        for pair in snapshots.windows(2) {
            assert!(pair[0].scheduled_settled_units <= pair[1].scheduled_settled_units);
            assert!(pair[0].oneshot_settled_units <= pair[1].oneshot_settled_units);
            assert!(pair[0].scheduled.grant <= pair[1].scheduled.grant);
        }
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.scheduled_settled_units, 28_028);
        assert_eq!(snapshot.oneshot_settled_units, 44_044);
        assert_eq!(snapshot.scheduled.grant, 4_004);
        assert_eq!(snapshot.scheduled.suspend, 0);
        assert_eq!(snapshot.scheduled.exhausted, 0);
        assert_eq!(snapshot.oneshot, FuelDecisionSnapshot::default());
    }

    #[test]
    fn projecting_finite_shapes_wraps_each_counter_independently() {
        let counters = FuelSnapshotByLimits {
            lifetime: FuelLimitBucket {
                decisions: FuelDecisionSnapshot {
                    grant: u64::MAX,
                    suspend: 2,
                    exhausted: 3,
                },
                settled_units: 3,
            },
            epoch: FuelLimitBucket {
                decisions: FuelDecisionSnapshot {
                    grant: 4,
                    suspend: u64::MAX,
                    exhausted: 5,
                },
                settled_units: u64::MAX,
            },
            both: FuelLimitBucket {
                decisions: FuelDecisionSnapshot {
                    grant: 5,
                    suspend: 6,
                    exhausted: u64::MAX,
                },
                settled_units: 4,
            },
            ..Default::default()
        };
        let snapshot = counters.by_policy();
        assert_eq!(
            snapshot.oneshot,
            FuelDecisionSnapshot {
                grant: 8,
                suspend: 7,
                exhausted: 7
            }
        );
        assert_eq!(snapshot.oneshot_settled_units, 6);
        assert_eq!(snapshot.scheduled, FuelDecisionSnapshot::default());
        assert_eq!(snapshot.scheduled_settled_units, 0);
    }

    #[test]
    fn local_and_published_counter_wrap_preserves_modular_totals() {
        let metrics = FuelMetrics::default();
        let mut first = metrics.writer();
        let mut second = metrics.writer();
        first.record_settled(FuelLimitsShape::None, u64::MAX - 3);
        first.record_settled(FuelLimitsShape::None, 7);
        first.flush();
        assert_eq!(metrics.snapshot().scheduled_settled_units, 3);
        second.record_settled(FuelLimitsShape::None, u64::MAX);
        second.flush();
        assert_eq!(metrics.snapshot().scheduled_settled_units, 2);
        first.record_settled(FuelLimitsShape::Both, u64::MAX);
        first.record_settled(FuelLimitsShape::Both, 1);
        // A wrapped zero sum must still reset the settlement-event count.
        first.flush();
        for _ in 0..255 {
            first.record_settled(FuelLimitsShape::Both, 1);
        }
        assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
        first.record_settled(FuelLimitsShape::Both, 1);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 256);
        drop(first);
        drop(second);
        assert_eq!(metrics.snapshot().scheduled_settled_units, 2);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 256);
    }
}
