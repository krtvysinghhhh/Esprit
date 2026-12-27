#!/usr/bin/env bash
set -euo pipefail
[[ $# = 1 && -s $1 ]] || { echo "Usage: $0 PATH_TO_ESPRIT" >&2; exit 2; }
scripts=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
prefix="$tmp/test prefix"
target=$prefix/bin/esprit
export HOME="$tmp/home"
mkdir "$HOME"

hash() {
    if command -v sha256sum >/dev/null; then
        sha256sum < "$1" | cut -d ' ' -f1
    else
        shasum -a 256 < "$1" | cut -d ' ' -f1
    fi
}
reject() {
    if bash "$scripts/../install.sh" --prefix "$prefix" "$@" 2>"$tmp/error"; then
        echo "Unexpected success: $*" >&2
        exit 1
    fi
}

digest=$(hash "$1")
printf '#!/bin/sh\nexit 42\n' > "$tmp/old"
old=$(hash "$tmp/old")
reject --binary "$1"
reject --binary "$1" --sha256 malformed
reject --binary "$1" --sha256 "$old"
[[ ! -e $target ]]
mkdir -p "$prefix/bin"
ln -s "$tmp/old" "$target"
reject --binary "$1" --sha256 "$digest"
[[ $(hash "$tmp/old") = "$old" ]]
unlink "$target"
bash "$scripts/../install.sh" --prefix "$prefix" --binary "$tmp/old" --sha256 "$old"
bash "$scripts/install.sh" --prefix "$prefix" --binary "$1" --sha256 "$digest"
cmp "$1" "$target"
"$target" --version
reject --binary "$tmp/old" --sha256 "$digest"
reject --rollback --sha256 "$digest"
cmp "$1" "$target"
cmp "$tmp/old" "$target.previous"
bash "$scripts/../install.sh" --prefix "$prefix" --rollback --sha256 "$old"
cmp "$tmp/old" "$target"
cmp "$1" "$target.previous"
[[ -x $target ]]
if compgen -G "$prefix/bin/.esprit.*" >/dev/null; then
    echo "Staging directory leaked" >&2
    exit 1
fi
echo "Installer checks passed"
