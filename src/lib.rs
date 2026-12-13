//! # SWMR Version-Based Single Object
//!
//! This crate provides a single-writer, multi-reader (SWMR) cell that supports
//! concurrent reads with no lock in the pin path and version-based garbage collection.
//! Pin validation can retry; reader registration and writer-side collection can lock.
//!
//! ## Core Concepts
//!
//! - **Single Object**: The `swmr_cell` library manages a single versioned object per `SwmrCell`.
//! - **Version**: Every publication advances a nonwrapping version. Check [`SwmrCell::try_reserve_write`] before writing near exhaustion.
//! - **Pinning**: Each guard fixes an object, not its contents. Its version is a protection lower bound, not a snapshot identifier.
//!
//! ## Typical Usage
//!
//! ```rust
//! # let demo = || {
//! use swmr_cell::SwmrCell;
//!
//! // 1. Create a new SWMR cell with an initial value
//! let mut cell = SwmrCell::new(42i32);
//!
//! // 2. Create a local reader for this thread (or pass to another thread)
//! let local = cell.local_reader();
//!
//! // 3. Pin and read the value by dereferencing the guard
//! let guard = local.pin();
//! assert_eq!(*guard, 42);
//! drop(guard);
//!
//! // 4. Writer updates the value
//! cell.store(100i32);
//!
//! // 5. Read the new value
//! let guard = local.pin();
//! assert_eq!(*guard, 100);
//! drop(guard);
//!
//! // 6. Manually collect garbage (optional, happens automatically too)
//! cell.collect();
//! # };
//! # #[cfg(all(feature = "loom", swmr_loom))] loom::model(demo);
//! # #[cfg(not(all(feature = "loom", swmr_loom)))] demo();
//! ```
#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(not(feature = "std"))]
extern crate alloc;

#[cfg(all(not(feature = "std"), any(test, all(feature = "loom", swmr_loom))))]
extern crate std;

#[cfg(all(swmr_loom, not(feature = "loom")))]
compile_error!("--cfg swmr_loom requires the loom feature");

mod reclaim;
mod shim;
mod write;

pub use reclaim::ReclaimStats;
use reclaim::{Policy, Reclamation};
pub use write::{WritePermit, WriteRejection};

#[cfg(all(test, not(all(feature = "loom", swmr_loom))))]
mod tests;
use crate::shim::{Arc, AtomicPtr, AtomicUsize, Box, Cell, Mutex, Ordering, Vec, VecDeque};
use core::{
    any::type_name, fmt, hint::spin_loop, marker::PhantomData, mem::replace, num::NonZeroUsize,
    ops::Deref, ptr::NonNull,
};

pub use swmr_barrier::{Accelerated, Backend, BarrierError, Portable};

/// Default threshold for automatic garbage reclamation (count of retired nodes).
/// 自动垃圾回收的默认阈值（已退休节点的数量）。
pub(crate) const AUTO_RECLAIM_THRESHOLD: usize = 16;

/// Represents a reader that is not currently pinned to any version.
/// 表示当前未被钉住到任何版本的读者。
pub(crate) const INACTIVE_VERSION: usize = usize::MAX;

/// A single-writer, multi-reader cell with version-based garbage collection.
///
/// `SwmrCell` provides safe concurrent access where one writer can update the value
/// and multiple readers can read it concurrently. Readers access the value by
/// creating a `LocalReader` and pinning it.
///
/// 单写多读单元，带有基于版本的垃圾回收。
///
/// `SwmrCell` 提供安全的并发访问，其中一个写入者可以更新值，
/// 多个读者可以并发读取它。读者通过创建 `LocalReader` 并 pin 来访问值。
pub struct SwmrCell<T: 'static, B: Backend = Portable> {
    shared: Arc<SharedState<T, B>>,
    garbage: GarbageSet<T>,
    reclamation: Reclamation,
}

impl<T: 'static> SwmrCell<T, Portable> {
    /// Create a new SWMR cell with default settings and the given initial value.
    ///
    /// 使用默认设置和给定的初始值创建一个新的 SWMR 单元。
    #[inline]
    pub fn new(data: T) -> Self {
        Self::builder().build(data)
    }

    /// Returns a builder for configuring the SWMR cell.
    ///
    /// 返回用于配置 SWMR 单元的构建器。
    #[inline]
    pub fn builder() -> SwmrCellBuilder<T, Portable> {
        SwmrCellBuilder::default()
    }

    /// Publish with the infallible portable barrier.
    ///
    /// # Panics
    /// Panics before publication on version exhaustion. To retain the input,
    /// use [`Self::try_reserve_write`] first.
    pub fn store(&mut self, data: T) {
        self.try_store(data)
            .expect("the portable barrier is infallible");
    }

    /// Update the value with the portable backend.
    ///
    /// # Panics
    /// Panics before invoking the closure on version exhaustion.
    pub fn update<F: FnOnce(&T) -> T>(&mut self, f: F) {
        self.try_update(f)
            .expect("the portable barrier is infallible");
    }

    /// Manually collect unpinned values with the portable backend.
    pub fn collect(&mut self) {
        self.try_collect()
            .expect("the portable barrier is infallible");
    }
}

