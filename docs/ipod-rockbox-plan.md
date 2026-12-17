# Plan: iPod (Rockbox dual-boot) target with an Apple iTunesDB

Status: **phase 1 implemented** (branch `ipod-itunesdb`, 2026-12-07), not yet tested on hardware.
Ported from ipodsync @ `477c54f`. What landed, and what differs from §4:

- `src/ipod/{chunk,hash58,playcounts,collate,tags,cache,build,device}.rs` + `mod.rs::sync_db`.
  hash58 output and collation weights are checked against the Python original in unit tests.
- Device kind `ipod` (aliases `rockbox`, `ipod-classic`), detected by `iPod_Control/`.
  `sync_library` calls `sync::write_ipod_database` after copy + playlists.
- Playlists: the app's existing `.m3u8` files in `Music/` are read (plus `/Playlists/`), so the
  playlist writer did not change.
- Per-device `ipod_firmware` (`stock` | `repriseos`) and `ipod_guid` in `sync.json`; no TUI editor yet.
- The mass-removal guard is inside `sync_db` (iTunesDB only), not in the app's file cleanup.
- Not done: §6 8.3 short names (long names are written; run the spike on hardware), phase 2 art,
  Video 5G, podcasts/video/Genius generation (existing Genius Mixes are kept).

Goal: sync albums from the mounted library to an iPod that dual-boots Rockbox and Apple
firmware, then write the **iTunesDB** (plus ArtworkDB) so the Apple-side firmware lists every
track, the same way [morgenman/RepriseOS-Sync-Tool](https://github.com/morgenman/RepriseOS-Sync-Tool)
(`ipodsync`) does. Rockbox needs nothing extra: its file browser reads the same `Music/` folder.

Reference read in full: `ipodsync/{__main__,sync,build,itunesdb,hash58,artwork,playcounts,
library,tags,vfat,collate,video,genius}.py`, README, HANDOFF, ROADMAP, docs/genius.md.
Not read: the bodies of `tests/*.py`, `ipod_inspect.py`, `collate_table.bin`'s bytes.

---

## 0. Licence — decided: relicense to GPL-3.0 and port ipodsync directly

`ipodsync` is **GPL-3.0**; this repo is **MIT** today. Decision (2026-12-07): the project
becomes **GPL-3.0-or-later**, so `src/ipod/` can be a direct Rust port of `ipodsync`
modules, including its data tables (hash58 S-boxes, `collate_table.bin`).

Steps 1–4 are done (branch `relicense-gpl3`). Steps 5–6 apply when ported code lands:
1. Add `COPYING` with the GPL-3.0 text (same file name ipodsync uses).
2. `Cargo.toml`: `license = "GPL-3.0-or-later"`.
3. README: a "Licence" section saying the project is GPL-3.0-or-later and that
   `src/ipod/` is ported from morgenman/RepriseOS-Sync-Tool.
4. Keep the MIT notice for the existing code. MIT code may be included in a GPL work as long
   as its copyright and permission notice stay with it. Put it in `LICENSES/MIT.txt` and name
   the copyright holders. The history has a second author (superwilso, 11 commits); tell
   them as a courtesy, though MIT does not require their consent.
5. Each ported file starts with a header naming the ipodsync source file it came from and
   the upstream commit hash, so later upstream fixes can be diffed and pulled in.
6. Do the same for `collate_table.bin`: copy it into `assets/ipod/` and record its upstream
   commit hash.

---

## 1. How ipodsync works (what we copy)

1. **Files are not copied by ipodsync.** The user puts audio anywhere under `Music/`,
   `Podcasts/<show>/`, `Videos/…`, `Playlists/*.m3u8`. ipodsync scans those folders and points
   the database at the files where they are. **For us:** our existing copy engine fills
   `Music/` and `Playlists/`, then the new DB step runs.
2. **It needs a template iTunesDB.** It reads `iPod_Control/iTunes/iTunesDB`. That file must already
   exist and be signed for this device's GUID. Every chunk ipodsync does not understand (games,
   auth data, smart playlists) is kept byte for byte. It does not create an iTunesDB from nothing.
3. **It rebuilds the track list, albums, master playlist, podcast and user playlists.** It writes
   jump tables, then signs the file with **hash58** (HMAC-SHA1 keyed from the 8-byte FireWire GUID).
4. **It writes ArtworkDB and `F<fid>_<n>.ithmb`** (RGB565 thumbnails), one image per album.
5. **It merges `Play Counts`** (plays, skips, ratings, bookmarks made on the device) into its
   cache and deletes that file, so the counts persist in the next iTunesDB.
6. **Writes are safe.** It writes `iTunesDB.ipodsync-new`, fsyncs, keeps `iTunesDB.bak` once and
   `iTunesDB.prev` every run, then renames. It refuses to write if the result does not parse
   back, the signature does not verify, or the drive is gone.
