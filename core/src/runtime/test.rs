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

// A count of one means no registration holds a clone of the waker.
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

// Parked after its first poll, so releasing it re-enqueues an existing task.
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

#[test]
fn drive_processes_work_ready_before_registration() {
    block_on(async {
        let (rt, ctx) = setup_runtime().await;
        let (release, mut completed) = setup_background(&ctx).await;
        let wakes = Arc::new(WakeProbe::default());
        let mut driver = pin!(rt.drive());

        let caller_wakes = Arc::new(WakeProbe::default());
        let mut call = Box::pin(ctx.async_with(async |_ctx| pending::<()>().await));
        assert!(caller_wakes.poll(call.as_mut()).is_pending());
        drop(call);
        release.send(()).unwrap();

        assert!(wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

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

        std::thread::spawn(move || release.send(()).unwrap())
            .join()
            .unwrap();
        assert!(wakes.get_count() > 0);
        assert!(wakes.poll(driver.as_mut()).is_pending());
        assert_eq!(completed.try_recv().unwrap(), Some(()));
    });
}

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

        if completed.try_recv().unwrap().is_none() {
            assert!(wakes.get_count() > 0, "wake during polling was lost");
            assert!(wakes.poll(driver.as_mut()).is_pending());
            assert_eq!(completed.try_recv().unwrap(), Some(()));
        }
    });
}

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

        assert_eq!(
            Arc::strong_count(&wakes),
            1,
            "completed caller retained its waker"
        );
    });
}