impl<T: 'static> SwmrCell<T, Accelerated> {
    /// Probe OS support before constructing an accelerated cell.
    ///
    /// To keep the input available for a fallback, call [`Accelerated::try_init`]
    /// separately, then pass the initialized backend to [`Self::with_backend`].
    pub fn try_new_accelerated(data: T) -> Result<Self, BarrierError> {
        Ok(Self::with_backend(data, Accelerated::try_init()?))
    }
}

impl<T: 'static, B: Backend> SwmrCell<T, B> {
    /// Construct a cell with a concrete backend, shared by all its readers.
    pub fn with_backend(data: T, backend: B) -> Self {
        SwmrCell::builder().with_backend(backend).build(data)
    }

    /// Create a new `LocalReader` for reading.
    ///
    /// Each thread should create its own `LocalReader` and reuse it.
    /// `LocalReader` is `!Sync` and should not be shared between threads.
    ///
    /// 创建一个新的 `LocalReader` 用于读取。
    /// 每个线程应该创建自己的 `LocalReader` 并重复使用。
    /// `LocalReader` 是 `!Sync` 的，不应在线程之间共享。
    #[inline]
    pub fn local_reader(&self) -> LocalReader<T, B> {
        LocalReader::new(self.shared.clone())
    }

    /// Create a new `SwmrReaderFactory` that can be shared across threads.
    ///
    /// `SwmrReaderFactory` is cloneable and can cross threads when `T: Send + Sync`.
    /// This is useful for distributing reader creation capability to other threads.
    ///
    /// 创建一个新的 `SwmrReaderFactory`，可以在线程之间共享。
    /// `SwmrReaderFactory` 可克隆，并可在 `T: Send + Sync` 时跨线程共享。
    /// 这对于将读者创建能力分发给其他线程很有用。
    #[inline]
    pub fn reader_factory(&self) -> SwmrReaderFactory<T, B> {
        SwmrReaderFactory {
            shared: self.shared.clone(),
        }
    }

    /// Store a new value, making it visible to readers.
    /// The old value is retired and will be garbage collected.
    ///
    /// This operation increments the global version.
    ///
    /// 存储新值，使其对读者可见。
    /// 旧值已退休，将被垃圾回收。
    /// 此操作会增加全局版本。
    ///
    /// If automatic collection fails, the new value has already been published
    /// and the version advanced. Retired values are retained. Retry collection
    /// with [`Self::try_collect`], not by repeating the write.
    ///
    /// # Panics
    /// At version `usize::MAX - 1`, panics before publishing and drops the
    /// input. Use [`Self::try_reserve_write`] for recoverable admission.
    #[inline]
    pub fn try_store(&mut self, data: T) -> Result<(), BarrierError> {
        self.reserve_write().try_store(data)
    }

    /// Get a reference to the previously stored value, if any.
    ///
    /// Returns `None` if no previous value exists (i.e., only the initial value has been stored).
    ///
    /// **Note**: The previous value is guaranteed not to be garbage collected because
    /// `collect()` uses `safety_limit = current_version - 2`, which always preserves
    /// the most recently retired value (version = current_version - 1).
    ///
    /// This is useful for comparing the current value with the previous one,
    /// or for implementing undo/rollback logic.
    ///
    /// 获取上一个存储值的引用（如果存在）。
    ///
    /// 如果不存在上一个值（即只存储了初始值），则返回 `None`。
    ///
    /// **注意**：上一个值保证不会被垃圾回收，因为 `collect()` 使用 `safety_limit = current_version - 2`，
    /// 这始终保留最近退休的值（版本 = current_version - 1）。
    ///
    /// 这对于将当前值与上一个值进行比较，或实现撤销/回滚逻辑很有用。
    ///
    /// # Example
    ///
    /// ```rust
    /// # let demo = || {
    /// use swmr_cell::SwmrCell;
    ///
    /// let mut cell = SwmrCell::new(1);
    /// assert!(cell.previous().is_none()); // No previous value yet
    ///
    /// cell.store(2);
    /// assert_eq!(cell.previous(), Some(&1)); // Previous value is 1
    ///
    /// cell.store(3);
    /// assert_eq!(cell.previous(), Some(&2)); // Previous value is 2
    /// # };
    /// # #[cfg(all(feature = "loom", swmr_loom))] loom::model(demo);
    /// # #[cfg(not(all(feature = "loom", swmr_loom)))] demo();
    /// ```
    #[inline]
    pub fn previous(&self) -> Option<&T> {
        self.garbage.back()
    }

    /// Get a reference to the current value (writer-only, no pinning required).
    ///
    /// This borrows the writer handle, preventing mutation for the life of the reference.
    ///
    /// 获取当前值的引用（仅写者可用，无需 pin）。
    /// 此操作借用写者句柄，在引用存活期间不能修改该值。
    #[inline]
    pub fn get(&self) -> &T {
        // Safety: We own the writer, and the current pointer is always valid.
        // 安全性：我们拥有写者，当前指针始终有效。
        unsafe { &*self.shared.ptr.load(Ordering::Acquire) }
    }

    /// Update the value using a closure.
    ///
    /// The closure receives the current value and should return the new value.
    /// Errors follow [`Self::try_store`]: the update is visible even if
    /// automatic collection fails.
    ///
    /// 使用闭包更新值。
    /// 闭包接收当前值并应返回新值。
    /// 如果自动回收失败，更新仍然可见。
    ///
    /// `try` refers to collection, **not** a fallible closure. If the closure
    /// panics nothing was published. A barrier error only follows publication.
    ///
    /// # Panics
    /// At version `usize::MAX - 1`, panics before calling `f`. Check admission
    /// with [`Self::try_reserve_write`] to avoid this panic.
    #[inline]
    pub fn try_update<F>(&mut self, f: F) -> Result<(), BarrierError>
    where
        F: FnOnce(&T) -> T,
    {
        self.reserve_write().try_update(f)
    }

    /// Get the current global version.
    ///
    /// Each committed write advances this counter, including writes that return a barrier error.
    ///
    /// 获取当前全局版本。
    /// 每次写入时版本会增加。
    #[inline]
    pub fn version(&self) -> usize {
        self.shared.global_version.load(Ordering::Acquire)
    }

    /// Get the number of retired objects waiting for garbage collection.
    ///
    /// 获取等待垃圾回收的已退休对象数量。
    #[inline]
    pub fn garbage_count(&self) -> usize {
        self.garbage.len()
    }

    /// Return writer-local scan and reclamation counters.
    pub fn reclaim_stats(&self) -> ReclaimStats {
        // One retirement per published version. Derive the exact count, even
        // after a destructor unwinds, without bookkeeping in the drop loop.
        ReclaimStats {
            scans: self.reclamation.scans,
            reclaimed: self.version() - self.garbage_count(),
            consecutive_stalls: self.reclamation.consecutive_stalls,
        }
    }

    /// Immediately scan and drain all eligible values, ignoring automatic
    /// scheduling and batch limits. The newest two retirements are retained.
    ///
    /// On barrier failure this call removes no slots, advances no watermark
    /// and frees no values. Registration may independently prune dead slots.
    pub fn try_collect(&mut self) -> Result<(), BarrierError> {
        self.collect_with(B::try_heavy, false)
    }

    fn collect_with(
        &mut self,
        heavy: impl FnOnce(&B) -> Result<(), BarrierError>,
        automatic: bool,
    ) -> Result<(), BarrierError> {
        let gc = &mut self.reclamation;
        let queue = &mut self.garbage.queue;

        // A limited automatic drain can resume a previously certified prefix.
        // Manual collection always makes a fresh attempt, even with work left.
        if !automatic || !queue.front().is_some_and(|(v, _)| *v < gc.before) {
            let version = self.shared.global_version.load(Ordering::Acquire);
            // Publication precedes this heavy barrier, which pairs with the
            // reader's light barrier. A failed barrier certifies nothing.
            heavy(&self.shared.barrier)?;
            let bound = self.shared.readers.lock().scan(version.saturating_sub(2));
            // A slot in pin validation can still contain an old version.
            // This cannot invalidate an already-certified prefix.
            gc.before = gc.before.max(bound);
            self.shared
                .reclaim_before
                .store(gc.before, Ordering::Release);
            gc.scan_completed(
                version,
                queue.front().is_some_and(|(v, _)| *v < gc.before),
                automatic,
            );
        }

        // Never run a user destructor under the registry lock. Pop first:
        // even if Drop unwinds, the queue owns every remaining allocation.
        let before = match queue.front() {
            Some((first, _)) if automatic => {
                // Versions increase strictly: this interval contains at most
                // batch values. Keep the safety bound even on saturation.
                gc.before.min(first.saturating_add(gc.policy.batch.get()))
            }
            _ => gc.before,
        };
        while let Some((version, _)) = queue.front() {
            if *version >= before {
                break;
            }
            queue.pop_front();
        }
        Ok(())
    }
}