7. **It never touches `/.rockbox`.**

Supported devices in the reference: **iPod Classic 6G/6.5G/7G only** (hash58). No Video 5G
(no hash), no nano. Linux only, because it reads FAT 8.3 names with a vfat ioctl.

---

## 2. On-device layout we will produce

```
/Music/<Artist>/<Album>/<NN Title>.<ext>      ← copy engine (existing)
/Playlists/*.m3u8                              ← existing playlist writer, root-relative paths
/Podcasts/<Show>/[YYYY-MM-DD] Title.mp3        ← later
/iPod_Control/iTunes/iTunesDB                  ← rebuilt + signed  (+ .bak, .prev)
/iPod_Control/iTunes/Play Counts               ← read, merged, deleted
/iPod_Control/Artwork/ArtworkDB, F*_*.ithmb    ← rebuilt
/iPod_Control/Device/SysInfo[Extended]         ← read only (GUID, model)
/.rockbox/                                     ← never touched
/.walkman-sync/ipod.sqlite                     ← new: per-device track ids, dbids, art placement
```

The cache lives on the iPod, like `.ipodsync/cache.sqlite` in the reference. Track ids and
dbids then survive moving the iPod between this Mac and a PC.

---

## 3. iTunesDB format notes (from the reference; check against libgpod)

All little-endian. Every record is `tag[4] | u32 header_len | u32 total_len or child_count`.
List chunks (`mhlt`, `mhlp`, `mhla`, `mhli`) store a child count at +8. `mhod` is a leaf.

```
mhbd  (root)  0x10 version · 0x14 child count · 0x18–0x20 db id
              0x30 u16 hash scheme (1 = hash58) · 0x58–0x6C hash58 (20 bytes)
              0xA4/0xA6 Genius targets (keep from template)
 ├ mhsd type 1 → mhlt → mhit*        tracks
 ├ mhsd type 2 → mhlp → mhyp*        playlists (master first; podcast pl flat)
 ├ mhsd type 3 → mhlp → mhyp*        podcasts grouped by show
 └ mhsd type 4 → mhla → mhia*        albums
```
Sections are filled only if the template has them, and are kept in the template's order.

**mhit** (header 0x248): 0x10 id · 0x14 visible=1 · 0x18 filetype 4CC as LE u32 (`"MP3 "`,
`"M4A "`, `"WAV "` …) · 0x1C vbr · 0x1F rating (stars×20) · 0x20 mtime (Mac epoch) ·
0x24 size · 0x28 length ms · 0x2C track no · 0x30 track count · 0x34 year · 0x38 bitrate ·
0x3C samplerate<<16 · 0x50 play count · 0x58 last played · 0x5C disc · 0x60 discs ·
0x68 date added · 0x6C bookmark ms · 0x70 dbid u64 · 0x7C artwork count · 0x80 art size ·
0x88 f32 sample rate · 0x9C skip count · 0xA4 has-art (1/2) · 0xA8 dbid2 u64 ·
0xD0 media type (1 audio, 4 podcast, …) · 0x120 album id · 0x12C size · 0x160 art id (mhii) ·
0x1E4 Genius id u64.
Mac epoch offset = 2 082 844 800 s.

**mhod strings** — 24-byte header (`+4`=24, `+8`=40+len, `+12`=type), body
`u32 1, u32 byte_len, u32 1, u32 0` then UTF-16LE. Types: 1 title, 2 location, 3 album,
4 artist, 5 genre, 6 filetype text, 8 comment, 12 composer, 13 grouping, 22 album artist,
100 playlist position, 200/201 album/album-artist (in `mhia`), 53 jump table.

**Location** = `":" + path.replace("/", ":")`, e.g. `:Music:Artist:Album:01 Song.mp3`.

**Track ids** start at 1000. Rows must be **sorted by id ascending**, because the firmware
binary-searches them. Out-of-order tracks silently disappear. Duplicate ids are a hard error.

**Albums** (`mhia`, header 88): `0x10 u32 album_id, u64 random sql id, u32 2`, children mhod
200/201. Key = (album, album artist or artist), numbered from 1.

**Master playlist** (`mhyp` with 0x14 = 1): keep its template mhods except types 52/53. Append five
**mhod 53 jump tables**: sort types 0x03 title, 0x04 album, 0x05 artist, 0x07 genre,
0x12 composer. Body `u32 sort_type, u32 n, 8×0`, then per letter
`u16 letter, u16 0, u32 start_pos, u32 count`. Then add one `mhip` (header 76; 0x14 item id 0,
0x18 track id) with a child mhod 100 for every track. mhod 52 sort indexes are **not**
written (the firmware sorts on its own).

