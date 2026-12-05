use alloc::sync::Arc;
use core::{
    future::Future,
    pin::Pin,
    sync::atomic::{fence, AtomicBool, Ordering},
    task::Context,
};

use event_listener::{Event, EventListener, Listener as _};

/// Wakes every poller waiting for scheduler work.
///
/// Notifying an [`Event`] always takes its internal lock, which is far too slow for every spawn
/// and wake. `armed` gates it: pollers set it before checking for work and notifiers only touch
/// the event if it was set. Both sides fence between their write and their read, so either the
/// poller sees the new work or the notifier sees the poller.
pub(crate) struct Notifier {
    event: Event,
    armed: AtomicBool,
}

impl Notifier {
    pub fn new() -> Self {
        Self {
            event: Event::new(),
            armed: AtomicBool::new(false),
        }
    }

    /// Wakes all registered pollers. Call after making the new work visible.
    pub fn notify(&self) {
        fence(Ordering::SeqCst);
        if self.armed.load(Ordering::Relaxed) && self.armed.swap(false, Ordering::Relaxed) {
            self.event.notify(usize::MAX);
        }
    }
}

/// A poller's registration with a [`Notifier`].
pub(crate) struct Listener {
    notifier: Arc<Notifier>,
    listener: Option<EventListener>,
}

impl Listener {
    pub fn new(notifier: Arc<Notifier>) -> Self {
        Self {
            notifier,
            listener: None,
        }
    }

    /// Registers the waker in `cx` to be woken by the next notification.
    /// Call before checking for work, so work added after the check is never missed.
    pub fn register(&mut self, cx: &mut Context<'_>) {
        loop {
            let listener = self
                .listener
                .get_or_insert_with(|| self.notifier.event.listen());
            if Pin::new(listener).poll(cx).is_pending() {
                break;
            }
            // Already notified: rearm, as that notification is consumed by the work check.
            self.listener = None;
        }
        self.notifier.armed.store(true, Ordering::Relaxed);
        fence(Ordering::SeqCst);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(listener) = self.listener.take() {
            // Every waiter was notified; cancellation must not forward its
            // notification and spuriously reschedule another waiter.
            listener.discard();
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use core::task::Waker;
    use futures_rs::task::ArcWake;

    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl ArcWake for WakeCount {
        fn wake_by_ref(this: &Arc<Self>) {
            this.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn notification_before_first_poll_is_rearmed() {
        let notifier = Arc::new(Notifier::new());
        // Another registered poller arms the notifier, so the notification below reaches the
        // event listener that has not been polled yet.
        let mut peer = Listener::new(notifier.clone());
        peer.register(&mut Context::from_waker(Waker::noop()));
        let mut listener = Listener::new(notifier.clone());
        listener.listener = Some(notifier.event.listen());
        notifier.notify();
        assert!(Pin::new(listener.listener.as_mut().unwrap())
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_ready());
        listener.listener = Some(notifier.event.listen());
        peer.register(&mut Context::from_waker(Waker::noop()));
        notifier.notify();

        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        listener.register(&mut Context::from_waker(&waker));
        assert_eq!(count.0.load(Ordering::SeqCst), 0);
        notifier.notify();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);

        let next_count = Arc::new(WakeCount::default());
        let next_waker = futures_rs::task::waker(next_count.clone());
        listener.register(&mut Context::from_waker(&next_waker));
        notifier.notify();
        assert_eq!(next_count.0.load(Ordering::SeqCst), 1);
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancelling_notified_listener_does_not_notify_new_listener() {
        let notifier = Arc::new(Notifier::new());
        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        let mut notified = Listener::new(notifier.clone());
        notified.register(&mut Context::from_waker(&waker));
        notifier.notify();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);

        let mut next = Listener::new(notifier.clone());
        next.register(&mut Context::from_waker(&waker));
        drop(notified);
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        notifier.notify();
        assert_eq!(count.0.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn notify_without_armed_listener_skips_event() {
        let notifier = Arc::new(Notifier::new());
        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        let mut listener = Listener::new(notifier.clone());
        listener.register(&mut Context::from_waker(&waker));

        notifier.notify();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert!(!notifier.armed.load(Ordering::SeqCst));

        // Re-registering after a notification must arm the notifier again.
        listener.register(&mut Context::from_waker(&waker));
        assert!(notifier.armed.load(Ordering::SeqCst));
        notifier.notify();
        assert_eq!(count.0.load(Ordering::SeqCst), 2);
    }
}
