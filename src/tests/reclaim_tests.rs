use crate::{BarrierError, INACTIVE_VERSION, Ordering, Portable, SwmrCell, WriteRejection};
use core::{cell::Cell, num::NonZeroUsize};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    vec::Vec,
};

#[test]
fn last_version_is_usable_and_exhaustion_is_pre_commit() {
    // Start with a synthetic offset, never enumerate generations or use an
    // invalid active version. The final valid write follows the normal path.
    let mut cell = SwmrCell::new(10);
    let reader = cell.local_reader();
    cell.shared
        .global_version
        .store(INACTIVE_VERSION - 2, Ordering::Release);
    cell.try_reserve_write(3).unwrap().try_store(11).unwrap();
    cell.collect();
    let guard = reader.pin();
    assert_eq!(guard.version(), INACTIVE_VERSION - 1);
    assert_eq!(*guard, 11);
    let snapshot = |cell: &SwmrCell<i32>| {
        (
            cell.shared.ptr.load(Ordering::Acquire),
            cell.version(),
            cell.garbage_count(),
            cell.previous().copied(),
            cell.shared.reclaim_before.load(Ordering::Acquire),
            cell.reclaim_stats(),
        )
    };
    let before = snapshot(&cell);
    assert!(matches!(
        cell.try_reserve_write(usize::MAX),
        Err(WriteRejection::VersionExhausted)
    ));
    let called = Cell::new(false);
    let result = catch_unwind(AssertUnwindSafe(|| {
        cell.update(|_| {
            called.set(true);
            12
        });
    }));
    assert!(result.is_err());
    assert!(!called.get());
    assert!(catch_unwind(AssertUnwindSafe(|| cell.store(12))).is_err());
    assert_eq!(snapshot(&cell), before);
    assert_eq!(*guard, 11);
}

#[test]
fn checked_pin_increment_is_shared_and_leaves_registration_unchanged() {
    let cell = SwmrCell::new(5);
    let reader = cell.local_reader();
    let g = reader.pin();
    // Simulate a full counter without leaking any real guards.
    reader.pin_count.set(usize::MAX);
    assert!(catch_unwind(AssertUnwindSafe(|| reader.pin())).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| g.clone())).is_err());
    assert_eq!(reader.pin_count.get(), usize::MAX);
    assert_eq!(reader.slot.active_version.load(Relaxed), 0);
    reader.pin_count.set(1);
    drop(g);
    assert_eq!(reader.slot.active_version.load(Relaxed), INACTIVE_VERSION);
}

#[test]
fn mixed_guards_only_clear_the_slot_after_the_last_drop() {
    let mut cell = SwmrCell::new(0);
    let reader = cell.local_reader();
    let outer = reader.pin();
    cell.store(1);
    let nested = reader.pin();
    let sibling = outer.clone();
    let last = nested.clone();
    assert_eq!((*outer, *nested, *sibling, *last), (0, 1, 0, 1));
    assert_eq!(last.version(), sibling.version());
    drop((nested, outer, sibling));
    for n in 2..6 {
        cell.store(n);
    }
    cell.collect();
    assert_eq!(cell.garbage_count(), 5);
    assert_eq!(*last, 1);
    assert_eq!(reader.slot.active_version.load(Relaxed), 0);
    drop(last);
    assert_eq!(reader.slot.active_version.load(Relaxed), INACTIVE_VERSION);
    cell.collect();
    assert_eq!(cell.garbage_count(), 2);
}

#[test]
fn admission_is_exclusive_and_does_not_run_an_update_or_move_input_on_rejection() {
    let mut cell = SwmrCell::new(0);
    let reader = cell.local_reader();
    let guard = reader.pin();
    let _ = cell.try_reserve_write(3).unwrap();
    assert_eq!(cell.version(), 0);
    for _ in 0..3 {
        cell.try_reserve_write(3)
            .unwrap()
            .try_update(|old| old + 1)
            .unwrap();
    }
    assert!(matches!(
        cell.try_reserve_write(3),
        Err(WriteRejection::BacklogFull)
    ));
    cell.collect();
    assert!(matches!(
        cell.try_reserve_write(3),
        Err(WriteRejection::BacklogFull)
    ));
    assert_eq!((*guard, *cell.get(), cell.garbage_count()), (0, 3, 3));
    drop(guard);
    cell.collect();
    cell.try_reserve_write(3).unwrap().try_store(4).unwrap();
    assert_eq!(cell.previous(), Some(&3));
    assert_eq!(cell.garbage_count(), 3);
}