**Collation** for jump tables: the firmware's primary-weight table for U+0000–U+00FF
(case- and accent-insensitive), with code-point order above that. ipodsync ships it as
`collate_table.bin` (256 × u32, weight = value >> 16), taken from the firmware. Under GPL-3.0 we
reuse that file as is (`include_bytes!`). Without jump tables the scroll letters only cover
Latin.

**User playlists** (`mhyp` cloned from the master header): persistent id = first 8 bytes of
SHA-1(name). When `Playlists/` exists, it replaces all non-master, non-podcast, non-Genius
playlists. Entries can be relative to the playlist, relative to the root, or `/Music/…`.

**hash58**: key = SHA1(FIXED18 ‖ y[16]), padded to 64 bytes. `y` comes from
lcm(guid[2i], guid[2i+1]) for i=0..3, looked up in two 256-byte tables. Sign = HMAC-SHA1 over the
whole file, with 0x18–0x20, 0x32–0x46 and 0x58–0x6C zeroed during hashing. Then set 0x30 = 1.
Test vectors: a real device's iTunesDB must verify before we sign anything.

**Play Counts** (`mhdp`): `u32 hlen, u32 elen, u32 count`. Per entry: plays, last played,
bookmark, rating (0xFFFFFFFF = unchanged), _, skips, last skipped. Entries are in mhit order;
ignore the file if the count differs.

**ArtworkDB**: `mhfd` → mhsd 1 (`mhli` of `mhii`) / mhsd 2 (empty `mhla`) / mhsd 3 (`mhlf` of
`mhif`). Image ids start at 0x64. Classic formats: 1061 = 55×55, 1055 = 128×128, 1060 = 320×320,
all RGB565 LE, centre-cropped with Lanczos. Images are deduplicated by SHA-1. `.ithmb` files roll
over at 500 MiB. Each track links through mhit 0x160.

---

## 4. Work breakdown (Rust, new module `src/ipod/`)

Each file below is a port of the matching `ipodsync` module (`itunesdb.py` → `chunk.rs`,
`hash58.py` → `hash58.rs`, `build.py` → `build.rs`, `collate.py` → `collate.rs`,
`playcounts.py` → `playcounts.rs`, `library.py` → `cache.rs`, `tags.py` → `tags.rs`,
`artwork.py` → `artwork.rs`). Port their tests in `tests/` alongside them
(`test_roundtrip`, `test_collate`, `test_artwork`, `test_stream`).

### Phase 1 — Classic 6G/7G, music only, no art (done)

| File | Job |
|---|---|
| `ipod/device.rs` | Detect `iPod_Control/` plus `iPod_Control/Device/SysInfo*`. Read `FirewireGuid` (16 hex) and `ModelNumStr`. Read `/.rockbox/rockbox-info.txt` for display only. Refuse an HFS+ iPod. |
| `ipod/chunk.rs` | A generic `mh??` tree: parse → `Chunk { tag, header: Vec<u8>, children \| body }` → serialize. Unknown chunks round-trip byte for byte. |
| `ipod/hash58.rs` | Key derivation, `verify`, `sign`. Unit test with a real device iTunesDB fixture. |
| `ipod/tags.rs` | Tag reading. Add the **`lofty`** crate (MP3/M4A/FLAC/Opus/Vorbis/WAV/AIFF). Map extension → filetype 4CC, media kind, playable flag. |
| `ipod/cache.rs` | Per-device sqlite: `tracks(path PK, size, mtime, id UNIQUE, dbid, added, tags JSON, playcount, skipcount, rating, last_played, last_skipped, bookmark)`. Re-read tags only on size/mtime change, with **FAT tolerance** (≤2 s, or whole-hour offsets ≤14 h). |
| `ipod/build.rs` | Build mhit/mhod/mhia, the master playlist rebuild, jump tables, user playlists from `Playlists/`. |
| `ipod/collate.rs` | Sort keys and jump letters (§3 Collation). |
| `ipod/playcounts.rs` | Merge `Play Counts` into the cache, then delete it once the new DB is in place. |
| `ipod/write.rs` | Write `.new`, fsync, `.bak` once, `.prev` each run, rename. Parse back and verify the signature before renaming. |
| `ipod/mod.rs::sync_db(root)` | Run the steps above. |

Changes to existing code:
- `walkman.rs`: new kind `ipod` (aliases `ipod`, `rockbox`, `ipod-classic`). Marker
  `iPod_Control/Device/SysInfo`, checked before Cinder/stock. Music folder `Music/`. `is_walkman` /
  volume discovery accepts it. The FAT serial code already covers FAT32 iPods.
- `sync.rs`: after `execute_copies` + `write_playlist_files` + `cleanup_stale`, call
  `ipod::sync_db` when kind = `ipod`. Playlists go to `/Playlists/` with root-relative paths.
- `storage.rs`: `is_preserved_dest` keeps `iPod_Control/`, `.rockbox/`, `.walkman-sync/`, and
  `.scrobbler.log`.
