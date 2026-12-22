#!/bin/sh
# Installs, updates, refuses a damaged download and uninstalls, on macOS:
#
#   HOME=<empty folder> scripts/test-install.sh <folder with the release files>
#
# Refuses a home folder that already has Media Ferry's data.
set -eu

files=$(cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
data="$HOME/Library/Application Support/Media Ferry"
exe="$data/app/media-ferry"
app="$HOME/Applications/Media Ferry.app"
icon="$HOME/Desktop/Media Ferry.command"

fail() { echo "FAILED: $1" >&2; exit 1; }
install() { MEDIA_FERRY_FILES=$1 MEDIA_FERRY_NO_OPEN=1 sh <"$here/install.sh"; }
settled() { [ -z "$(find "$data/app" -name '.install*')" ] || fail "$1 left files behind"; }

if [ -e "$data" ] || [ -e "$app" ] || [ -e "$icon" ]; then
    fail "$HOME already has Media Ferry"
fi
bad=$(mktemp -d)
trap 'rm -rf "$bad"' EXIT
mkdir -p "$data" "$HOME/Desktop"
echo '{"source_dir": "/kept"}' >"$data/sync.json"

install "$files"
"$exe" --version
if [ ! -d "$app" ] || [ ! -x "$icon" ]; then fail "no icons"; fi
settled install

install "$files"
settled update

before=$(shasum "$exe")
cp "$files"/* "$bad"
echo x >>"$bad/media-ferry-macos.tar.gz"
if install "$bad"; then fail "took a damaged download"; fi
[ "$(shasum "$exe")" = "$before" ] || fail "a damaged download changed the program"
settled "a damaged download"

"$exe" --uninstall
if [ -e "$app" ] || [ -e "$icon" ] || [ -e "$data/app" ]; then fail "uninstall left something"; fi
grep -q /kept "$data/sync.json" || fail "settings were lost"
echo "All install checks passed."