#[test]
fn backoff_is_bounded_and_manual_collection_is_immediate() {
    let mut cell = SwmrCell::builder()
        .auto_reclaim_threshold(Some(4))
        .max_reclaim_interval(NonZeroUsize::new(4).unwrap())
        .with_backend(Portable)
        .build(0);
    let reader = cell.local_reader();
    let guard = reader.pin();
    let mut scans = Vec::new();
    for v in 1..=15 {
        let before = cell.reclaim_stats();
        cell.store(v);
        if before != cell.reclaim_stats() {
            scans.push(v);
        }
    }
    assert_eq!(scans, [5, 7, 11, 15]);
    assert_eq!(cell.reclaim_stats().consecutive_stalls, 4);
    drop(guard);
    for v in 16..=19 {
        cell.store(v);
    }
    assert_eq!(cell.garbage_count(), 2);
    assert_eq!(cell.reclaim_stats().reclaimed, 17);
    assert_eq!(cell.reclaim_stats().consecutive_stalls, 0);
    let guard = reader.pin();
    for v in 20..=30 {
        cell.store(v);
    }
    drop(guard);
    let before = cell.reclaim_stats().scans;
    cell.collect();
    assert_eq!(cell.reclaim_stats().scans, before + 1);
    assert_eq!(cell.garbage_count(), 2);
    assert_eq!(cell.previous(), Some(&29));
}

#[test]
fn default_slow_reader_scan_count_and_eager_reference() {
    for (interval, expected) in [(None, 68), (Some(NonZeroUsize::MIN), 4080)] {
        let mut builder = SwmrCell::builder();
        if let Some(limit) = interval {
            builder = builder.max_reclaim_interval(limit);
        }
        let mut cell = builder.build(0);
        let reader = cell.local_reader();
        let guard = reader.pin();
        for n in 1..=4096 {
            cell.store(n);
        }
        assert_eq!(cell.garbage_count(), 4096);
        assert_eq!(cell.reclaim_stats().scans, expected);
        assert_eq!(cell.reclaim_stats().reclaimed, 0);
        assert_eq!(*guard, 0);
        drop(guard);
        cell.collect();
        assert_eq!(cell.garbage_count(), 2);
    }
}

#[test]
fn batch_limit_reuses_certified_prefix_but_manual_failure_drains_nothing() {
    let mut cell = SwmrCell::builder()
        .auto_reclaim_threshold(Some(8))
        .auto_reclaim_batch(NonZeroUsize::new(2).unwrap())
        .build(0);
    for n in 1..=9 {
        cell.store(n);
    }
    assert_eq!(cell.reclaim_stats().scans, 1);
    assert_eq!(cell.reclaim_stats().reclaimed, 2);
    let before = cell.reclaim_stats();
    assert!(
        cell.collect_with(|_| Err(BarrierError::HeavyBarrierFailed(1)), false)
            .is_err()
    );
    assert_eq!(cell.reclaim_stats(), before);
    assert_eq!(cell.garbage_count(), 7);
    cell.store(10);
    cell.store(11);
    assert_eq!(cell.reclaim_stats().reclaimed, 4);
    assert_eq!(cell.reclaim_stats().scans, 1);
    assert_eq!(cell.previous(), Some(&10));
    cell.collect();
    assert_eq!(cell.reclaim_stats().reclaimed, 9);
    assert_eq!(cell.garbage_count(), 2);
}

#[test]
fn failed_automatic_collection_is_not_a_successful_stall_or_a_failed_write() {
    let mut cell = SwmrCell::builder().auto_reclaim_threshold(Some(2)).build(0);
    cell.store(1);
    cell.store(2);
    let mut calls = 0;
    let error = BarrierError::HeavyBarrierFailed(5);
    let result = cell.reserve_write().update_with(
        |v| {
            calls += 1;
            v + 1
        },
        |_| Err(error),
    );
    assert_eq!(result, Err(error));
    assert_eq!(*cell.get(), 3);
    assert_eq!(cell.reclaim_stats().scans, 0);
    assert_eq!(cell.reclaim_stats().consecutive_stalls, 0);
    cell.try_collect().unwrap();
    assert_eq!(cell.garbage_count(), 2);
    assert_eq!(calls, 1);
    assert_eq!(cell.reclaim_stats().reclaimed, 1);
}

#[test]
fn registry_prunes_without_writes_and_after_writer_shutdown() {
    let cell = SwmrCell::builder().auto_reclaim_threshold(None).build(42);
    let factory = cell.reader_factory();
    let reader = factory.local_reader();
    let guard = reader.pin();
    let churn = || {
        for _ in 0..140 {
            drop(reader.clone());
            drop(factory.local_reader().into_swmr());
            let slots = factory.shared.readers.lock();
            assert!(slots.slots.len() <= 65);
        }
        assert_eq!(factory.shared.reclaim_before.load(Relaxed), 0);
        assert_eq!(*guard, 42);
    };
    churn();
    assert_eq!(cell.reclaim_stats().scans, 0);
    drop(cell);
    churn();
}

