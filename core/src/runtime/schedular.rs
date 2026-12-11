use alloc::sync::Arc;
use core::{
    cell::Cell, future::Future, mem::offset_of, pin::Pin, sync::atomic::Ordering, task::Context,
};

mod notify;
mod queue;
mod task;
mod vtable;
mod waker;

use crate::{
    runtime::schedular::task::{ErasedTask, Task},
    util::Defer,
};
use queue::Queue;

pub(crate) use self::notify::Listener;
use self::task::ErasedTaskPtr;

#[derive(Debug)]
pub enum SchedularPoll {
    /// Returns that the schedular should yield back to the root schedular.
    ShouldYield,
    /// There was no work to be done.
    Empty,
    /// No work could be done.
    Pending,
    /// Work was done, but we didn't finish.
    PendingProgress,
}

enum Next {
    Task(ErasedTaskPtr),
    Empty,
    Inconsistent,
}

/// Runs futures spawned inside the runtime.
///
/// Everything except `ready` is only touched while the runtime lock is held, so it uses plain
/// cells. `ready` is the one structure task wakers reach from other threads.
pub struct Schedular {
    len: Cell<usize>,
    /// Whether pollers already know about the tasks spawned since the last poll: either a poll
    /// is running and will pick them up, or waiting pollers were notified and will poll next.
    /// Saves a notification (and its fence) on every spawn.
    pollers_notified: Cell<bool>,
    /// Tasks waiting to be polled, in first-in first-out order, both newly spawned and woken.
    /// Each entry owns a reference to its task.
    ready: Arc<Queue>,
    all_next: Cell<Option<ErasedTaskPtr>>,
    all_prev: Cell<Option<ErasedTaskPtr>>,
}

impl Schedular {
    /// Create a new schedular.
    pub fn new() -> Self {
        let queue = Arc::new(Queue::new());
        unsafe {
            Pin::new_unchecked(&*queue).init();
        }
        Schedular {
            len: Cell::new(0),
            pollers_notified: Cell::new(false),
            ready: queue,
            all_prev: Cell::new(None),
            all_next: Cell::new(None),
        }
    }

    /// Returns if there are no pending tasks.
    pub fn is_empty(&self) -> bool {
        self.all_next.get().is_none()
    }

    /// Returns a registration that is notified whenever a task becomes ready to poll.
    pub fn listen(&self) -> Listener {
        self.ready.listen()
    }

    /// # Safety
    /// This function erases any lifetime associated with the future.
    /// Caller must ensure that either the future completes or is dropped before the lifetime
    pub unsafe fn push<F>(&self, f: F)
    where
        F: Future<Output = ()>,
    {
        let queue = Arc::downgrade(&self.ready);

        // These should always be the same as task has a repr(C);
        assert_eq!(offset_of!(Task<F>, head), offset_of!(Task<u8>, head));
        assert_eq!(offset_of!(Task<F>, body), offset_of!(Task<u8>, body));

        // The task starts out marked as queued, so wakes before its first poll are no-ops.
        // One reference for the all-list and one for the ready queue.
        let task = ErasedTask::new(Arc::new(Task::new(queue, f)));
        self.push_task_to_all(task.clone());
        Pin::new_unchecked(&*self.ready).push(ErasedTask::into_ptr(task).as_node_ptr());
        self.len.set(self.len.get() + 1);

        if !self.pollers_notified.replace(true) {
            self.ready.notify();
        }
    }

    /// Add a new task to the all task list.
    /// The all task list owns a reference to the task while it is in the list.
    unsafe fn push_task_to_all(&self, task: ErasedTask) {
        let task = ErasedTask::into_ptr(task);

        task.body().next.set(self.all_next.get());

        if let Some(x) = self.all_next.get() {
            x.body().prev.set(Some(task));
        }
        self.all_next.set(Some(task));
        if self.all_prev.get().is_none() {
            self.all_prev.set(Some(task));
        }
    }