impl<T: 'static, B: Backend> Drop for SwmrCell<T, B> {
    fn drop(&mut self) {
        if self.garbage.len() != 0 {
            // A reader may outlive the writer and still hold a retired value.
            // Defer all remaining reclamation until the last shared owner drops.
            *self.shared.retired_at_shutdown.lock() = replace(&mut self.garbage, GarbageSet::new());
        }
    }
}

/// A handle for creating `LocalReader`s. It is shareable when `T: Send + Sync`.
///
/// A factory for a thread-local payload such as `Cell` cannot cross threads:
///
/// ```compile_fail
/// use core::cell::Cell;
/// use swmr_cell::SwmrReaderFactory;
///
/// fn require_send<T: Send>() {}
/// require_send::<SwmrReaderFactory<Cell<u32>>>();
/// ```
///
/// Unlike `LocalReader`, which is `!Sync` but movable when `T: Send + Sync`,
/// `SwmrReaderFactory` is `Clone`, and is `Sync` when `T: Send + Sync`. It holds a reference to the shared state
/// but does not register a reader slot until `local_reader()` is called.
///
/// 可以跨线程共享的用于创建 `LocalReader` 的句柄。
///
/// 与 `!Sync` 的 `LocalReader` 不同，
/// `SwmrReaderFactory` 可克隆，在 `T: Send + Sync` 时实现 `Sync`。它持有共享状态的引用，
/// 但直到调用 `local_reader()` 时才注册读者槽。
pub struct SwmrReaderFactory<T: 'static, B: Backend = Portable> {
    shared: Arc<SharedState<T, B>>,
}

