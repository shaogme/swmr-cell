use crate::{Accelerated, BarrierError, Ordering, SwmrCell};
use std::{
    env::var,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
};

struct Tracked {
    value: usize,
    drops: Arc<AtomicUsize>,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Relaxed);
    }
}

#[test]
fn failed_collection_retains_retired_values_and_preserves_watermark() {
    let drops = Arc::new(AtomicUsize::new(0));
    let item = |value| Tracked {
        value,
        drops: drops.clone(),
    };
    let mut cell = SwmrCell::builder()
        .auto_reclaim_threshold(Some(2))
        .build(item(0));
    cell.store(item(1));
    cell.store(item(2));
    let reader = cell.local_reader();
    let guard = reader.pin();
    let dropped_reader = cell.local_reader();
    drop(dropped_reader);

    let watermark = cell.shared.min_active_version.load(Ordering::Relaxed);
    let slots = cell.shared.readers.lock().len();
    let failure = BarrierError::HeavyBarrierFailed(1);
    assert_eq!(
        cell.store_then(item(3), |cell| cell.collect_with(|_| Err(failure))),
        Err(failure)
    );
    assert_eq!(cell.version(), 3);
    assert_eq!(cell.get().value, 3);
    assert_eq!(guard.value, 2);
    assert_eq!(cell.garbage_count(), 3);
    assert_eq!(cell.shared.readers.lock().len(), slots);
    assert_eq!(
        cell.shared.min_active_version.load(Ordering::Relaxed),
        watermark
    );
    assert_eq!(drops.load(Relaxed), 0);

    cell.try_collect().unwrap();
    assert_eq!(cell.garbage_count(), 2);
    assert_eq!(drops.load(Relaxed), 1);
    assert_eq!(guard.value, 2);
}

#[test]
fn retired_values_follow_reader_lifetime_at_writer_shutdown() {
    let drops = Arc::new(AtomicUsize::new(0));
    let item = |value| Tracked {
        value,
        drops: drops.clone(),
    };
    let mut cell = SwmrCell::new(item(0));
    let factory = cell.reader_factory();
    let reader = factory.local_reader();
    let guard = reader.pin();
    cell.store(item(1));

    drop(cell);
    assert_eq!(drops.load(Relaxed), 0);
    assert_eq!(guard.value, 0);
    assert_eq!(factory.local_reader().pin().value, 1);
    drop(guard);
    drop(reader);
    assert_eq!(drops.load(Relaxed), 0);
    drop(factory);
    assert_eq!(drops.load(Relaxed), 2);
}

#[test]
fn accelerated_readers_and_writer_use_the_same_backend() {
    let backend = match Accelerated::try_init() {
        Ok(backend) => backend,
        Err(error) if var("SWMR_REQUIRE_ACCELERATED").as_deref() == Ok("1") => {
            panic!("acceleration required by the test environment: {error}");
        }
        Err(error) => {
            std::eprintln!("skipping accelerated path: {error}");
            return;
        }
    };

    let mut cell = SwmrCell::builder()
        .with_backend(backend)
        .auto_reclaim_threshold(Some(4))
        .build(0usize);
    let factory = cell.reader_factory();
    let start = Barrier::new(3);
    thread::scope(|scope| {
        for _ in 0..2 {
            let factory = factory.clone();
            let start = &start;
            scope.spawn(move || {
                let reader = factory.local_reader();
                start.wait();
                let mut last = 0;
                for _ in 0..2000 {
                    let guard = reader.pin();
                    assert!(*guard >= last);
                    last = *guard;
                }
            });
        }

        start.wait();
        for value in 1..=512 {
            cell.try_store(value).unwrap();
        }
    });
    cell.try_update(|value| value + 1).unwrap();
    cell.try_collect().unwrap();
    assert_eq!(*factory.local_reader().pin(), 513);
    assert_eq!(cell.garbage_count(), 2);
}
