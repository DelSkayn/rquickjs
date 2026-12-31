use crate::{Context, Function, JsLifetime, Runtime, UserDataError, UserDataGuard};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

struct DropCounter(Arc<AtomicUsize>);

unsafe impl<'js> JsLifetime<'js> for DropCounter {
    type Changed<'to> = Self;
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct JsData<'js> {
    function: Function<'js>,
    _drops: DropCounter,
}

unsafe impl<'js> JsLifetime<'js> for JsData<'js> {
    type Changed<'to> = JsData<'to>;
}

#[test]
fn context_userdata_is_independent() {
    let rt = Runtime::new().unwrap();
    let first = Context::full(&rt).unwrap();
    let second = Context::full(&rt).unwrap();

    first.with(|ctx| {
        assert!(ctx.userdata::<i32>().is_none());
        assert!(ctx.remove_userdata::<i32>().unwrap().is_none());
        assert!(ctx.store_userdata(10_i32).unwrap().is_none());
    });
    second.with(|ctx| {
        assert!(ctx.userdata::<i32>().is_none());
        assert!(ctx.store_userdata(20_i32).unwrap().is_none());
    });
    first.with(|ctx| {
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 10);
        assert_eq!(*ctx.store_userdata(11_i32).unwrap().unwrap(), 10);
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 11);
    });
    second.with(|ctx| {
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 20);
        assert_eq!(*ctx.remove_userdata::<i32>().unwrap().unwrap(), 20);
        assert!(ctx.userdata::<i32>().is_none());
    });
    first.with(|ctx| {
        assert_eq!(*ctx.remove_userdata::<i32>().unwrap().unwrap(), 11);
        assert!(ctx.remove_userdata::<i32>().unwrap().is_none());
    });
}

#[test]
fn runtime_userdata_is_shared_but_separate_from_context_userdata() {
    let rt = Runtime::new().unwrap();
    let first = Context::full(&rt).unwrap();
    let second = Context::full(&rt).unwrap();

    first.with(|ctx| {
        assert!(ctx.runtime_userdata::<i32>().is_none());
        assert!(ctx.remove_runtime_userdata::<i32>().unwrap().is_none());
        assert!(ctx.store_runtime_userdata(10_i32).unwrap().is_none());
        assert!(ctx.store_userdata(1_i32).unwrap().is_none());
    });
    second.with(|ctx| {
        assert!(ctx.userdata::<i32>().is_none());
        assert_eq!(*ctx.runtime_userdata::<i32>().unwrap(), 10);
        assert_eq!(*ctx.store_runtime_userdata(20_i32).unwrap().unwrap(), 10);
        assert!(ctx.store_userdata(2_i32).unwrap().is_none());
    });
    first.with(|ctx| {
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 1);
        assert_eq!(*ctx.runtime_userdata::<i32>().unwrap(), 20);
        assert_eq!(*ctx.remove_runtime_userdata::<i32>().unwrap().unwrap(), 20);
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 1);
    });
    second.with(|ctx| {
        assert!(ctx.runtime_userdata::<i32>().is_none());
        assert!(ctx.remove_runtime_userdata::<i32>().unwrap().is_none());
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 2);
    });
}

#[test]
fn context_guards_block_mutation_until_all_are_dropped() {
    let rt = Runtime::new().unwrap();
    let context = Context::full(&rt).unwrap();
    context.with(|ctx| {
        ctx.store_userdata(10_i32).unwrap();
        ctx.store_userdata(20_u32).unwrap();
        let first: UserDataGuard<'_, i32> = ctx.userdata().unwrap();
        let second = ctx.userdata::<i32>().unwrap();
        assert_eq!((*first, *second), (10, 10));

        let UserDataError(rejected) = ctx.store_userdata(11_i32).unwrap_err();
        assert_eq!(rejected, 11);
        let UserDataError(rejected) = ctx.store_userdata(21_u32).unwrap_err();
        assert_eq!(rejected, 21);
        let UserDataError(rejected) = ctx.store_userdata(30_u64).unwrap_err();
        assert_eq!(rejected, 30);
        assert!(ctx.remove_userdata::<i32>().is_err());
        assert!(ctx.remove_userdata::<u32>().is_err());
        assert!(ctx.remove_userdata::<u64>().is_err());

        // A context borrow does not borrow the runtime's map.
        assert!(ctx.store_runtime_userdata(1_i32).unwrap().is_none());
        assert_eq!(*ctx.remove_runtime_userdata::<i32>().unwrap().unwrap(), 1);

        drop(first);
        assert!(ctx.store_userdata(12_i32).is_err());
        assert!(ctx.remove_userdata::<u32>().is_err());
        assert_eq!(*second, 10);
        drop(second);

        assert_eq!(*ctx.store_userdata(11_i32).unwrap().unwrap(), 10);
        assert_eq!(*ctx.remove_userdata::<u32>().unwrap().unwrap(), 20);
        assert!(ctx.store_userdata(30_u64).unwrap().is_none());
    });
}

