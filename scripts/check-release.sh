#!/usr/bin/env bash
# Fail closed on any version/control inconsistency.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/check-release.sh [--help] [<tag>]

Checks the current tree before it is published as <tag> (see RELEASING.md).
<tag> defaults to v<version> from Cargo.toml, and must match it.
USAGE
}

tag=""
while [ $# -gt 0 ]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            printf "check-release: unexpected argument '%s'; see --help.\n" "$1" >&2
            exit 1
            ;;
        *)
            if [ -n "$tag" ]; then
                printf "check-release: unexpected argument '%s'; see --help.\n" "$1" >&2
                exit 1
            fi
            tag=$1
            shift
            ;;
    esac
done

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export PATH="$HOME/.cargo/bin:$PATH"

fail() { printf 'check-release: %s\n' "$*" >&2; exit 1; }

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$version" ] || fail "no version in Cargo.toml"
grep -q "version = \"$version\"" Cargo.lock || fail "Cargo.lock is out of sync"
grep -q "^## \[$version\]" CHANGELOG.md || fail "CHANGELOG has no section $version"
codename=$(sed -n 's/.*CODENAME: &str = "\([^"]*\)".*/\1/p' src/version.rs | head -1)
grep -q "$codename" CHANGELOG.md || fail "codename missing from CHANGELOG"

tag="${tag:-v$version}"
if [ "$tag" != "v$version" ]; then
    fail "tag $tag does not match the version in Cargo.toml (v$version)."
fi
if ! git rev-parse --verify --quiet "refs/tags/$tag" >/dev/null; then
    printf 'check-release: tag %s not found. This script checks a release before it is published, in the repository where its tag lives.\n' "$tag" >&2
    release_tags=$(git tag --list 'v*' | sort -V)
    if [ -n "$release_tags" ]; then
        printf 'Release tags here:\n%s\n' "$release_tags" >&2
    else
        printf 'Release tags here: none\n' >&2
    fi
    printf 'To build the current tree, use scripts/build-snapshot.sh. To rebuild a published release, use scripts/build-release.sh <tag>.\n' >&2
    exit 1
fi
git merge-base --is-ancestor "$(git rev-parse "$tag")" HEAD || fail "tag is not an ancestor of HEAD"

cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --lib
cargo test --locked --test nam_offline
cargo doc --no-deps --locked
command -v cargo-deny >/dev/null 2>&1 \
    || fail "cargo-deny is not installed (cargo install --locked cargo-deny)."
command -v cargo-audit >/dev/null 2>&1 \
    || fail "cargo-audit is not installed (cargo install --locked cargo-audit)."
cargo deny check
cargo audit

archive="dist/nam-tui-$version-linux-x86_64.tar.gz"
if [ ! -f "$archive" ]; then
    if [ ! -x target/debug/nam-tui ] && [ ! -x target/release/nam-tui ]; then
        cargo build --locked
    fi
    bin=target/debug/nam-tui
    [ -x "$bin" ] || bin=target/release/nam-tui
fi
if [ -f "$archive" ]; then
    [ -f "$archive.sha256" ] || fail "archive checksum missing"
    if grep -q '/' "$archive.sha256"; then
        fail ".sha256 contains an absolute path"
    fi
    (cd dist && sha256sum -c "$(basename "$archive").sha256")
    manifest=$(tar -xOzf "$archive" "$(basename "$archive" .tar.gz)/SHA256SUMS")
    status=0
    grep -qE '^/|\.\.' <<<"$manifest" || status=$?
    if [ "$status" -eq 0 ]; then
        fail "SHA256SUMS contains an absolute path or .."
    fi
    if [ "$status" -ge 2 ]; then
        fail "cannot check the manifest paths"
    fi
    tmp=$(mktemp -d)
    extract=$(mktemp -d)
    trap 'rm -rf "$tmp" "$extract"' EXIT
    cp "$archive" "$archive.sha256" "$tmp/"
    (cd "$tmp" && sha256sum -c "$(basename "$archive").sha256")
    tar -xzf "$archive" -C "$extract"
    rootdir="$extract/$(basename "$archive" .tar.gz)"
    (cd "$rootdir" && sha256sum -c SHA256SUMS)
    bin="$rootdir/nam-tui"
    found=$(cd "$rootdir" && find . -type f ! -name SHA256SUMS -printf '%P\n' | sort)
    listed=$(printf '%s\n' "$manifest" | awk '{print $2}' | sort)
    if [ "$found" != "$listed" ]; then
        fail "SHA256SUMS does not cover exactly the archive files"
    fi
fi
out=$("$bin" --version)
printf '%s\n' "$out"
if [ "$version" = "0.2.0" ]; then
    case "$out" in
        "nam-tui $version \"$codename\""|"nam-tui $version « $codename »") ;;
        *) fail "--version mismatch: $out" ;;
    esac
else
    [ "$out" = "nam-tui $version \"$codename\"" ] || fail "--version mismatch: $out"
fi
# Identity strings that must not leak into the release. They are read from the
# build machine, so no user or host name is written in this script.
patterns=()
for value in "$HOME" "$root" "$(id -un)" "$(uname -n)" ".cargo-home" ".rustup-home"; do
    if [ -n "$value" ]; then
        patterns+=(-e "$value")
    fi
done
if [ -f "$archive" ]; then
    status=0
    grep -aqF "${patterns[@]}" "$bin" || status=$?
    if [ "$status" -eq 0 ]; then
        fail "binary contains a forbidden path or identity"
    fi
    if [ "$status" -ne 1 ]; then
        fail "cannot scan the binary for identity strings"
    fi
    status=0
    grep -raqF "${patterns[@]}" "$rootdir" || status=$?
    if [ "$status" -eq 0 ]; then
        fail "archive file contains a forbidden path or identity"
    fi
    if [ "$status" -ne 1 ]; then
        fail "cannot scan the archive files for identity strings"
    fi
else
    printf 'check-release: identity check skipped: no release archive in dist/\n'
fi

printf 'check-release: OK (%s)\n' "$version"