    /// Removes the task from the all task list.
    /// Dropping the ownership the list has.
    unsafe fn pop_task_all(&self, task: ErasedTaskPtr) {
        // Leave the task marked as queued for good so its wakers never enqueue it again.
        task.body().queued.store(true, Ordering::Release);
        if !task.body().done.replace(true) {
            task.task_drop();
        }

        // detach the task from the all list
        if let Some(next) = task.body().next.get() {
            next.body().prev.set(task.body().prev.get())
        } else {
            self.all_prev.set(task.body().prev.get());
        }
        if let Some(prev) = task.body().prev.get() {
            prev.body().next.set(task.body().next.get())
        } else {
            self.all_next.set(task.body().next.get());
        }

        let _ = unsafe { ErasedTask::from_ptr(task) };
        // drop the ownership of the all list,
        // Task is now dropped or only owned by wakers or
        self.len.set(self.len.get() - 1);
    }

    /// Returns the next task to poll.
    ///
    /// A returned task is not done, so the all-list keeps it alive.
    unsafe fn next_task(&self) -> Next {
        loop {
            let node = match Pin::new_unchecked(&*self.ready).pop() {
                queue::Pop::Empty => return Next::Empty,
                queue::Pop::Inconsistant => return Next::Inconsistent,
                queue::Pop::Value(x) => x,
            };
            // Take back the reference the waker handed to the queue. A task that finished after
            // it was queued is only kept alive by that reference, so dropping it frees the task.
            let task = ErasedTask::from_ptr(ErasedTaskPtr::from_nonnull(node.cast()));
            if !task.body().done.get() {
                return Next::Task(ErasedTask::as_ptr(&task));
            }
        }
    }

    pub unsafe fn poll(&self, cx: &mut Context) -> SchedularPoll {
        // Tasks spawned while polling are picked up by this poll. Once it returns, the next spawn
        // has to notify again.
        self.pollers_notified.set(true);
        let _reset = Defer::new((), |_| self.pollers_notified.set(false));

        if self.is_empty() {
            // No tasks, nothing to be done.
            return SchedularPoll::Empty;
        }

        let mut iteration = 0;
        let mut requeued = 0;

        loop {
            let task = match self.next_task() {
                Next::Task(task) => task,
                Next::Empty if iteration > 0 => return SchedularPoll::PendingProgress,
                Next::Empty => return SchedularPoll::Pending,
                Next::Inconsistent => {
                    // A waker is midway through pushing; try again on the next poll.
                    cx.waker().wake_by_ref();
                    return SchedularPoll::ShouldYield;
                }
            };

            let prev = task.body().queued.swap(false, Ordering::AcqRel);
            debug_assert!(prev);

            // If polling panics the task must still be removed from the list.
            let remove = Defer::new((), |_| self.pop_task_all(task));
            let waker = waker::borrow(task);
            iteration += 1;

            if task
                .task_drive(&mut Context::from_waker(&waker))
                .is_pending()
            {
                remove.take();
                // Give the parent executor a chance to run once every task had a turn, or once
                // a few tasks woke themselves straight away: parked tasks count towards `len`,
                // so a busy task could otherwise hold on for a long time.
                requeued += task.body().queued.load(Ordering::Relaxed) as usize;
                if requeued > 2 || iteration > self.len.get() {
                    cx.waker().wake_by_ref();
                    return SchedularPoll::ShouldYield;
                }
            }
        }
    }

    /// Remove all tasks from the list.
    pub fn clear(&self) {
        // Clear all pending futures from the all list
        while let Some(c) = self.all_next.get() {
            unsafe { self.pop_task_all(c) }
        }

        loop {
            let cur = match unsafe { Pin::new_unchecked(&*self.ready).pop() } {
                queue::Pop::Empty => break,
                queue::Pop::Value(x) => x,
                queue::Pop::Inconsistant => {
                    #[cfg(feature = "std")]
                    std::thread::yield_now();
                    continue;
                }
            };

            unsafe { ErasedTask::from_ptr(ErasedTaskPtr::from_nonnull(cur.cast())) };
        }
    }
}

