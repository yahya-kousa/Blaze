#!/bin/sh
set -eu

if [ "$#" -ne 3 ]; then
    printf '%s\n' 'Usage: scripts/package-linux.sh BINARY ARCH OUTPUT_DIR' >&2
    exit 2
fi
binary=$1
case "$2" in
    x86_64|aarch64) name="blaze-linux-$2" ;;
    *) printf '%s\n' "Unsupported Linux architecture: $2" >&2; exit 2 ;;
esac
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd -P)
mkdir -p -- "$3"
output=$(CDPATH='' cd -- "$3" && pwd -P)
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p -- "$stage/$name/packaging"
install -m 755 -- "$binary" "$stage/$name/blaze"
install -m 755 -- "$root/install.sh" "$stage/$name/install.sh"
install -m 755 -- "$root/packaging/launch" "$stage/$name/packaging/launch"
install -m 644 -- "$root/packaging/blaze.desktop" "$stage/$name/packaging/blaze.desktop"
install -m 644 -- "$root/packaging/blaze-icon.png" "$stage/$name/packaging/blaze-icon.png"
tar -czf "$output/$name.tar.gz" -C "$stage" "$name"
(cd "$output" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