impl<T: 'static, B: Backend> SwmrReaderFactory<T, B> {
    /// Create a new `LocalReader` for the current thread.
    ///
    /// 为当前线程创建一个新的 `LocalReader`。
    #[inline]
    pub fn local_reader(&self) -> LocalReader<T, B> {
        LocalReader::new(self.shared.clone())
    }
}

impl<T: 'static, B: Backend> Clone for SwmrReaderFactory<T, B> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T: 'static, B: Backend> fmt::Debug for SwmrReaderFactory<T, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwmrReaderFactory")
            .field("backend", &type_name::<B>())
            .finish()
    }
}

/// A builder for configuring and creating a SWMR cell.
///
/// 用于配置和创建 SWMR 单元的构建器。
pub struct SwmrCellBuilder<T, B: Backend = Portable> {
    policy: Policy,
    barrier: B,
    marker: PhantomData<T>,
}

impl<T: 'static, B: Backend> SwmrCellBuilder<T, B> {
    /// Sets the threshold for automatic garbage reclamation.
    ///
    /// When the number of retired objects exceeds this threshold,
    /// writes trigger automatic reclamation, subject to the retry interval.
    ///
    /// Set to `None` to disable automatic reclamation.
    /// Default is `Some(16)`.
    ///
    /// 设置自动垃圾回收的阈值。
    /// 当退休队列长度超过此阈值时，按重试间隔在写入时自动触发回收。
    /// 设置为 `None` 以禁用自动回收。
    /// 默认为 `Some(16)`。
    #[inline]
    pub fn auto_reclaim_threshold(mut self, threshold: Option<usize>) -> Self {
        self.policy.threshold = threshold;
        self
    }

    /// After a successful automatic scan with no eligible retirement, wait
    /// 2, 4, 8, ... additional publications, capped at this limit (default 64).
    /// Set to 1 to scan on every write above threshold, as in 0.4.0.
    /// This is not a memory bound. A manual collection always scans immediately.
    pub fn max_reclaim_interval(mut self, writes: NonZeroUsize) -> Self {
        self.policy.max_interval = writes;
        self
    }

    /// Limit automatic destruction to this many values per write (default:
    /// unlimited). Does not bound destructor time, manual collection or shutdown.
    /// A batch of 1 cannot reduce a backlog while every write adds a retirement.
    pub fn auto_reclaim_batch(mut self, values: NonZeroUsize) -> Self {
        self.policy.batch = values;
        self
    }

    /// Change the backend before constructing the cell.
    pub fn with_backend<C: Backend>(self, backend: C) -> SwmrCellBuilder<T, C> {
        SwmrCellBuilder {
            policy: self.policy,
            barrier: backend,
            marker: PhantomData,
        }
    }

    /// Creates a new SWMR cell with the configured settings and initial value.
    ///
    /// 使用配置的设置和初始值创建一个新的 SWMR 单元。
    pub fn build(self, data: T) -> SwmrCell<T, B> {
        let shared = Arc::new(SharedState {
            barrier: self.barrier,
            retired_at_shutdown: Mutex::new(GarbageSet::new()),
            ownership: PhantomData,
            global_version: AtomicUsize::new(0),
            reclaim_before: AtomicUsize::new(0),
            ptr: AtomicPtr::new(Box::into_raw(Box::new(data))),
            readers: Mutex::new(Registry::new()),
        });

        SwmrCell {
            shared,
            garbage: GarbageSet::new(),
            reclamation: Reclamation::new(self.policy),
        }
    }
}

impl<T: 'static> Default for SwmrCellBuilder<T, Portable> {
    fn default() -> Self {
        SwmrCellBuilder {
            policy: Policy::default(),
            barrier: Portable,
            marker: PhantomData,
        }
    }
}