impl Drop for Schedular {
    fn drop(&mut self) {
        self.clear()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use alloc::{rc::Rc, vec::Vec};
    use core::{
        cell::RefCell,
        future::poll_fn,
        task::{Poll, Waker},
    };

    fn poll_once(schedular: &Schedular) -> SchedularPoll {
        unsafe { schedular.poll(&mut Context::from_waker(Waker::noop())) }
    }

    /// Completes after waking itself `n` times, recording every poll.
    fn yield_n(
        log: Rc<RefCell<Vec<&'static str>>>,
        name: &'static str,
        mut n: usize,
    ) -> impl Future<Output = ()> {
        poll_fn(move |cx| {
            log.borrow_mut().push(name);
            if n == 0 {
                return Poll::Ready(());
            }
            n -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        })
    }

    #[test]
    fn spawned_tasks_first_run_in_spawn_order() {
        let schedular = Schedular::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        for name in ["a", "b", "c"] {
            unsafe { schedular.push(yield_n(log.clone(), name, 0)) };
        }
        while !matches!(poll_once(&schedular), SchedularPoll::Empty) {}
        assert_eq!(*log.borrow(), ["a", "b", "c"]);
    }

    #[test]
    fn spawn_chain_does_not_starve_woken_task() {
        fn chain<'a>(schedular: &'a Schedular, log: Rc<RefCell<Vec<&'static str>>>, left: usize) {
            let future = async move {
                log.borrow_mut().push("chain");
                if left > 0 {
                    chain(schedular, log, left - 1);
                }
            };
            unsafe { schedular.push(future) };
        }

        let schedular = &Schedular::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        unsafe { schedular.push(yield_n(log.clone(), "woken", 1)) };
        chain(schedular, log.clone(), 1_000);
        while !matches!(poll_once(schedular), SchedularPoll::Empty) {}

        let log = log.borrow();
        let second_woken = log.iter().rposition(|x| *x == "woken").unwrap();
        assert!(
            second_woken < 10,
            "woken task waited for {second_woken} polls"
        );
    }

    #[test]
    fn spawn_notifies_waiting_pollers_once_per_poll() {
        use core::sync::atomic::AtomicUsize;
        use futures_rs::task::ArcWake;

        #[derive(Default)]
        struct WakeCount(AtomicUsize);
        impl ArcWake for WakeCount {
            fn wake_by_ref(this: &Arc<Self>) {
                this.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let schedular = Schedular::new();
        let count = Arc::new(WakeCount::default());
        let waker = futures_rs::task::waker(count.clone());
        let mut listener = schedular.listen();
        let wakes = || count.0.load(Ordering::SeqCst);

        listener.register(&mut Context::from_waker(&waker));
        unsafe { schedular.push(async {}) };
        assert_eq!(wakes(), 1);

        // Already woken and not polled yet: a second spawn has nothing to add.
        unsafe { schedular.push(async {}) };
        assert_eq!(wakes(), 1);

        listener.register(&mut Context::from_waker(&waker));
        while !matches!(poll_once(&schedular), SchedularPoll::Empty) {}
        listener.register(&mut Context::from_waker(&waker));
        unsafe { schedular.push(async {}) };
        assert_eq!(wakes(), 2);
    }

    #[test]
    fn self_waking_task_yields_despite_parked_tasks() {
        let schedular = Schedular::new();
        for _ in 0..1_000 {
            unsafe { schedular.push(poll_fn(|_| Poll::<()>::Pending)) };
        }
        // Let the parked tasks take their first poll.
        while !matches!(poll_once(&schedular), SchedularPoll::Pending) {}

        let log = Rc::new(RefCell::new(Vec::new()));
        unsafe { schedular.push(yield_n(log.clone(), "hot", usize::MAX)) };
        assert!(matches!(poll_once(&schedular), SchedularPoll::ShouldYield));
        assert!(
            log.borrow().len() <= 3,
            "polled {} times",
            log.borrow().len()
        );
    }
}
