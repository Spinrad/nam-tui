#!/usr/bin/env bash
# Build a reproducible distribution archive from a clean clone of a tag.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/build-release.sh [--help] [--list] [--from <repository>] [<tag>]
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
from_given=false
tag=""
tag_given=false
while [ $# -gt 0 ]; do
    case "$1" in
        --list)
            list=true
            shift
            ;;
        --from)
            [ $# -ge 2 ] || { usage >&2; exit 1; }
            if [ "$from_given" = true ]; then
                printf 'build-release: --from given twice.\n' >&2
                exit 1
            fi
            from=$2
            from_given=true
            shift 2
            ;;
        -h|--help)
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
            tag_given=true
            shift
            ;;
    esac
done

if [ "$list" = true ] && [ -n "$tag" ]; then
    printf 'build-release: --list takes no tag.\n' >&2
    exit 1
fi

report_unreadable_repository() {
    if [ "$from_given" = true ]; then
        printf 'build-release: cannot read the repository given with --from: %s\n' "$1" >&2
    else
        printf 'build-release: cannot reach %s. To build from a local clone, use --from <path>.\n' "$1" >&2
    fi
}

remote_tags() {
    git ls-remote --tags --refs "$1" 'refs/tags/v*' \
        | awk '{print $2}' | sed 's#^refs/tags/##' | sort -V
}

if [ "$list" = true ]; then
    source="${from:-$public_url}"
    if ! git ls-remote --tags --refs "$source" 'refs/tags/v*' >/dev/null 2>&1; then
        report_unreadable_repository "$source"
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
    printf 'build-release: the working tree is not clean; commit or set aside your changes first.\n' >&2
    exit 1
fi

if ! git ls-remote --tags --refs "$source" 'refs/tags/v*' >/dev/null 2>&1; then
    report_unreadable_repository "$source"
    exit 1
fi

if [ -n "$(git ls-remote --tags --refs "$source" "refs/tags/$tag")" ]; then
    found=true
else
    found=false
fi

if [ "$found" != true ]; then
    printf 'build-release: release %s not found in %s.\n' "$tag" "$source" >&2
    if [ "$tag_given" = false ]; then
        printf '(No tag given: %s comes from Cargo.toml and is not published yet. To build the current tree, use scripts/build-snapshot.sh.)\n' "$tag" >&2
    fi
    tags=$(remote_tags "$source")
    if [ -n "$tags" ]; then
        printf 'Available releases:\n%s\n' "$tags" >&2
    else
        printf 'No release tags found in %s.\n' "$source" >&2
    fi
    exit 1
fi

sbom_generator=""
if command -v cargo-cyclonedx >/dev/null 2>&1; then
    if ! command -v jq >/dev/null 2>&1; then
        printf 'build-release: cargo-cyclonedx is installed but jq is not; install jq to write the SBOM.\n' >&2
        exit 1
    fi
    sbom_generator="cargo-cyclonedx"
elif command -v cargo-sbom >/dev/null 2>&1; then
    sbom_generator="cargo-sbom"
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
export CARGO_ENCODED_RUSTFLAGS="-Ctarget-cpu=x86-64-v3"$'\x1f'"--remap-path-prefix=$HOME=/build/home"$'\x1f'"--remap-path-prefix=$clone=/build/nam-tui"$'\x1f'"--remap-path-prefix=$CARGO_HOME=/cargo"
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
if [ -f "$clone/THIRD_PARTY_LICENSES.md" ]; then
    for file in THIRD_PARTY_LICENSES.md AGENTS.md CONTRIBUTING.md RELEASING.md SECURITY.md CODE_OF_CONDUCT.md; do
        if [ -f "$clone/$file" ]; then
            cp "$clone/$file" "$stage/"
        else
            printf 'build-release: %s is not in %s; skipping it\n' \
                "$file" "$tag" >&2
        fi
    done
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

if [ "$sbom_generator" = "cargo-cyclonedx" ]; then
    (cd "$clone" && cargo cyclonedx --format json --describe crate)
    timestamp=$(date -u -d "@$source_date_epoch" +%Y-%m-%dT%H:%M:%SZ)
    jq --arg ts "$timestamp" '.metadata.timestamp = $ts' \
        "$clone/nam-tui.cdx.json" > "$stage/sbom.cdx.json"
    sed -i "s#$clone#/build/nam-tui#g" "$stage/sbom.cdx.json"
elif [ "$sbom_generator" = "cargo-sbom" ]; then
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
if [ -z "$sbom_generator" ]; then
    printf 'build-release: no SBOM tool found (cargo-cyclonedx with jq, or cargo-sbom); the archive contains SBOM-UNAVAILABLE.txt instead.\n' >&2
fi
