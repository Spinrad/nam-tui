#!/usr/bin/env bash
# Build a self-contained snapshot bundle of the current tree under dist/. Never touches system dirs.
set -euo pipefail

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

export NAM_TUI_SNAPSHOT_VERSION="$version"
export NAM_TUI_BUILD_COMMIT="$hash"
export NAM_TUI_BUILD_DATE="$date_local"

cargo build --release --locked
mkdir -p "$stage/scripts"
install -Dm755 target/release/nam-tui "$stage/nam-tui"
cp README.md LICENSE THIRD_PARTY_NOTICES.md "$stage/"
cp -r docs "$stage/docs"

cat > "$stage/run.sh" <<'RUN'
#!/bin/sh
set -u
cd "$(dirname "$0")"
./nam-tui --check || true
exec ./nam-tui --rt-hardening "$@"
RUN
chmod 755 "$stage/run.sh"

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

{
    printf 'version=%s\n' "$version"
    printf 'commit=%s\n' "$hash"
    printf 'date=%s\n' "$date_local"
    printf 'target=%s\n' "$(rustc -vV | awk '/^host:/{print $2}')"
    printf 'rustc=%s\n' "$(rustc --version)"
    printf 'tests:\n'
    cargo test --lib 2>&1 | grep -E 'test result'
    cargo test --test nam_offline 2>&1 | grep -E 'test result'
} > "$stage/BUILD-INFO.txt"

(
    cd "$stage"
    sha256sum nam-tui README.md LICENSE THIRD_PARTY_NOTICES.md BUILD-INFO.txt \
        run.sh run-bench.sh scripts/bench.sh > SHA256SUMS
)
tar -C "$root/dist" -czf "$root/dist/$name.tar.gz" "$name"
(cd "$root/dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
printf '%s\n' "$root/dist/$name.tar.gz"
