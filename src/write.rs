//! Admission and publication are separate so callers can keep their input on
//! rejection without changing the meaning of a post-commit barrier error.

use crate::{
    Backend, BarrierError, INACTIVE_VERSION, Portable, Retired, SwmrCell,
    shim::{Box, Ordering},
};
use core::{error::Error, fmt, ptr::NonNull};

/// This write has **not** committed. No value or closure has been consumed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteRejection {
    /// No version remains below the reserved idle marker. Replace the cell.
    VersionExhausted,
    /// Publishing would exceed the requested number of retired values.
    BacklogFull,
}

impl fmt::Display for WriteRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::VersionExhausted => "swmr-cell version exhausted",
            Self::BacklogFull => "swmr-cell retired value limit reached",
        })
    }
}

impl Error for WriteRejection {}

/// An exclusive permission for **one** publication. Dropping it does nothing.
///
/// Obtain this via [`SwmrCell::try_reserve_write`]. This checks the version
/// and retirement budget, not whether later heap allocations will succeed.
#[must_use = "dropping the permit leaves the cell unchanged"]
pub struct WritePermit<'a, T: 'static, B: Backend = Portable> {
    cell: &'a mut SwmrCell<T, B>,
    current: usize,
}

impl<T: 'static, B: Backend> SwmrCell<T, B> {
    /// Check the version and backlog *before* moving a value or running an update.
    /// The exclusive borrow prevents any intervening write or collection.
    ///
    /// `max_retired` counts values, not bytes. It includes the two retained
    /// generations, so use at least three for sustained writes. Use `usize::MAX`
    /// for a version check only. To enforce a limit, use this for every write.
    /// On [`WriteRejection::BacklogFull`], try collecting after readers unpin.
    /// On [`WriteRejection::VersionExhausted`], migrate to a fresh cell.
    ///
    /// ```
    /// # let demo = || {
    /// use swmr_cell::{SwmrCell, WriteRejection};
    /// let mut cell = SwmrCell::new(String::new());
    /// let input = String::from("next");
    /// assert!(matches!(cell.try_reserve_write(0), Err(WriteRejection::BacklogFull)));
    /// // Still own the input. A failure *after* publication is different:
    /// let permit = cell.try_reserve_write(32).unwrap();
    /// permit.try_store(input).unwrap();
    /// assert_eq!(cell.get(), "next");
    /// # };
    /// # #[cfg(all(feature = "loom", swmr_loom))] loom::model(demo);
    /// # #[cfg(not(all(feature = "loom", swmr_loom)))] demo();
    /// ```
    #[inline]
    pub fn try_reserve_write(
        &mut self,
        max_retired: usize,
    ) -> Result<WritePermit<'_, T, B>, WriteRejection> {
        let current = self.version();
        if current >= INACTIVE_VERSION - 1 {
            return Err(WriteRejection::VersionExhausted);
        }
        if self.garbage_count() >= max_retired {
            return Err(WriteRejection::BacklogFull);
        }
        Ok(WritePermit {
            cell: self,
            current,
        })
    }

    #[inline]
    pub(super) fn reserve_write(&mut self) -> WritePermit<'_, T, B> {
        self.try_reserve_write(usize::MAX)
            .expect("no version left; replace this SwmrCell")
    }
}

impl<T: 'static, B: Backend> WritePermit<'_, T, B> {
    /// Publish the input. On error the write committed; retry collection only.
    #[inline]
    pub fn try_store(self, data: T) -> Result<(), BarrierError> {
        self.publish(data, B::try_heavy)
    }

    /// Call `f` once, then publish. On error do not rerun the closure.
    #[inline]
    pub fn try_update(self, f: impl FnOnce(&T) -> T) -> Result<(), BarrierError> {
        self.update_with(f, B::try_heavy)
    }

    pub(super) fn update_with(
        self,
        f: impl FnOnce(&T) -> T,
        heavy: impl FnOnce(&B) -> Result<(), BarrierError>,
    ) -> Result<(), BarrierError> {
        let data = f(self.cell.get());
        self.publish(data, heavy)
    }

    pub(super) fn publish(
        self,
        data: T,
        heavy: impl FnOnce(&B) -> Result<(), BarrierError>,
    ) -> Result<(), BarrierError> {
        let Self { cell, current } = self;
        // The permit exists only below MAX - 1 and borrows the sole writer.
        // Reserve before publishing: growing the queue must never unwind with
        // a retired allocation in a local owner while readers still borrow it.
        let next = current + 1;
        cell.garbage.queue.reserve(1);
        let ptr = &cell.shared.ptr;
        let old = NonNull::new(ptr.load(Ordering::Acquire)).expect("live cell");
        let new = Box::into_raw(Box::new(data));

        // Only this writer ever changes ptr/global_version. A writer handoff
        // transfers exclusive ownership; readers never publish to these two
        // locations. Release the pointer first: acquiring version N implies
        // a later pointer load cannot precede the publication for N. Keep
        // both stores *before* the heavy barrier, never the reverse.
        ptr.store(new, Ordering::Release);
        cell.shared.global_version.store(next, Ordering::Release);
        cell.garbage.queue.push_back((current, Retired(old)));

        if cell.reclamation.due(next, cell.garbage_count()) {
            cell.collect_with(heavy, true)?;
        }
        Ok(())
    }
}
