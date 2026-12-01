#!/usr/bin/env bash
# Build a reproducible distribution archive from a clean clone of a tag.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
tag="${1:-v$version}"
if ! git rev-parse --verify --quiet "refs/tags/$tag" >/dev/null; then
    printf 'tag %s not found; create it before the release\n' "$tag" >&2
    exit 1
fi
if [ -n "$(git status --porcelain)" ]; then
    printf 'working tree is not clean; refusing to build\n' >&2
    exit 1
fi

source_date_epoch=$(git log -1 --format=%ct "$tag")
work=$(mktemp -d "${TMPDIR:-/tmp}/nam-tui-release.XXXXXX")
trap 'rm -rf "$work"' EXIT
clone="$work/src"
git clone --quiet --no-local "$root" "$clone"
git -C "$clone" checkout --quiet --detach "$tag"

name="nam-tui-$version-linux-x86_64"
stage="$work/$name"
mkdir -p "$stage/scripts"
export SOURCE_DATE_EPOCH="$source_date_epoch"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_ENCODED_RUSTFLAGS="-Ctarget-cpu=x86-64-v3"$'\x1f'"--remap-path-prefix=$HOME=/build/home"$'\x1f'"--remap-path-prefix=$root=/build/nam-tui"$'\x1f'"--remap-path-prefix=$CARGO_HOME=/cargo"
(
    cd "$clone"
    cargo build --profile dist --locked
)
install -Dm755 "$clone/target/dist/nam-tui" "$stage/nam-tui"
cp README.md LICENSE THIRD_PARTY_NOTICES.md CHANGELOG.md "$stage/"
cp -r docs "$stage/docs"

cat > "$stage/run.sh" <<'RUN'
#!/bin/sh
set -u
cd "$(dirname "$0")"
if ! grep -qw avx2 /proc/cpuinfo || ! grep -qw fma /proc/cpuinfo; then
    echo "nam-tui requires an x86-64-v3 CPU with AVX2 and FMA; this CPU is missing one of them." >&2
    exit 1
fi
./nam-tui --check "$@" || true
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

if command -v cargo-cyclonedx >/dev/null 2>&1; then
    (cd "$clone" && cargo cyclonedx --format json --describe crate)
    timestamp=$(date -u -d "@$source_date_epoch" +%Y-%m-%dT%H:%M:%SZ)
    jq --arg ts "$timestamp" '.metadata.timestamp = $ts' \
        "$clone/nam-tui.cdx.json" > "$stage/sbom.cdx.json"
    sed -i "s#$clone#/build/nam-tui#g" "$stage/sbom.cdx.json"
elif command -v cargo-sbom >/dev/null 2>&1; then
    (cd "$clone" && cargo sbom > "$stage/sbom.spdx.json")
else
    printf 'SBOM: neither cargo-cyclonedx nor cargo-sbom is available\n' > "$stage/SBOM-UNAVAILABLE.txt"
fi

{
    printf 'version=%s\n' "$version"
    printf 'commit=%s\n' "$(git -C "$clone" rev-parse HEAD)"
    printf 'tag=%s\n' "$tag"
    printf 'source_date_epoch=%s\n' "$source_date_epoch"
    printf 'target=%s\n' "$(rustc -vV | awk '/^host:/{print $2}')"
    printf 'rustc=%s\n' "$(rustc --version)"
} > "$stage/BUILD-INFO.txt"
manifest=$(mktemp)
(
    cd "$stage"
    find . -type f ! -name SHA256SUMS -printf '%P\0' \
        | sort -z | xargs -0 sha256sum > "$manifest"
)
mv "$manifest" "$stage/SHA256SUMS"

out="$root/dist"
mkdir -p "$out"
archive="$out/$name.tar.gz"
tar --sort=name --mtime="@$source_date_epoch" --owner=0 --group=0 \
    --numeric-owner --mode=u+rwX,go+rX,go-w -C "$work" -cf - "$name" \
    | gzip -n > "$archive"
(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
printf '%s\n' "$archive"