// Owns one retired allocation without creating a unique Box while readers
// can still borrow it. The allocation is rebuilt as a Box only on reclamation.
struct Retired<T>(NonNull<T>);

// SAFETY: ownership of the allocation may move between threads when T: Send.
unsafe impl<T: Send> Send for Retired<T> {}
// SAFETY: a shared reference to Retired only permits shared access to T.
unsafe impl<T: Sync> Sync for Retired<T> {}

impl<T> Drop for Retired<T> {
    fn drop(&mut self) {
        // SAFETY: this is the unique owner and the protocol no longer lends
        // the value to readers (or all readers are gone at shared-state drop).
        unsafe { drop(Box::from_raw(self.0.as_ptr())) };
    }
}

/// Manages retired objects and their reclamation.
///
/// This struct encapsulates the logic for:
/// - Storing retired objects in version-ordered queue.
/// - Reclaiming objects when they are safe to delete.
///
/// 管理已退休对象及其回收。
///
/// 此结构体封装了以下逻辑：
/// - 将已退休对象存储在按版本排序的队列中。
/// - 当对象可以安全删除时进行回收。
struct GarbageSet<T> {
    /// Queue of garbage items, ordered by version.
    /// Each element is (version, node).
    queue: VecDeque<(usize, Retired<T>)>,
}

impl<T> GarbageSet<T> {
    /// Create a new empty garbage set.
    /// 创建一个新的空垃圾集合。
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
    }

    /// Get the total number of retired objects.
    /// 获取已退休对象的总数。
    #[inline]
    fn len(&self) -> usize {
        self.queue.len()
    }

    /// Get a reference to the most recently retired object (the previous value).
    /// 获取最近退休对象（上一个值）的引用。
    #[inline]
    fn back(&self) -> Option<&T> {
        // SAFETY: the queue owns the allocation and it cannot be removed
        // while the writer is borrowed.
        self.queue
            .back()
            .map(|(_, node)| unsafe { node.0.as_ref() })
    }
}

/// Separate slow-path maintenance from value reclamation. Do not lock, count
/// references or update shared metrics during pin/unpin.
struct Registry {
    slots: Vec<Arc<ReaderSlot>>,
    cursor: usize,
}

impl Registry {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            cursor: 0,
        }
    }

    fn register(&mut self, slot: Arc<ReaderSlot>) {
        // Check a bounded number of slots on growth, even on read-only
        // workloads and after writer shutdown. A full periodic sweep would
        // impose an O(n) latency spike on one registering reader. Vec growth
        // itself is still amortized, not worst-case constant time.
        if self.slots.len() >= 64 {
            for _ in 0..4 {
                if self.cursor >= self.slots.len() {
                    self.cursor = 0;
                }
                // Only the registry owns a dead slot. There are no weak
                // handles, and reader clones always register fresh slots.
                if Arc::strong_count(&self.slots[self.cursor]) == 1 {
                    self.slots.swap_remove(self.cursor);
                } else {
                    self.cursor += 1;
                }
            }
        }
        self.slots.push(slot);
    }

    fn scan(&mut self, mut bound: usize) -> usize {
        // Inspect even stale slots before pruning. Only the acquired version,
        // never a reference count, constrains value reclamation. Idle is MAX.
        for slot in &self.slots {
            bound = bound.min(slot.active_version.load(Ordering::Acquire));
        }
        self.slots.retain(|slot| Arc::strong_count(slot) > 1);
        self.cursor = 0;
        bound
    }
}

/// A slot allocated for a reader thread to record its active version.
///
/// Cache-aligned to prevent false sharing between readers.
///
/// 为读者线程分配的槽，用于记录其活跃版本。
/// 缓存对齐以防止读者之间的伪共享。
#[derive(Debug)]
#[repr(align(64))]
pub(crate) struct ReaderSlot {
    /// The version currently being accessed by the reader, or INACTIVE_VERSION.
    /// 读者当前访问的版本，或 INACTIVE_VERSION。
    pub(crate) active_version: AtomicUsize,
}

/// Global shared state for the version GC domain.
///
/// Contains publication state, a reclamation watermark and the reader registry.
///
/// version GC 域的全局共享状态。
/// 包含全局版本、回收界线、数据指针和读者槽表。
#[repr(align(64))]
pub(crate) struct SharedState<T: 'static, B: Backend = Portable> {
    barrier: B,
    retired_at_shutdown: Mutex<GarbageSet<T>>,
    // The atomic pointer does not carry T's Send/Sync bounds.
    ownership: PhantomData<T>,
    /// The global monotonic version counter.
    /// 全局单调版本计数器。
    pub(crate) global_version: AtomicUsize,
    /// Exclusive, monotone reclamation boundary, not a live reader minimum.
    /// 单调的回收界线，并非实时最小读者版本。
    pub(crate) reclaim_before: AtomicUsize,
    /// The current data pointer.
    /// 当前数据指针。
    pub(crate) ptr: AtomicPtr<T>,
    /// List of all registered reader slots. Protected by a Mutex.
    /// 所有注册读者槽的列表。由 Mutex 保护。
    readers: Mutex<Registry>,
}