- **Mass-removal guard:** refuse if more than max(200, 10 %) of known tracks vanished, unless the
  user confirms in the TUI.
- **Move detection:** match vanished files to new files by (size, title, artist, album,
  whole seconds), and keep id/dbid so play counts follow the file.
- **Path limit:** skip and report paths over 257 UTF-8 bytes or 256 UTF-16 units.
- TUI: a "building iPod database…" step, and dashboard rows for model, GUID, track count in
  the DB, and the time of the last DB write.

### Phase 2 — art, video iPods, polish
- `ipod/artwork.rs`: ArtworkDB + `.ithmb`. Reuse `art.rs` sidecar/embedded lookup and the
  `image` crate. Add RGB565 output, dedupe, and rollover/compaction.
- **iPod Video 5G/5.5G:** no hash. Write hash scheme 0 and skip signing. The
  formats/artwork sizes differ (look these up in libgpod). Detect the model from
  `SysInfo` `ModelNumStr`.
- Liked Songs → `Playlists/Liked Songs.m3u8`. Optionally set mhit rating = 100 for liked tracks.
- Play Counts → scrobbles. The file has only the *last* play time and a count delta, so we can
  submit one accurate scrobble per track plus a count. Rockbox's own `.scrobbler.log` (Rockbox
  side) already uploads through the existing `upload_scrobbles`.

### Phase 3 — optional
- Create an iTunesDB from scratch when none exists (build `mhbd` + sections from defaults,
  then sign). The reference cannot do this. Until then, tell the user to restore or initialise the
  iPod once in Finder/iTunes.
- Podcasts (mhsd 3 grouping), video kinds, Genius (`Extras.itdb`, mhit 0x1E4). The reference has
  all three; they are low priority for an album sync tool.

---

## 5. Formats: what the Apple side can play

Stock Apple firmware plays MP3, AAC, ALAC, WAV/AIFF at 16 bits. ipodsync relies on the
**RepriseOS firmware fork** to play Opus, FLAC, Vorbis, and hi-res WAV. For those files it writes
filetype `"WAV "` and describes a decoded 16-bit PCM stream: Opus at 48 kHz, others halved until
≤48 kHz, ≤2 channels, `bitrate = rate×ch×16/1000`, `size = 44 + ms×rate/1000×ch×2`.

Settings per device, `ipod.formats`:
- `stock` (default): list FLAC/Opus/Vorbis in the DB only if transcoded. Optional
  **FLAC → ALAC** with ffmpeg during copy (lossless; Rockbox plays ALAC too). Otherwise those
  files are copied for Rockbox and left out of the iTunesDB, and the report says so.
- `repriseos`: include them, using the virtual-WAV fields above.

---

## 6. 8.3 short names — needs a spike first

ipodsync writes each path component as its FAT 8.3 alias, because Apple's FAT driver "cannot
find some long-named entries". It reads aliases through a Linux-only vfat ioctl. Options for
macOS/Windows:
1. **Windows:** `GetShortPathNameW` gives the alias directly.
2. **macOS:** msdosfs does not expose aliases. Read the FAT32 directory entries from the
   mounted volume's raw device (needs privileges), or compute aliases ourselves (fragile:
   `~N` depends on the order of collisions).
3. Sidestep the problem: name dest files so the long name is safe (short, ASCII, no
   collisions), and test whether the Apple firmware then finds every file.

**Spike:** copy ~500 tracks with long Unicode names, write the DB with long-name locations, and
count tracks that will not play on the device. Pick an option from the result.

---

## 7. Tests

- Round trip: parse → serialize a real device iTunesDB is byte-identical.
- hash58: verify a real signed DB, re-sign it, and get the same bytes.
- Jump tables and collation on ASCII, accented, Cyrillic and CJK names.
- Ids ascending and unique; dbids stable across a rename/move.
- Play Counts merge (count matches / count mismatch ignored).
- FAT mtime tolerance, path limit, mass-removal guard.
- Fixture iPod root (`tempfile`) with a template iTunesDB; run full sync → build → verify.
- Manual on hardware: Classic 7G (and 6G). Browse Artists/Albums/Songs, use scroll letters,
  play, rate on the device, re-sync, and check the rating and play count survive. Boot Rockbox
  and check its file browser and `.scrobbler.log` still work.

## 8. Open questions

1. ~~Licence route~~ — decided: GPL-3.0-or-later, direct port (§0).
2. Which iPod model(s), and is the Apple side stock 2.0.5 or RepriseOS? This decides §5.
3. Is FLAC → ALAC transcoding wanted, or should lossless files be left to Rockbox?
4. Is restoring the iPod in Finder once acceptable for phase 1, or is from-scratch DB
   creation needed early?
5. Album art in phase 1 or phase 2?
