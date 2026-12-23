#!/bin/bash
# Regenerate the README screenshots (assets/screens/*.png) and animations
# (assets/screens/*.gif) on macOS.
#
# Builds a demo library of silent, tagged MP3s by made-up artists on a disk
# image mounted at /Volumes/MEDIA, a 64 GB sparse "player" at
# /Volumes/NIGHTWALK, and draws the real TUI screens from them with
# `cargo test readme_shots -- --ignored` (src/tui/readme_shots.rs). Each frame
# is written as HTML and snapshotted with WebKit (scripts/html-to-png.swift).
# Your own sync.json, catalog and credentials are never read.
#
# Needs: ffmpeg, swiftc (Xcode command line tools). Both images are detached
# and deleted at the end.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/media-ferry-shots.XXXXXX")"
media=/Volumes/MEDIA
player=/Volumes/NIGHTWALK
for v in "$media" "$player"; do
  if [ -e "$v" ]; then echo "$v is already mounted; eject it first" >&2; exit 1; fi
done

cleanup() {
  hdiutil detach -quiet "$media" 2>/dev/null || true
  hdiutil detach -quiet "$player" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

hdiutil create -quiet -size 2g -fs HFS+ -volname MEDIA "$work/media.dmg"
hdiutil create -quiet -size 64g -type SPARSE -fs HFS+ -volname NIGHTWALK "$work/player.sparseimage"
hdiutil attach -quiet -nobrowse "$work/media.dmg"
hdiutil attach -quiet -nobrowse "$work/player.sparseimage"
mkdir -p "$player/MUSIC" "$work/root" "$work/out"

album=0
covers=(0x1e3a8a:0xf59e0b 0x7c2d12:0xfde68a 0x064e3b:0x86efac 0x4c1d95:0xf0abfc
        0x0f172a:0x38bdf8 0x831843:0xfbcfe8 0x365314:0xfef08a 0x1f2937:0xfb923c)
mk() { # genre artist album year track...
  local genre="$1" artist="$2" title="$3" year="$4" n=1 c dir
  shift 4
  dir="$media/Music/$artist/$title"
  mkdir -p "$dir"
  c="${covers[$((album % 8))]}"
  ffmpeg -loglevel error -f lavfi -i "gradients=s=600x600:c0=${c%%:*}:c1=${c##*:}:x0=0:y0=0:x1=600:y1=600" \
    -frames:v 1 "$dir/cover.jpg"
  album=$((album + 1))
  for t in "$@"; do
    ffmpeg -loglevel error -f lavfi -i anullsrc=r=44100:cl=stereo -t $((180 + RANDOM % 120)) -b:a 320k \
      -metadata artist="$artist" -metadata album_artist="$artist" -metadata album="$title" \
      -metadata title="$t" -metadata track=$n -metadata date="$year" -metadata genre="$genre" \
      "$dir/$(printf %02d $n) $t.mp3"
    n=$((n + 1))
  done
}
mk Electronic "Aurora Vale" "Glass Harbour" 2019 Tidewater Lanterns "North Light" "Paper Boats" "Low Sun"
mk Electronic "Aurora Vale" "Night Ferry" 2022 Departure "Open Water" "Harbour Lights" Arrival
mk Jazz "The Copper Quartet" "Blue Hours" 2015 "Slow Burn" "Midnight Tram" "Rain on Brass" "Last Set"
mk Jazz "The Copper Quartet" "Live at the Lantern" 2018 Intro "Copper Blues" Encore
mk Rock "Static Gardens" "Overgrown" 2021 Weeds Bloom "Feedback Flowers" "Root System" Compost
mk Folk "Juniper Lane" "Small Hours" 2017 Kettle "Porch Song" Willow
mk Ambient "Mira Okonkwo" "Field Notes" 2023 "Morning Fog" Reeds Estuary "Dusk Chorus"
mk Pop "Neon Orchard" "Fruit Machine" 2020 Cherry "Plum Wine" "Sour Apple" "Orchard Party"

cat > "$work/root/sync.json" <<EOF
{
  "source_dir": "$media/Music",
  "playlist_dir": "$media/Music",
  "copy_workers": 2,
  "auto_detect_drives": false,
  "active_device": "demo0001",
  "devices": {
    "demo0001": {
      "name": "Night Walkman", "internal_serial": "demo0001", "device_kind": "stock",
      "internal_drive": "$player/MUSIC", "sd_drive": "", "dest": "auto",
      "selection": {
        "mode": "chosen",
        "include": [
          {"artist": "Aurora Vale"}, {"artist": "The Copper Quartet"},
          {"album": "Static Gardens/Overgrown"}, {"artist": "Mira Okonkwo"}
        ],
        "exclude": []
      }
    },
    "demo0002": {
      "name": "WM1A", "internal_serial": "demo0002", "device_kind": "stock",
      "internal_drive": "", "sd_drive": "", "dest": "auto"
    }
  }
}
EOF

cd "$repo"
# built as GitHub would, so the README shows the production app
GITHUB_ACTIONS=true \
SONY_SYNC_ROOT="$work/root" \
SONY_SYNC_CATALOG="$work/root/catalog.sqlite" \
SONY_SYNC_CREDENTIALS="$media/.media-ferry/credentials.json" \
README_SHOTS_OUT="$work/out" \
  cargo test --offline --lib readme_shots -- --ignored --quiet

swiftc -O scripts/html-to-png.swift -o "$work/html2png"
mkdir -p assets/screens
for html in "$work"/out/*.html; do
  name="$(basename "${html%.html}")"
  "$work/html2png" "$html" "$work/$name.png" 1260 840
  sips -s format png --resampleWidth 1260 "$work/$name.png" --out "assets/screens/$name.png" >/dev/null
done
cp "$work"/out/*.gif assets/screens/
ls -1 assets/screens
