use core::{
    future::Future,
    ops::{Deref, DerefMut},
    pin::Pin,
    task::{ready, Context, Poll},
};

use alloc::sync::Arc;
use async_lock::{futures::LockArc, Mutex, MutexGuard, MutexGuardArc};

use super::r#async::InnerRuntime;

#[cfg(feature = "parallel")]
use std::sync::Mutex as StdMutex;
#[cfg(feature = "parallel")]
use std::thread::{self, ThreadId};

/// Async runtime mutex that records the thread currently inside the critical section.
///
/// `WithFuture::Drop` uses that record to tell same-thread lock ownership from
/// contention by another thread. The lock itself stays non-reentrant.
pub(crate) struct TrackedMutex {
    mutex: Arc<Mutex<InnerRuntime>>,
    #[cfg(feature = "parallel")]
    owner: StdMutex<Option<ThreadId>>,
}

pub(crate) struct TrackedGuard<'a> {
    guard: MutexGuard<'a, InnerRuntime>,
    mutex: &'a TrackedMutex,
}

pub(crate) struct TrackedGuardArc {
    guard: MutexGuardArc<InnerRuntime>,
    mutex: Arc<TrackedMutex>,
}

pub(crate) struct TrackedLock<'a> {
    mutex: &'a TrackedMutex,
    inner: async_lock::futures::Lock<'a, InnerRuntime>,
}

pub(crate) struct TrackedLockArc {
    mutex: Arc<TrackedMutex>,
    inner: LockArc<InnerRuntime>,
}

impl TrackedMutex {
    #[allow(clippy::arc_with_non_send_sync)]
    pub(crate) fn new(runtime: InnerRuntime) -> Self {
        Self {
            mutex: Arc::new(Mutex::new(runtime)),
            #[cfg(feature = "parallel")]
            owner: StdMutex::new(None),
        }
    }

    pub(crate) fn lock(&self) -> TrackedLock<'_> {
        TrackedLock {
            mutex: self,
            inner: self.mutex.lock(),
        }
    }

    pub(crate) fn try_lock(&self) -> Option<TrackedGuard<'_>> {
        let guard = self.mutex.try_lock()?;
        self.claim_owner();
        Some(TrackedGuard { guard, mutex: self })
    }

    pub(crate) fn lock_arc(self: &Arc<Self>) -> TrackedLockArc {
        TrackedLockArc {
            mutex: self.clone(),
            inner: self.mutex.lock_arc(),
        }
    }

    /// Blocks until the mutex is acquired.
    ///
    /// Used from `Drop`, which cannot `.await`. Callers must not invoke this
    /// while the current thread already owns the lock.
    #[cfg(feature = "parallel")]
    pub(crate) fn lock_blocking(&self) -> TrackedGuard<'_> {
        #[cfg(all(feature = "std", not(target_family = "wasm")))]
        {
            let guard = self.mutex.lock_blocking();
            self.claim_owner();
            TrackedGuard { guard, mutex: self }
        }

        #[cfg(not(all(feature = "std", not(target_family = "wasm"))))]
        {
            loop {
                if let Some(guard) = self.try_lock() {
                    return guard;
                }
                core::hint::spin_loop();
            }
        }
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn held_by_current_thread(&self) -> bool {
        *self.lock_owner() == Some(thread::current().id())
    }

    fn claim_owner(&self) {
        #[cfg(feature = "parallel")]
        {
            *self.lock_owner() = Some(thread::current().id());
        }
    }

    fn clear_owner(&self) {
        #[cfg(feature = "parallel")]
        {
            *self.lock_owner() = None;
        }
    }

    #[cfg(feature = "parallel")]
    fn lock_owner(&self) -> std::sync::MutexGuard<'_, Option<ThreadId>> {
        self.owner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl TrackedGuardArc {
    /// Refresh the recorded owner after a `Send` future that held this guard is
    /// polled on a different thread.
    pub(crate) fn refresh_owner(&self) {
        self.mutex.claim_owner();
    }
}

impl Drop for TrackedGuard<'_> {
    fn drop(&mut self) {
        // Clear while the mutex is still held so another thread cannot acquire
        // and publish itself as owner before this store.
        self.mutex.clear_owner();
    }
}

impl Drop for TrackedGuardArc {
    fn drop(&mut self) {
        self.mutex.clear_owner();
    }
}

impl Deref for TrackedGuard<'_> {
    type Target = InnerRuntime;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for TrackedGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Deref for TrackedGuardArc {
    type Target = InnerRuntime;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for TrackedGuardArc {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<'a> Future for TrackedLock<'a> {
    type Output = TrackedGuard<'a>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: `inner` is not moved while it is pending.
        let guard = ready!(unsafe { Pin::new_unchecked(&mut this.inner) }.poll(cx));
        this.mutex.claim_owner();
        Poll::Ready(TrackedGuard {
            guard,
            mutex: this.mutex,
        })
    }
}

impl Future for TrackedLockArc {
    type Output = TrackedGuardArc;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: `inner` is not moved while it is pending.
        let guard = ready!(unsafe { Pin::new_unchecked(&mut this.inner) }.poll(cx));
        this.mutex.claim_owner();
        Poll::Ready(TrackedGuardArc {
            guard,
            mutex: this.mutex.clone(),
        })
    }
}

#[cfg(feature = "parallel")]
unsafe impl Send for TrackedLock<'_> {}
#[cfg(feature = "parallel")]
unsafe impl Send for TrackedLockArc {}
#[cfg(feature = "parallel")]
unsafe impl Send for TrackedGuard<'_> {}
#[cfg(feature = "parallel")]
unsafe impl Send for TrackedGuardArc {}
