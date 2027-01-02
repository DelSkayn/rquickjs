use alloc::{
    ffi::CString,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{
    future::Future,
    pin::Pin,
    result::Result as StdResult,
    task::{ready, Context, Poll},
};
#[cfg(feature = "parallel")]
use std::sync::mpsc::{self, Sender};

use super::{
    job_error::JobError,
    lock::{TrackedLockArc, TrackedMutex},
    opaque::RuntimeOpaque,
    raw::RawRuntime,
    schedular::{Listener, SchedularPoll},
    spawner::DriveFuture,
    InterruptHandler, MemoryUsage, PromiseHook, RejectionTracker,
};
use crate::allocator::Allocator;
#[cfg(feature = "loader")]
use crate::loader::{Loader, Resolver};
use crate::Result;

#[derive(Debug)]
pub(crate) struct InnerRuntime {
    pub runtime: RawRuntime,
}

#[cfg(feature = "parallel")]
unsafe impl Send for InnerRuntime {}

/// A weak handle to the async runtime.
///
/// Holding onto this struct does not prevent the runtime from being dropped.
#[cfg_attr(feature = "doc-cfg", doc(cfg(feature = "futures")))]
#[derive(Clone)]
pub struct AsyncWeakRuntime {
    inner: Weak<TrackedMutex>,
    #[cfg(feature = "parallel")]
    pending_free: Sender<crate::context::owner::OwnedContext>,
}

impl AsyncWeakRuntime {
    pub fn try_ref(&self) -> Option<AsyncRuntime> {
        self.inner.upgrade().map(|inner| AsyncRuntime {
            inner,
            #[cfg(feature = "parallel")]
            pending_free: self.pending_free.clone(),
        })
    }
}

/// Asynchronous QuickJS runtime, entry point of the library.
#[cfg_attr(feature = "doc-cfg", doc(cfg(feature = "futures")))]
#[derive(Clone)]
pub struct AsyncRuntime {
    // use Arc instead of Ref so we can use OwnedLock
    pub(crate) inner: Arc<TrackedMutex>,
    #[cfg(feature = "parallel")]
    pub(crate) pending_free: Sender<crate::context::owner::OwnedContext>,
}

impl PartialEq for AsyncRuntime {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for AsyncRuntime {}

// Since all functions which use runtime are behind a mutex
// sending the runtime to other threads should be fine.
#[cfg(feature = "parallel")]
unsafe impl Send for AsyncRuntime {}
#[cfg(feature = "parallel")]
unsafe impl Send for AsyncWeakRuntime {}

// Since a global lock needs to be locked for safe use
// using runtime in a sync way should be safe as
// simultaneous accesses is synchronized behind a lock.
#[cfg(feature = "parallel")]
unsafe impl Sync for AsyncRuntime {}
#[cfg(feature = "parallel")]
unsafe impl Sync for AsyncWeakRuntime {}

impl AsyncRuntime {
    /// Create a new runtime.
    ///
    /// Will generally only fail if not enough memory was available.
    ///
    /// # Features
    /// *If the `"rust-alloc"` feature is enabled the Rust's global allocator will be used in favor of libc's one.*
    // Annoying false positive clippy lint
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new() -> Result<Self> {
        let opaque = RuntimeOpaque::with_spawner();

        #[cfg(feature = "parallel")]
        let (pending_free, pending_free_recv) = mpsc::channel();
        let runtime = unsafe {
            RawRuntime::new(
                opaque,
                #[cfg(feature = "parallel")]
                pending_free_recv,
            )
        }?;

        Ok(Self {
            inner: Arc::new(TrackedMutex::new(InnerRuntime { runtime })),
            #[cfg(feature = "parallel")]
            pending_free,
        })
    }

    /// Create a new runtime using specified allocator
    ///
    /// Will generally only fail if not enough memory was available.
    // Annoying false positive clippy lint
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new_with_alloc<A>(allocator: A) -> Result<Self>
    where
        A: Allocator + 'static,
    {
        let opaque = RuntimeOpaque::with_spawner();

        #[cfg(feature = "parallel")]
        let (pending_free, pending_free_recv) = mpsc::channel();
        let runtime = unsafe {
            RawRuntime::new_with_allocator(
                opaque,
                allocator,
                #[cfg(feature = "parallel")]
                pending_free_recv,
            )
        }?;

        Ok(Self {
            inner: Arc::new(TrackedMutex::new(InnerRuntime { runtime })),
            #[cfg(feature = "parallel")]
            pending_free,
        })
    }

    /// Get weak ref to runtime
    pub fn weak(&self) -> AsyncWeakRuntime {
        AsyncWeakRuntime {
            inner: Arc::downgrade(&self.inner),
            #[cfg(feature = "parallel")]
            pending_free: self.pending_free.clone(),
        }
    }

    /// Set a closure which is called when a Promise is rejected.
    #[inline]
    pub async fn set_host_promise_rejection_tracker(&self, tracker: Option<RejectionTracker>) {
        unsafe {
            self.inner
                .lock()
                .await
                .runtime
                .set_host_promise_rejection_tracker(tracker);
        }
    }

    /// Set a closure which is called when a promise is created, resolved, or chained.
    #[inline]
    pub async fn set_promise_hook(&self, tracker: Option<PromiseHook>) {
        unsafe {
            self.inner.lock().await.runtime.set_promise_hook(tracker);
        }
    }

    /// Set a closure which is regularly called by the engine when it is executing code.
    /// If the provided closure returns `true` the interpreter will raise and uncatchable
    /// exception and return control flow to the caller.
    #[inline]
    pub async fn set_interrupt_handler(&self, handler: Option<InterruptHandler>) {
        unsafe {
            self.inner
                .lock()
                .await
                .runtime
                .set_interrupt_handler(handler);
        }
    }

    /// Set the module loader
    #[cfg(feature = "loader")]
    #[cfg_attr(feature = "doc-cfg", doc(cfg(feature = "loader")))]
    pub async fn set_loader<R, L>(&self, resolver: R, loader: L)
    where
        R: Resolver + 'static,
        L: Loader + 'static,
    {
        unsafe {
            self.inner.lock().await.runtime.set_loader(resolver, loader);
        }
    }

    /// Set the info of the runtime
    pub async fn set_info<S: Into<Vec<u8>>>(&self, info: S) -> Result<()> {
        let string = CString::new(info)?;
        unsafe {
            self.inner.lock().await.runtime.set_info(string);
        }
        Ok(())
    }

    /// Set a limit on the max amount of memory the runtime will use.
    ///
    /// Setting the limit to 0 is equivalent to unlimited memory.
    ///
    /// Note that is a Noop when a custom allocator is being used,
    /// as is the case for the "rust-alloc" or "allocator" features.
    pub async fn set_memory_limit(&self, limit: usize) {
        unsafe {
            self.inner.lock().await.runtime.set_memory_limit(limit);
        }
    }

    /// Set a limit on the max size of stack the runtime will use.
    ///
    /// The default is QuickJS's `JS_DEFAULT_STACK_SIZE`, 1 MiB. On `wasm32-unknown-unknown`,
    /// set a limit explicitly (see the README). Limits above 16 MiB are clamped to 16 MiB.
    pub async fn set_max_stack_size(&self, limit: usize) {
        unsafe {
            self.inner.lock().await.runtime.set_max_stack_size(limit);
        }
    }

    /// Set a memory threshold for garbage collection.
    pub async fn set_gc_threshold(&self, threshold: usize) {
        unsafe {
            self.inner.lock().await.runtime.set_gc_threshold(threshold);
        }
    }

    /// Manually run the garbage collection.
    ///
    /// Most QuickJS values are reference counted and
    /// will automatically free themselves when they have no more
    /// references. The garbage collector is only for collecting
    /// cyclic references.
    pub async fn run_gc(&self) {
        unsafe {
            let mut lock = self.inner.lock().await;
            lock.runtime.drain_pending_free();
            lock.runtime.run_gc();
        }
    }

    /// Get memory usage stats
    pub async fn memory_usage(&self) -> MemoryUsage {
        unsafe { self.inner.lock().await.runtime.memory_usage() }
    }

    /// Test for pending jobs
    ///
    /// Returns true when at least one job is pending.
    #[inline]
    pub async fn is_job_pending(&self) -> bool {
        let lock = self.inner.lock().await;

        lock.runtime.is_job_pending() || !lock.runtime.get_opaque().spawner_is_empty()
    }

    /// Run all futures and jobs in the runtime until all are finished.
    ///
    /// Returns the first failed job's exception as a [`JobError`]. Calling this
    /// again continues with the jobs left in the queue. A Rust panic raised
    /// inside a job is resumed at the failure site.
    #[inline]
    pub async fn idle(&self) -> StdResult<(), JobError> {
        IdleFuture::new(self.clone()).await
    }

    /// Drop `value` while this runtime is exclusively owned.
    pub(crate) fn drop_locked<T>(&self, value: T) {
        if let Some(guard) = self.inner.try_lock() {
            drop(value);
            guard.runtime.drain_pending_free();
            return;
        }

        // A failed `try_lock` on this thread means the current critical section
        // already owns the runtime. Drop under that ownership instead of waiting
        // on a mutex this thread cannot release.
        #[cfg(not(feature = "parallel"))]
        {
            drop(value);
        }

        #[cfg(feature = "parallel")]
        {
            if self.inner.held_by_current_thread() {
                drop(value);
                return;
            }

            let guard = self.inner.lock_blocking();
            drop(value);
            guard.runtime.drain_pending_free();
        }
    }

    /// Returns a future that drives futures spawned inside the runtime even when
    /// the runtime is not otherwise in use.
    ///
    /// The future resolves with `Ok(())` when the runtime is dropped, or with the
    /// first failed job's exception as [`JobError`]. Poll it again to continue
    /// driving the remaining queue.
    pub fn drive(&self) -> DriveFuture {
        DriveFuture::new(self.weak())
    }
}

enum IdleState {
    Initial,
    Lock {
        lock_future: Option<TrackedLockArc>,
        // Here to ensure the lock remains valid.
        _runtime: AsyncRuntime,
    },
}

struct IdleFuture {
    rt: AsyncRuntime,
    state: IdleState,
    listener: Option<Listener>,
}

impl IdleFuture {
    fn new(rt: AsyncRuntime) -> Self {
        Self {
            rt,
            state: IdleState::Initial,
            listener: None,
        }
    }
}

impl Future for IdleFuture {
    type Output = StdResult<(), JobError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = unsafe { self.get_unchecked_mut() };
        if let Some(listener) = &mut this.listener {
            listener.register(cx);
        }

        loop {
            let lock = match this.state {
                IdleState::Initial => {
                    let lock_future = this.rt.inner.lock_arc();
                    this.state = IdleState::Lock {
                        lock_future: Some(lock_future),
                        _runtime: this.rt.clone(),
                    };
                    continue;
                }
                IdleState::Lock {
                    ref mut lock_future,
                    ..
                } => {
                    let res = unsafe {
                        ready!(Pin::new_unchecked(lock_future.as_mut().unwrap()).poll(cx))
                    };
                    *lock_future = None;
                    res
                }
            };

            lock.refresh_owner();
            lock.runtime.update_stack_top();
            lock.runtime.drain_pending_free();

            this.listener
                .get_or_insert_with(|| lock.runtime.get_opaque().listen())
                .register(cx);

            loop {
                match lock.runtime.execute_pending_job() {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(err) => {
                        this.state = IdleState::Initial;
                        this.listener = None;
                        return Poll::Ready(Err(err));
                    }
                }

                match lock.runtime.get_opaque().poll(cx) {
                    SchedularPoll::ShouldYield | SchedularPoll::Pending => {
                        this.state = IdleState::Initial;
                        return Poll::Pending;
                    }
                    SchedularPoll::Empty => {
                        this.listener = None;
                        return Poll::Ready(Ok(()));
                    }
                    SchedularPoll::PendingProgress => {}
                }
            }
        }
    }
}

#[cfg(feature = "parallel")]
unsafe impl Send for IdleFuture {}

#[cfg(test)]
macro_rules! async_test_case {
    ($name:ident => ($rt:ident,$ctx:ident) { $($t:tt)* }) => {
    #[test]
    fn $name() {
        #[cfg(feature = "parallel")]
        let mut new_thread = tokio::runtime::Builder::new_multi_thread();

        #[cfg(not(feature = "parallel"))]
        let mut new_thread = tokio::runtime::Builder::new_current_thread();

        let rt = new_thread
            .enable_all()
            .build()
            .unwrap();

        #[cfg(feature = "parallel")]
        {
            rt.block_on(async {
                let $rt = crate::AsyncRuntime::new().unwrap();
                let $ctx = crate::AsyncContext::full(&$rt).await.unwrap();

                $($t)*

            })
        }
        #[cfg(not(feature = "parallel"))]
        {
            let set = tokio::task::LocalSet::new();
            set.block_on(&rt, async {
                let $rt = crate::AsyncRuntime::new().unwrap();
                let $ctx = crate::AsyncContext::full(&$rt).await.unwrap();

                $($t)*
            })
        }
    }
    };
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use crate::*;

    use self::context::EvalOptions;

    #[test]
    fn runtime_equality_compares_identity() {
        let runtime = AsyncRuntime::new().unwrap();
        let cloned = runtime.clone();
        let other = AsyncRuntime::new().unwrap();

        assert!(runtime == cloned);
        assert!(cloned == runtime);
        assert!(runtime != other);
        assert!(runtime == runtime.weak().try_ref().unwrap());
    }

    async_test_case!(basic => (_rt,ctx){
        ctx.async_with(async |ctx|{
            let res: i32 = ctx.eval("1 + 1").unwrap();
            assert_eq!(res,2i32);
        }).await.unwrap();
    });

    async_test_case!(sleep_closure => (_rt,ctx){

        let mut a = 1;
        let a_ref = &mut a;


        ctx.async_with(async |ctx|{
            tokio::time::sleep(Duration::from_secs_f64(0.01)).await;
            ctx.globals().set("foo","bar").unwrap();
            *a_ref += 1;
        }).await.unwrap();
        assert_eq!(a,2);
    });

    async_test_case!(drive => (rt,ctx){
        use std::sync::{Arc, atomic::{Ordering,AtomicUsize}};

        #[cfg(feature = "parallel")]
        tokio::spawn(rt.drive());
        #[cfg(not(feature = "parallel"))]
        tokio::task::spawn_local(rt.drive());

        // Give drive time to start.
        tokio::time::sleep(Duration::from_secs_f64(0.01)).await;

        let number = Arc::new(AtomicUsize::new(0));
        let number_clone = number.clone();
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate_clone = gate.clone();
        let done = Arc::new(tokio::sync::Notify::new());
        let done_clone = done.clone();

        ctx.async_with(async |ctx|{
            ctx.spawn(async move {
                gate_clone.notified().await;
                number_clone.store(1,Ordering::SeqCst);
                done_clone.notify_one();
            });
        }).await.unwrap();
        // Task is blocked on gate, so value is definitely still 0.
        assert_eq!(number.load(Ordering::SeqCst),0);
        // Unblock the task and wait for it to complete.
        gate.notify_one();
        done.notified().await;
        assert_eq!(number.load(Ordering::SeqCst),1);

    });

    async_test_case!(no_drive => (rt,ctx){
        use std::sync::{Arc, atomic::{Ordering,AtomicUsize}};

        let number = Arc::new(AtomicUsize::new(0));
        let number_clone = number.clone();

        ctx.async_with(async |ctx|{
            ctx.spawn(async move {
                tokio::task::yield_now().await;
                number_clone.store(1,Ordering::SeqCst);
            });
        }).await.unwrap();
        assert_eq!(number.load(Ordering::SeqCst),0);
        tokio::time::sleep(Duration::from_secs_f64(0.01)).await;
        assert_eq!(number.load(Ordering::SeqCst),0);

    });

    async_test_case!(idle => (rt,ctx){
        use std::sync::{Arc, atomic::{Ordering,AtomicUsize}};

        let number = Arc::new(AtomicUsize::new(0));
        let number_clone = number.clone();

        ctx.async_with(async |ctx|{
            ctx.spawn(async move {
                tokio::task::yield_now().await;
                number_clone.store(1,Ordering::SeqCst);
            });
        }).await.unwrap();
        assert_eq!(number.load(Ordering::SeqCst),0);
        rt.idle().await.unwrap();
        assert_eq!(number.load(Ordering::SeqCst),1);

    });

    async_test_case!(recursive_spawn => (rt,ctx){
        use tokio::sync::oneshot;

        ctx.async_with(async |ctx|{
            let ctx_clone = ctx.clone();
            let (tx,rx) = oneshot::channel::<()>();
            let (tx2,rx2) = oneshot::channel::<()>();
            ctx.spawn(async move {
                tokio::task::yield_now().await;

                let ctx = ctx_clone.clone();

                ctx_clone.spawn(async move {
                    tokio::task::yield_now().await;
                    ctx.spawn(async move {
                        tokio::task::yield_now().await;
                        tx2.send(()).unwrap();
                        tokio::task::yield_now().await;
                    });
                    tokio::task::yield_now().await;
                    tx.send(()).unwrap();
                });

                // Add a bunch of futures just to make sure possible segfaults are more likely to
                // happen
                for _ in 0..32{
                    ctx_clone.spawn(async move {})
                }

            });
            tokio::time::timeout(Duration::from_millis(500), rx).await.unwrap().unwrap();
            tokio::time::timeout(Duration::from_millis(500), rx2).await.unwrap().unwrap();
        }).await.unwrap();

    });

    async_test_case!(recursive_spawn_from_script => (rt,ctx) {
        use std::sync::atomic::{Ordering, AtomicUsize};
        use crate::prelude::Func;

        static COUNT: AtomicUsize = AtomicUsize::new(0);
        static SCRIPT: &str = r#"

        async function main() {

          setTimeout(() => {
            inc_count()
            setTimeout(async () => {
                inc_count()
            }, 100);
          }, 100);
        }

        main().catch(print);


        "#;

        fn inc_count(){
            COUNT.fetch_add(1,Ordering::Relaxed);
        }

        fn set_timeout_spawn<'js>(ctx: Ctx<'js>, callback: Function<'js>, millis: usize) -> Result<()> {
            ctx.spawn(async move {
                tokio::time::sleep(Duration::from_millis(millis as u64)).await;
                callback.call::<_, ()>(()).unwrap();
            });

            Ok(())
        }


        ctx.async_with(async |ctx|{

            let res: Result<Promise> = (|| {
                let globals = ctx.globals();

                globals.set("inc_count", Func::from(inc_count))?;

                globals.set("setTimeout", Func::from(set_timeout_spawn))?;
                let options = EvalOptions{
                    promise: true,
                    strict: false,
                    ..EvalOptions::default()
                };

                ctx.eval_with_options(SCRIPT, options)?
            })();

            match res.catch(&ctx){
                Ok(promise) => {
                    if let Err(err) = promise.into_future::<Value>().await.catch(&ctx){
                        eprintln!("{}", err)
                    }
                },
                Err(err) => {
                    eprintln!("{}", err)
                },
            };

        })
        .await.unwrap();

        rt.idle().await.unwrap();

        assert_eq!(COUNT.load(Ordering::Relaxed),2);
    });

    async_test_case!(idle_returns_failed_job => (rt, ctx) {
        ctx.async_with(async |ctx| {
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('idle failure'); })").unwrap();
        }).await.unwrap();

        let err = rt.idle().await.unwrap_err();
        ctx.with(|ctx| {
            ctx.globals().set("err", err.into_value(&ctx).unwrap()).unwrap();
            assert_eq!(ctx.eval::<std::string::String, _>("err.message").unwrap(), "idle failure");
        }).await;
    });

    async_test_case!(async_with_returns_failed_job => (rt, ctx) {
        let err = ctx.async_with(async |ctx| {
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('with failure'); })").unwrap();
            tokio::task::yield_now().await;
        }).await.unwrap_err();

        ctx.with(|ctx| {
            ctx.globals().set("err", err.into_value(&ctx).unwrap()).unwrap();
            assert_eq!(ctx.eval::<std::string::String, _>("err.message").unwrap(), "with failure");
        }).await;
    });

    async_test_case!(drive_returns_failed_job => (rt, ctx) {
        ctx.async_with(async |ctx| {
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('drive failure'); })").unwrap();
        }).await.unwrap();

        let err = rt.drive().await.unwrap_err();
        ctx.with(|ctx| {
            ctx.globals().set("err", err.into_value(&ctx).unwrap()).unwrap();
            assert_eq!(ctx.eval::<std::string::String, _>("err.message").unwrap(), "drive failure");
        }).await;
    });

    async_test_case!(reentering_idle_continues_the_queue => (rt, ctx) {
        ctx.async_with(async |ctx| {
            ctx.eval::<(), _>(
                "queueMicrotask(() => { throw new Error('one'); });\
                 queueMicrotask(() => { globalThis.done = 1; });",
            ).unwrap();
        }).await.unwrap();

        let first = rt.idle().await.unwrap_err();
        // The next drain releases unread exceptions, so consume this one first.
        ctx.with(|ctx| {
            ctx.globals().set("err", first.into_value(&ctx).unwrap()).unwrap();
        }).await;
        rt.idle().await.unwrap();
        ctx.with(|ctx| {
            assert_eq!(ctx.eval::<std::string::String, _>("err.message").unwrap(), "one");
            assert_eq!(ctx.eval::<i32, _>("globalThis.done").unwrap(), 1);
        }).await;
    });

    async_test_case!(interrupt_handler_idle => (rt, ctx) {
        use std::time::Instant;

        let timeout = Duration::from_millis(100);
        let start_time = Instant::now();

        rt.set_interrupt_handler(Some(Box::new(move || start_time.elapsed() >= timeout)))
            .await;

        let _ = ctx.async_with(async |ctx| {
            ctx.eval::<(), _>(r#"
                async function example() {
                    while (true) {
                        await Promise.resolve();
                    }
                }
                example();
            "#)
        }).await;

        // This previously caused an assertion failure in gc_decref_child
        // due to the interrupt handler corrupting reference counts during
        // pending job execution. The interrupt may fail a job, so the result
        // is intentionally ignored.
        let _ = rt.idle().await;
    });

    #[cfg(feature = "parallel")]
    fn assert_is_send<T: Send>(t: T) -> T {
        t
    }

    #[cfg(feature = "parallel")]
    fn assert_is_sync<T: Send>(t: T) -> T {
        t
    }

    #[cfg(feature = "parallel")]
    #[tokio::test]
    async fn ensure_types_are_send_sync() {
        let rt = AsyncRuntime::new().unwrap();

        std::mem::drop(assert_is_sync(rt.idle()));
        std::mem::drop(assert_is_sync(rt.drive()));

        std::mem::drop(assert_is_send(rt.idle()));
        std::mem::drop(assert_is_send(rt.drive()));

        fn assert_job_error_is_send<T: Send>() {}
        assert_job_error_is_send::<JobError>();
    }

    fn poll_once<F: std::future::Future>(
        future: std::pin::Pin<&mut F>,
    ) -> std::task::Poll<F::Output> {
        let waker = futures_rs::task::noop_waker();
        future.poll(&mut std::task::Context::from_waker(&waker))
    }

    #[cfg(feature = "parallel")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dropping_suspended_async_with_frees_values_under_the_lock() {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        ctx.with(|ctx| ctx.eval::<(), _>("globalThis.o = { k: 1 }").unwrap())
            .await;

        let ctx2 = ctx.clone();
        let worker = tokio::spawn(async move {
            for _ in 0..200 {
                ctx2.with(|ctx| {
                    let _: Value = ctx
                        .eval("globalThis.q = []; for (let i = 0; i < 50; i++) q.push({ a: { b: i } }, o, o); 0")
                        .unwrap();
                })
                .await;
                tokio::task::yield_now().await;
            }
        });

        for _ in 0..100 {
            let fut = ctx.async_with(async |ctx| {
                let mut values: Vec<Object> = vec![];
                for _ in 0..20 {
                    values.push(ctx.globals().get("o").unwrap());
                    values.push(Object::new(ctx.clone()).unwrap());
                }
                tokio::time::sleep(Duration::from_secs(3600)).await;
                drop(values);
            });
            let _ = tokio::time::timeout(Duration::from_micros(50), fut).await;
        }

        worker.await.unwrap();
        ctx.with(|ctx| {
            assert_eq!(ctx.eval::<i32, _>("o.k").unwrap(), 1);
        })
        .await;
    }

    #[cfg(feature = "parallel")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_async_with_after_lock_handoff_does_not_deadlock() {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();

        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let entered_clone = entered.clone();
        let holder = tokio::spawn({
            let ctx = ctx.clone();
            async move {
                ctx.with(move |_| {
                    entered_clone.notify_one();
                    std::thread::sleep(Duration::from_millis(50));
                })
                .await;
            }
        });
        entered.notified().await;

        let mut fut = Box::pin(ctx.async_with(async |_ctx| {}));
        assert!(poll_once(fut.as_mut()).is_pending());

        holder.await.unwrap();
        // The pending lock future now owns the mutex after the holder released it.
        drop(fut);
    }

    #[tokio::test]
    async fn dropping_suspended_async_with_inside_with_does_not_deadlock() {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        ctx.with(|ctx| ctx.eval::<(), _>("globalThis.o = { k: 1 }").unwrap())
            .await;

        let mut fut = Box::pin(ctx.async_with(async |ctx| {
            let _value: Object = ctx.globals().get("o").unwrap();
            std::future::pending::<()>().await;
        }));
        assert!(poll_once(fut.as_mut()).is_pending());

        ctx.with(|_| {
            drop(fut);
        })
        .await;
    }

    #[tokio::test]
    async fn dropping_suspended_async_with_while_idle_pending_does_not_deadlock() {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();

        ctx.async_with(async |ctx| {
            ctx.spawn(std::future::pending());
        })
        .await
        .unwrap();

        let mut idle = Box::pin(rt.idle());
        assert!(poll_once(idle.as_mut()).is_pending());

        let mut fut = Box::pin(ctx.async_with(async |_ctx| {
            std::future::pending::<()>().await;
        }));
        assert!(poll_once(fut.as_mut()).is_pending());
        drop(fut);
        drop(idle);
    }
}
