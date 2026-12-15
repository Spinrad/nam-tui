#!/usr/bin/env bash
# Check that the block processing without tracing reads no clock in a release binary.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/check-zero-cost.sh [--help] [BINARY]

Checks, on a release binary, that the block processing without tracing reads no
clock, and that the two traced variants do.
  BINARY    release binary to inspect (default: target/release/nam-tui)
  --help    show this help
USAGE
}

case "${1:-}" in
    -h|--help)
        usage
        exit 0
        ;;
    -*)
        usage >&2
        exit 1
        ;;
esac
if [ "$#" -gt 1 ]; then
    usage >&2
    exit 1
fi
binary="${1:-target/release/nam-tui}"

if ! command -v objdump >/dev/null 2>&1; then
    printf 'zero-cost check: objdump is missing (package binutils)\n' >&2
    exit 2
fi

disassembly=$(mktemp)
trap 'rm -f "$disassembly"' EXIT
objdump -d -C --no-show-raw-insn "$binary" >"$disassembly"

count_clock_reads() {
    local pattern=$1
    awk -v pattern="$pattern" '
        /^[0-9a-f]+ <.*>:/ {
            matched = ($0 ~ pattern)
            if (matched) {
                found = 1
            }
            next
        }
        matched && /call/ && /clock_gettime/ { count++ }
        END { printf "%d %d\n", found + 0, count + 0 }
    ' "$disassembly"
}

no_trace_pattern='BlockProcessor>::process::<nam_tui::audio::trace::NoTrace>'
stage_stats_pattern='BlockProcessor>::process::<nam_tui::audio::trace::StageStats<nam_tui::audio::trace::MonotonicClock>>'
ring_trace_pattern='BlockProcessor>::process::<nam_tui::audio::trace::RingTrace<nam_tui::audio::trace::MonotonicClock>>'

read -r no_trace_found no_trace <<<"$(count_clock_reads "$no_trace_pattern")"
read -r stage_stats_found stage_stats <<<"$(count_clock_reads "$stage_stats_pattern")"
read -r ring_trace_found ring_trace <<<"$(count_clock_reads "$ring_trace_pattern")"

missing_symbol() {
    printf 'zero-cost check: no function matches %s in %s; the release build may have inlined it, so update the pattern in this script\n' \
        "$1" "$binary" >&2
    exit 2
}

[ "$no_trace_found" -ne 0 ] || missing_symbol "$no_trace_pattern"
[ "$stage_stats_found" -ne 0 ] || missing_symbol "$stage_stats_pattern"
[ "$ring_trace_found" -ne 0 ] || missing_symbol "$ring_trace_pattern"

if [ "$no_trace" -ne 0 ]; then
    printf 'zero-cost check failed: NoTrace reads the clock %d times\n' "$no_trace" >&2
    exit 1
fi
if [ "$stage_stats" -eq 0 ]; then
    printf 'zero-cost check failed: StageStats reads no clock, so this check would prove nothing\n' >&2
    exit 1
fi
if [ "$ring_trace" -eq 0 ]; then
    printf 'zero-cost check failed: RingTrace reads no clock, so this check would prove nothing\n' >&2
    exit 1
fi

printf '%-12s clock reads: %-3d (expected %s)\n' NoTrace "$no_trace" 0
printf '%-12s clock reads: %-3d (expected %s)\n' StageStats "$stage_stats" 'more than 0'
printf '%-12s clock reads: %-3d (expected %s)\n' RingTrace "$ring_trace" 'more than 0'
printf 'zero-cost check passed\n'
