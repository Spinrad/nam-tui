#!/usr/bin/env bash
# Build a self-contained snapshot bundle of the current tree under dist/. Never touches system dirs.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/build-snapshot.sh [--help]

Builds the current tree into a dated archive under dist/, for testing work in
progress. It takes no version: to rebuild a published release, use
scripts/build-release.sh <tag>.
USAGE
}

unexpected_argument() {
    printf "build-snapshot: unexpected argument '%s'. This script builds the current tree and takes no version; see --help.\n" "$1" >&2
    exit 1
}

if [ "$#" -gt 0 ]; then
    if [ "$#" -eq 1 ] && { [ "$1" = "--help" ] || [ "$1" = "-h" ]; }; then
        usage
        exit 0
    fi
    for argument in "$@"; do
        case "$argument" in
            --help|-h) ;;
            *) unexpected_argument "$argument" ;;
        esac
    done
    unexpected_argument "$1"
fi

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export PATH="$HOME/.cargo/bin:$PATH"

date_local=$(date +%Y%m%d)
hash=$(git rev-parse --short HEAD)
pkg_version=$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' | head -1)
[ -n "$pkg_version" ] || { printf 'build-snapshot: cannot read the package version\n' >&2; exit 1; }
version="${pkg_version}+${date_local}.${hash}"
name="nam-tui-snapshot-${date_local}-${hash}"
stage="$root/dist/$name"
# A previous run may have left the stage in dist/; start from an empty one.
rm -rf "${stage:?}"

export NAM_TUI_SNAPSHOT_VERSION="$version"

cargo build --release --locked
mkdir -p "$stage/scripts"
install -Dm755 target/release/nam-tui "$stage/nam-tui"
cp README.md LICENSE THIRD_PARTY_NOTICES.md CHANGELOG.md "$stage/"
cp -r docs "$stage/docs"

cat > "$stage/run.sh" <<'RUN'
#!/bin/sh
set -u
cd "$(dirname "$0")" || exit 1
require_x86_64_v3() {
    missing=
    for flag in avx avx2 bmi1 bmi2 f16c fma lzcnt movbe; do
        case "$flag" in
            lzcnt)
                if ! grep -qw lzcnt /proc/cpuinfo && ! grep -qw abm /proc/cpuinfo; then
                    missing="$missing $flag"
                fi
                ;;
            *)
                if ! grep -qw "$flag" /proc/cpuinfo; then
                    missing="$missing $flag"
                fi
                ;;
        esac
    done
    if [ -n "$missing" ]; then
        printf 'nam-tui needs an x86-64-v3 CPU; this one lacks:%s\n' "$missing" >&2
        exit 1
    fi
}
require_x86_64_v3
./nam-tui --check "$@" || true
exec ./nam-tui --rt-hardening "$@"
RUN
chmod 755 "$stage/run.sh"

# Trees without THIRD_PARTY_LICENSES.md are published releases up to 0.3.0-dev.3: keep their archive layout so they rebuild identically.
if [ -f "$root/THIRD_PARTY_LICENSES.md" ]; then
    cp THIRD_PARTY_LICENSES.md AGENTS.md CONTRIBUTING.md RELEASING.md SECURITY.md \
        CODE_OF_CONDUCT.md "$stage/"
    cat > "$stage/run-bench.sh" <<'RUNBENCH'
#!/bin/sh
# Offline benchmark of the nam-tui binary next to this script, with hardening
# like run.sh. Options are passed to nam-tui --bench, for example --model
# model.nam. The result goes to bench-<UTC time>.json in the current directory.
set -eu
out="bench-$(date -u +%Y%m%dT%H%M%SZ).json"
exec "$(dirname "$0")/nam-tui" --bench --rt-hardening --bench-json "$out" "$@"
RUNBENCH
    chmod 755 "$stage/run-bench.sh"
    rmdir "$stage/scripts"
else
    cat > "$stage/scripts/bench.sh" <<'BENCH'
#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
out="bench-$(date -u +%Y%m%dT%H%M%SZ).json"
exec ./nam-tui --bench --bench-json "$out" "$@"
BENCH
    chmod 755 "$stage/scripts/bench.sh"

    cat > "$stage/run-bench.sh" <<'RUNBENCH'
#!/bin/sh
set -eu
cd "$(dirname "$0")"
exec scripts/bench.sh "$@"
RUNBENCH
    chmod 755 "$stage/run-bench.sh"
fi

{
    printf 'version=%s\n' "$version"
    printf 'commit=%s\n' "$hash"
    printf 'date=%s\n' "$date_local"
    printf 'target=%s\n' "$(rustc -vV | awk '/^host:/{print $2}')"
    printf 'rustc=%s\n' "$(rustc --version)"
    printf 'tests:\n'
    env -u NAM_TUI_SNAPSHOT_VERSION cargo test --lib 2>&1 | grep -E 'test result'
    env -u NAM_TUI_SNAPSHOT_VERSION cargo test --test nam_offline 2>&1 | grep -E 'test result'
} > "$stage/BUILD-INFO.txt"

if [ -f "$root/THIRD_PARTY_LICENSES.md" ]; then
    (
        cd "$stage"
        sha256sum nam-tui README.md LICENSE THIRD_PARTY_NOTICES.md CHANGELOG.md \
            THIRD_PARTY_LICENSES.md AGENTS.md CONTRIBUTING.md RELEASING.md \
            SECURITY.md CODE_OF_CONDUCT.md BUILD-INFO.txt run.sh run-bench.sh \
            > SHA256SUMS
    )
else
    (
        cd "$stage"
        sha256sum nam-tui README.md LICENSE THIRD_PARTY_NOTICES.md CHANGELOG.md BUILD-INFO.txt \
            run.sh run-bench.sh scripts/bench.sh > SHA256SUMS
    )
fi
tar -C "$root/dist" -czf "$root/dist/$name.tar.gz" "$name"
(cd "$root/dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
printf '%s\n' "$root/dist/$name.tar.gz"
