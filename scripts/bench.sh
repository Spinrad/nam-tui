#!/usr/bin/env bash
# Offline benchmark campaign: no sound card needed.
#
# Usage:
#   scripts/bench.sh /path/to/model.nam [more.nam ...]
#   BENCH_CPU=2 scripts/bench.sh /path/to/model.nam
#
# Outputs timestamped JSON and, when available, perf stat counters.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/bench.sh [--help] [model.nam ...]

Builds a release binary, then runs the offline benchmark on each model, or on a
synthetic model when none is given. Results go to target/bench-<time>/, or to
$BENCH_OUTDIR. Set BENCH_CPU=N to pin the benchmark to CPU N. perf stat
counters are added when perf is allowed.
USAGE
}

models=()
for argument in "$@"; do
    case "$argument" in
        --help|-h)
            usage
            exit 0
            ;;
        -*)
            printf "bench: unknown option '%s'; see --help.\n" "$argument" >&2
            exit 1
            ;;
        *)
            models+=("$argument")
            ;;
    esac
done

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
