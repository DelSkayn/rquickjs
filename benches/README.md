# Benchmarks

Benchmarks use [Criterion](https://criterion-rs.github.io/book/). A **target** is
one executable, such as `async_bench`. A **group** contains related measurements,
such as `spawn`, with cases such as `spawn/1000`.

## Run

From the repository root:

```sh
cargo bench --manifest-path benches/Cargo.toml
cargo bench --manifest-path benches/Cargo.toml --features parallel

# Run one target or filter its measurements.
cargo bench --manifest-path benches/Cargo.toml --bench async_bench -- spawn/

# Check every measurement without collecting samples.
cargo bench --manifest-path benches/Cargo.toml -- --test
```

This is a separate Cargo workspace so CI can run the same suite against `master`
without changing its package manifest. Use `--manifest-path` rather than plain
`cargo bench`.

## Add benchmarks

**Related work:** add a measurement or group to an existing target. In
`async_bench.rs`, register another workload in `scheduler_benchmarks`, or add a
function accepting `&mut Criterion` to the existing `criterion_group!` list.
Use stable names, unique across all targets, so revisions can be compared.

**A separate area:** create a file such as `benches/conversion_bench.rs`:

```rust
use std::hint::black_box;
use criterion::{criterion_group, criterion_main, Criterion};

fn conversions(c: &mut Criterion) {
    c.bench_function("conversion/to_string", |b| {
        b.iter(|| black_box(42).to_string());
    });
}

criterion_group!(benches, conversions);
criterion_main!(benches);
```

Register it in `benches/Cargo.toml`:

```toml
[[bench]]
name = "conversion_bench"
path = "conversion_bench.rs"
harness = false
```

No workflow or script changes are needed; CI discovers all Cargo benchmark targets.

## CI

After tests pass, CI compares the PR head with `master` on the same runner, with
and without `parallel`. Both revisions use the PR's benchmark suite. Criterion
collects 20 samples per measurement, with a 1-second warm-up and a 3-second target
measurement time. A table of median times and the PR's speedup over master
appears in the job summary; raw data, HTML reports, and logs are artifacts.
Results are informational because runner noise and run order affect timings.

To compare locally, run:

```sh
bash scripts/compare-benchmarks.sh /path/to/master /path/to/pr /tmp/bench-results ""
```

Requires Bash, `jq`, and `realpath`. Use separate checkouts and a fresh output
directory. **The baseline checkout's `benches/` directory is replaced.** Pass
`parallel` as the final argument for that configuration.

The scheduler workloads come from [PR #617](https://github.com/DelSkayn/rquickjs/pull/617).
They exclude runtime/context creation and teardown. Nested spawning and the
parallel-feature run still use a single-threaded executor; these workloads do not
measure external I/O wakes, fairness, or multiple independent pollers.