#[test]
fn runtime_guards_block_mutation_until_all_are_dropped() {
    let rt = Runtime::new().unwrap();
    let first = Context::full(&rt).unwrap();
    let second = Context::full(&rt).unwrap();
    // Use separate with calls, rather than nesting locks on the same runtime.
    first.with(|ctx| {
        ctx.store_runtime_userdata(10_i32).unwrap();
        ctx.store_runtime_userdata(20_u32).unwrap();
    });
    second.with(|ctx| {
        let first: UserDataGuard<'_, i32> = ctx.runtime_userdata().unwrap();
        let second = ctx.runtime_userdata::<i32>().unwrap();
        assert_eq!((*first, *second), (10, 10));

        let UserDataError(rejected) = ctx.store_runtime_userdata(11_i32).unwrap_err();
        assert_eq!(rejected, 11);
        let UserDataError(rejected) = ctx.store_runtime_userdata(21_u32).unwrap_err();
        assert_eq!(rejected, 21);
        let UserDataError(rejected) = ctx.store_runtime_userdata(30_u64).unwrap_err();
        assert_eq!(rejected, 30);
        assert!(ctx.remove_runtime_userdata::<i32>().is_err());
        assert!(ctx.remove_runtime_userdata::<u32>().is_err());
        assert!(ctx.remove_runtime_userdata::<u64>().is_err());

        // A runtime borrow does not borrow this context's map.
        assert!(ctx.store_userdata(1_i32).unwrap().is_none());
        assert_eq!(*ctx.remove_userdata::<i32>().unwrap().unwrap(), 1);

        drop(first);
        assert!(ctx.store_runtime_userdata(12_i32).is_err());
        assert!(ctx.remove_runtime_userdata::<u32>().is_err());
        assert_eq!(*second, 10);
        drop(second);

        assert_eq!(*ctx.store_runtime_userdata(11_i32).unwrap().unwrap(), 10);
        assert_eq!(*ctx.remove_runtime_userdata::<u32>().unwrap().unwrap(), 20);
        assert!(ctx.store_runtime_userdata(30_u64).unwrap().is_none());
    });
    first.with(|ctx| {
        assert_eq!(*ctx.runtime_userdata::<i32>().unwrap(), 11);
    });
}

// wasm uses `panic=abort`, so `catch_unwind` cannot catch the expected assertion panic.
#[cfg_attr(target_arch = "wasm32", ignore)]
#[test]
fn clearing_userdata_rejects_active_guards() {
    let map = super::UserDataMap::default();
    map.insert(42_i32).unwrap();
    let guard = map.get::<i32>().unwrap();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| map.clear()));
    assert!(result.is_err());
    assert_eq!(*guard, 42);

    drop(guard);
    map.clear();
    assert!(map.get::<i32>().is_none());
}

#[test]
fn absent_lookups_do_not_borrow_either_map() {
    let rt = Runtime::new().unwrap();
    let context = Context::full(&rt).unwrap();
    context.with(|ctx| {
        ctx.store_userdata(1_i32).unwrap();
        ctx.store_runtime_userdata(2_i32).unwrap();
        let local = ctx.userdata::<u32>();
        let shared = ctx.runtime_userdata::<u32>();
        assert!(local.is_none());
        assert!(shared.is_none());

        assert_eq!(*ctx.store_userdata(3_i32).unwrap().unwrap(), 1);
        assert_eq!(*ctx.store_runtime_userdata(4_i32).unwrap().unwrap(), 2);
        assert_eq!(*ctx.remove_userdata::<i32>().unwrap().unwrap(), 3);
        assert_eq!(*ctx.remove_runtime_userdata::<i32>().unwrap().unwrap(), 4);
        drop((local, shared));
    });
}

#[test]
fn js_userdata_lives_until_the_last_context_clone_is_dropped() {
    let rt = Runtime::new().unwrap();
    let context = Context::full(&rt).unwrap();
    let clone = context.clone();
    let drops = Arc::new(AtomicUsize::new(0));
    context.with(|ctx| {
        let function = ctx.eval("() => 42").unwrap();
        ctx.store_userdata(JsData {
            function,
            _drops: DropCounter(drops.clone()),
        })
        .unwrap();
    });
    drop(context);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    clone.with(|ctx| {
        let data = ctx.userdata::<JsData>().unwrap();
        assert_eq!(data.function.call::<_, i32>(()).unwrap(), 42);
    });
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(clone);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    rt.run_gc();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn runtime_userdata_outlives_contexts() {
    let rt = Runtime::new().unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let context = Context::full(&rt).unwrap();
    context.with(|ctx| {
        ctx.store_runtime_userdata(DropCounter(drops.clone()))
            .unwrap();
    });
    drop(context);
    assert_eq!(drops.load(Ordering::SeqCst), 0);

    let context = Context::full(&rt).unwrap();
    context.with(|ctx| {
        let data = ctx.runtime_userdata::<DropCounter>().unwrap();
        assert!(Arc::ptr_eq(&data.0, &drops));
    });
    drop(context);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(rt);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn populated_context_can_be_dropped_inside_another_context_scope() {
    let rt = Runtime::new().unwrap();
    let owner = Context::full(&rt).unwrap();
    let survivor = Context::full(&rt).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    owner.with(|ctx| {
        ctx.store_userdata(JsData {
            function: ctx.eval("() => 42").unwrap(),
            _drops: DropCounter(drops.clone()),
        })
        .unwrap();
    });
    survivor.with(move |ctx| {
        ctx.store_userdata(7_i32).unwrap();
        drop(owner);
        assert_eq!(*ctx.userdata::<i32>().unwrap(), 7);
        assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2);
    });
    survivor.with(|ctx| assert_eq!(*ctx.userdata::<i32>().unwrap(), 7));
    // With parallel enabled, the owner's free is queued until another context
    // is freed with the runtime lock available (or the runtime is dropped).
    drop(survivor);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

struct ReentrantData<'js> {
    function: Function<'js>,
    drops: DropCounter,
    runtime: bool,
}

unsafe impl<'js> JsLifetime<'js> for ReentrantData<'js> {
    type Changed<'to> = ReentrantData<'to>;
}

