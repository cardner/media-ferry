# Plan: iPod running RockWheel 3.0

Status: **implemented, not yet synced on hardware** (2026-12-19). Detection and paths were checked
read-only against the device. See §6 for what landed. The test device is `purplePod`, an iPod Video 5G
with an iFlash adapter, running RockWheel 3.0.0. It is mounted at `/Volumes/PURPLEPOD`.

## 1. What goes wrong today

The sync succeeds, but RockWheel shows none of the music and none of the playlists.

What is on the iPod after a sync:

| Path | Contents |
|---|---|
| `iPod_Control/Music/F00…F48/` | 452 files with short names (`F05/3NE8TA.m4a`), written by media-ferry |
| `Playlists/*.m3u8` | 4 Navidrome playlists, lines like `/iPod_Control/Music/F05/3NE8TA.m4a` |
| `iPod_Control/iTunes/` | **no `iTunesDB`**. There is only `iTunesControl`, 500 MB of zeros, which we did not write. |
| `flactest/` | 7 FLAC test files |

What RockWheel's own log says (`.rockbox/health.log`):

```
covers: 7 songs read …
playlists: … 4 seen, 4 made again; 74 lines …, 74 unmatched
```

RockWheel indexed only the 7 `flactest` songs. It found all 4 playlists, but none of their 74
lines matched a song in its library.

### Why

RockWheel (a Rockbox fork) treats `/iPod_Control/Music` as **Finder's folder**. Songs there are
known only through `iPod_Control/iTunes/iTunesDB`. Songs anywhere else are **sideloaded**: the
iPod reads their tags itself. From the firmware source:

- `apps/itunesdb.h`: `ITUNESDB_MUSIC_DIR "/iPod_Control/Music"`, `itunesdb_synced_path()`.
- `apps/tagcache.c`: the scan and the sideload check skip synced paths (`check_skips_synced &&
  itunesdb_synced_path(path)`, around line 13295). Synced songs are given their files by walking
  `ITUNESDB_MUSIC_DIR` against the iTunesDB's entries (`synced_walk()`, around line 13625).

media-ferry treats this device as `device_kind: "ipod"`. That path copies into `iPod_Control/Music`
and then writes the iTunesDB, but `ipod::sync_db` (`src/ipod/mod.rs:665`) needs an existing,
hash58-signed iTunesDB to use as a template. This iPod has none, so the step logs
"iTunesDB not found …" and stops. The Video 5G is not supported there anyway (`docs/ipod-rockbox-plan.md`).

The result is music in a folder RockWheel ignores without a database, and playlists that point
into that folder.

## 2. Options

**A. Sideload layout (recommended).** On RockWheel, copy to `/Music/<Artist>/<Album>/<Track>`,
outside `iPod_Control`. Write `/Playlists/*.m3u8` with root paths to those files. Write no
iTunesDB. RockWheel reads the tags, builds its library, and matches the playlists. It plays FLAC,
Opus and the other formats, so no format filtering is needed. This mostly reuses code paths that exist today.

**B. Write an iTunesDB for the Video 5G.** That would mean building a database from nothing (no
template, no hash58 on 5G). The gain is Finder-style ratings and play counts through
`iPod_Control/iTunes/Play Counts`. It is much more work and risk, and Apple's 1.3 firmware is not in
use on this device. Defer it. Option A does not prevent doing B later.

## 3. Implementation (option A)

1. **Detect RockWheel.** Add `ipod::device::rockwheel_version(root) -> Option<String>`. It reads
   `.rockbox/rockbox-info.txt` and returns the `Version:` value when the first `Distribution:` line
   says `RockWheel`. Add `Firmware::RockWheel` to `src/ipod/tags.rs`. Make `Firmware::resolve`
   pick it when the setting is empty, and accept `"rockwheel"` as an explicit `ipod_firmware`.
   Add tests with a sample `rockbox-info.txt`, including plain Rockbox (no `Distribution:`), which
   must not match.
2. **Choose the music folder by firmware.** When the firmware is RockWheel, the iPod's music
   folder is `/Music` instead of `iPod_Control/Music`. Do this where `dest` / `internal_drive` is
   resolved for an iPod (`walkman::volume_root`, `sync::ipod_layout`), so the copy engine,
   manifest, playlists and cleanup all agree. When a RockWheel device is detected, change
   `internal_drive` to `<root>/Music` automatically, and log the change.
