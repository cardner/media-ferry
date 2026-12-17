# Plan: album artwork on the iPod (RepriseOS / Apple firmware)

Status: phases A and B done. Covers show in RepriseOS on SKINNY-BOY after a sync with `src/ipod/artwork_write.rs` (confirmed 2026-12-08, which also answers A4 and §10 Q1). Follows [`ipod-rockbox-plan.md`](ipod-rockbox-plan.md), where artwork was
"phase 2". Written 2026-12-08.

## 1. Why there is no artwork today

Phase 1 ported the iTunesDB writer but not upstream's `ipodsync/artwork.py`. As a result:

- every track record (`mhit`) says "no artwork": `art_id` is always 0, so `0x7C` (artwork count) = 0,
  `0xA4` (has artwork) = 2 and `0x160` (image link) = 0 (`src/ipod/build.rs:225-237`);
- no `iPod_Control/Artwork/ArtworkDB` or `F*_1.ithmb` files are written;
- each sync rewrites the iTunesDB, so artwork that iTunes (or ipodsync) once linked is unlinked
  even if its files are still on the iPod.

The cover images themselves are on the iPod: the library sync copies them (135 `.jpg` in `Music/`
on SKINNY-BOY), and Rockbox can show them. The Apple-side menus can't, because the firmware
never reads image files from music folders. It reads only pre-rendered thumbnails through the
ArtworkDB.

RepriseOS is a fork of Apple firmware 2.0.5 and keeps Apple's artwork pipeline (its changes are
to codecs, memory and the Now Playing screen; see §8). Fixing this therefore means writing
Apple's artwork database exactly as iTunes does, which is what upstream ipodsync does.

## 2. How the firmware finds a cover

```
iTunesDB  mhit 0x160 (art id) ──► ArtworkDB  mhii (image id, song dbid, source size)
                                               └─ mhod 2 ─ mhni (format id, ithmb offset, size, w×h)
                                                            └─ mhod 3 ":F1060_1.ithmb"
                                   F1060_1.ithmb  raw RGB565 pixels at that offset
```

Fields that must agree:

| Where | Field | Value |
|---|---|---|
| mhit 0x7C | artwork count | 1 if linked |
| mhit 0x80 | artwork size | original image byte count (same as mhii 0x30) |
| mhit 0xA4 | has artwork | 1 yes / 2 no |
| mhit 0x160 | mhii link | image id (ids start at 0x64) |
| mhii 0x10 / 0x14 | image id / song dbid | dbid of the album's first track |
| mhni | format, offset, slot size, padded w/h | one per format |