impl Drop for ReentrantData<'_> {
    fn drop(&mut self) {
        let ctx = self.function.ctx();
        if self.runtime {
            assert!(ctx.runtime_userdata::<Self>().is_none());
            assert!(ctx.runtime_userdata::<i32>().is_none());
            assert!(ctx.store_runtime_userdata(1_i32).is_err());
            assert!(ctx.remove_runtime_userdata::<i32>().is_err());
        } else {
            assert!(ctx.userdata::<Self>().is_none());
            assert!(ctx.userdata::<i32>().is_none());
            assert!(ctx.store_userdata(1_i32).is_err());
            assert!(ctx.remove_userdata::<i32>().is_err());
        }
        assert_eq!(self.drops.0.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn context_userdata_teardown_can_reenter_the_closed_store() {
    let rt = Runtime::new().unwrap();
    let context = Context::full(&rt).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    context.with(|ctx| {
        ctx.store_userdata(42_i32).unwrap();
        ctx.store_userdata(ReentrantData {
            function: ctx.eval("() => 42").unwrap(),
            drops: DropCounter(drops.clone()),
            runtime: false,
        })
        .unwrap();
    });
    drop(context);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn runtime_userdata_teardown_can_reenter_the_closed_store() {
    let rt = Runtime::new().unwrap();
    let context = Context::full(&rt).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    context.with(|ctx| {
        ctx.store_runtime_userdata(42_i32).unwrap();
        ctx.store_runtime_userdata(ReentrantData {
            function: ctx.eval("() => 42").unwrap(),
            drops: DropCounter(drops.clone()),
            runtime: true,
        })
        .unwrap();
    });
    drop(context);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(rt);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "futures")]
#[tokio::test]
async fn async_userdata_scope_and_teardown() {
    use crate::{AsyncContext, AsyncRuntime};

    let rt = AsyncRuntime::new().unwrap();
    let owner = AsyncContext::full(&rt).await.unwrap();
    let survivor = AsyncContext::full(&rt).await.unwrap();
    let local_drops = Arc::new(AtomicUsize::new(0));
    let runtime_drops = Arc::new(AtomicUsize::new(0));
    owner
        .with(|ctx| {
            ctx.store_userdata(JsData {
                function: ctx.eval("() => 42").unwrap(),
                _drops: DropCounter(local_drops.clone()),
            })
            .unwrap();
            ctx.store_runtime_userdata(DropCounter(runtime_drops.clone()))
                .unwrap();
        })
        .await;
    let clone = owner.clone();
    drop(owner);
    assert_eq!(local_drops.load(Ordering::SeqCst), 0);
    clone
        .async_with(async |ctx| {
            let data = ctx.userdata::<JsData>().unwrap();
            tokio::task::yield_now().await;
            assert_eq!(data.function.call::<_, i32>(()).unwrap(), 42);
        })
        .await
        .unwrap();
    survivor
        .async_with(async move |ctx| {
            assert!(ctx.userdata::<JsData>().is_none());
            assert!(ctx.runtime_userdata::<DropCounter>().is_some());
            ctx.store_userdata(7_i32).unwrap();
            drop(clone);
            tokio::task::yield_now().await;
            assert_eq!(*ctx.userdata::<i32>().unwrap(), 7);
        })
        .await
        .unwrap();
    // A synchronous scope drains any frees deferred by the async scope under parallel.
    survivor
        .with(|ctx| assert_eq!(*ctx.userdata::<i32>().unwrap(), 7))
        .await;
    assert_eq!(local_drops.load(Ordering::SeqCst), 1);
    assert_eq!(runtime_drops.load(Ordering::SeqCst), 0);
    drop(survivor);
    assert_eq!(runtime_drops.load(Ordering::SeqCst), 0);
    drop(rt);
    assert_eq!(runtime_drops.load(Ordering::SeqCst), 1);
}