3. **Readable names, not 8.3 short names.** Skip `migrate_ipod_layout` and `short_path` on
   RockWheel. Keep the library's own `Artist/Album/NN Title.ext` paths so the iPod's file browser
   is usable. RockWheel's FAT32 driver reads long names.
4. **No iTunesDB step.** In `sync_library`, skip `sync::write_ipod_database` for RockWheel and log
   one line saying why ("RockWheel reads tags from /Music; no iTunesDB needed").
5. **Playlists.** `PlaylistTarget::ipod(root, "Music")` already writes `/Playlists/*.m3u8` with
   absolute lines (`/Music/Artist/Album/01 x.flac`), which RockWheel accepts. Check that
   `ipod_line` gives that form when the folder is `Music`. Keep UTF-8 and the emoji names:
   RockWheel's build has `utf8proc`. It matched all 4 files by name.
6. **Move an existing sync once.** For a device that already has `iPod_Control/Music/Fnn` from
   media-ferry (this one), move the files listed in the manifest
   (`iPod_Control/Music/.sony-sync-manifest.tsv`) to their long paths under `/Music`. Then rewrite
   the playlists and the manifest. Moving on the same volume is a rename, with no copying. Leave
   anything not in the manifest alone. Do not touch `iTunesControl`.
7. **Likes and plays.** RockWheel writes `/.scrobbler.log`. Check its `#CLIENT/` header and map
   it in `likes::log_media_player` (`src/likes.rs:1718`) to "iPod (RockWheel)". Ratings of
   sideloaded songs stay inside RockWheel's tagcache. Reading them back is out of scope.
8. **AppleDouble clutter.** macOS leaves `._*` files beside every file we write (452 of them
   here). RockWheel skips them in playlists, but they count as files. Run `dot_clean` on the
   volume (or delete `._*` under the folders we own) after copying, as eject already does for
   the Walkman if it does.
9. **TUI.** Show the firmware ("RockWheel 3.0.0") on the device line. The `device-switcher`
   branch is the natural home, but land 1–6 first, separately from it.

## 4. Verification on the device

1. Sync, eject, and let RockWheel run "Updating Library".
2. In `.rockbox/health.log`, the `songs read` count should match the number of files synced, and
   the `playlists:` line should show `0 unmatched`.
3. Browse Artists/Albums, and open each of the 4 playlists on the iPod.
4. Play a few tracks, reconnect, and check that `.scrobbler.log` is read by the likes and plays sync.

## 5. Workaround (withdrawn)

Setting `internal_drive` to `<root>/Music` does **not** work on its own: `ipod_music_path` turns a
saved `<root>/Music` back into `iPod_Control/Music`. Use `ipod_firmware: "rockwheel"` instead, or
leave it empty so the firmware is detected.

## 6. What landed

**iPod sub-type** (`ipod::Firmware`, `src/ipod/tags.rs`). It is saved per device as `ipod_firmware`:

| sub-type | music folder | names | iTunesDB |
|---|---|---|---|
| `stock` | `iPod_Control/Music` | `Fnn/` 8.3 | required: a missing one fails the step |
| `repriseos` | `iPod_Control/Music` | `Fnn/` 8.3 | required |
| `rockbox` | `iPod_Control/Music` | `Fnn/` 8.3 | for the Apple side: a missing one is only a warning |
| `rockwheel` | `Music` | the library's | never written |

- **Detection** (`ipod::device::detect_firmware`, used when `ipod_firmware` is empty or "auto"):
  - RockWheel: `.rockbox/rockbox-info.txt` says `Distribution: RockWheel`, or a pre-3.0 build has
    its state files.
  - RepriseOS: a `Reprise/` folder.
  - Rockbox: `.rockbox/`.
  - Otherwise stock.
- **Music folder:** `SyncSettings::internal_drive()` → `walkman::ipod_music_path_for` gives
  `<root>/Music` on RockWheel. Everything downstream follows it: copy, manifest, playlists, likes,
  cleanup, `ipod_layout`.
- **Short names:** `ipod::uses_short_names(folder)` is true only inside `iPod_Control`. The copy
  plan, `AppConfig::device_rel`, playlist lines (`ipod_line`), likes (`DeviceVolume::device_rel`)
  and `fix_ipod_playlist_paths` all use it.
