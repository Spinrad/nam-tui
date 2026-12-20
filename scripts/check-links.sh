#!/usr/bin/env bash
# Check that the relative links in Markdown files lead to existing files.
set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: scripts/check-links.sh <directory>

Checks that every relative link in the Markdown files under <directory>
leads to an existing file or directory. In a git work tree, only the files
git tracks, or would track, are read: ignored ones such as scratch/ or dist/
are skipped. Elsewhere, every Markdown file except under .git and target.
Prints file:line: target for each broken link and exits 1 if there is any.
  --help    show this help
USAGE
}

case "${1:-}" in
    -h|--help)
        usage
        exit 0
        ;;
    -*)
        printf "check-links: unexpected argument '%s'; see --help.\n" "$1" >&2
        exit 1
        ;;
esac
if [ "$#" -ne 1 ]; then
    usage >&2
    exit 1
fi
directory=$1
if [ ! -d "$directory" ]; then
    usage >&2
    exit 1
fi

missing=0
list_files() {
    if git -C "$directory" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        git -C "$directory" ls-files --cached --others --exclude-standard -- '*.md' |
            while IFS= read -r path; do
                file="$directory/$path"
                if [ -e "$file" ]; then
                    printf '%s\n' "$file"
                fi
            done
    else
        find "$directory" -type f -name '*.md' \
            -not -path '*/.git/*' -not -path '*/.git' \
            -not -path '*/target/*' -not -path '*/target' \
            -not -path '.git/*' -not -path 'target/*'
    fi
}

while IFS= read -r file; do
    case "$file" in
        */*) file_dir=${file%/*} ;;
        *) file_dir=. ;;
    esac
    line_number=0
    while IFS= read -r line || [ -n "$line" ]; do
        line_number=$((line_number + 1))
        while IFS= read -r match; do
            [ -n "$match" ] || continue
            target=${match#](}
            target=${target%)}
            case "$target" in
                http://*|https://*|mailto:*|\#*) continue ;;
            esac
            original=$target
            target=${target%%#*}
            case "$target" in
                /*)
                    printf '%s:%d: %s\n' "$file" "$line_number" "$original" >&2
                    missing=1
                    continue
                    ;;
            esac
            resolved="$file_dir/$target"
            if [ ! -e "$resolved" ]; then
                printf '%s:%d: %s\n' "$file" "$line_number" "$original" >&2
                missing=1
            fi
        done < <(printf '%s\n' "$line" | grep -o '](\([^)]*\))' || true)
    done < "$file"
done < <(list_files | LC_ALL=C sort)

if [ "$missing" -ne 0 ]; then
    exit 1
fi