impl<T: 'static, B: Backend> Drop for SharedState<T, B> {
    fn drop(&mut self) {
        // Drop the current value held by ptr to avoid leaking it.
        // Drop ptr 持有的当前值，以避免泄漏。
        let ptr = self.ptr.load(Ordering::Acquire);
        if !ptr.is_null() {
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
    }
}

/// A reader thread's local version state.
///
/// Each reader thread should create exactly one `LocalReader` via `SwmrCell::local_reader()`.
/// It is `!Sync` (due to `Cell`), but movable when `T: Send + Sync`.
///
/// The `LocalReader` is used to:
/// - Pin the thread to the current version via `pin()`.
/// - Obtain a `PinGuard` that protects access to values and can be dereferenced.
///
/// **Thread Safety**: `LocalReader` is not `Sync` and must be used by only one thread.
///
/// 读者线程的本地版本状态。
/// 每个读者线程应该通过 `SwmrCell::local_reader()` 创建恰好一个 `LocalReader`。
/// 它是 `!Sync` 的（因为 `Cell`）；当 `T: Send + Sync` 时可移交给另一个线程。
/// `LocalReader` 用于：
/// - 通过 `pin()` 将线程钉住到当前版本。
/// - 获取保护对值访问的 `PinGuard`，可以解引用来读取值。
///   **线程安全性**：`LocalReader` 不是 `Sync` 的，必须仅由一个线程使用。
pub struct LocalReader<T: 'static, B: Backend = Portable> {
    slot: Arc<ReaderSlot>,
    shared: Arc<SharedState<T, B>>,
    pin_count: Cell<usize>,
}

impl<T: 'static, B: Backend> LocalReader<T, B> {
    fn new(shared: Arc<SharedState<T, B>>) -> Self {
        let slot = Arc::new(ReaderSlot {
            active_version: AtomicUsize::new(INACTIVE_VERSION),
        });

        // Register the reader immediately in the shared readers list
        shared.readers.lock().register(Arc::clone(&slot));

        LocalReader {
            slot,
            shared,
            pin_count: Cell::new(0),
        }
    }

    /// Check if this reader is currently pinned.
    ///
    /// 检查此读者当前是否被 pin。
    #[inline]
    pub fn is_pinned(&self) -> bool {
        self.pin_count.get() > 0
    }

    /// Get the current global version.
    ///
    /// Note: This returns the global version, not the pinned version.
    /// To get the pinned version, use `PinGuard::version()`.
    ///
    /// 获取当前全局版本。
    /// 注意：这返回全局版本，而不是 pin 的版本。
    /// 要获取 pin 的版本，请使用 `PinGuard::version()`。
    #[inline]
    pub fn version(&self) -> usize {
        self.shared.global_version.load(Ordering::Acquire)
    }

    /// Capture a pointer protected until the returned guard is dropped.
    /// A nested pin reloads the pointer using the existing protection version.
    /// Cloning a guard instead preserves the exact same pointer.
    ///
    /// # Panics
    /// Panics before modifying the slot if the nesting count is exhausted.
    ///
    /// ```
    /// # let demo = || {
    /// use swmr_cell::SwmrCell;
    /// let mut cell = SwmrCell::new(10);
    /// let reader = cell.local_reader();
    /// let outer = reader.pin();
    /// cell.store(11);
    /// let nested = reader.pin();
    /// let cloned = outer.clone();
    /// assert_eq!((*outer, *nested, *cloned), (10, 11, 10));
    /// assert_eq!(nested.version(), outer.version());
    /// drop((outer, nested));
    /// assert!(reader.is_pinned());
    /// drop(cloned);
    /// assert!(!reader.is_pinned());
    /// # };
    /// # #[cfg(all(feature = "loom", swmr_loom))] loom::model(demo);
    /// # #[cfg(not(all(feature = "loom", swmr_loom)))] demo();
    /// ```
    #[inline]
    pub fn pin(&self) -> PinGuard<'_, T, B> {
        let pin_count = self.pin_count.get();

        // Nested pins protect the same lower bound, not necessarily the
        // same object. Acquire a new pointer; only clone reuses the old one.
        if pin_count > 0 {
            self.add_pin(pin_count);
            let ptr = self.shared.ptr.load(Ordering::Acquire);
            let version = self.slot.active_version.load(Ordering::Acquire);

            return PinGuard {
                local: self,
                ptr,
                version,
            };
        }

        // First pin: need to acquire a version and validate it.
        // 首次 pin：需要获取版本并验证。
        let version = loop {
            let current_version = self.shared.global_version.load(Ordering::Acquire);

            self.slot
                .active_version
                .store(current_version, Ordering::Release);

            // Light barrier coupled with Writer's Heavy barrier prevents Store-Load reordering.
            self.shared.barrier.light();

            // Check if our version is still valid (not yet reclaimed).
            // 检查我们的版本是否仍然有效（尚未被回收）。
            let reclaim_before = self.shared.reclaim_before.load(Ordering::Acquire);

            if current_version >= reclaim_before {
                break current_version;
            }

            // Version was reclaimed between our read and store.
            // Retry with a fresh version.
            // 版本在我们读取和存储之间被回收了。
            // 用新版本重试。
            spin_loop();
        };

        self.pin_count.set(1);

        // Capture the pointer and version at pin time for snapshot semantics.
        // 在 pin 时捕获指针和版本以实现快照语义。
        let ptr = self.shared.ptr.load(Ordering::Acquire);

        PinGuard {
            local: self,
            ptr,
            version,
        }
    }

    #[inline]
    fn add_pin(&self, count: usize) {
        debug_assert_ne!(count, 0);
        self.pin_count
            .set(count.checked_add(1).expect("pin count exhausted"));
    }

    /// Create a new `SwmrReaderFactory` from this `LocalReader`.
    ///
    /// `SwmrReaderFactory` is cloneable and can cross threads when `T: Send + Sync`.
    /// This is equivalent to calling `swmr_cell.reader_factory()`, but using the `LocalReader`'s reference to the shared state.
    ///
    /// 从此 `LocalReader` 创建一个新的 `SwmrReaderFactory`。
    /// `SwmrReaderFactory` 可克隆，并可在 `T: Send + Sync` 时跨线程共享。
    /// 这相当于调用 `swmr_cell.reader_factory()`，但使用 `LocalReader` 对共享状态的引用。
    #[inline]
    pub fn reader_factory(&self) -> SwmrReaderFactory<T, B> {
        SwmrReaderFactory {
            shared: self.shared.clone(),
        }
    }

    /// Convert this `LocalReader` into a `SwmrReaderFactory`.
    ///
    /// This consumes the `LocalReader` and returns a `SwmrReaderFactory`
    /// that can be sent to another thread to create new `LocalReader`s.
    ///
    /// 将此 `LocalReader` 转换为 `SwmrReaderFactory`。
    /// 这会消耗 `LocalReader` 并返回一个 `SwmrReaderFactory`，
    /// 该 `SwmrReaderFactory` 可以发送到另一个线程以创建新 `LocalReader`。
    #[inline]
    pub fn into_swmr(self) -> SwmrReaderFactory<T, B> {
        SwmrReaderFactory {
            shared: self.shared,
        }
    }
}

