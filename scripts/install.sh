#!/bin/sh
# Installs or updates Media Ferry on macOS, for this user only:
#
#   curl -fsSL https://github.com/cardner/media-ferry/releases/latest/download/install.sh | sh
#
# It never uses sudo, changes PATH or touches your settings. To choose:
#   MEDIA_FERRY_VERSION=v0.3.0   this version, not the latest
#   MEDIA_FERRY_FILES=<folder>   release files already on this computer
#   MEDIA_FERRY_NO_OPEN=1        do not open the app afterwards
set -eu

repo=https://github.com/cardner/media-ferry
archive=media-ferry-macos.tar.gz
work=

die() {
    printf 'Media Ferry was not installed: %s\n' "$1" >&2
    exit 1
}

cleanup() {
    if [ -n "$work" ]; then rm -rf "$work"; fi
}

fetch() {
    if [ -n "${MEDIA_FERRY_FILES:-}" ]; then
        cp "$MEDIA_FERRY_FILES/$1" "$work/$1" || die "$1 is not in $MEDIA_FERRY_FILES"
        return
    fi
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 2 \
        -o "$work/$1" "$from/$1" || die "could not download $from/$1"
}

main() {
    [ "$(uname -s)" = Darwin ] || die "this script is for macOS; on Windows use install.ps1"
    [ "$(id -u)" -ne 0 ] || die "run it without sudo, as the user who will use it"
    [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 11 ] || die "it needs macOS 11 or later"

    version=${MEDIA_FERRY_VERSION:-}
    case $version in
        '') from=$repo/releases/latest/download ;;
        *[!A-Za-z0-9.+-]*) die "MEDIA_FERRY_VERSION should look like v0.3.0" ;;
        *) from=$repo/releases/download/$version ;;
    esac

    # the folder `paths::program_dir` names, so the app can uninstall itself
    program="$HOME/Library/Application Support/Media Ferry/app"
    mkdir -p "$program"
    # beside the program, so that moving the new one into place is one step
    work=$(mktemp -d "$program/.install.XXXXXX")
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP

    echo "Downloading Media Ferry..."
    fetch "$archive"
    fetch SHA256SUMS.txt

    echo "Checking the download..."
    want=$(awk -v name="$archive" '$2 == name { print $1 }' "$work/SHA256SUMS.txt")
    got=$(shasum -a 256 "$work/$archive" | cut -d' ' -f1)
    [ -n "$want" ] || die "SHA256SUMS.txt does not list $archive"
    [ "$want" = "$got" ] || die "the download is damaged (its checksum differs). Try again"
    tar -xzf "$work/$archive" -C "$work" || die "the download could not be unpacked"
    name=$("$work/media-ferry" --version) || die "the new version does not run on this Mac"

    # a rename: writing over a signed program can make macOS stop it
    for file in COPYING THIRD-PARTY-NOTICES.txt; do
        mv -f "$work/$file" "$program/$file"
    done
    mv -f "$work/media-ferry" "$program/media-ferry"
    "$program/media-ferry" --install-shortcut >/dev/null ||
        die "the program is in $program, but its icons could not be made"

    echo "Installed $name. Open it from the Media Ferry icon on your Desktop."
    [ -z "${MEDIA_FERRY_NO_OPEN:-}" ] || return 0
    app="$HOME/Applications/Media Ferry.app"
    [ -d "$app" ] || app="$HOME/Desktop/Media Ferry.command"
    open "$app" || true
}

# last, so a download cut short runs nothing
main
