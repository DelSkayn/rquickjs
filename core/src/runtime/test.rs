//! Scheduler notifications for `AsyncRuntime::drive()` (drivers) and
//! `AsyncContext::async_with()` (callers).
//!
//! Each poller gets a distinct waker: joining futures on one executor task could
//! give them the same waker and hide an overwritten registration. Wake assertions
//! precede manual repolling, which could otherwise process the queued work and
//! hide the fact that an executor would never have scheduled that poll.
//!
//! Permanently pending caller roots isolate scheduler notifications from the
//! root future's own wakes. Reference counts are checked before runtime teardown
//! or another notification can release stale registrations.

use std::{
    future::{pending, Future},
    pin::{pin, Pin},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::{Context, Poll},
};

use futures_rs::{channel::oneshot, executor::block_on, task::ArcWake};

use crate::{AsyncContext, AsyncRuntime, Promise};

// A waker clone owns one Arc reference. Keeping no Waker in the probe itself
// makes a count of one mean that only the test, not a registration, owns it.
#[derive(Default)]
struct WakeProbe {
    count: AtomicUsize,
}

impl ArcWake for WakeProbe {
    fn wake_by_ref(this: &Arc<Self>) {
        this.count.fetch_add(1, Ordering::SeqCst);
    }
}

impl WakeProbe {
    fn poll<F: Future>(self: &Arc<Self>, future: Pin<&mut F>) -> Poll<F::Output> {
        let waker = futures_rs::task::waker(self.clone());
        future.poll(&mut Context::from_waker(&waker))
    }

    fn get_count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn reset(&self) {
        self.count.store(0, Ordering::SeqCst);
    }
}

async fn setup_runtime() -> (AsyncRuntime, AsyncContext) {
    let rt = AsyncRuntime::new().unwrap();
    let ctx = AsyncContext::full(&rt).await.unwrap();
    (rt, ctx)
}

// After its first poll, this task waits outside the ready queue. Sending release
// exercises re-enqueueing an existing task, not Spawner's new-task notification.
async fn setup_background(ctx: &AsyncContext) -> (oneshot::Sender<()>, oneshot::Receiver<()>) {
    let (release, waiting) = oneshot::channel();
    let (done, completed) = oneshot::channel();
    ctx.with(|ctx| {
        ctx.spawn(async move {
            waiting.await.unwrap();
            done.send(()).unwrap();
        });
    })
    .await;
    (release, completed)
}

/// A caller polls the scheduler, then completes from JS microtasks without a
/// Rust spawn that could independently rescue the driver.
#[test]
fn drive_wakes_after_async_with_completes() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let driver_wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(driver_wakes.poll(driver.as_mut()).is_pending());

        let caller_wakes = Arc::new(WakeProbe::default());
        let mut call = Box::pin(ctx.async_with(async |ctx| {
            let promise: Promise = ctx
                .eval("(async () => { await Promise.resolve(); return 'ok'; })()")
                .unwrap();
            promise.into_future::<String>().await.unwrap()
        }));
        assert!(matches!(
            caller_wakes.poll(call.as_mut()),
            Poll::Ready(Ok(value)) if value == "ok"
        ));
        drop(call);

        driver_wakes.reset();
        release.send(()).unwrap();
        assert!(
            driver_wakes.get_count() > 0,
            "background wake was lost after async_with completed"
        );
        assert!(driver_wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// An immediately ready root returns before polling the scheduler, so it must
/// leave the driver's notification interest intact.
#[test]
fn drive_wakes_after_synchronous_call() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(wakes.poll(driver.as_mut()).is_pending());

        let caller_wakes = Arc::new(WakeProbe::default());
        let mut call = Box::pin(ctx.async_with(async |_ctx| "ok"));
        assert!(matches!(
            caller_wakes.poll(call.as_mut()),
            Poll::Ready(Ok("ok"))
        ));
        drop(call);

        wakes.reset();
        release.send(()).unwrap();
        assert!(wakes.get_count() > 0);
        assert!(wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Registering a second driver must not overwrite the first driver's waker;
/// both need notification when an existing task becomes runnable.
#[test]
fn all_drivers_wake_when_existing_work_becomes_ready() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let first_wakes = Arc::new(WakeProbe::default());
        let second_wakes = Arc::new(WakeProbe::default());
        let mut first = pin!(rt.drive());
        let mut second = pin!(rt.drive());
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert!(second_wakes.poll(second.as_mut()).is_pending());
        first_wakes.reset();
        second_wakes.reset();

        release.send(()).unwrap();
        assert!(first_wakes.get_count() > 0, "first driver was overwritten");
        assert!(
            second_wakes.get_count() > 0,
            "second driver was not notified"
        );
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
        assert!(second_wakes.poll(second.as_mut()).is_pending());
    });
}