impl<T: 'static, B: Backend> Clone for LocalReader<T, B> {
    #[inline]
    fn clone(&self) -> Self {
        Self::new(self.shared.clone())
    }
}

/// A guard that keeps the current thread pinned to a version.
///
/// `PinGuard` is obtained by calling `LocalReader::pin()`.
/// It implements `Deref<Target = T>` to allow reading the current value.
/// It is `!Send` and `!Sync` because it references a `!Sync` `LocalReader`.
/// Its lifetime is bound to the `LocalReader` it came from.
///
/// While a `PinGuard` is held, the thread is considered "active" at a particular version,
/// and the garbage collector will not reclaim data from that version.
///
/// `PinGuard` supports internal cloning via reference counting (increments the pin count),
/// allowing nested pinning. The thread remains pinned until all cloned guards are dropped.
///
/// **Safety**: The `PinGuard` is the mechanism that ensures safe concurrent access to
/// shared values. Readers must always hold a valid `PinGuard` when accessing
/// shared data.
///
/// 一个保持当前线程被钉住到一个版本的守卫。
/// `PinGuard` 通过调用 `LocalReader::pin()` 获得。
/// 它实现了 `Deref<Target = T>`，允许读取当前值。
/// 它是 `!Send` 和 `!Sync` 的，因为它引用了一个 `!Sync` 的 `LocalReader`。
/// 它的生命周期被绑定到它来自的 `LocalReader`。
/// 当 `PinGuard` 被持有时，线程被认为在特定版本"活跃"，
/// 垃圾回收器不会回收该版本的数据。
/// `PinGuard` 支持通过引用计数的内部克隆（增加 pin 计数），允许嵌套 pinning。
/// 线程保持被钉住直到所有克隆的守卫被 drop。
/// **安全性**：`PinGuard` 是确保对值安全并发访问的机制。
/// 读者在访问共享数据时必须始终持有有效的 `PinGuard`。
#[must_use]
pub struct PinGuard<'a, T: 'static, B: Backend = Portable> {
    local: &'a LocalReader<T, B>,
    /// The pointer captured at pin time for snapshot semantics.
    /// 在 pin 时捕获的指针，用于快照语义。
    ptr: *const T,
    /// The protection lower bound, not the identity of the captured object.
    version: usize,
}