- **TUI:**
  - Settings has an "iPod firmware" row (`auto / stock / repriseos / rockbox / rockwheel`). On
    auto it shows what was detected and where the music goes.
  - The Device row also accepts `rockwheel`, `rockbox`, `repriseos` and `ipod-stock`.
  - Player labels read `iPod · RockWheel`. A firmware is shown only when it is set or detected.

**Missing iTunesDB** (`sync::missing_itunesdb`, called before `ipod::sync_db`):
- RockWheel: the step is skipped and logs one line.
- Stock/RepriseOS: the step fails. The log says how many tracks are unlisted and how to fix it (set
  the iPod up once in Finder/iTunes, then sync again). If a Rockbox build is on the disk, it also
  names the `ipod_firmware` value to set.
- Rockbox: a warning only.

**Migration** (`ipod::rockwheel::migrate_out_of_control`, run by `sync::migrate_ipod_layout` on
RockWheel):
- Moves only the files listed in the manifest out of `iPod_Control/Music` into `/Music`. Each file
  goes back to its library path: the short name is matched to the catalog. A file with no known
  path keeps its short name.
- Moves the manifest records to their new names.
- Rewrites `/Playlists` lines from `/iPod_Control/Music/…` to `/Music/…`.
- Moves `Liked Songs.m3u8` into `/Music`.
- Never touches files Finder wrote.
- On purplePod, all 224 manifest entries map to library paths.

**Smaller items:**
- `.scrobbler.log` from RockWheel (`#CLIENT/RockWheel 3.0.0`, from `apps/scrobbler.c`) is labelled
  "iPod (RockWheel)".
- After an iPod sync, `ipod::rockwheel::clean_apple_double` deletes macOS `._*` files in the music
  folder, `/Playlists` and `.walkman-sync`. It deletes only files that carry the AppleDouble header.

**Still open:**
- Ratings and likes: done (`ipod::tagcache`, `ratings::is_rockwheel`). See `docs/likes.md`.
- ListenBrainz play counts are not written into RockWheel's database. RockWheel's own play counts are read but not used.
- The Video 5G has no hash58 support. A stock 5G with an iTunesDB would still fail its signature check.
- The first sync after the migration plans `+N add` in its preview. The files are then moved, not
  copied: the existing `jobs.retain` drops them.

## 7. Covers prepared on the computer

After a sync, RockWheel's Updating Library decodes every new embedded picture itself. On purplePod
that took 248 s of a 361 s update: 147 pictures at 1.5–2.5 s each (`covers: … decoded in …` in
`.rockbox/health.log`).

RockWheel 3.0 can instead take covers from `.rockbox/covers_inbox.dat`, which the computer writes
(format: RockWheel's `apps/covers_table.h`). The build says it reads that file with `covers_inbox`
in the `Features:` line of `rockbox-info.txt`. `ipod::covers_inbox` writes it after each RockWheel
sync, for the songs that sync copied:

- **Finding the picture.** The picture's bytes are found as the firmware's tag reader finds them
  (`picture_span`: FLAC PICTURE blocks by rank, the MP4 `covr` atom, the ID3v2.3/2.4 APIC frame).
  The bytes are read from the library file, which the copy matches byte for byte. A song is left
  to the iPod when the firmware's choice can't be copied exactly: a Vorbis-comment picture,
  unsynchronised or compressed ID3 frames, or ID3v2.2.
- **What is written.** Only the required large block: the picture fitted into the screen height
  (240 px on the Video and 6G, 176 on the Color/Photo), never enlarged, RGB565 little-endian. The
  iPod makes its Cover Flow, frame and list sizes from it.
- **Several syncs before the iPod reads it.** An inbox the iPod hasn't read yet is merged into the
  next one, not replaced.
- **Duplicates.** Two different pictures with the same size and quick key are both left out, as
  the firmware asks.

Checked on purplePod's files:
- For the 60 FLAC songs the iPod had already made covers of, the picture offset, size, CRC and
  Adler from `picture_span` all match `covers_songs.dat`.
- The firmware's own `covers_table.c` accepts the whole file made from 1,162 songs (335 pictures,
  36.6 MB): header, index, every block, and lookups by quick key and by sums.
- **Still to check on the device:** after the next sync's Updating Library, `health.log` should
  show `covers: the computer's N pictures, by media-ferry` and `N taken from the computer's`.
  M4A and MP3 offsets have been checked only against the parser's rules, not yet on the iPod.
