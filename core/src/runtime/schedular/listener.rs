use alloc::sync::Arc;
use core::{future::Future, pin::Pin, task::Context};

use event_listener::{Event, EventListener, Listener as _};

pub(crate) struct Listener {
    event: Arc<Event>,
    listener: Option<EventListener>,
}

impl Listener {
    pub fn new(event: Arc<Event>) -> Self {
        Self {
            event,
            listener: None,
        }
    }

    pub fn register(&mut self, cx: &mut Context<'_>) {
        loop {
            let listener = self.listener.get_or_insert_with(|| self.event.listen());
            if Pin::new(listener).poll(cx).is_pending() {
                return;
            }
            // A notification may arrive before the first poll stores a waker.
            // Rearm before checking work so returning Pending cannot lose it.
            self.listener = None;
        }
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
        let event = Arc::new(Event::new());
        let mut listener = Listener::new(event.clone());
        listener.listener = Some(event.listen());
        event.notify(usize::MAX);

        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        listener.register(&mut Context::from_waker(&waker));
        assert_eq!(count.0.load(Ordering::SeqCst), 0);
        event.notify(usize::MAX);
        assert_eq!(count.0.load(Ordering::SeqCst), 1);

        let next_count = Arc::new(WakeCount::default());
        let next_waker = futures_rs::task::waker(next_count.clone());
        listener.register(&mut Context::from_waker(&next_waker));
        event.notify(usize::MAX);
        assert_eq!(next_count.0.load(Ordering::SeqCst), 1);
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancelling_notified_listener_does_not_notify_new_listener() {
        let event = Arc::new(Event::new());
        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        let mut notified = Listener::new(event.clone());
        notified.register(&mut Context::from_waker(&waker));
        event.notify(usize::MAX);
        assert_eq!(count.0.load(Ordering::SeqCst), 1);

        let mut next = Listener::new(event.clone());
        next.register(&mut Context::from_waker(&waker));
        drop(notified);
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        event.notify(usize::MAX);
        assert_eq!(count.0.load(Ordering::SeqCst), 2);
    }
}
