use alloc::{sync::Arc, vec::Vec};
use core::{
    cell::{Cell, RefCell},
    future::Future,
    mem::offset_of,
    pin::Pin,
    sync::atomic::Ordering,
    task::Context,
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
    /// Tasks spawned since the last poll. Spawning requires the runtime lock, so new tasks skip
    /// the cross-thread queue. Entries do not own a reference: the all-list keeps them alive.
    /// Popped last-in first-out, so a freshly spawned child runs while it is still in cache.
    spawned: RefCell<Vec<ErasedTaskPtr>>,
    /// Tasks re-queued by their waker. Each entry owns a reference to its task.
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
            spawned: RefCell::new(Vec::new()),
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
        let task = ErasedTask::new(Arc::new(Task::new(queue, f)));
        let task = self.push_task_to_all(task);
        self.spawned.borrow_mut().push(task);
        self.len.set(self.len.get() + 1);

        self.ready.notify();
    }

    /// Add a new task to the all task list.
    /// The all task list owns a reference to the task while it is in the list.
    unsafe fn push_task_to_all(&self, task: ErasedTask) -> ErasedTaskPtr {
        let task = ErasedTask::into_ptr(task);

        task.body().next.set(self.all_next.get());

        if let Some(x) = self.all_next.get() {
            x.body().prev.set(Some(task));
        }
        self.all_next.set(Some(task));
        if self.all_prev.get().is_none() {
            self.all_prev.set(Some(task));
        }
        task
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

    /// Returns the next task to poll, preferring newly spawned tasks.
    ///
    /// A returned task is not done, so the all-list keeps it alive.
    unsafe fn next_task(&self) -> Next {
        if let Some(task) = self.spawned.borrow_mut().pop() {
            return Next::Task(task);
        }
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
        if self.is_empty() {
            // No tasks, nothing to be done.
            return SchedularPoll::Empty;
        }

        let mut iteration = 0;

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
                // Once every task had a turn, give the parent executor a chance to run. Tasks that
                // woke themselves were pushed to the back of the queue and wait for the next round.
                if iteration > self.len.get() {
                    cx.waker().wake_by_ref();
                    return SchedularPoll::ShouldYield;
                }
            }
        }
    }

    /// Remove all tasks from the list.
    pub fn clear(&self) {
        // The spawned list does not own its tasks, so empty it before they are freed.
        self.spawned.borrow_mut().clear();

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