impl<T: 'static, B: Backend> PinGuard<'_, T, B> {
    /// A protection lower bound, not a snapshot identifier. Even the first
    /// pin loads the version and pointer separately. For exact identity, carry
    /// an application sequence number in the immutable payload.
    ///
    /// 保护版本是下界，不是精确的快照编号。
    #[inline]
    pub fn version(&self) -> usize {
        self.version
    }
}

impl<'a, T, B: Backend> Deref for PinGuard<'a, T, B> {
    type Target = T;

    /// Dereference to access the pinned value.
    ///
    /// The object identity is stable; `T` may still have interior mutability.
    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: registration and the writer scan use one mutex. A new
        // registration after that scan observes its preceding publications.
        // Otherwise the first pin announces its version before light, then
        // loads the pointer after light. If a successful post-publication
        // heavy + scan misses that announcement, the paired Store→Load
        // barriers force the pointer load to see that publication or newer.
        // If seen, the slot bounds reclamation: acquiring version N makes
        // the subsequent pointer load see at least N. The validation can
        // retry stale announcements; the post-scan watermark alone is NOT
        // the barrier pair. Nested pins reload under the same protection;
        // clones retain the exact pointer. Only the final release clears
        // the slot, and the borrowed reader keeps shared state (including
        // retirements handed off by a departing writer) alive throughout.
        unsafe { &*self.ptr }
    }
}

impl<'a, T, B: Backend> Clone for PinGuard<'a, T, B> {
    /// Clone the same captured pointer and protection version, unlike a fresh nested pin.
    ///
    /// Cloning increments the pin count, and the thread remains pinned until all cloned guards
    /// are dropped. This allows multiple scopes to hold pins simultaneously.
    ///
    /// 克隆此守卫以创建嵌套 pin。
    ///
    /// 克隆会增加 pin 计数，线程保持被钉住直到所有克隆的守卫被 drop。
    /// 这允许多个作用域同时持有 pin。
    ///
    /// # Panics
    /// Panics before incrementing a full pin count.
    #[inline]
    fn clone(&self) -> Self {
        let pin_count = self.local.pin_count.get();

        assert!(
            pin_count > 0,
            "BUG: Cloning a PinGuard in an unpinned state (pin_count = 0). \
             This indicates incorrect API usage or a library bug."
        );

        self.local.add_pin(pin_count);

        PinGuard {
            local: self.local,
            ptr: self.ptr,
            version: self.version,
        }
    }
}

impl<'a, T, B: Backend> Drop for PinGuard<'a, T, B> {
    #[inline]
    fn drop(&mut self) {
        let pin_count = self.local.pin_count.get();
        // The counter is local. Only the final guard publishes inactivity;
        // an earlier drop must leave the entire protection interval intact.
        if pin_count == 1 {
            self.local.pin_count.set(0);
            self.local
                .slot
                .active_version
                .store(INACTIVE_VERSION, Ordering::Release);
        } else {
            self.local
                .pin_count
                .set(pin_count.checked_sub(1).expect("pin guard underflow"));
        }
    }
}

impl<T: 'static, B: Backend> AsRef<T> for PinGuard<'_, T, B> {
    #[inline]
    fn as_ref(&self) -> &T {
        self.deref()
    }
}

// ============================================================================
// Standard Trait Implementations
// 标准 trait 实现
// ============================================================================

impl<T: Default + 'static> Default for SwmrCell<T, Portable> {
    /// Create a new SWMR cell with the default value.
    ///
    /// 使用默认值创建一个新的 SWMR 单元。
    #[inline]
    fn default() -> Self {
        SwmrCell::from(T::default())
    }
}

impl<T: 'static> From<T> for SwmrCell<T, Portable> {
    /// Create a new SWMR cell from a value.
    ///
    /// 从一个值创建一个新的 SWMR 单元。
    #[inline]
    fn from(value: T) -> Self {
        SwmrCellBuilder::default().build(value)
    }
}

impl<T: fmt::Debug + 'static, B: Backend> fmt::Debug for SwmrCell<T, B> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwmrCell")
            .field("value", self.get())
            .field("version", &self.version())
            .field("garbage_count", &self.garbage_count())
            .field("reclaim_threshold", &self.reclamation.policy.threshold)
            .field("backend", &type_name::<B>())
            .finish()
    }
}

impl<T: 'static, B: Backend> fmt::Debug for LocalReader<T, B> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalReader")
            .field("is_pinned", &self.is_pinned())
            .field("version", &self.version())
            .field("backend", &type_name::<B>())
            .finish()
    }
}

impl<T: fmt::Debug + 'static, B: Backend> fmt::Debug for PinGuard<'_, T, B> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinGuard")
            .field("value", &self.deref())
            .field("version", &self.version)
            .field("backend", &type_name::<B>())
            .finish()
    }
}
