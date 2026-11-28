#!/usr/bin/env bash
# Deterministic, ALSA-free benchmark campaign on x86_64.
#
# Usage:
#   scripts/bench.sh /path/to/model.nam [more.nam ...]
#   BENCH_CPU=2 scripts/bench.sh /path/to/model.nam
#
# Outputs timestamped JSON and, when available, perf stat counters.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --locked

stamp=$(date -u +%Y%m%dT%H%M%SZ)
outdir="${BENCH_OUTDIR:-$root/target/bench-$stamp}"
mkdir -p "$outdir"
cpu_args=()
if [ -n "${BENCH_CPU:-}" ]; then
    cpu_args=(--bench-cpu "$BENCH_CPU")
fi

if [ "$#" -eq 0 ]; then
    models=()
else
    models=("$@")
fi

run_one() {
    local model="${1:-}"
    local name
    if [ -n "$model" ]; then
        name=$(basename "$model" .nam)
    else
        name="synthetic"
    fi
    local json="$outdir/bench-$name-$stamp.json"
    local perf="$outdir/perf-$name-$stamp.txt"
    local args=(--bench --bench-json "$json" "${cpu_args[@]}")
    if [ -n "$model" ]; then
        args+=(--model "$model")
    fi

    if command -v perf >/dev/null 2>&1; then
        if perf stat -e cycles,instructions,cache-misses -o "$perf" -- \
            ./target/release/nam-tui "${args[@]}"; then
            printf 'bench: %s\nperf:  %s\n' "$json" "$perf"
            return
        fi
        printf 'perf unavailable or refused; running benchmark without perf for %s\n' "$name" >&2
    fi
    ./target/release/nam-tui "${args[@]}"
    printf 'bench: %s\n' "$json"
}

if [ "${#models[@]}" -eq 0 ]; then
    run_one
else
    for model in "${models[@]}"; do
        run_one "$model"
    done
fi