/// Finishing a short-lived caller must not strand a pending caller that also
/// depends on scheduler notifications.
#[test]
fn pending_caller_wakes_after_another_caller_completes() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let first_wakes = Arc::new(WakeProbe::default());
        let mut first = pin!(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(first_wakes.poll(first.as_mut()).is_pending());

        let second_wakes = Arc::new(WakeProbe::default());
        let mut second = Box::pin(ctx.async_with(async |ctx| {
            let promise: Promise = ctx.eval("Promise.resolve().then(() => 42)").unwrap();
            promise.into_future::<i32>().await.unwrap()
        }));
        assert!(matches!(
            second_wakes.poll(second.as_mut()),
            Poll::Ready(Ok(42))
        ));
        drop(second);
        first_wakes.reset();

        release.send(()).unwrap();
        assert!(
            first_wakes.get_count() > 0,
            "completed caller displaced pending caller"
        );
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Cancellation bypasses the normal Ready path. Dropping a pending caller must
/// leave the driver's subscription usable without another spawn or JS entry.
#[test]
fn drive_wakes_after_pending_caller_is_cancelled() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let driver_wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(driver_wakes.poll(driver.as_mut()).is_pending());

        let caller_wakes = Arc::new(WakeProbe::default());
        let mut call = Box::pin(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(caller_wakes.poll(call.as_mut()).is_pending());
        drop(call);
        driver_wakes.reset();

        release.send(()).unwrap();
        assert!(
            driver_wakes.get_count() > 0,
            "cancelled caller stranded driver"
        );
        assert!(driver_wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Dropping the most recently polled caller must preserve an earlier caller's
/// independent notification interest.
#[test]
fn pending_caller_wakes_after_another_caller_is_cancelled() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let first_wakes = Arc::new(WakeProbe::default());
        let second_wakes = Arc::new(WakeProbe::default());
        let mut first = pin!(ctx.async_with(async |_ctx| pending::<()>().await));
        let mut second = Box::pin(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert!(second_wakes.poll(second.as_mut()).is_pending());
        drop(second);
        first_wakes.reset();

        release.send(()).unwrap();
        assert!(
            first_wakes.get_count() > 0,
            "cancelled caller stranded pending caller"
        );
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// A wake sent only to the latest driver can disappear into a cancelled task.
/// Unsubscribing that driver must not strand a driver that is still alive.
#[test]
fn earlier_driver_wakes_after_latest_driver_is_cancelled() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let first_wakes = Arc::new(WakeProbe::default());
        let second_wakes = Arc::new(WakeProbe::default());
        let mut first = pin!(rt.drive());
        let mut second = Box::pin(rt.drive());
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert!(second_wakes.poll(second.as_mut()).is_pending());
        drop(second);
        first_wakes.reset();

        release.send(()).unwrap();
        assert!(
            first_wakes.get_count() > 0,
            "cancelled driver stranded earlier driver"
        );
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Notifications need not be remembered for a driver that has not registered
/// yet, provided its first work check observes the already-populated ready queue.
#[test]
fn drive_processes_work_ready_before_registration() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());

        // First poll the background task so releasing it actually enqueues a wake.
        let caller_wakes = Arc::new(WakeProbe::default());
        let mut call = Box::pin(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(caller_wakes.poll(call.as_mut()).is_pending());
        drop(call);
        release.send(()).unwrap();

        assert!(wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Once a driver returns Pending, new readiness must schedule another poll.
/// Joining the producer thread orders the assertion without relying on sleeps.
// WASI has no threads.
#[cfg(not(target_family = "wasm"))]
#[test]
fn drive_wakes_for_work_ready_after_registration() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(wakes.poll(driver.as_mut()).is_pending());
        wakes.reset();

        // The internal task waker can be invoked outside the runtime's thread.
        std::thread::spawn(move || release.send(()).unwrap())
            .join()
            .unwrap();
        assert!(wakes.get_count() > 0);
        assert!(wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// A task may wake while its own poll is still active, then return Pending.
/// Its requeued work must complete now or leave a wake for another driver poll;
/// this tests local progress, not notification of other dormant pollers.
// WASI has no threads.
#[cfg(not(target_family = "wasm"))]
#[test]
fn wake_during_task_poll_is_not_lost() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (done, mut completed) = oneshot::channel();
        ctx.with(|ctx| {
            ctx.spawn(async move {
                let mut first_poll = true;
                std::future::poll_fn(|cx| {
                    if std::mem::replace(&mut first_poll, false) {
                        let waker = cx.waker().clone();
                        std::thread::spawn(move || waker.wake()).join().unwrap();
                        Poll::Pending
                    } else {
                        Poll::Ready(())
                    }
                })
                .await;
                done.send(()).unwrap();
            });
        })
        .await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(wakes.poll(driver.as_mut()).is_pending());

        // Completion in this poll or a notification to poll again are both valid.
        if completed.try_recv().unwrap().is_none() {
            assert!(wakes.get_count() > 0, "wake during polling was lost");
            assert!(wakes.poll(driver.as_mut()).is_pending());
            assert_eq!(completed.try_recv().unwrap(), Some(()));
        }
    });
}

/// A future can be repolled by a different executor task. Its identity stays the
/// same, but notifications must target its latest waker rather than the old one.
#[test]
fn driver_registration_updates_to_its_latest_waker() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let old_wakes = Arc::new(WakeProbe::default());
        let new_wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(old_wakes.poll(driver.as_mut()).is_pending());
        assert!(new_wakes.poll(driver.as_mut()).is_pending());
        old_wakes.reset();
        new_wakes.reset();

        release.send(()).unwrap();
        assert!(
            new_wakes.get_count() > 0,
            "latest driver waker was not notified"
        );
        assert_eq!(
            old_wakes.get_count(),
            0,
            "obsolete driver waker was notified"
        );
        assert!(new_wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// A caller can also move between executor tasks; its registration must notify
/// the latest waker rather than retaining the previous task's waker.
#[test]
fn caller_registration_updates_to_its_latest_waker() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let old_wakes = Arc::new(WakeProbe::default());
        let new_wakes = Arc::new(WakeProbe::default());
        let mut call = pin!(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(old_wakes.poll(call.as_mut()).is_pending());
        assert!(new_wakes.poll(call.as_mut()).is_pending());
        old_wakes.reset();
        new_wakes.reset();

        release.send(()).unwrap();
        assert!(
            new_wakes.get_count() > 0,
            "latest caller waker was not notified"
        );
        assert_eq!(
            old_wakes.get_count(),
            0,
            "obsolete caller waker was notified"
        );
        assert!(new_wakes.poll(call.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// An empty scheduler has no internal task waker to notify anyone. Spawning its
/// first task must wake all subscribed drivers, preserving the old spawn path.
#[test]
fn spawning_work_notifies_all_idle_drivers() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let first_wakes = Arc::new(WakeProbe::default());
        let second_wakes = Arc::new(WakeProbe::default());
        let mut first = pin!(rt.drive());
        let mut second = pin!(rt.drive());
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert!(second_wakes.poll(second.as_mut()).is_pending());
        first_wakes.reset();
        second_wakes.reset();

        let (done, mut completed) = oneshot::channel();
        ctx.with(|ctx| ctx.spawn(async move { done.send(()).unwrap() }))
            .await;
        assert!(
            first_wakes.get_count() > 0,
            "spawn did not notify first idle driver"
        );
        assert!(
            second_wakes.get_count() > 0,
            "spawn did not notify second idle driver"
        );
        assert!(first_wakes.poll(first.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Exercises live callers and drivers together, so one slot per poller category
/// cannot pass. A second release after repolling also checks notification rearming.
#[test]
fn all_live_pollers_wake_across_repeated_notifications() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let work = [setup_background(&ctx).await, setup_background(&ctx).await];
        let caller_wakes: [_; 3] = std::array::from_fn(|_| Arc::new(WakeProbe::default()));
        let mut callers: [_; 3] =
            std::array::from_fn(|_| Box::pin(ctx.async_with(async |_ctx| pending::<()>().await)));
        let driver_wakes: [_; 2] = std::array::from_fn(|_| Arc::new(WakeProbe::default()));
        let mut drivers: [_; 2] = std::array::from_fn(|_| Box::pin(rt.drive()));

        for (release, mut completed) in work {
            for (wakes, call) in caller_wakes.iter().zip(&mut callers) {
                assert!(wakes.poll(call.as_mut()).is_pending());
                wakes.reset();
            }
            for (wakes, driver) in driver_wakes.iter().zip(&mut drivers) {
                assert!(wakes.poll(driver.as_mut()).is_pending());
                wakes.reset();
            }

            release.send(()).unwrap();
            // Check every notification before any poller can drain the work.
            for (index, wakes) in caller_wakes.iter().enumerate() {
                assert!(
                    wakes.get_count() > 0,
                    "pending caller {index} was not notified"
                );
            }
            for (index, wakes) in driver_wakes.iter().enumerate() {
                assert!(wakes.get_count() > 0, "driver {index} was not notified");
            }
            assert!(driver_wakes[0].poll(drivers[0].as_mut()).is_pending());
            assert_eq!(completed.try_recv().unwrap(), Some(()));
        }
    });
}

/// Refreshing one subscription must neither clear its peer nor retain its old
/// waker. A single-poller replacement test alone cannot detect either peer loss.
#[test]
fn updating_a_caller_waker_preserves_other_registrations() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let peer_wakes = Arc::new(WakeProbe::default());
        let old_wakes = Arc::new(WakeProbe::default());
        let new_wakes = Arc::new(WakeProbe::default());
        let mut peer = pin!(ctx.async_with(async |_ctx| pending::<()>().await));
        let mut call = pin!(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(peer_wakes.poll(peer.as_mut()).is_pending());
        assert!(old_wakes.poll(call.as_mut()).is_pending());
        assert!(new_wakes.poll(call.as_mut()).is_pending());
        assert_eq!(
            Arc::strong_count(&old_wakes),
            1,
            "obsolete waker was retained"
        );
        peer_wakes.reset();
        old_wakes.reset();
        new_wakes.reset();

        release.send(()).unwrap();
        assert!(
            peer_wakes.get_count() > 0,
            "updating a caller displaced its peer"
        );
        assert!(new_wakes.get_count() > 0);
        assert_eq!(old_wakes.get_count(), 0);
        assert!(new_wakes.poll(call.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Removing a non-latest registration must not invalidate either neighboring
/// subscription or later notify the cancelled one; latest-only removal can hide
/// registry indexing or unlinking mistakes that this three-caller setup exposes.
#[test]
fn cancelling_a_middle_caller_preserves_both_survivors() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes: [_; 3] = std::array::from_fn(|_| Arc::new(WakeProbe::default()));
        let mut callers: Vec<_> = (0..3)
            .map(|_| Box::pin(ctx.async_with(async |_ctx| pending::<()>().await)))
            .collect();
        for (probe, call) in wakes.iter().zip(&mut callers) {
            assert!(probe.poll(call.as_mut()).is_pending());
        }
        drop(callers.remove(1));
        assert_eq!(
            Arc::strong_count(&wakes[1]),
            1,
            "cancelled caller retained its waker"
        );
        for probe in &wakes {
            probe.reset();
        }

        release.send(()).unwrap();
        assert!(wakes[0].get_count() > 0, "earlier caller was displaced");
        assert!(wakes[2].get_count() > 0, "later caller was displaced");
        assert_eq!(wakes[1].get_count(), 0, "cancelled caller was notified");
        assert!(wakes[0].poll(callers[0].as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// Guards against waking displaced wakers on registration: alternating idle
/// pollers would otherwise keep rescheduling each other without any ready work.
#[test]
fn idle_pollers_do_not_wake_each_other() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (_release, _completed) = setup_background(&ctx).await;
        let first_wakes = Arc::new(WakeProbe::default());
        let second_wakes = Arc::new(WakeProbe::default());
        let caller_wakes = Arc::new(WakeProbe::default());
        let mut first = pin!(rt.drive());
        let mut second = pin!(rt.drive());
        let mut call = pin!(ctx.async_with(async |_ctx| pending::<()>().await));

        for _ in 0..16 {
            assert!(first_wakes.poll(first.as_mut()).is_pending());
            assert!(second_wakes.poll(second.as_mut()).is_pending());
            assert!(caller_wakes.poll(call.as_mut()).is_pending());
        }
        assert_eq!(
            first_wakes.get_count(),
            0,
            "idle first driver was rescheduled"
        );
        assert_eq!(
            second_wakes.get_count(),
            0,
            "idle second driver was rescheduled"
        );
        assert_eq!(caller_wakes.get_count(), 0, "idle caller was rescheduled");
    });
}

/// Repeated polls must update/reuse an existing subscription, not append another
/// waker every time. No readiness event occurs to drain and hide that accumulation.
#[test]
fn repeated_driver_polls_do_not_accumulate_waker_references() {
    block_on(async {
        let (rt, _ctx) = setup_runtime().await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(wakes.poll(driver.as_mut()).is_pending());
        let references = Arc::strong_count(&wakes);

        for _ in 0..64 {
            assert!(wakes.poll(driver.as_mut()).is_pending());
        }
        assert_eq!(
            Arc::strong_count(&wakes),
            references,
            "each poll retained another waker"
        );
    });
}

/// Driver cancellation must release its registration immediately, even if no new
/// task is ever spawned. Repeating the cycle checks cleanup without runtime teardown.
#[test]
fn cancelled_drivers_release_their_waker_registrations() {
    block_on(async {
        let (rt, _ctx) = setup_runtime().await;
        let wakes = Arc::new(WakeProbe::default());

        for _ in 0..32 {
            let mut driver = Box::pin(rt.drive());
            assert!(wakes.poll(driver.as_mut()).is_pending());
            drop(driver);
            assert_eq!(
                Arc::strong_count(&wakes),
                1,
                "cancelled driver retained its waker"
            );
        }
    });
}

/// Caller cancellation needs its own cleanup path. The blocked internal task
/// keeps the scheduler nonempty so each caller actually enters scheduler polling.
#[test]
fn cancelled_callers_release_their_waker_registrations() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (_release, _completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());

        for _ in 0..32 {
            let mut call = Box::pin(ctx.async_with(async |_ctx| pending::<()>().await));
            assert!(wakes.poll(call.as_mut()).is_pending());
            drop(call);
            assert_eq!(
                Arc::strong_count(&wakes),
                1,
                "cancelled caller retained its waker"
            );
        }
    });
}

/// Once registered, a driver must refresh its waker even if its next poll stops
/// at the runtime mutex rather than reaching scheduler polling.
#[test]
fn driver_waker_updates_while_waiting_for_runtime_lock() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let old_wakes = Arc::new(WakeProbe::default());
        let new_wakes = Arc::new(WakeProbe::default());
        let mut driver = Box::pin(rt.drive());
        assert!(old_wakes.poll(driver.as_mut()).is_pending());

        let idle_wakes = Arc::new(WakeProbe::default());
        let mut idle = pin!(rt.idle());
        assert!(idle_wakes.poll(idle.as_mut()).is_pending());
        assert!(new_wakes.poll(driver.as_mut()).is_pending());
        old_wakes.reset();
        new_wakes.reset();

        release.send(()).unwrap();
        assert!(new_wakes.get_count() > 0);
        assert_eq!(old_wakes.get_count(), 0);
        drop(driver);
        assert_eq!(Arc::strong_count(&new_wakes), 1);
        assert!(matches!(
            idle_wakes.poll(idle.as_mut()),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// A job error ends one driver poll, but the same driver can be used again.
/// Its old registration must be released and a later poll must create a new one.
#[test]
fn errored_driver_releases_its_waker_and_can_resume() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());
        assert!(wakes.poll(driver.as_mut()).is_pending());
        ctx.with(|ctx| {
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('failed job'); })")
                .unwrap();
        })
        .await;

        assert!(matches!(wakes.poll(driver.as_mut()), Poll::Ready(Err(_))));
        assert_eq!(Arc::strong_count(&wakes), 1);
        assert!(wakes.poll(driver.as_mut()).is_pending());
        wakes.reset();
        release.send(()).unwrap();
        assert!(wakes.get_count() > 0);
        assert!(wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

/// A job error must release a caller's registration just like normal completion,
/// even when the completed outer future has not been dropped.
#[test]
fn errored_caller_releases_its_waker_registration() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (_release, _completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut call = pin!(ctx.async_with(async |ctx| {
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('failed job'); })")
                .unwrap();
            pending::<()>().await;
        }));
        assert!(matches!(wakes.poll(call.as_mut()), Poll::Ready(Err(_))));
        assert_eq!(Arc::strong_count(&wakes), 1);
    });
}

/// Cancelling idle must release both the notification registration and the
/// runtime mutex it holds across polls, without waiting for background work.
#[test]
fn cancelled_idle_releases_its_waker_and_runtime_lock() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (_release, _completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut idle = Box::pin(rt.idle());
        assert!(wakes.poll(idle.as_mut()).is_pending());
        drop(idle);
        assert_eq!(Arc::strong_count(&wakes), 1);
        let mut access = pin!(ctx.with(|_| ()));
        assert!(wakes.poll(access.as_mut()).is_ready());
    });
}

