# SWMR-Cell: Version-Based Single-Writer Multi-Reader Cell

[![Crates.io](https://img.shields.io/crates/v/swmr-cell)](https://crates.io/crates/swmr-cell)
[![Documentation](https://docs.rs/swmr-cell/badge.svg)](https://docs.rs/swmr-cell)
[![License](https://img.shields.io/crates/l/swmr-cell)](LICENSE-MIT)

[中文文档](./README_CN.md)

A versioned cell for one writer and multiple readers. After reader registration, `pin()` takes no lock, but its validation can retry during concurrent writes and collection. Reader registration and writer-side reclamation may take locks.

Each guard borrows a snapshot until it is dropped. The writer retires old values and reclaims them once no active reader can still observe them. A reader or reader factory can outlive the writer; any remaining retired values are then retained until the last shared handle is dropped.

## Usage

Add `swmr-cell` to your `Cargo.toml`:

```toml
[dependencies]
swmr-cell = "0.4"
```

### Select a barrier backend

`SwmrCell<T, B = Portable>` uses the same concrete backend for the writer, reader factories, readers, and guards. `SwmrCell::new(value)` uses `Portable`, which needs no OS support and retains the infallible `store`, `update`, and `collect` methods.

For a read-heavy workload, probe for an accelerated backend before sharing the cell:

```rust
use swmr_cell::{Accelerated, BarrierError, SwmrCell};

fn run() -> Result<(), BarrierError> {
    let backend = Accelerated::try_init()?;
    let mut cell = SwmrCell::builder()
        .with_backend(backend)
        .auto_reclaim_threshold(Some(128))
        .build(42);
    let reader = cell.local_reader();
    assert_eq!(*reader.pin(), 42);

    cell.try_store(43)?;
    cell.try_collect()?;
    Ok(())
}
```

`SwmrCell::try_new_accelerated(value)` is the short form with default settings. If you want automatic fallback without consuming the initial value on a failed probe, match on `Accelerated::try_init()` first: call a generic startup function with the returned backend on success and with `Portable` on failure. Keep the concrete reader type inside the worker or batch so that `pin()` does not dispatch on the backend. An enum facade used for individual reads still needs to dispatch on each call.

**Writer errors:** `try_collect()` does not reclaim any values or move the reclamation watermark if the heavy barrier fails. If automatic collection fails during `try_store()` or `try_update()`, the write has already committed. Retry collection, not the write. The backend does not change while readers exist.

**Migrating from 0.3:** old `SwmrCell<T, false>` becomes `SwmrCell<T>` (or `SwmrCell<T, Portable>`). Replace `SwmrCell<T, true>` and `.read_preferred()` with `Accelerated` and explicit initialization. Public reader and guard types now take the same backend type. `Default` and `From<T>` construct only portable cells.

### no_std Support

To use `swmr-cell` in a `no_std` environment, disable the default features and enable the `spin` feature. Note that this crate relies on `alloc`, so a global allocator must be available.

```toml
[dependencies]
swmr-cell = { version = "0.4", default-features = false, features = ["spin"] }
```

### Basic Example

```rust
use swmr_cell::SwmrCell;

// 1. Create a new SWMR cell with an initial value
let mut cell = SwmrCell::new(42i32);

// 2. Create a local reader for this thread (each thread needs its own local reader)
let local = cell.local_reader();

// 3. Pin and read the value
// The guard provides a snapshot of the value at the moment of pinning
let guard = local.pin();
assert_eq!(*guard, 42);
drop(guard); // Reader is no longer accessing the data

// 4. Writer updates the value
// This creates a new version; old version is retired
cell.store(100i32);

// 5. Read the new value
let guard = local.pin();
assert_eq!(*guard, 100);
```

### Threaded Example

```rust
use swmr_cell::SwmrCell;
use std::thread;

fn main() {
    let mut cell = SwmrCell::new(0);
    
    let mut reader_handles = vec![];
    
    for i in 0..3 {
        // Create a LocalReader for each thread
        let local = cell.local_reader();
        
        let handle = thread::spawn(move || {
            loop {
                let guard = local.pin();
                let val = *guard;
                println!("Reader {} saw: {}", i, val);
                if val == 10 { break; }
                drop(guard); // unpin before sleeping or doing other work
                thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        reader_handles.push(handle);
    }
    
    // Writer updates values
    for i in 1..=10 {
        cell.store(i);
        thread::sleep(std::time::Duration::from_millis(20));
    }
    
    for h in reader_handles {
        h.join().unwrap();
    }
}
```

### Using `SwmrReaderFactory` for Shared Reader Creation

If you need to distribute the ability to create readers to multiple threads (e.g., in a thread pool where threads are dynamic), you can use `SwmrReaderFactory`. Unlike `LocalReader`, `SwmrReaderFactory` can be shared across threads when `T: Send + Sync`; it is also `Clone`.

```rust
use swmr_cell::SwmrCell;
use std::thread;

let mut cell = SwmrCell::new(0);

// Create a SwmrReaderFactory that can be shared
let reader_factory = cell.reader_factory();

for i in 0..3 {
    // Clone the factory for each thread
    let factory = reader_factory.clone();
    
    thread::spawn(move || {
        // Create a LocalReader on the thread using the factory
        let local = factory.local_reader();
        
        // ... use local reader ...
    });
}
```

You can also obtain a `SwmrReaderFactory` from an existing `LocalReader` if you need to pass the capability to another thread:

```rust
// 1. Share: Create a SwmrReaderFactory from a LocalReader
let local_reader = cell.local_reader();
let factory = local_reader.reader_factory(); 
thread::spawn(move || {
    let local = factory.local_reader();
    // ...
});

// 2. Convert: Consume LocalReader to get SwmrReaderFactory
let local_reader = cell.local_reader();
let factory = local_reader.into_swmr(); // Consumes local_reader
thread::spawn(move || {
    let local = factory.local_reader();
    // ...
});
```

### Writer Utilities

`SwmrCell` provides several utilities for the writer:

```rust
let mut cell = SwmrCell::new(10);

// Update value using a closure
cell.update(|v| v + 5);
assert_eq!(*cell.get(), 15);

// Access the previous (retired) value
// Useful for rollback or comparison
assert_eq!(cell.previous(), Some(&10));
```

## Configuration

You can customize the garbage collection behavior using `SwmrCell::builder()`:

```rust
use swmr_cell::SwmrCell;

let mut cell = SwmrCell::builder()
    .auto_reclaim_threshold(Some(128)) // When the queue exceeds 128 (default: 16)
    .max_reclaim_interval(16.try_into().unwrap()) // Retry within 16 more writes
    .auto_reclaim_batch(32.try_into().unwrap())   // Up to 32 destructors per write
    // .auto_reclaim_threshold(None)   // Disable automatic GC
    .build(0);
```

- The queue must **exceed** the threshold. After an automatic scan finds no eligible values, retry after 2, 4, 8, … further publications, capped at 64 by default. Set `max_reclaim_interval` to 1 for the eager 0.4.0 behavior. A failed barrier is an error, not a stalled scan. Manual `try_collect()` always scans immediately.
- `auto_reclaim_batch` limits how many eligible values one write can destroy (default unlimited). A later write may continue a previously certified prefix without another barrier. A limit of one cannot drain a growing queue. The limit does not apply to manual collection or shutdown and cannot bound the runtime of a destructor.
- `garbage_count()` reports backlog; `reclaim_stats()` reports successful scans, retirements reclaimed and consecutive stalled scans. Long pins can still retain arbitrarily many values. Fewer scans do not cap memory.

### Before and after commit

`try_update(FnOnce(&T) -> T)` runs the closure once, not as a fallible business operation. A panic in the closure occurs before publication. A returned `BarrierError` from an automatic collection occurs **after** publication; retry only `try_collect()`. An unwinding destructor can also interrupt collection after publication.

Version 0 is the initial value; `usize::MAX` is reserved for inactive slots. At `usize::MAX - 1`, further direct writes panic before publishing or running an update closure. This can matter on 32-bit platforms. For recoverable admission, check a one-use permit first:

```rust
use swmr_cell::{SwmrCell, WriteRejection};

let mut cell = SwmrCell::new(String::new());
let input = String::from("next");
match cell.try_reserve_write(256) {
    Err(WriteRejection::VersionExhausted) => { /* replace the cell; still own input */ }
    Err(WriteRejection::BacklogFull) => { /* release pins and collect; still own input */ }
    Ok(permit) => permit.try_store(input).unwrap(), // portable
}
```

This exclusive permit checks the version and retirement budget, not allocator capacity. Use it **for every write** to enforce a backlog bound in objects, not bytes. Allow at least three because the two newest retirements are retained. Use `usize::MAX` for the version check alone. Dropping a permit without writing changes nothing.

## Snapshots and reclamation

1. A guard fixes object identity, not interior mutability. `guard.version()` is a **protection lower bound**, not an exact ID. The pointer and version are loaded separately. A nested `pin()` can see a newer pointer with the old bound; `guard.clone()` keeps the original pointer. Store a business sequence in the immutable payload if it must match exactly. Nesting overflow panics before changing the count.
2. A single writer publishes the pointer before the new version. Readers announce a version before the light barrier, validate the watermark and then capture a pointer. The writer scans after a successful paired heavy barrier. The certified prefix excludes every version at or above the lowest active version or the current version minus two (saturating). The post-scan watermark is not a substitute for the barrier pair.
3. `LocalReader` is `!Sync`, not thread-affine: an unborrowed handle can move when `T: Send + Sync`. Reuse one per worker. A factory clone is cheap; cloning a reader registers a new slot. Registration checks up to four old slots once the registry reaches 64. Collection also removes dead slots. No worker runs when idle.
4. Stop admitting readers, let guards go, explicitly collect, then drop the writer, factories and readers. If the writer exits first, the last shared owner inherits the remaining destruction work. Even an idle factory keeps the queue alive.

See [reclamation measurements and tradeoffs](docs/reclamation.md).

## Testing

- Native: `cargo test --locked`. On supported machines require acceleration with `SWMR_REQUIRE_ACCELERATED=1`. `--features loom` alone and `--all-features` remain native.
- Model: `RUSTFLAGS="--cfg swmr_loom" LOOM_MAX_PERMUTATIONS=20000 cargo test --locked --release --features loom --test loom_tests`. Apply `--cfg swmr_loom` through `RUSTFLAGS` to the entire Rust dependency graph, not just this crate. Keep this crate's `--features loom`; setting the cfg alone is rejected. For modeled doctests, also set `RUSTDOCFLAGS="--cfg swmr_loom"`. This models only Portable, not OS barriers.

## License

This project is licensed under either of

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.
