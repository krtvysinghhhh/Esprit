#!/usr/bin/env bash
# Use a private prefix and a digest obtained independently from a trusted source.
set -euo pipefail
umask 077

die() { printf '%s\n' "$*" >&2; exit 1; }
usage() { die "Usage: $0 --prefix DIR (--binary FILE | --rollback) --sha256 TRUSTED_DIGEST"; }

prefix=''
binary=''
expected=''
rollback=0
while (($#)); do
    case $1 in
        --prefix) prefix=${2:-}; shift ;;
        --binary) binary=${2:-}; shift ;;
        --sha256) expected=${2:-}; shift ;;
        --rollback) rollback=1 ;;
        *) usage ;;
    esac
    shift
done
[[ -n $prefix && $expected =~ ^[a-fA-F0-9]{64}$ ]] || usage
[[ $prefix = /* ]] || prefix=$PWD/$prefix
dir=$prefix/bin
target=$dir/esprit
previous=$target.previous
if ((rollback)); then
    [[ -z $binary ]] || usage
    binary=$previous
fi
[[ -f $binary && -s $binary ]] || die "Expected a nonempty local binary"
[[ ! -L $dir ]] || die "Refusing symlink: $dir"
for path in "$target" "$previous"; do
    [[ ! -L $path && ( ! -e $path || -f $path ) ]] || die "Unsafe destination: $path"
done

mkdir -p "$dir"
stage=$(mktemp -d "$dir/.esprit.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
cat < "$binary" > "$stage/esprit"
if command -v sha256sum >/dev/null; then
    digest=$(sha256sum < "$stage/esprit")
elif command -v shasum >/dev/null; then
    digest=$(shasum -a 256 < "$stage/esprit")
else
    die "Install sha256sum or shasum to verify the binary"
fi
[[ ${digest%% *} = "$(printf '%s' "$expected" | tr A-F a-f)" ]] || die "SHA-256 mismatch"
chmod 755 "$stage/esprit"

# Keep the live executable in place until the final same-filesystem rename.
if [[ -f $target ]]; then
    cp -p "$target" "$stage/previous"
    mv -f "$stage/previous" "$previous"
fi
mv -f "$stage/esprit" "$target"
printf 'Installed %s\n' "$target"
