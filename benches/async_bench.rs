use std::{
    future::Future,
    time::{Duration, Instant},
};

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use rquickjs::{AsyncContext, AsyncRuntime};

fn scheduler_benchmarks(c: &mut Criterion) {
    let spawn_sizes = [100, 1_000, 100_000, 1_000_000];
    let promise_sizes = [100, 1_000, 10_000, 100_000];
    benchmark_sizes(c, "spawn", &spawn_sizes, spawned_futures);
    benchmark_sizes(c, "js_promises", &promise_sizes, js_promises);
    benchmark_sizes(c, "chained_promises", &promise_sizes, chained_promises);
    benchmark_sizes(c, "concurrent_spawns", &spawn_sizes, concurrent_spawns);
}

fn benchmark_sizes<F, Fut>(c: &mut Criterion, name: &str, sizes: &[usize], mut workload: F)
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Duration>,
{
    let mut group = c.benchmark_group(name);
    for &size in sizes {
        group.throughput(Throughput::Elements(size as u64));
        group.bench_with_input(BenchmarkId::from_parameter(size), &size, |b, &size| {
            // Each workload returns only its operation time, excluding runtime
            // creation and teardown. Criterion still controls iteration counts.
            b.iter_custom(|iterations| {
                futures::executor::block_on(async {
                    let mut elapsed = Duration::ZERO;
                    for _ in 0..iterations {
                        elapsed += workload(size).await;
                    }
                    elapsed
                })
            });
        });
    }
    group.finish();
}

async fn spawned_futures(n: usize) -> Duration {
    let rt = AsyncRuntime::new().unwrap();
    let ctx = AsyncContext::full(&rt).await.unwrap();
    let start = Instant::now();

    ctx.with(|ctx| {
        for _ in 0..n {
            ctx.spawn(async {});
        }
    })
    .await;
    rt.idle().await.unwrap();

    start.elapsed()
}

async fn js_promises(n: usize) -> Duration {
    let rt = AsyncRuntime::new().unwrap();
    let ctx = AsyncContext::full(&rt).await.unwrap();
    let start = Instant::now();

    let count = ctx
        .async_with(async |ctx| {
            let code = format!(
                r#"
                (async function run() {{
                    let count = 0;
                    const promises = [];
                    for (let i = 0; i < {n}; i++) {{
                        promises.push(Promise.resolve(i).then(v => count++));
                    }}
                    await Promise.all(promises);
                    return count;
                }})()
                "#
            );
            ctx.eval::<rquickjs::Promise, _>(code)
                .unwrap()
                .into_future::<usize>()
                .await
                .unwrap()
        })
        .await
        .unwrap();

    let elapsed = start.elapsed();
    assert_eq!(count, n);
    elapsed
}

async fn chained_promises(depth: usize) -> Duration {
    let rt = AsyncRuntime::new().unwrap();
    let ctx = AsyncContext::full(&rt).await.unwrap();
    let start = Instant::now();

    let count = ctx
        .async_with(async |ctx| {
            let code = format!(
                r#"
                (async function run() {{
                    let p = Promise.resolve(0);
                    for (let i = 0; i < {depth}; i++) {{
                        p = p.then(v => v + 1);
                    }}
                    return await p;
                }})()
                "#
            );
            ctx.eval::<rquickjs::Promise, _>(code)
                .unwrap()
                .into_future::<usize>()
                .await
                .unwrap()
        })
        .await
        .unwrap();

    let elapsed = start.elapsed();
    assert_eq!(count, depth);
    elapsed
}

async fn concurrent_spawns(n: usize) -> Duration {
    let rt = AsyncRuntime::new().unwrap();
    let ctx = AsyncContext::full(&rt).await.unwrap();
    let start = Instant::now();

    ctx.with(|ctx| {
        for _ in 0..100 {
            let parent_ctx = ctx.clone();
            ctx.spawn(async move {
                for _ in 0..n / 100 {
                    parent_ctx.spawn(async {});
                }
            });
        }
    })
    .await;
    rt.idle().await.unwrap();

    start.elapsed()
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    targets = scheduler_benchmarks
}
criterion_main!(benches);
