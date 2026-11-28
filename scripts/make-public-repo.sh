#!/usr/bin/env bash
# Export a single-commit public repository. Never adds a remote.
set -euo pipefail

if [ "$#" -lt 2 ]; then
    printf 'usage: %s <destination> <noreply@users.noreply.github.com> [ref]\n' "$0" >&2
    exit 2
fi
dest=$1
noreply=$2
ref=${3:-release/0.2.0-public}
name="Vincent Bonnevialle"

case "$noreply" in
    *@users.noreply.github.com) ;;
    *) printf 'adresse noreply GitHub obligatoire\n' >&2; exit 2 ;;
esac
case "$dest" in
    /*) ;;
    *) printf 'destination absolue requise\n' >&2; exit 2 ;;
esac
if [ -e "$dest" ]; then
    printf 'destination déjà existante : %s\n' "$dest" >&2
    exit 2
fi

root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$dest"
git -C "$root" archive --format=tar "$ref" | tar -x -C "$dest"
rm -rf "$dest/dist"
cache_home=".cargo""-home"
rustup_home=".rustup""-home"
if [ -e "$dest/$cache_home" ] || [ -e "$dest/$rustup_home" ] || [ -e "$dest/target" ]; then
    printf 'export contaminé par un dossier de build\n' >&2
    exit 1
fi

# Public repositories do not need local toolchain cache entries.
sed -i '/cargo-home/d; /rustup-home/d' "$dest/.gitignore"
git -C "$dest" init -q -b main
git -C "$dest" config user.name "$name"
git -C "$dest" config user.email "$noreply"
git -C "$dest" add -A
GIT_AUTHOR_NAME="$name" GIT_AUTHOR_EMAIL="$noreply" \
GIT_COMMITTER_NAME="$name" GIT_COMMITTER_EMAIL="$noreply" \
    git -C "$dest" commit -q -m "nam-tui 0.2.0 « El Finlandés »"
GIT_COMMITTER_NAME="$name" GIT_COMMITTER_EMAIL="$noreply" \
    git -C "$dest" -c user.name="$name" -c user.email="$noreply" \
    tag -a v0.2.0 -m "nam-tui 0.2.0 « El Finlandés »"

printf 'public repo: %s\n' "$dest"
git -C "$dest" log --format='%h %an <%ae> | %cn <%ce> %s'