/// idle owns its listener inside the polling closure so a completed allocation
/// retains neither its waker nor the runtime mutex.
#[test]
fn completed_idle_releases_its_waker_and_runtime_lock() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut idle = pin!(rt.idle());
        assert!(wakes.poll(idle.as_mut()).is_pending());
        wakes.reset();
        release.send(()).unwrap();
        assert!(wakes.get_count() > 0);
        assert!(matches!(wakes.poll(idle.as_mut()), Poll::Ready(Ok(()))));
        assert_eq!(completed.try_recv().unwrap(), Some(()));
        assert_eq!(Arc::strong_count(&wakes), 1);
        let mut access = pin!(ctx.with(|_| ()));
        assert!(wakes.poll(access.as_mut()).is_ready());
    });
}

/// Completion must unsubscribe on Ready, not just Drop: executors can retain a
/// completed future's allocation. The root channel has already consumed its wake,
/// so a remaining probe reference exposes stale scheduler registration ownership.
#[test]
fn completed_callers_release_their_waker_registrations() {
    block_on(async {
        let (_rt, ctx) = setup_runtime().await;
        let (_release, _completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let (release, waiting) = oneshot::channel::<()>();
        let mut call = pin!(ctx.async_with(async move |_ctx| waiting.await.unwrap()));
        assert!(wakes.poll(call.as_mut()).is_pending());
        release.send(()).unwrap();
        assert!(matches!(wakes.poll(call.as_mut()), Poll::Ready(Ok(()))));

        // A completed future may remain allocated; cleanup must not depend on drop.
        assert_eq!(
            Arc::strong_count(&wakes),
            1,
            "completed caller retained its waker"
        );
    });
}
