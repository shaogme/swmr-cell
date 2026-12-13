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
    .auto_reclaim_threshold(Some(128)) // Trigger GC automatically after 128 stores (default: 16)
    // .auto_reclaim_threshold(None)   // Disable automatic GC
    .build(0);
```

- **auto_reclaim_threshold**: Controls how many retired objects are buffered before scanning readers for reclamation. Larger values reduce GC overhead but increase memory usage.

## How It Works

1.  **Versions**: The cell maintains a global monotonic version counter. Each `store` increments the version.
2.  **Readers**: Each `LocalReader` has a slot where it publishes the version it is currently accessing (`active_version`).
3.  **Reclamation**: When the writer updates the value, the old value is added to a garbage queue with the version it belonged to.
4.  **Collection**: After a successful heavy barrier, the writer scans all active reader slots. It calculates the minimum version currently visible to any reader. Any garbage from versions strictly older than this minimum is safe to reclaim.

## Safety

- `LocalReader` is `!Sync` and must remain on the thread that uses it.
- `PinGuard` is bound to the lifetime of the `LocalReader` and prevents the underlying data from being freed while held.
- Accessing the data via `PinGuard` is safe because the writer guarantees that no version visible to an active reader will be deallocated.

## Testing

Run `cargo test --locked` for native tests and `LOOM_MAX_PERMUTATIONS=20000 cargo test --locked --release --features loom --test loom_tests` for the same bounded model runs as CI. Loom exercises portable fences only. Set `SWMR_REQUIRE_ACCELERATED=1` on a supported machine to make a failed probe fail the native tests instead of skipping acceleration.

## License

This project is licensed under either of

 * Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
 * MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.
