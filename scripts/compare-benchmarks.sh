#!/usr/bin/env bash
set -euo pipefail

# Usage: bash scripts/compare-benchmarks.sh BASELINE_CHECKOUT CANDIDATE_CHECKOUT OUTPUT_DIR FEATURES
# BASELINE_CHECKOUT must be disposable: its benches/ directory is replaced by
# the candidate's entire standalone suite. Use a fresh OUTPUT_DIR for each run.
# Requires cargo, rustc, jq, realpath, and critcmp. No timing output is parsed.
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
    critcmp --target-dir "$output" --export "$revision" > "$output/$revision.json"
}

build_benchmarks "$baseline" master
build_benchmarks "$candidate" pr
measure_benchmarks "$baseline" master
measure_benchmarks "$candidate" pr
critcmp --target-dir "$output" --color never "$output/master.json" "$output/pr.json" \
    | tee "$output/comparison.txt"

{
    printf '## Benchmark comparison\n\n'
    printf -- '- Configuration: `%s` (standalone suite always enables `rquickjs/futures`)\n' "${features:-futures (no additional features)}"
    printf -- '- master: `%s`\n' "$(git -C "$baseline" rev-parse HEAD)"
    printf -- '- PR head: `%s`\n' "$(git -C "$candidate" rev-parse HEAD)"
    printf -- '- Toolchain: `%s`\n' "$(rustc --version)"
    printf -- '- Criterion: 20 samples, 1 s warm-up, 3 s measurement per benchmark.\n'
    printf -- '- All benchmark binaries built first, then master and PR measured sequentially on the same runner.\n\n'
    printf 'critcmp ratios are relative to the fastest baseline in each row (1.00 is fastest); lower time is better.\n'
    printf 'Hosted-runner noise and run order can affect results. This report is advisory, not a regression gate.\n\n'
    printf '```text\n'
    cat "$output/comparison.txt"
    printf '```\n'
} > "$output/summary.md"
cat "$output/summary.md"