#[test]
fn registration_and_writer_handoff_preserve_guards() {
    let mut cell = SwmrCell::new(0);
    let factory = cell.reader_factory();
    let reader = cell.local_reader();
    let guard = reader.pin();
    cell.store(1);
    let mut cell = thread::scope(|scope| {
        scope.spawn(move || {
            for _ in 0..512 {
                assert!(*factory.local_reader().pin() >= 1);
            }
        });
        scope
            .spawn(move || {
                for i in 2..=512 {
                    cell.store(i);
                    if i % 17 == 0 {
                        cell.collect();
                    }
                }
                cell
            })
            .join()
            .unwrap()
    });
    assert_eq!(cell.garbage_count(), 512);
    assert_eq!(*guard, 0);
    assert_eq!(*reader.pin(), 512);
    drop(guard);
    cell.collect();
    assert_eq!(cell.garbage_count(), 2);
    assert_eq!(cell.shared.readers.lock().slots.len(), 1);
}

#[test]
fn zero_sized_values_drop_once_per_publication() {
    static DROPS: AtomicUsize = AtomicUsize::new(0);
    struct Z;
    impl Drop for Z {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Relaxed);
        }
    }
    let mut cell = SwmrCell::new(Z);
    let reader = cell.local_reader();
    let guard = reader.pin();
    for _ in 0..6 {
        cell.store(Z);
    }
    cell.collect();
    assert_eq!(DROPS.load(Relaxed), 0);
    drop(guard);
    cell.collect();
    assert_eq!(DROPS.load(Relaxed), 4);
    drop((cell, reader));
    assert_eq!(DROPS.load(Relaxed), 7);
}

#[test]
fn unwinding_destructor_leaves_the_rest_owned_and_recoverable() {
    struct Item(usize, Arc<[AtomicUsize; 6]>);
    impl Drop for Item {
        fn drop(&mut self) {
            assert_eq!(self.1[self.0].fetch_add(1, Relaxed), 0);
            assert_ne!(self.0, 1, "simulated destructor failure");
        }
    }
    let drops = Arc::new(core::array::from_fn(|_| AtomicUsize::new(0)));
    let mut cell = SwmrCell::new(Item(0, drops.clone()));
    for n in 1..=5 {
        cell.store(Item(n, drops.clone()));
    }
    assert!(catch_unwind(AssertUnwindSafe(|| cell.collect())).is_err());
    assert_eq!(cell.garbage_count(), 3);
    assert_eq!(cell.reclaim_stats().reclaimed, 2);
    assert_eq!(cell.get().0, 5);
    cell.collect();
    assert_eq!(cell.garbage_count(), 2);
    drop(cell);
    assert!(drops.iter().all(|n| n.load(Relaxed) == 1));
}

#[test]
fn registration_prunes_a_burst_only_when_maintenance_runs() {
    let cell = SwmrCell::new(7);
    let factory = cell.reader_factory();
    let current = factory.local_reader();
    let guard = current.pin();
    let burst: Vec<_> = (0..256).map(|_| factory.local_reader()).collect();
    drop(burst);
    drop(cell);
    // No background work while idle. Further registrations make bounded
    // progress even though the writer is gone.
    assert_eq!(factory.shared.readers.lock().slots.len(), 257);
    for _ in 0..128 {
        drop(factory.local_reader());
    }
    let registry = factory.shared.readers.lock();
    assert!(registry.slots.len() <= 64);
    assert!(
        registry
            .slots
            .iter()
            .any(|slot| Arc::ptr_eq(slot, &current.slot))
    );
    assert_eq!(*guard, 7);
}

#[test]
fn update_unwind_never_publishes() {
    let mut cell = SwmrCell::new(41);
    let before = cell.reclaim_stats();
    let mut calls = 0;
    let result = catch_unwind(AssertUnwindSafe(|| {
        cell.update(|_| {
            calls += 1;
            panic!("user closure failed")
        });
    }));
    assert!(result.is_err());
    assert_eq!(calls, 1);
    assert_eq!(
        (*cell.get(), cell.version(), cell.garbage_count()),
        (41, 0, 0)
    );
    assert_eq!(cell.reclaim_stats(), before);
    cell.update(|n| n + 1);
    assert_eq!(*cell.get(), 42);
}