Album formats on the Classic (RGB565 little-endian; from upstream and confirmed by iTunes dumps in
iOpenPod#178):

| Format | Use | Size | Row stride | Slot bytes |
|---|---|---|---|---|
| 1061 | list rows | 55×55 | 56 px | 6,160 |
| 1055 | Now Playing | 128×128 | 128 px | 32,768 |
| 1060 | Cover Flow | 320×320 | 320 px | 204,800 |

Formats 1068 (video poster) and 1069 (Genius Mix cover) are listed in the ArtworkDB's format
table but not written for albums.

## 3. Phase A: investigate (on SKINNY-BOY, before writing code)

1. **Current artwork state.** List `iPod_Control/Artwork/`. SKINNY-BOY has a `.ipodsync/` folder,
   so upstream ipodsync has been run on it and may have left an ArtworkDB and `.ithmb` files.
   Record their sizes and image count: a parser for them is the first thing built (A3).
2. **Art sources per album.** Add an ignored test (like `dry_run_on_real_ipod`) that reports,
   for each album folder in `Music/`:
   - the folder image it would use, and its kind (baseline or progressive JPEG, CMYK, PNG, WebP);
   - whether the first track has embedded art (`covr`, `APIC` or FLAC `PICTURE`);
   - albums with neither.

   This gives the "art found" baseline that the implementation must match.
3. **Reference dumps.** Write an `ArtworkDB` parser (the same chunk shape as the iTunesDB:
   `mhfd`/`mhsd`/`mhli`/`mhii`/`mhod`/`mhni`/`mhlf`/`mhif`), and dump:
   - an ArtworkDB that iTunes (Windows) or Finder wrote for this iPod model, from a restore and
     one album synced with art;
   - the one upstream ipodsync wrote, if A1 finds it.

   Diff header fields against the table in §2 and §6. Keep the iTunes dump as a test fixture.
4. **Confirm the RepriseOS assumption.** Copy upstream's ArtworkDB-producing setup to a spare
   folder and check, on the device, that RepriseOS shows art from an iTunes-style ArtworkDB.
   If upstream art showed when they last ran ipodsync, this is already confirmed. Ask about it
   before testing.

Exit criteria for phase A: a written list of albums with/without art, a parsed reference
ArtworkDB, and confirmation that RepriseOS reads the standard layout.

### Phase A findings (2026-12-08)

The tools are in `src/ipod/artwork.rs`:

- `folder_image` and `embedded_image`: cover sources (B1, already done);
- `image_kind`: format, size, colour components, and whether the `image` crate decodes it;
- `inventory` and `inventory_report`: A2;
- `dump_artwork_db` and `device_report`: A1 and A3. The report covers the `Artwork/` files,
  images per format with their sizes, thumbnails that point past the end of their `.ithmb`
  file, and how many iTunesDB tracks link to art.

All of it is read-only. Run it with:

```bash
WALKMAN_SYNC_IPOD_ROOT=/Volumes/SKINNY-BOY cargo test --lib artwork_phase_a -- --ignored --nocapture
WALKMAN_SYNC_ART_DIR=/Volumes/Music cargo test --lib artwork_phase_a -- --ignored --nocapture
```

**Library (`/Volumes/Music`):**

- 2,026 album folders and 24,372 tracks:
  - 1,975 (97.5 %) have a folder image;
  - 29 have embedded art only;
  - 22 have no art (listed in the run output).
- Folder images are almost all `cover.jpg`.
- Source kinds:
  - 1,958 baseline JPEG, 37 progressive JPEG, 3 CMYK JPEG and 5 PNG all decode with the
    current `image` features, so no new codecs are needed for these.
  - 1 embedded GIF (Kill Creek / *Long Story Short*) doesn't decode. Either add the `image`
    crate's `gif` feature or list it as "no art". Recommendation: add `gif`; it's small.
- 35 sources are smaller than 320 px. They get upscaled for Cover Flow (1060), which is
  acceptable; the log should say which ones.
- 81 sources aren't square. Fill-and-crop trims their edges. Upstream does the same, as does
  the existing TUI art in `src/art.rs`.
- `/Volumes/Music/Alkaline Trio` (the current `source_dir`): 15 of 15 albums have `cover.jpg`.

So with folder images first and embedded art second, about 99 % of albums will get art, and the
rest are listed.

**Library sync:** cover files reach the iPod already (135 `.jpg` in SKINNY-BOY's `Music/`),
so phase B needs no change to the copy step.

**Existing code to share:** `src/art.rs` (the dashboard's cover preview) already finds sidecar
covers and embedded pictures. Phase B should use one source picker for both, so the dashboard
preview and the iPod always show the same cover. Upstream's name ranking (in `artwork.rs`)
also covers `front*` and the largest-image fallback, so it's the one to keep.

**Device (SKINNY-BOY, 2026-12-08):**

- `iPod_Control/Artwork` is missing and there is no ArtworkDB. Nothing is left over from
  earlier ipodsync runs, so there's no reference ArtworkDB on this iPod to compare against.
- iTunesDB: 236 tracks, 0 linked to artwork. This confirms §1: the cause is the missing
  writer, not a broken one.
- `Music/`: 135 album folders and 236 tracks. Every album has a `cover.jpg` (135 JPEG, all
  decode); none has only embedded art, and none has no art.
- All 135 covers are smaller than 320 px. The ones checked are 200×200, and 4 aren't square.
  The library's copies are 500–700 px, for example Alkaline Trio / *Good Mourning*. Some
  albums on the iPod, such as *Is This Thing Cursed*, aren't in `/Volumes/Music` at all, so
  these covers came from another source.
  - **Consequence for phase B:** with only the iPod's own files to go on (the rebuild menu
    item), Cover Flow (1060, 320×320) is upscaled from 200 px and looks soft. Sizes 1055
    (128) and 1061 (55) are fine. The renderer should still accept small sources. When a
    sync has the library at hand, it should render from the library file instead (see §10).

**Still to do:**

- A4: confirm RepriseOS shows covers from an iTunes-style ArtworkDB (see §10 Q1). There's no
  existing ArtworkDB to test with, so this has to wait for the first one phase B writes.
  Start with a handful of albums.

## 4. Phase B: implement (port `artwork.py` → `src/ipod/artwork_write.rs`)

**Done (2026-12-08):** steps 1–9 below, except where noted:

- Sources come from the iPod's own files (`artwork::folder_image`, `embedded_image`). Preferring
  the library's larger copy during a normal sync isn't done yet; see the device findings above.
- The `image` crate's `gif` feature is on, so the Kill Creek cover decodes.
- The ArtworkDB is written right before the iTunesDB, after the iTunesDB has been built and
  checked (not inside `build` as upstream does), so a failed build leaves both untouched.
- Rendering runs in chunks of 64 with rayon. The full library (2,016 album folders) took
  173 s on this Mac, reading from `/Volumes/Music`: 1,994 folders have art, and the 22
  without are the same as in phase A.
- Tests: slot sizes, RGB565 and row padding, the ArtworkDB round-tripped through
  `dump_artwork_db`, shared images, no re-render on a second run, a truncated `.ithmb`
  rebuilt, foreign `.ithmb` files replaced, a dry run writing nothing, and an end-to-end
  `sync_db` with links in mhit 0x160/0x80. Also an ignored `render_library_sample` that saves
  PNG previews decoded from the `.ithmb` files.


Order of work, each step with tests before the next:

1. **Sources** (`artwork::source_for(album_dir, tracks)`):
   - a folder image ranked by name (`cover`, `folder`, `front`, `album`, `albumart`,
     `albumartlarge`), else the largest `.jpg`/`.jpeg`/`.png`, ignoring `._*` files;
   - else the embedded art in the album's first track (by path) via lofty, preferring the
     front cover (picture type 3);
   - one source per album folder, shared by all its tracks (iPod "sparse" artwork).
2. **Render** (`image` 0.24 is already a dependency, with jpeg and png):
   - decode, then scale to fill and centre-crop, with Lanczos3, per format;
   - convert to RGB565 LE and pad each row to the stride (1061: 55 → 56 px);
   - render in parallel with `rayon` (already a dependency);
   - images that won't decode (CMYK or arithmetic JPEG, WebP) are listed in the log with their
     path, not rendered;
   - `RENDER_VERSION` constant: bumping it re-renders everything once.
3. **Cache** (tables added to the existing `.walkman-sync/ipod.sqlite`, same schema as upstream):
   - `art_sources(dir, source, size, mtime, hash, bytes)` and
     `art_images(hash, bytes, thumbs json)`;
   - unchanged sources (size + FAT-tolerant mtime) are not re-read; identical images (SHA-1)
     are stored once.
4. **`.ithmb` files**:
   - append-only `F<fmt>_<n>.ithmb`, rolling over at 500 MiB as iTunes does (never at 32 MB:
     iOpenPod#178);
   - before use, check every file is at least as long as the cache expects, otherwise wipe and
     re-render all of them;
   - `.ithmb` files with no cache rows (written by iTunes or ipodsync) are wiped on the first
     run, as upstream does, and the log says so;
   - compact when dead space is ≥ 64 MiB and ≥ 10 % (copy live slots, no re-render).
5. **ArtworkDB writer**, byte-compatible with upstream:
   - `mhfd` 0x84 header, 0x10 = 6 (as iTunes), 0x30 = 2, next id;
   - three `mhsd`: images, albums (empty), formats (1061, 1055, 1060, 1068, 1069);
   - every `mhii` ends with an mhod-6 holding an empty `mhaf`, as iTunes does;
   - `mhni` 0x28 repeats the slot size, as iTunes does.
6. **Link into the iTunesDB.** Fill `Track.art_id`/`art_size` from the image ids (fields already
   exist) before `apply_tracks`.
7. **Write order, so a link never points at a missing image:**
   1. append `.ithmb` data and fsync;
   2. commit the cache;
   3. write `ArtworkDB` atomically (temp + rename, keeping `ArtworkDB.prev`);
   4. write the iTunesDB as today.

   A crash between steps leaves the old iTunesDB pointing at images that are still in the
   append-only `.ithmb` files.
8. **Dry run** reports counts only and writes nothing under `Artwork/`.
9. **Sync and menu "b"** both run artwork. Add `ipod_artwork: false` in `sync.json` to skip it
   (upstream's `--no-art`).

## 5. Phase C: make it visible and dependable

- Log lines:
  - `artwork: 41 of 44 albums have art (3 read, 3 rendered, 0 unreadable)`;
  - `no art: <album folder>` for each album without art (capped, like the playlist "not found"
    lines);
  - the ithmb wipe and compaction messages.
- The rebuild screen lists the albums without art, so they can be fixed in the library
  (add a `cover.jpg`).
- Library side: check that the sync copies folder images for every album. It already copies
  `.jpg` files; confirm `.png` and upper-case `.JPG` are copied too, and that excluded-album
  rules don't drop them.
- Rockbox (aside): it reads `cover.jpg`/`folder.jpg` itself. Baseline JPEG only, so a
  progressive JPEG shows in RepriseOS (we decode it) but not in Rockbox. Phase A's report shows
  if that matters.

## 6. Rules from known failures (keep as tests)

| Rule | Why |
|---|---|
| F1061 is 55×55 in a 56-px stride (6,160 bytes), never 56×56 | iTunes dumps; iOpenPod#178 closing note |
| Don't write 1068 for audio tracks | iTunes writes it only for video (iOpenPod#178) |
| mhii 0x30 / mhit 0x80 = original image byte count, not a made-up size | iTunes writes real source sizes (iOpenPod#178) |
| Large `.ithmb` files (500 MiB rollover) | many 30 MB shards broke a 7G (iOpenPod#178; disputed) |
| Every slot of a format is the same size | mixed 1061 sizes seen in a broken writer |
| One image per album, ids from 0x64, song dbid = first track's dbid | upstream / libgpod |
| `.ithmb` sizes checked against the cache before each sync | a truncated file shows garbage or blank art |

## 7. Tests

1. **Unit tests:**
   - RGB565 packing;
   - fill-and-crop geometry (tall, wide and tiny sources);
   - stride padding;
   - source ranking;
   - embedded art from MP3, M4A and FLAC fixtures, generated in the test.
2. **Byte-for-byte against upstream:**
   - render a fixed small PNG and compare the ArtworkDB and `.ithmb` bytes with
     `artwork.py`'s output, run with `python3 -I` in a scratch venv with Pillow and numpy;
   - pixels may differ slightly between Pillow's and `image`'s Lanczos, so compare structure
     exactly and pixels within ±1 per channel;
   - like the hash58 test, store the expected values in the test.
3. **iTunes fixture** from A3: our parser reads it, and our writer's header fields match it
   field by field (except ids and offsets).
4. **End-to-end on the fake iPod**, extending `real_audio_sync_keeps_ids_across_moves`:
   - albums with a `cover.jpg`, with embedded art, and with none;
   - check the mhit links, `.ithmb` sizes, re-sync with no re-render, a changed cover
     re-rendered, a removed album collected, and a truncated `.ithmb` causing a rebuild.
5. **Real-iPod dry run** (ignored test, like the existing one): counts only.
6. **On the device (RepriseOS):** see §9.

## 8. RepriseOS notes

- RepriseOS PR #110 (not merged) adds the current cover to the main-menu Now Playing preview
  (128×128, i.e. format 1055). It also raised the flash block cache from 6 to 10 MiB because
  artwork loads could hang the UI at 6–8 MiB. Hard-disk iPods were not affected. So:
  - write 1055 for every album;
  - expect large libraries with art to be heavy on memory (Apple's heap ran out around 35,000
    tracks with artwork).
- FLAC/Opus tracks are typed as WAV in the iTunesDB (phase 1). Artwork links don't depend on
  file type, so they get art like any other track.

## 9. Device checklist

After the first sync with artwork:

- [ ] Music → Albums shows thumbnails (1061)
- [ ] Cover Flow shows covers (1060)
- [ ] Now Playing shows the cover (1055), for an M4A, an MP3 and a FLAC track
- [ ] An album without art shows the default note, not garbage
- [ ] Re-sync without changes: "0 rendered", ArtworkDB unchanged
- [ ] Replace one album's `cover.jpg`, re-sync: only that album re-rendered, new cover shown
- [ ] Rockbox still boots and shows its own covers

If art doesn't show:

1. Dump our ArtworkDB next to the iTunes fixture (A3) and diff the headers.
2. Check `mhit 0x160` ids against the `mhii` ids.
3. Restore `ArtworkDB.prev`.

## 10. Open questions

1. Has upstream ipodsync shown artwork on SKINNY-BOY under RepriseOS before? This decides
   whether A4 needs its own device test.
2. Should an album with no cover file fall back to embedded art from *any* of its tracks, or only
   the first (upstream uses the first)?
3. Genius Mix covers (format 1069) and video posters (1068): out of scope here, since
   walkman-sync builds neither Genius nor videos.
4. Is there an iTunes/Finder-written ArtworkDB for a Classic 6G/7G available as a fixture, or
   should one be made on this iPod (needs a restore)?

## Sources

- morgenman/RepriseOS-Sync-Tool `ipodsync/artwork.py` @ 477c54f (GPL-3.0), the code to port
- <https://github.com/TheRealSavi/iOpenPod/issues/178>: 7G artwork failures, F1061 size,
  1068, ithmb shard size
- <https://github.com/RepriseOS/repriseos/pull/110>: RepriseOS Now Playing art and artwork
  memory limits
- libgpod `db-artwork-writer.c`, `ithumb-writer.c` (layout, via upstream)
