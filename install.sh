#!/bin/sh
set -eu

set_default=false
case "${1:-}" in
    --set-default) set_default=true; shift ;;
    -h|--help)
        printf '%s\n' 'Usage: ./install.sh [--set-default]' \
            'Install Blaze for the current Linux user. Set BLAZE_BIN_DIR to override ~/.local/bin.'
        exit 0 ;;
esac
if [ "$#" -ne 0 ]; then
    printf '%s\n' 'Usage: ./install.sh [--set-default]' >&2
    exit 2
fi
if [ "$(uname -s)" != Linux ]; then
    printf '%s\n' 'Desktop installation is supported on Linux.' >&2
    exit 1
fi
if [ "$set_default" = true ] && ! command -v xdg-mime >/dev/null 2>&1; then
    printf '%s\n' 'Install xdg-utils to set the default editor with --set-default.' >&2
    exit 1
fi

root=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
bin_dir=${BLAZE_BIN_DIR:-"$HOME/.local/bin"}
data_dir=${XDG_DATA_HOME:-"$HOME/.local/share"}
for dir in "$bin_dir" "$data_dir"; do
    case "$dir" in
        /*) ;;
        *) printf '%s\n' "Installation directories must be absolute: $dir" >&2; exit 1 ;;
    esac
done

binary="$root/blaze"
if [ ! -x "$binary" ]; then
    (cd "$root" && cargo build --locked --release --target-dir "$root/target")
    binary="$root/target/release/blaze"
fi

apps="$data_dir/applications"
desktop_id=tech.yahyak.Blaze.desktop
icons="$data_dir/icons/hicolor/256x256/apps"
mkdir -p -- "$bin_dir" "$data_dir/blaze" "$apps" "$icons"
new_binary=$(mktemp -- "$bin_dir/.blaze.XXXXXXXX")
new_desktop=
trap 'rm -f -- "$new_binary" "${new_desktop:-}"' EXIT
new_desktop=$(mktemp -- "$apps/.blaze.XXXXXXXX.desktop")
install -m 755 -- "$binary" "$new_binary"
install -m 755 -- "$root/packaging/launch" "$data_dir/blaze/launch"
install -m 644 -- "$root/packaging/blaze-icon.png" "$icons/${desktop_id%.desktop}.png"

# Desktop entries and their quoted Exec arguments each have an escape layer.
desktop_arg() {
    printf '%s' "$1" | sed -e 's/\\/\\\\\\\\/g' -e 's/["$`]/\\\\&/g' -e 's/%/%%/g'
}
{
    cat "$root/packaging/blaze.desktop"
    printf 'Exec="%s" "%s" -- %%f\n' "$(desktop_arg "$data_dir/blaze/launch")" "$(desktop_arg "$bin_dir/blaze")"
} > "$new_desktop"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$new_desktop"
fi
chmod 644 -- "$new_desktop"
mv -f -- "$new_binary" "$bin_dir/blaze"
mv -f -- "$new_desktop" "$apps/$desktop_id"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$apps"
fi

if [ "$set_default" = true ]; then
    types=$(sed -n 's/^MimeType=//p' "$root/packaging/blaze.desktop" | tr ';' ' ')
    # MIME types contain no whitespace and xdg-mime takes them as separate arguments.
    set -f
    # shellcheck disable=SC2086
    xdg-mime default "$desktop_id" $types
fi
printf 'Installed Blaze at %s and added it to the app launcher.\n' "$bin_dir/blaze"
case ":${PATH:-}:" in
    *":$bin_dir:"*) ;;
    *) printf 'Add %s to your shell PATH to run blaze by name.\n' "$bin_dir" ;;
esac
