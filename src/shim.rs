#[cfg(not(all(feature = "loom", swmr_loom)))]
pub use core::{
    cell::Cell,
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};
#[cfg(all(feature = "loom", swmr_loom))]
pub use loom::{
    cell::Cell,
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};

#[cfg(not(all(feature = "loom", swmr_loom)))]
mod memory {
    #[cfg(feature = "std")]
    mod inner {
        pub use std::{boxed::Box, collections::VecDeque, sync::Arc, vec::Vec};
    }

    #[cfg(not(feature = "std"))]
    mod inner {
        pub use alloc::{boxed::Box, collections::VecDeque, sync::Arc, vec::Vec};
    }

    pub use inner::*;
}

#[cfg(all(feature = "loom", swmr_loom))]
mod memory {
    pub use loom::sync::Arc;
    pub use std::{boxed::Box, collections::VecDeque, vec::Vec};
}

pub use memory::*;

// Lock (Mutex) Abstraction
#[cfg(all(feature = "loom", swmr_loom))]
mod loom_mutex {
    use loom::sync::{Mutex as LoomMutex, MutexGuard};

    pub struct Mutex<T>(LoomMutex<T>);

    impl<T> Mutex<T> {
        #[inline]
        pub fn new(t: T) -> Self {
            Self(LoomMutex::new(t))
        }

        #[inline]
        pub fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
}

#[cfg(all(feature = "loom", swmr_loom))]
pub use loom_mutex::Mutex;

#[cfg(not(all(feature = "loom", swmr_loom)))]
mod locks {
    #[cfg(feature = "std")]
    mod std_mutex {
        use std::ops::{Deref, DerefMut};
        use std::sync;

        /// Like `std::sync::Mutex` except that it does not poison itself.
        pub struct Mutex<T: ?Sized>(sync::Mutex<T>);

        impl<T> Mutex<T> {
            #[inline]
            pub fn new(t: T) -> Self {
                Self(sync::Mutex::new(t))
            }
        }

        impl<T: ?Sized> Mutex<T> {
            #[inline]
            pub fn lock(&self) -> MutexGuard<'_, T> {
                MutexGuard(self.0.lock().unwrap_or_else(|e| e.into_inner()))
            }
        }

        pub struct MutexGuard<'a, T: ?Sized + 'a>(sync::MutexGuard<'a, T>);

        impl<'a, T: ?Sized> Deref for MutexGuard<'a, T> {
            type Target = T;
            #[inline]
            fn deref(&self) -> &T {
                self.0.deref()
            }
        }

        impl<'a, T: ?Sized> DerefMut for MutexGuard<'a, T> {
            #[inline]
            fn deref_mut(&mut self) -> &mut T {
                self.0.deref_mut()
            }
        }
    }

    #[cfg(feature = "std")]
    pub use std_mutex::Mutex;

    #[cfg(not(feature = "std"))]
    pub use spin::Mutex;
}

#[cfg(not(all(feature = "loom", swmr_loom)))]
pub use locks::*;

// Ensure a compile error in no_std environment without spin feature.
// 确保在 no_std 且没有 spin 的情况下报错
#[cfg(all(
    not(feature = "std"),
    not(feature = "spin"),
    not(all(feature = "loom", swmr_loom))
))]
compile_error!("To use swmr-cell in no_std, you must enable the 'spin' feature or 'loom' feature.");
