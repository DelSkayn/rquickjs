use alloc::{sync::Arc, vec::Vec};
use core::{
    cell::UnsafeCell,
    hint,
    ops::{Deref, DerefMut},
    sync::atomic::{fence, AtomicBool, Ordering},
    task::{Context, Waker},
};

/// Wakes every poller waiting for scheduler work.
///
/// Pollers come and go independently (`drive`, `idle`, `async_with` futures), so every registered
/// waker must be woken, not just the latest one.
///
/// `armed` keeps notification off the hot path: pollers set it before checking for work and
/// notifiers only take the lock if it was set. Both sides fence between their write and their
/// read, so either the poller sees the new work or the notifier sees the poller.
pub(crate) struct Notifier {
    armed: AtomicBool,
    waiters: SpinLock<Waiters>,
}

/// Wakers registered since the last notification.
///
/// Each notification starts a new generation, so a listener knows its slot is gone without the
/// notifier having to tell it.
#[derive(Default)]
struct Waiters {
    generation: u64,
    wakers: Vec<Option<Waker>>,
}

impl Notifier {
    pub fn new() -> Self {
        Self {
            armed: AtomicBool::new(false),
            waiters: SpinLock::new(Waiters::default()),
        }
    }

    /// Wakes all registered pollers. Call after making the new work visible.
    pub fn notify(&self) {
        fence(Ordering::SeqCst);
        if !(self.armed.load(Ordering::Relaxed) && self.armed.swap(false, Ordering::Relaxed)) {
            return;
        }
        let mut wakers = {
            let mut waiters = self.waiters.lock();
            waiters.generation += 1;
            core::mem::take(&mut waiters.wakers)
        };
        // Woken outside the lock, as a waker may register again straight away.
        wakers.drain(..).flatten().for_each(Waker::wake);
        // Hand the buffer back so registering does not allocate on every wake cycle, unless a
        // listener already took a slot in the new generation.
        let mut waiters = self.waiters.lock();
        if waiters.wakers.is_empty() {
            waiters.wakers = wakers;
        }
    }
}

/// A poller's registration with a [`Notifier`].
pub(crate) struct Listener {
    notifier: Arc<Notifier>,
    /// `(generation, index)` of this listener's slot in [`Waiters::wakers`].
    slot: Option<(u64, usize)>,
}

impl Listener {
    pub fn new(notifier: Arc<Notifier>) -> Self {
        Self {
            notifier,
            slot: None,
        }
    }

    /// Registers the waker in `cx` to be woken by the next notification.
    /// Call before checking for work, so work added after the check is never missed.
    pub fn register(&mut self, cx: &mut Context<'_>) {
        {
            let mut waiters = self.notifier.waiters.lock();
            let generation = waiters.generation;
            match self.slot {
                Some((g, index)) if g == generation => match &mut waiters.wakers[index] {
                    Some(waker) => waker.clone_from(cx.waker()),
                    slot => *slot = Some(cx.waker().clone()),
                },
                _ => {
                    self.slot = Some((generation, waiters.wakers.len()));
                    waiters.wakers.push(Some(cx.waker().clone()));
                }
            }
        }
        self.notifier.armed.store(true, Ordering::Relaxed);
        fence(Ordering::SeqCst);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some((generation, index)) = self.slot {
            let waker = {
                let mut waiters = self.notifier.waiters.lock();
                if waiters.generation != generation {
                    return;
                }
                waiters.wakers[index].take()
            };
            drop(waker);
        }
    }
}

/// A minimal lock for the waiter list, usable without `std`.
///
/// Only held for a few instructions and an occasional `Vec` growth, never while waking.
struct SpinLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: access to `value` is serialized by `locked`.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    fn lock(&self) -> SpinGuard<'_, T> {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while self.locked.load(Ordering::Relaxed) {
                hint::spin_loop();
            }
        }
        SpinGuard(self)
    }
}

struct SpinGuard<'a, T>(&'a SpinLock<T>);

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock, so no other reference to `value` exists.
        unsafe { &*self.0.value.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard holds the lock, so no other reference to `value` exists.
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for SpinGuard<'_, T> {
    fn drop(&mut self) {
        self.0.locked.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use core::sync::atomic::AtomicUsize;
    use futures_rs::task::ArcWake;

    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl ArcWake for WakeCount {
        fn wake_by_ref(this: &Arc<Self>) {
            this.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counter() -> (Arc<WakeCount>, Waker) {
        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        (count, waker)
    }

    fn wakes(count: &WakeCount) -> usize {
        count.0.load(Ordering::SeqCst)
    }

    #[test]
    fn notify_wakes_every_listener() {
        let notifier = Arc::new(Notifier::new());
        let (count_a, waker_a) = counter();
        let (count_b, waker_b) = counter();
        let mut a = Listener::new(notifier.clone());
        let mut b = Listener::new(notifier.clone());
        a.register(&mut Context::from_waker(&waker_a));
        b.register(&mut Context::from_waker(&waker_b));

        notifier.notify();
        assert_eq!((wakes(&count_a), wakes(&count_b)), (1, 1));

        // Both are consumed until they register again.
        notifier.notify();
        assert_eq!((wakes(&count_a), wakes(&count_b)), (1, 1));

        a.register(&mut Context::from_waker(&waker_a));
        notifier.notify();
        assert_eq!((wakes(&count_a), wakes(&count_b)), (2, 1));
    }

    #[test]
    fn dropped_listener_is_not_woken() {
        let notifier = Arc::new(Notifier::new());
        let (count_a, waker_a) = counter();
        let (count_b, waker_b) = counter();
        let mut a = Listener::new(notifier.clone());
        let mut b = Listener::new(notifier.clone());
        a.register(&mut Context::from_waker(&waker_a));
        b.register(&mut Context::from_waker(&waker_b));

        drop(a);
        notifier.notify();
        assert_eq!((wakes(&count_a), wakes(&count_b)), (0, 1));
    }

    #[test]
    fn register_replaces_previous_waker() {
        let notifier = Arc::new(Notifier::new());
        let (old_count, old_waker) = counter();
        let (new_count, new_waker) = counter();
        let mut listener = Listener::new(notifier.clone());
        listener.register(&mut Context::from_waker(&old_waker));
        listener.register(&mut Context::from_waker(&new_waker));

        notifier.notify();
        assert_eq!((wakes(&old_count), wakes(&new_count)), (0, 1));
        assert!(notifier.waiters.lock().wakers.is_empty());
    }

    #[test]
    fn notify_without_armed_listener_skips_lock() {
        let notifier = Arc::new(Notifier::new());
        notifier.notify();
        assert_eq!(notifier.waiters.lock().generation, 0);

        let (count, waker) = counter();
        let mut listener = Listener::new(notifier.clone());
        listener.register(&mut Context::from_waker(&waker));
        notifier.notify();
        assert_eq!(wakes(&count), 1);
        assert_eq!(notifier.waiters.lock().generation, 1);
        assert!(!notifier.armed.load(Ordering::SeqCst));

        notifier.notify();
        assert_eq!(notifier.waiters.lock().generation, 1);
    }
}
