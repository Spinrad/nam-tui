#!/usr/bin/env bash
# Regenerate THIRD_PARTY_LICENSES.md from the Cargo.lock dependency set.
set -euo pipefail

about_version="0.9.3"
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

usage() {
    cat <<'USAGE'
Usage: scripts/update-licenses.sh [--check]

Regenerates THIRD_PARTY_LICENSES.md, the license texts and NOTICE files of
the Rust dependencies, with cargo-about 0.9.3 and jq.
  --check   compare with the committed file instead of writing it;
            exit 1 if it is out of date
  --help    show this help
USAGE
}

check=false
case "${1:-}" in
    --check)
        check=true
        shift
        ;;
    -h|--help)
        usage
        exit 0
        ;;
    "")
        ;;
    *)
        printf "update-licenses: unexpected argument '%s'; see --help.\n" "$1" >&2
        exit 1
        ;;
esac
if [ "$#" -gt 0 ]; then
    printf "update-licenses: unexpected argument '%s'; see --help.\n" "$1" >&2
    exit 1
fi

found=$(cargo about --version 2>/dev/null || true)
if [ "$found" != "cargo-about $about_version" ]; then
    printf 'update-licenses: needs cargo-about %s (found: %s); install it with: cargo install --locked --features cli cargo-about@%s\n' \
        "$about_version" "${found:-none}" "$about_version" >&2
    exit 1
fi
if ! command -v jq >/dev/null 2>&1; then
    printf 'update-licenses: needs jq\n' >&2
    exit 1
fi

tmp=$(mktemp)
json=$(mktemp)
metadata=$(mktemp)
crates=$(mktemp)
notices=$(mktemp)
trap 'rm -f "$tmp" "$json" "$metadata" "$crates" "$notices"' EXIT

cargo fetch --locked
cargo about generate --frozen --fail -c about.toml about.hbs -o "$tmp"
cargo about generate --frozen --fail -c about.toml --format json > "$json"

if ! jq -e '.licenses | type == "array" and length > 0' "$json" >/dev/null; then
    jq 'paths' "$json" | head
    exit 1
fi

jq -r '.licenses[].used_by[].crate | "\(.name)\t\(.version)"' "$json" \
    | LC_ALL=C sort -u > "$crates"

cargo metadata --format-version 1 --locked --offline \
    | jq -r '.packages[] | [.name, .version, (.manifest_path | rtrimstr("/Cargo.toml"))] | @tsv' \
    > "$metadata"

while IFS=$'\t' read -r name version; do
    [ -n "$name" ] || continue
    dir=$(awk -F'\t' -v name="$name" -v version="$version" \
        '$1 == name && $2 == version { print $3; exit }' "$metadata")
    [ -n "$dir" ] || continue
    for candidate in NOTICE NOTICE.txt NOTICE.md; do
        if [ -f "$dir/$candidate" ]; then
            printf '%s\t%s\t%s\n' "$name" "$version" "$dir/$candidate" >> "$notices"
            break
        fi
    done
done < "$crates"

if [ ! -s "$notices" ]; then
    printf 'update-licenses: no NOTICE file found, but NeuralAmpModeler-rs ships one\n' >&2
    exit 1
fi

while IFS=$'\t' read -r name version path; do
    if grep -q '^~~~' "$path"; then
        printf 'update-licenses: %s %s: NOTICE contains a line starting with ~~~\n' \
            "$name" "$version" >&2
        exit 1
    fi
done < "$notices"

{
    printf '## NOTICE files\n\n'
    printf "Under the Apache License 2.0, the attribution notices in a crate's NOTICE\n"
    printf 'file must be passed on with works that include it. These are the NOTICE\n'
    printf 'files at the root of the crates above, as shipped.\n\n'
    while IFS=$'\t' read -r name version path; do
        printf '### %s %s\n\n~~~text\n' "$name" "$version"
        awk 1 "$path"
        printf '~~~\n\n'
    done < "$notices"
} >> "$tmp"

# Some crates ship license files with CRLF line endings. .gitattributes stores
# this file with LF, so normalise here; otherwise --check would fail in a fresh
# clone.
sed -i 's/\r$//' "$tmp"

if [ "$check" = true ]; then
    if ! cmp -s "$tmp" THIRD_PARTY_LICENSES.md; then
        printf 'update-licenses: THIRD_PARTY_LICENSES.md is out of date; run scripts/update-licenses.sh\n' >&2
        exit 1
    fi
else
    chmod 644 "$tmp"
    mv "$tmp" THIRD_PARTY_LICENSES.md
fi
