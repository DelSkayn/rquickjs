use alloc::sync::Arc;
use core::{
    mem::ManuallyDrop,
    pin::Pin,
    ptr::NonNull,
    sync::atomic::Ordering,
    task::{RawWaker, RawWakerVTable, Waker},
};

use super::{
    queue::Queue,
    task::{ErasedTask, ErasedTaskPtr},
    Task,
};

unsafe fn task_ptr(ptr: *const ()) -> ErasedTaskPtr {
    ErasedTaskPtr::from_nonnull(NonNull::new_unchecked(ptr as *mut Task<()>))
}

unsafe fn schedular_clone(ptr: *const ()) -> RawWaker {
    task_ptr(ptr).task_incr();
    RawWaker::new(ptr, &SCHEDULAR_WAKER_V_TABLE)
}

/// On success the caller must push one reference to the task onto the returned queue.
unsafe fn claim(task: ErasedTaskPtr) -> Option<Arc<Queue>> {
    task.body()
        .queued
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .ok()?;
    // Owned, as the task may be freed as soon as it is pushed.
    Some(task.body().queue.clone())
}

unsafe fn schedular_wake(ptr: *const ()) {
    let task = ErasedTask::from_ptr(task_ptr(ptr));
    if let Some(queue) = claim(ErasedTask::as_ptr(&task)) {
        Pin::new_unchecked(&*queue).push(ErasedTask::into_ptr(task).as_node_ptr());
        queue.notify();
    }
}

unsafe fn schedular_wake_ref(ptr: *const ()) {
    let task = task_ptr(ptr);
    if let Some(queue) = claim(task) {
        task.task_incr();
        Pin::new_unchecked(&*queue).push(task.as_node_ptr());
        queue.notify();
    }
}

unsafe fn schedular_drop(ptr: *const ()) {
    task_ptr(ptr).task_decr();
}

static SCHEDULAR_WAKER_V_TABLE: RawWakerVTable = RawWakerVTable::new(
    schedular_clone,
    schedular_wake,
    schedular_wake_ref,
    schedular_drop,
);

/// A waker that does not own a reference count.
///
/// # Safety
/// The task must stay alive for as long as the returned waker is used.
pub unsafe fn borrow(task: ErasedTaskPtr) -> ManuallyDrop<Waker> {
    let ptr = task.as_nonnull().as_ptr();
    // SAFETY: never dropped, so the reference count this waker does not own is never released.
    ManuallyDrop::new(unsafe {
        Waker::from_raw(RawWaker::new(ptr.cast(), &SCHEDULAR_WAKER_V_TABLE))
    })
}
