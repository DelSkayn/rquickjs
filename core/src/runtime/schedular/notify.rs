use alloc::{sync::Arc, vec::Vec};
use core::{
    cell::UnsafeCell,
    hint,
    ops::{Deref, DerefMut},
    sync::atomic::{fence, AtomicBool, Ordering},
    task::{Context, Waker},
};

/// Wakes every waiting poller. `armed` lets `notify` skip the lock when nobody waits: both sides
/// fence between their write and their read, so neither can miss the other.
pub(crate) struct Notifier {
    armed: AtomicBool,
    waiters: SpinLock<Waiters>,
}

/// Each notification starts a new generation, invalidating every slot.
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

    /// Call after making the new work visible.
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
        // Outside the lock, as a waker may register again straight away.
        wakers.drain(..).flatten().for_each(Waker::wake);
        // Reuse the buffer unless a listener already registered.
        let mut waiters = self.waiters.lock();
        if waiters.wakers.is_empty() {
            waiters.wakers = wakers;
        }
    }
}

pub(crate) struct Listener {
    notifier: Arc<Notifier>,
    /// `(generation, index)` in [`Waiters::wakers`].
    slot: Option<(u64, usize)>,
}

impl Listener {
    pub fn new(notifier: Arc<Notifier>) -> Self {
        Self {
            notifier,
            slot: None,
        }
    }

    /// Call before checking for work.
    pub fn register(&mut self, cx: &mut Context<'_>) {
        let waker = cx.waker();
        let replaced = {
            let mut waiters = self.notifier.waiters.lock();
            let generation = waiters.generation;
            match self.slot {
                Some((g, index)) if g == generation => {
                    let slot = &mut waiters.wakers[index];
                    match slot {
                        Some(current) if current.will_wake(waker) => None,
                        _ => slot.replace(waker.clone()),
                    }
                }
                _ => {
                    self.slot = Some((generation, waiters.wakers.len()));
                    waiters.wakers.push(Some(waker.clone()));
                    None
                }
            }
        };
        // Dropped outside the lock, as a waker's drop may re-enter the notifier.
        drop(replaced);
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

/// Usable without `std`; held briefly and never while waking.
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
    #[cfg(not(target_family = "wasm"))]
    fn replaced_waker_is_dropped_outside_the_lock() {
        struct DropsListener {
            _peer: Listener,
        }
        impl ArcWake for DropsListener {
            fn wake_by_ref(_: &Arc<Self>) {}
        }

        let notifier = Arc::new(Notifier::new());
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread_notifier = notifier.clone();
        std::thread::spawn(move || {
            let mut peer = Listener::new(thread_notifier.clone());
            peer.register(&mut Context::from_waker(Waker::noop()));
            let reentrant = Arc::new(DropsListener { _peer: peer });
            let reentrant_waker = futures_rs::task::waker(reentrant);

            let mut listener = Listener::new(thread_notifier);
            listener.register(&mut Context::from_waker(&reentrant_waker));
            drop(reentrant_waker);
            // Replacing the waker drops its last reference, which drops `peer`.
            listener.register(&mut Context::from_waker(Waker::noop()));
            done_tx.send(()).unwrap();
        });
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok(),
            "re-entrant waker drop deadlocked"
        );
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn waker_can_register_again_from_wake() {
        struct Reregisters(std::sync::Mutex<Option<Listener>>);
        impl ArcWake for Reregisters {
            fn wake_by_ref(this: &Arc<Self>) {
                if let Some(listener) = this.0.lock().unwrap().as_mut() {
                    listener.register(&mut Context::from_waker(Waker::noop()));
                }
            }
        }

        let notifier = Arc::new(Notifier::new());
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread_notifier = notifier.clone();
        std::thread::spawn(move || {
            let reentrant = Arc::new(Reregisters(std::sync::Mutex::new(Some(Listener::new(
                thread_notifier.clone(),
            )))));
            let mut listener = Listener::new(thread_notifier.clone());
            listener.register(&mut Context::from_waker(&futures_rs::task::waker(
                reentrant,
            )));
            thread_notifier.notify();
            done_tx.send(()).unwrap();
        });
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok(),
            "re-entrant wake deadlocked"
        );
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
