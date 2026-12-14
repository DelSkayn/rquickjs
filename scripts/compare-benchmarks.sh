#!/usr/bin/env bash
set -euo pipefail

# Usage: bash scripts/compare-benchmarks.sh BASELINE_CHECKOUT CANDIDATE_CHECKOUT OUTPUT_DIR FEATURES
# BASELINE_CHECKOUT must be disposable: its benches/ directory is replaced by
# the candidate's entire standalone suite. Use a fresh OUTPUT_DIR for each run.
# Requires cargo, rustc, jq, and realpath. Timings come from Criterion's estimates.json.
baseline=$(realpath "$1")
candidate=$(realpath "$2")
features=$4
mkdir -p "$3"
output=$(realpath "$3")
mkdir -p "$output/build"
export CARGO_TARGET_DIR="$output/build"
export CRITERION_HOME="$output/criterion"

rm -rf -- "$baseline/benches"
mkdir -p "$baseline/benches"
tar -C "$candidate/benches" --exclude=target -cf - . | tar -C "$baseline/benches" -xf -

build_benchmarks() {
    local checkout=$1
    local revision=$2
    local target executable
    mkdir -p "$output/build/$revision"
    cargo bench --manifest-path "$checkout/benches/Cargo.toml" \
        --benches --features "$features" --no-run --message-format=json \
        > "$output/$revision-build.jsonl"
    # Preserve every bench executable before the shared target's next build can
    # replace it. The manifest records target names and their saved binary paths.
    jq -r '
        select(.reason == "compiler-artifact")
        | select(.target.kind | index("bench"))
        | select(.executable != null)
        | [.target.name, .executable] | @tsv
    ' "$output/$revision-build.jsonl" |
        while IFS=$'\t' read -r target executable; do
            cp "$executable" "$output/build/$revision/$target"
            printf '%s\t%s\n' "$target" "$output/build/$revision/$target"
        done > "$output/$revision-benchmarks.tsv"
}

measure_benchmarks() {
    local checkout=$1
    local revision=$2
    local target executable
    # --bench selects Criterion's measurement mode when running binaries directly.
    while IFS=$'\t' read -r target executable; do
        (cd "$checkout/benches" && "$executable" --bench --save-baseline "$revision" \
            --sample-size 20 --warm-up-time 1 --measurement-time 3 --color never) \
            2>&1 | tee "$output/$revision-$target.log"
    done < "$output/$revision-benchmarks.tsv"
}

# Prints one markdown row per benchmark with both median times and the PR's speedup.
compare_benchmarks() {
    local benchmark directory
    printf '| benchmark | master | PR | PR vs master |\n|---|--:|--:|--:|\n'
    find "$CRITERION_HOME" -path '*/master/benchmark.json' | sort | while read -r benchmark; do
        directory=$(dirname "$(dirname "$benchmark")")
        jq -r --slurpfile master "$directory/master/estimates.json" \
            --slurpfile pr "$directory/pr/estimates.json" \
            '[.full_id, $master[0].median.point_estimate, $pr[0].median.point_estimate] | @tsv' \
            "$benchmark"
    done | sort -V | awk -F'\t' '
        function duration(ns) {
            if (ns >= 1e9) return sprintf("%.2f s", ns / 1e9)
            if (ns >= 1e6) return sprintf("%.2f ms", ns / 1e6)
            if (ns >= 1e3) return sprintf("%.2f µs", ns / 1e3)
            return sprintf("%.1f ns", ns)
        }
        {
            ratio = $2 / $3
            if (ratio >= 1.02) change = sprintf("**%.2fx faster**", ratio)
            else if (ratio <= 1 / 1.02) change = sprintf("**%.2fx slower**", 1 / ratio)
            else change = "same"
            printf "| %s | %s | %s | %s |\n", $1, duration($2), duration($3), change
        }'
}

build_benchmarks "$baseline" master
build_benchmarks "$candidate" pr
measure_benchmarks "$baseline" master
measure_benchmarks "$candidate" pr
compare_benchmarks | tee "$output/comparison.md"

{
    printf '## Benchmark comparison\n\n'
    printf -- '- Configuration: `%s` (standalone suite always enables `rquickjs/futures`)\n' "${features:-futures (no additional features)}"
    printf -- '- master: `%s`\n' "$(git -C "$baseline" rev-parse HEAD)"
    printf -- '- PR head: `%s`\n' "$(git -C "$candidate" rev-parse HEAD)"
    printf -- '- Toolchain: `%s`\n' "$(rustc --version)"
    printf -- '- Criterion: 20 samples, 1 s warm-up, 3 s measurement per benchmark.\n'
    printf -- '- All benchmark binaries built first, then master and PR measured sequentially on the same runner.\n\n'
    printf 'Times are Criterion medians. Changes under 2%% are shown as "same".\n'
    printf 'Hosted-runner noise and run order can affect results. This report is advisory, not a regression gate.\n\n'
    cat "$output/comparison.md"
} > "$output/summary.md"
cat "$output/summary.md"
