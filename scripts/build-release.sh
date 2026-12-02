#!/usr/bin/env bash
# Build a reproducible distribution archive from a clean clone of a tag.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/build-release.sh [--list] [--from <repository>] [<tag>]
  --list               list the release tags available in the repository
  --from <repository>  where to take the release from (default:
                       https://github.com/Spinrad/nam-tui; use --from .
                       for this clone)
  <tag>                release to build, for example v0.2.1 (default: the
                       version in Cargo.toml, as v<version>)
USAGE
}

public_url="https://github.com/Spinrad/nam-tui"
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

list=false
from=""
tag=""
while [ $# -gt 0 ]; do
    case "$1" in
        --list)
            list=true
            shift
            ;;
        --from)
            [ $# -ge 2 ] || { usage >&2; exit 1; }
            from=$2
            shift 2
            ;;
        --help)
            usage
            exit 0
            ;;
        -*)
            usage >&2
            exit 1
            ;;
        *)
            [ -z "$tag" ] || { usage >&2; exit 1; }
            tag=$1
            shift
            ;;
    esac
done

remote_tags() {
    git ls-remote --tags --refs "$1" 'refs/tags/v*' \
        | awk '{print $2}' | sed 's#^refs/tags/##' | sort -V
}

if [ "$list" = true ]; then
    source="${from:-$public_url}"
    if ! git ls-remote --tags --refs "$source" 'refs/tags/v*' >/dev/null 2>&1; then
        printf 'build-release: cannot reach %s. To build from a local clone, use --from <path>.\n' "$source" >&2
        exit 1
    fi
    remote_tags "$source"
    exit 0
fi

current_version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
tag="${tag:-v$current_version}"

source="${from:-$public_url}"

local_source=false
if [ -d "$source" ] && [ "$(cd "$source" && pwd -P)" = "$(cd "$root" && pwd -P)" ]; then
    local_source=true
fi

if [ "$local_source" = true ] && [ -n "$(git status --porcelain)" ]; then
    printf 'working tree is not clean; refusing to build\n' >&2
    exit 1
fi

if ! git ls-remote --tags --refs "$source" 'refs/tags/v*' >/dev/null 2>&1; then
    printf 'build-release: cannot reach %s. To build from a local clone, use --from <path>.\n' "$source" >&2
    exit 1
fi

if [ -n "$(git ls-remote --tags --refs "$source" "refs/tags/$tag")" ]; then
    found=true
else
    found=false
fi

if [ "$found" != true ]; then
    printf 'build-release: release %s not found in %s.\n' "$tag" "$source" >&2
    tags=$(remote_tags "$source")
    if [ -n "$tags" ]; then
        printf 'Available releases:\n%s\n' "$tags" >&2
    else
        printf 'No release tags found in %s.\n' "$source" >&2
    fi
    exit 1
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/nam-tui-release.XXXXXX")
trap 'rm -rf "$work"' EXIT
clone="$work/src"
git clone --quiet --no-local "$source" "$clone"
git -C "$clone" checkout --quiet --detach "$tag"
source_date_epoch=$(git -C "$clone" log -1 --format=%ct)

version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$clone/Cargo.toml" | head -1)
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
for file in README.md LICENSE THIRD_PARTY_NOTICES.md CHANGELOG.md; do
    if [ -f "$clone/$file" ]; then
        cp "$clone/$file" "$stage/"
    else
        printf 'build-release: %s is not in %s; skipping it\n' \
            "$file" "$tag" >&2
    fi
done
if [ -d "$clone/docs" ]; then
    cp -r "$clone/docs" "$stage/docs"
else
    printf 'build-release: %s is not in %s; skipping it\n' \
        "docs/" "$tag" >&2
fi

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
    printf 'target=%s\n' "$(cd "$clone" && rustc -vV | awk '/^host:/{print $2}')"
    printf 'rustc=%s\n' "$(cd "$clone" && rustc --version)"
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
