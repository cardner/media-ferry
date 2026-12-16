# Media Ferry

One `media-ferry` binary (Windows `.exe`, macOS) that ferries your music library, playlists, likes and ListenBrainz scrobbles to and from Sony Walkmans, iPods and Android players. No Python runtime.

```
cargo build --release
target/release/media-ferry --install-shortcut   # Windows: Desktop + Start Menu
                                                 # macOS: Desktop .command + ~/Applications .app
target/release/media-ferry                      # dashboard in the current terminal
cargo test
```

After `--install-shortcut`:

* **Windows** — pin **Media Ferry** from the Start Menu or the desktop. The shortcut uses `media-ferry.ico` next to the exe (extracted from the binary on install). Double-click opens a console. Windows Terminal is used when `wt.exe` is on PATH; otherwise a plain console.
* **macOS** — double-click **Media Ferry** on the Desktop (Terminal.app), or drag `~/Applications/Media Ferry.app` to the Dock. Both pick up `media-ferry.png`. Cinder mounts as `/Volumes/WALKMAN`; an Android card in a USB reader is `/Volumes/<label>/Music`. A Windows UNC library path (`\\server\share`) is tried as `/Volumes/<share>` when the UNC is missing.

Re-running `--install-shortcut` overwrites the old Python `.lnk` / `.command` / `.app` at the same names, so existing pins keep working.

Settings live in `sync.json` (nested `devices` map keyed by volume serial). The file catalog is `.sony-sync/catalog.sqlite`. Likes state is `.likesync/state.json`. Same schema as the old Python app, so a library is not re-hashed from scratch. ListenBrainz and AudioMuse credentials are kept apart from all of these, in a per-user `credentials.json` (see [Accounts](#accounts)).

MusicBee likes stay Windows-only. Helper scripts `audit_scrobbles.py`, `paste_lastfm.py`, and `tracklist_scrobbler.py` are still Python, still talk to Last.fm, and are not part of the app.

### Upgrading from the Last.fm version

* Likes and scrobbles now go to **ListenBrainz**. Last.fm settings (`LASTFM_*` in `.env`, `lastfm_*` in `listen_sources.conf`) are ignored.
* Set your ListenBrainz token once in **Settings** (press `l`). It is saved on this computer, not on the player.
* The likes sync starts ListenBrainz with no history: on its first run, whatever ListenBrainz already has loved is only added to the merged list, never read as an unlike. `lastfm_enabled` in `likesync.json` is read as `listenbrainz_enabled`.
* AudioMuse settings from `.env` or a player's `listen_sources.conf` are copied into the credentials file on first run.

---

## Scan architecture

First index is slow if every MP3 is hashed end-to-end. The dashboard is slow if every launch walks the Walkman over USB. The binary:

* **Identity** is a canonical relative path plus a content key. The path key is NFC, `/`-separated, and ASCII-lowercased on both Windows and macOS, so a backslash manifest row matches a Mac listing. Display paths keep original case. `flac-` / `flacraw-` / `mp3h-` are unchanged. Legacy `mp3-` rows stay until the file size changes. WAV, AIFF, DSF, DFF, and M4A/ALAC/AAC get a header key (`wav-`, `aiff-`, `dsf-`, `dff-`, `m4a-`, `aac-`) that ignores tags and reads at most the first 64KB of audio. A stored manifest key is kept; the header is read only when that key is empty.
* **Enumerate vs enrich:** walk `rel/size/mtime` with no audio open; open headers only for new/changed source files and for dest files that still have an empty key. On a UNC path, mapped drive, or other network mount, size alone marks a row unchanged, so SMB timestamps do not re-key an existing library. A copy is skipped when the keys match, or when either key is empty and the size matches. Mtime does not force a recopy.
* **Launch opens from the catalog:** the library is not walked on launch unless the catalog has none yet. `i` re-indexes it; Sync, preview, and Cleanup walk it first so the copy plan matches the disk. The dashboard asks for `i` once the library index is a day old.
* **Tags:** besides artist, title, album and track number, the catalog keeps album artist, genre
  and year (FLAC/Ogg Vorbis comments, MP3 ID3). A catalog made before that gains the columns on
  start; `I` fills them in for files already indexed.
* **Fast library walk:** each library folder's modified time is saved in the catalog (`dirs` table). A walk lists every folder, one level at a time in parallel (8 at once on a network share), but stats files only in folders whose time changed. Adding, removing, or renaming a file changes its folder's time; editing a file in place does not, so `I` (Re-index whole library) reads every file. A folder that cannot be listed (a share refusing a request) keeps its catalog rows instead of reading as deleted.
* **Library contents:** **audio only**. Nested album playlists, cover art, AppleDouble `._*`, and recycle/`@eaDir` trees are not cataloged. Playlists come from the playlist folder rewrite onto MUSIC root. **Skip dest walk** iff the plugged serial already has a catalog (`volume_for_root(kind, live_path).file_count > 0`). First plug of Walkman B always walks. Card vs `adb://` / `mtp://` stay different serials.
* **Walk dest** on Index Walkman, Sync, preview, Cleanup, `r` after `i`/`w`. Dest catalog is audio-only. Sync/Cleanup also list leftover nested sidecars (cover art, `.cue`/`.nfo`, nested `.m3u8`, `.partial`) for deletion. Root playlists, `cinder_*`, likes, and scrobble logs stay. After `i`/`w`, the report rebuilds from sqlite.
* **Parallel enrich:** rayon on a local source disk; serial on UNC, other network mounts, ADB, and dest USB.
* **Player id:** FAT/exFAT volumes keep the 8-hex Windows volume serial. macOS reads that serial from the boot sector before a diskutil UUID. `.sony-sync-serial` is written only when missing, and only with that 8-hex id, so an existing `sync.json` device is not replaced. `adb-` and `mtp-` ids are left as they are.

No AcoustID. No dest MP3 hash over USB.

---

## Android Walkmans (ZX500 / A100, WM1AM2, A300 / ZX700)

Stock W. Music on these players is a different USB world from a Cinder A50. Settings ▸ **Device**
is `cinder` (default), `android-walkman`, `stock`, or `ipod`.

On `android-walkman`:

* music and relative `.m3u8` playlists go in **`Music/`** (Sony's default folder — do not rename it);
* DSD/AIFF (`.dsf` / `.dff` / `.aiff`) copy with the rest of the library;
* `Liked Songs.m3u8` is written; Cinder like-import files and `cinder_playlists/` are not;
* `.scrobbler.log` upload is skipped (the player has WiFi; stock W. Music does not write that log);
* a last-known drive letter is **not** swept if its volume serial no longer matches the catalog.

How to connect:

1. **microSD in a USB reader** — the usual ZX505 path (16 GB internal). Set destination to **sd**.
   After the copy, on the player: W. Music ▸ Update Database. On a Mac the card appears under
   `/Volumes/<label>/Music`.
2. **ADB** (USB debugging) — if the unit allows it, re-detect mounts; dest URIs look like
   `adb://SERIAL/sdcard/Music`. Media Ferry fetches Google platform-tools into
   `%LOCALAPPDATA%\Media Ferry\platform-tools` (Windows) or
   `~/Library/Application Support/Media Ferry/platform-tools` (macOS) on first use, so `adb`
   does not need to be on PATH. A `platform-tools` folder next to the exe or in the app
   directory is used if present. Override with `SONY_SYNC_ADB`; set `SONY_SYNC_NO_ADB_FETCH=1`
   to skip the download. USB debugging must still be enabled on the player, and this computer
   authorized. Google's Android SDK license applies to the fetched tools.
3. **MTP File Transfer** — Windows only (Explorer's WALKMAN portable device), used when ADB is
   locked or `adb devices` sees nothing. Slower, and skip-if-present is size-only. On a Mac
   with USB debugging locked, use the card reader instead.

Hearts / bookmarks inside W. Music live in Sony's private database and are not written by this
tool. ListenBrainz and MusicBee likes still land as the **Liked Songs** playlist.

---

## Stock Walkmans (NW-WM1A first)

Settings ▸ **Device** `stock` (alias `wm1a`) is a non-Cinder mass-storage player. The NW-WM1A is the one this path is written for. NW-A55, ZX300, and WM1Z use the same code later; they do not have their own checks yet.

A volume with `DevIcon.fil` or `DevLogo.fil` and no Cinder files is `stock`. Cinder files still win. `.scrobbler.log` does not select a kind. A card that only has `MUSIC` does not downgrade a saved `stock` or `cinder` profile.

On `stock`:

* music goes in `MUSIC/`;
* library playlists and AudioMuse mixes are relative `.m3u` files in that folder (`Mix.m3u8` is written as `Mix.m3u`). `cinder_playlists/` is not written. They follow the same plan as an iPod's (see *iPod* below), recorded in `.walkman-sync/playlists.json` at the volume root: one playlist per name or track list, library first, so a mix never sits next to a library playlist of the same name. **Sync library** writes the library playlists (only tracks being synced) and keeps the mixes; an AudioMuse pull (**Playlists**, `3`) writes the mixes and keeps the library's. A playlist gone from its source is removed; another tool's `.m3u` is left alone and blocks a duplicate, unless it is named like a library playlist or mix (an older copy of this app's, taken over; an old `Mix.m3u8` beside it is removed);
* likes round-trip through `MUSIC/Liked Songs.m3u`. That is a playlist, not a bookmark heart. A missing file does not unlike anything. A file that still matches the last write does not unlike anything either;
* AudioMuse scores are not written. The WM1A has no Channels screen;
* plays upload from `.scrobbler.log` at the internal volume root. Stock firmware does not create that file. The on-device recorder is a separate package and is not installed by Media Ferry. Plug in the player itself; a card in a reader does not carry the log.

After a copy, unplug and let the player rebuild its library.

---

## Several players, one library

The source library and album exclusions are shared. Each player is its own profile, keyed by
volume serial: mounts, dest (internal vs SD), device kind, and disk budgets. That unit's dest
catalog and likes snapshot stay separate, so syncing a ZX505 cannot sweep an A50. Accounts
(ListenBrainz, AudioMuse) are shared by every player.

Plug in the player you mean and Media Ferry matches it automatically. With more than one plugged
in at once (say an iPod and a Walkman), press `d` to choose — see [Devices](#devices). A rescan
keeps the active player while it is plugged in; otherwise it binds the first one found.

On-device files (`cinder_*`, `Liked Songs.m3u8`, `.scrobbler.log`) are per disk. Rename the
active player in Settings. A first-seen serial toasts `new Walkman: …`.

---

## ListenBrainz, AudioMuse, and accounts

Scrobbles and likes go to [ListenBrainz](https://listenbrainz.org). AudioMuse mixes and scores
come from your AudioMuse server; iPod playlists can come from Navidrome. All are set up once, in **Settings**, and work with every player.

### Accounts

ListenBrainz, AudioMuse and Navidrome credentials are set in **Settings** and saved once per computer user —
not in `sync.json`, not per Walkman, and not on the player:

| OS | file |
|---|---|
| Windows | `%APPDATA%\Media Ferry\credentials.json` |
| macOS | `~/Library/Application Support/Media Ferry/credentials.json` |
| Linux | `~/.config/Media Ferry/credentials.json` |

Media Ferry was called Walkman Sync. A `credentials.json` under the old `Walkman Sync` folder is
copied here on first run, platform-tools already fetched there are still used, and the
`.walkman-sync/` folder on each player keeps its name.

`SONY_SYNC_CREDENTIALS` overrides the path. Type `-` in a credential prompt to clear it. Empty
fields fall back to `LISTENBRAINZ_TOKEN`, `LISTENBRAINZ_URL`, `AUDIOMUSE_URL`, `AUDIOMUSE_TOKEN`,
`NAVIDROME_URL`, `NAVIDROME_API_KEY`, `NAVIDROME_USER`, `NAVIDROME_PASSWORD` (environment or `.env`). On the very first run, if a Walkman has a `listen_sources.conf`
(`listenbrainz_token`, `audiomuse_url`, `audiomuse_token`), those values are copied into the file
once; after that the device is never read for credentials. Old `lastfm_*` keys are ignored.

### Settings rows

| row | what it does |
|---|---|
| ListenBrainz token | Paste a new token (input is hidden). It is checked with the server; a rejected token is not saved, and one that cannot be checked (offline) is saved as *not verified*. |
| ListenBrainz user | Filled from the token. `⏎` checks the saved token again. |
| ListenBrainz API | Blank means the public server. Set it for a self-hosted ListenBrainz. |
| AudioMuse URL / token | Your AudioMuse server and its token, if it needs one. |
| Navidrome URL | Your Navidrome (or other OpenSubsonic) server, for iPod playlists. |
| Navidrome API key | Navidrome 0.65+: create a key for this player in Navidrome and paste it (input is hidden). The app first checks that the server offers API keys, then asks it whose key it is and fills the user row. A refused key, or a server without API keys, is not saved; a key that cannot be checked (offline) is saved as *not verified*. With a key saved, the user and password are not used, and no password needs to be stored. |
| Navidrome user / password | Only for servers without API keys. The password is stored in `credentials.json` and sent only as a salted token. |
| Credentials saved in | Where `credentials.json` lives on this computer. |
| Sync: likes | `⏎` turns the likes step of **Sync library** on or off (device ⇄ ListenBrainz ⇄ MusicBee). On by default. |
| Sync: Navidrome playlists (iPod) | Sync pulls Navidrome playlists into the iPod's playlist plan. On by default. Off: the ones on the iPod are kept; **Playlists** (`3`) can still pull them. |
| Sync: AudioMuse mixes (iPod) | Sync pulls AudioMuse mixes too. Off by default (pull them from **Playlists**). |
| Sync: ListenBrainz play counts (iPod) | Sync shows ListenBrainz play counts on the iPod (`ipod_listenbrainz_plays` on the device). On by default. |

A switch that is on but cannot run says why (*not an iPod*, *Navidrome not set up*, …). Sync's switches
are saved in `sync.json` as `sync_steps` only once one is changed.

Tokens show only their first four characters. `l` on the dashboard jumps to these rows.

### Scrobbles

Press `6` to see pending plays and upload them. `.scrobbler.log` rows marked `L` are sent to ListenBrainz `submit-listens` (`listen_type: import`)
in batches of 100, with album, track number, duration, and the MusicBrainz id when the log has
one. Sent rows are removed from the log; a failed batch and everything after it stay for the next
upload. Plays dated before 2002 (an unset Walkman clock) are kept and reported, since
ListenBrainz rejects them.

---

## The likes sync

### Why it needs three-way state

The Walkman has no WiFi, so it can never call ListenBrainz itself. Cinder therefore writes a file and a
PC tool carries it — the same shape scrobbling already has:

```
device  /contents/cinder_liked.conf        object ids   (the real store, meaningless off-device)
        /contents/cinder_loved.tsv         artist ⇥ title   ← Cinder exports on every change
        /contents/cinder_liked_import.tsv  artist ⇥ title   → likesync writes, Cinder consumes
        /contents/MUSIC/Liked Songs.m3u8   the playable list on the device
listenbrainz  feedback score 1 (get-feedback / recording-feedback)
musicbee an exported playlist (and optionally file-tag ratings)
```

A three-way set comparison cannot tell "just loved over here" from "just unliked over there", so
likes keep a snapshot of each source (`.likesync/state.json`) and diffs each source against
**its own** previous snapshot. The device snapshot is keyed `device:<serial>`. The rules that fall out of that:

* **first run is additive** — the union of all three, nothing is ever removed;
* **a source that is not available contributes nothing** — an unplugged Walkman or a ListenBrainz
  outage is not evidence that anything was unliked;
* **while an import is pending** (Cinder has not merged it yet) the device is additive-only — its
  export still shows the pre-push list, and treating that as removals would push the difference
  back out as unloves;
* **a conflict keeps the like** by default (`conflict: liked`), because losing a hand-curated like
  to an ambiguity is worse than keeping one you meant to drop. `conflict: latest` is the opposite.

### Matching

Everything is keyed on `artist + title`, normalised: case, curly punctuation, `feat.` credits and
re-issue suffixes (`- Remastered 2009`, `(2021 Mix)`, `(Deluxe Edition)`) fold away, while
anything that marks a *different recording* — live, remix, acoustic, demo — stays distinct.

### Setting it up

1. **ListenBrainz** — paste your user token (listenbrainz.org ▸ Settings ▸ User token) into
   **Settings ▸ ListenBrainz token** (or press `l`); see [Accounts](#accounts).
2. **MusicBee** (Windows) — export a Loved/Liked playlist as `.m3u` into the playlists folder.
3. **The device** — nothing to configure. The `Liked Songs.m3u8` playlist works on any Cinder
   build; the hearts on the device only update on a build that has the liked-import.

### What it writes

| file | when |
|---|---|
| `<device>\MUSIC\Liked Songs.m3u8` | always, per dest drive, listing only that drive's tracks |
| `<device>\cinder_liked_import.tsv` | when `device_import` is on (internal volume only) |
| `<playlists>\Liked Songs.m3u8` | when `musicbee_export_playlist` is on |
| ListenBrainz | `recording-feedback` score 1 / 0, one call per change. A love needs a MusicBrainz match (`metadata/lookup`); unmatched tracks are reported and retried next run. |

### On the device

Cinder's import (`likes.rs`) replaces the liked set with the resolved rows and renames the file to
`.tsv.done`. It refuses to act on a file with no `# artist` header, or on one whose rows resolve
to nothing — in both cases the file is left in place for the next boot. An empty file *with* the
header is honoured: that means "everything was unliked".

On an **iPod** (RepriseOS or Apple firmware) a like is a **5-star rating**: the firmware has no like
button, and 4 stars or fewer is not a like. Rate a track 5 stars in Now Playing to like it; lower
the rating to unlike it. The likes sync reads the ratings the iPod will have after its next sync
(including a `Play Counts` file it has not merged yet). Tracks liked elsewhere are set to 5 stars,
overwriting a lower rating; the old rating is remembered and put back if the track is unliked
later. A 5-star rating you gave on the iPod is never cleared by an unlike made elsewhere (the log
says so). New ratings reach the iPod with the next iTunesDB write: **Sync library** runs the likes
sync just before writing the iTunesDB, and **5 Likes ▸ apply** rewrites it straight after.
`Liked Songs.m3u8` is still written as a playlist to browse.

On-The-Go as a like button: set `"ipod_on_the_go_likes": true` on the device in `sync.json`.
Tracks you add to On-The-Go on the iPod (hold the center button) are rated 5 stars, and so liked,
on the next sync, and On-The-Go is then cleared. Off (the default), On-The-Go is kept and each
iTunesDB rewrite points it at the same songs again: its file lists tracks by their position,
which a rewrite changes.

---

## AudioMuse mixes and Channels scores

Media Ferry owns the AudioMuse pull. On Walkmans, Navidrome playlists stay with listen_pull; an
iPod gets them from Media Ferry (see *Navidrome playlists* in the iPod section). Set
**Settings ▸ AudioMuse URL** (and token, if the server needs one); see *Accounts* above.

**Playlists** (`3`) offers the AudioMuse pull when AudioMuse is set up. On a Cinder Walkman it calls `GET /api/playlists` and `GET /api/sync` and
writes Cinder's next-boot imports at the internal volume root (`/contents`), not under `MUSIC/`:

| file | what Cinder does |
|---|---|
| `cinder_playlist_import.tsv` | AudioMuse mixes (`am:` ids). Existing Navidrome rows in that file are kept. |
| `cinder_audiomuse_import.tsv` | Channels scores (energy mapped onto 0–1 arousal). Copied to `cinder_audiomuse.tsv`. |

It does not fetch OpenSubsonic playlists, and it does not write `.m3u8` into `MUSIC/` — Cinder
resolves artist/title/album on boot. Android Walkmans skip this pull (no Cinder import). If
AudioMuse is down, previous import files stay put so Navidrome rows are not wiped.

After the pull, unplug and let Cinder boot so the mixes land in `cinder_playlists/` and the scores
reach Channels.

---

## iPod with Rockbox (Apple iTunesDB)

Settings ▸ **Device** `ipod` (aliases `rockbox`, `ipod-classic`) is an iPod Classic 6G/6.5G/7G that
dual-boots Rockbox and Apple firmware. A volume with an `iPod_Control/` folder is detected as one.

On `ipod`:

* music goes in **`iPod_Control/Music/F00`–`F49/`** under short names (`F12/K7Q2ZP.flac`), the way
  Finder and iTunes store it. Apple's firmware and RepriseOS play only from `iPod_Control/Music`,
  and RepriseOS skips tracks whose paths are long (its budget shrinks as the library grows; at
  1,300 tracks paths over ~55 characters failed). A library file always gets the same short name,
  so re-syncs find it. Files already on the iPod under long paths (an older sync, Rockbox tools)
  are renamed into this layout on the next sync or rebuild, keeping their play counts; playlists
  are pointed at the new names. Rockbox plays them too: browse by its Database view (tags), as
  its file browser only shows the short names;
* after the copy, Media Ferry rebuilds `iPod_Control/iTunes/iTunesDB` and signs it (hash58) for this
  iPod, so the Apple firmware lists every track under Artists / Albums / Songs, with scroll letters;
* **playlists** — library playlists, AudioMuse mixes and Navidrome playlists — are planned together
  and written to **`/Playlists/<name>.m3u8`** with absolute `/iPod_Control/Music/...` paths, so
  Rockbox opens them and the iTunesDB lists them. `Liked Songs.m3u8` stays in `iPod_Control/Music/`
  (the likes sync writes it). Every `.m3u8` in `/Playlists/` becomes an iPod playlist; lines other
  tools wrote for the old `/Music/` folder are pointed at `/iPod_Control/Music/` on each sync.
  **No playlist is put on the iPod twice.** Two playlists are the same when their names match
  (ignoring case, punctuation, dashes and AudioMuse's `_automatic` / `_instant` / `_radio`
  suffixes, so Navidrome's `Late_automatic` is the AudioMuse pull's `Late`), or, from different
  sources, when about 80% of their tracks are the same (both with at least 5), so a copy missing a
  few songs not found in the library still counts. One source's differently named playlists are
  all kept. The first source wins — library playlists, then AudioMuse mixes, then Navidrome — and
  within a source the one with more tracks found; the log says what each skipped playlist matched.
  Playlists with no track in the library are left out. Media Ferry records which source wrote each
  file in `.walkman-sync/playlists.json`: a playlist its source no longer has is removed, but only
  when that source was read this time (a playlist folder that is not mounted, Navidrome down, or
  AudioMuse not pulled keeps its files). Files it did not write — another tool's, Liked Songs — are
  never changed and block a duplicate, except a `/Playlists` file named like a library playlist or
  AudioMuse mix, which an older version of this app wrote: it is taken over (a `Mix.m3u` becomes
  `Mix.m3u8`). **Sync library** plans library playlists, plus Navidrome playlists and AudioMuse mixes when their
  switches are on (Settings ▸ *Sync: …*), before it copies.
  **Playlists** (`3`) is where playlists are looked at and pulled: it first shows the plan without
  going online (the iPod's playlists by source with track counts, AudioMuse and Navidrome as last
  pulled, other tools' files, what the next sync writes or removes, and every skipped playlist with
  what it matched), then offers to pull AudioMuse and Navidrome now (whichever are set up). A pull
  previews the new plan; on yes it writes the playlists, copies the tracks the iPod lacks and rebuilds
  the iTunesDB. A service that does not answer keeps its playlists on the iPod;
* a track any of those playlists names is copied even if its folder is excluded or did not fit (while
  the budget allows), so no playlist points at a missing file. After AudioMuse or a likes apply, the missing tracks are
  copied straight away (nothing is removed) and the iTunesDB is rebuilt;
* **Navidrome playlists:** with a Navidrome URL and an API key (or, before Navidrome 0.65, a user
  and password) saved (*Accounts*), **Sync library** and **Playlists** (`3`) pull every Navidrome playlist into the
  plan above. Songs are matched to library files by the path Navidrome reports (its music folder
  prefix is dropped), else by artist and title; songs not in the library are listed and left out.
  A track is copied once however many playlists name it, and not at all when the iPod already has
  it. With AudioMuse configured, AudioMuse's mixes stored in Navidrome are skipped outright, since
  the AudioMuse pull writes them. If Navidrome cannot be reached, its playlists on the iPod are kept;
* the same song stored twice (say, copied once by another tool under another name) is listed once
  in the Apple menus; playlists naming either copy get it. Album art comes from the library's album
  folder (`cover.jpg` etc.), else the art embedded in the first track;
* plays, skips and ratings made on the Apple side (`Play Counts`) are merged and kept;
* with a ListenBrainz token saved, each sync also pulls your ListenBrainz play counts, so plays from
  Rockbox, a Walkman or a computer show on the iPod. Each track shows the **larger** of its own count
  and ListenBrainz's, never the sum, so a play counted in both places is not doubled. ListenBrainz
  only computes all-time counts for your top 1000 recordings, about once a day: other tracks keep
  the iPod's own count, and new plays appear a day or so after upload. Last-played times come from
  your recent listens. Tracks are matched by artist and title (`feat.` and remaster notes ignored),
  preferring the same album. If the fetch fails, the last counts are kept. Turn off
  Settings ▸ *Sync: ListenBrainz play counts* (`"ipod_listenbrainz_plays": false`) to show only the iPod's own counts;
* scrobbles (`6`) upload to ListenBrainz from `/.scrobbler.log` at the iPod's root. Both firmwares
  can write it: in RepriseOS install the **Playback Log** extension (Settings ▸ Playback Log ▸
  Format: Scrobbler); in Rockbox turn on Settings ▸ Playback Settings ▸ Last.fm Log. Both add to
  the same file. Listens are labelled "iPod (RepriseOS)" or "iPod (Rockbox)" after the `#CLIENT`
  line in the log header, which names whichever firmware created the file. A log whose header says
  `#TZ/UNKNOWN` (Rockbox) has its times sent as UTC, and the upload log warns that plays may be off
  by your UTC offset. AudioMuse scores (Channels) are not used;
* plays the Apple side only counts in `Play Counts` (no Playback Log) are added to `/.scrobbler.log`
  on the next sync, and uploaded with the rest, **for tracks ListenBrainz already has plays of** (see
  the next point; off with it). Plays a log already holds are subtracted, including rows uploaded
  since the last sync (kept in `.walkman-sync/scrobbled.log` until the next iTunesDB write), so a
  play is sent once. `Play Counts` keeps a count and the last play time, not one row per play: the
  last play keeps its exact time, earlier ones are placed back to back before it, one track length
  apart, and plays that would fall before the previous sync are left out. A Rockbox play of the same
  track since the last sync is also subtracted, so the Apple-side play may be skipped;
* there is no SD card: the dashboard and Settings say so, and music always goes to the iPod.

Menu **b — iPod: rebuild iTunesDB from its Music folder** rewrites the database from the music
already on the iPod, without copying anything from the library: use it after adding files to
`iPod_Control/Music/` by hand or from Rockbox, or if the Apple menus are out of date.

Before the first sync the iPod needs an iTunesDB of its own: restore or set it up once in
Finder/iTunes. Media Ferry reads the FireWire GUID from `iPod_Control/Device/SysInfo`
(or the USB serial on macOS); set `ipod_guid` in the device's `sync.json` entry if neither works.
Each sync keeps `iTunesDB.bak` (first run) and `iTunesDB.prev` (last run), and refuses to drop more
than 10 % of known tracks at once, not counting the files the sync itself removed (music no longer
chosen for the iPod). Files in `iPod_Control/Music/Fnn/` that this app did not copy (Finder's,
iTunes') are never removed; the ones it copied are removed when they are no longer wanted. The tag cache lives on the iPod in `.walkman-sync/ipod.sqlite`.

When the iPod has a `Reprise/` folder (the RepriseOS firmware), FLAC, Opus, Vorbis and hi-res WAV
are listed in the Apple menus too. Without it, the stock firmware plays MP3, AAC, ALAC and 16-bit
WAV, and the other files are copied for Rockbox but left out of the Apple menus. Set
`"ipod_firmware"` to `"stock"` or `"repriseos"` on the device in `sync.json` to override.

Album art: each album folder's cover (`cover.jpg`, `folder.jpg`, … or else the art embedded in
its first track) is rendered into `iPod_Control/Artwork` (ArtworkDB and `.ithmb` files) on every
sync and rebuild. Only new or changed covers are rendered; the first run on a large library takes
a few minutes. Albums without art are listed in the log. Set `"ipod_artwork": false` on the device
in `sync.json` to skip it.

Artists: the Apple menus list artists by album artist, so `Drake feat. Rihanna` doesn't get its own
entry beside `Drake`. A track whose album artist is set shows under it, and the credit moves into
the title in the iTunesDB: `Song (feat. Rihanna)`, `(with …)` for `&`, `,` or `x`, `(vs. …)`, or
`[Other Artist]` when the artist doesn't start with the album artist. Titles that already name the
credit stay as they are, and compilations (and `Various Artists` albums) keep their track artists.
Your files' tags, scrobbles and play matching are unaffected. Set `"ipod_album_artists": false` on
the device in `sync.json` to list track artists instead.

A sample instead of the whole library (any player, set on the device in `sync.json`):

* `"sample_gb": 25` syncs a random sample of whole albums totalling up to 25 GB. The albums are
  ranked by a seed (by default derived from the player), so every sync keeps the same sample and a
  newly added album only joins if it ranks in. Set `"sample_seed"` to any other number to draw a
  different sample. Playlist tracks are still added on top (see above);
* `"keep_existing": true` never removes or moves files on the player: a sync only adds and updates
  them, and the stale-file cleanup finds nothing to delete.

### Choosing music for a player

Each player can hold the whole library (the default) or only the music chosen for it. Press `4` on
the dashboard (or Settings ▸ Music on this player) to choose:

- `↑↓`/`jk` move, `space` chooses or unchooses, `x` leaves out, `⏎`/`→` opens the next level
  (artist › albums › tracks, playlist › its tracks), `←`/`⌫` goes back up.
- `a` (or `ctrl+a`) marks every row in the list, and `shift+↑↓` (or `J`/`K`) marks rows one by one.
  While rows are marked, `space` chooses them all (or unchooses them all, when every one is
  already chosen) and `x` leaves them all out; `a` again or `esc` clears the marks. With a filter
  on, only the matching rows are marked.
- `tab` or `1`–`4` switch between Artists, Albums, Tracks and Playlists; `/` filters (in Tracks,
  type two letters to search every track). The filter also reads tags: `genre:jazz`, `year:195`
  (a prefix) and `artist:trio` (album artist or artist tag); words combine, so `jazz year:196`
  works, and a plain word matches the name, genre or artist tag. Albums show their years and
  genre. Genre, year and album artist come from the catalog: a library indexed before they were
  read gets them on the next `I` (Re-index whole library), which reads every file once.
- `L` puts the liked songs on this player always (♥ marks them): every track the likes sync has
  as liked and the library has, even from an excluded artist or album (a track exclude still
  wins).
- `m` switches between the whole library and only chosen music, `v` lists the rules (`d` deletes
  one), `s` saves, `?` shows the keys, and `esc` goes back to the menu (asking first if anything is
  unsaved).
- `[x]` all chosen, `[~]` some, `[ ]` none; in whole-library mode `[-]` marks what is left out. The
  bottom line shows what the next sync copies and removes, and the space budget.

The Playlists view (`4`) lists library playlists and the Navidrome and AudioMuse playlists from
their last pull, with when that was; `p` pulls them again. Every pull (the sync's playlist step, the
Playlists screen, the AudioMuse pull, `p`) is kept in `.sony-sync/remote_playlists.json`, so the
list works offline.

- **iPod:** every playlist goes on unless you leave it out (in "only chosen music" mode, only the
  chosen ones). A playlist left out is removed from the iPod even when its server can't be reached.
- **Walkman (stock, Cinder, Android):** a Navidrome playlist goes on only when you choose it. The
  sync writes it as `<name>.m3u8` beside the library playlists (Cinder: also in
  `cinder_playlists/`), with its tracks, and removes it once you unchoose it. AudioMuse mixes keep
  their own way onto a Walkman (Cinder's import, the stock Walkman's AudioMuse pull); choosing one
  there brings its tracks.

A sync that would remove more than 10 % of the files on the player asks you to type `yes`.

The choice is saved in the device's `sync.json` entry, so it can also be written by hand:

```json
"selection": {
  "mode": "chosen",
  "include": [
    { "artist": "Radiohead" },
    { "album": "Portishead/Dummy" },
    { "track": "Bjork/Homogenic/01 Hunter.flac" },
    { "playlist": "library", "name": "Road Trip" },
    { "playlist": "navidrome", "name": "Late Night", "id": "3b1f…" }
  ],
  "exclude": [
    { "album": "Radiohead/Amnesiac" },
    { "track": "Radiohead/OK Computer/12 The Tourist.flac" }
  ]
}
```

* `"mode": "all"` is the whole library minus `exclude`; `"chosen"` is only what `include` names.
* An artist is a top-level library folder and an album is a track's folder, both relative to the
  library root. A track is a path under the library root; give its content `key` too and a moved
  file is found again.
* Rules stay live: a new album of a chosen artist is synced next time.
* The most specific rule wins (track › playlist › album › artist), and on a tie `exclude` wins. A
  chosen playlist brings its tracks even from an excluded artist, so it never points at a missing file.
* `playlist` is `library`, `navidrome` or `audiomuse`; a Navidrome `id` finds the playlist again
  after it is renamed. Only the chosen library playlists are written (in `"all"` mode, all but the
  excluded ones). A Navidrome or AudioMuse playlist rule needs a pull first; until then the sync log
  says it has nothing cached for it.
* When the budget is too small, whole-artist choices are cut before albums, playlists and single
  tracks; the sync log says what was left out, and names any rule that matches nothing.
* Global *excluded albums* (Settings) apply first. `sample_gb` is not used while music is chosen.

Not done yet: iPod Video 5G (no hash) and FAT 8.3 short names.
See [`docs/ipod-rockbox-plan.md`](docs/ipod-rockbox-plan.md).

---

## The UI

```
 MEDIA FERRY                              walkman connected   listenbrainz Superwils0
 ┌─ Storage ──────────────────┐ ┌─ This sync ────────────────┐
 │ Internal 41G dest          │ │ +12 add  ~3 modify  -4 remove │
 ...
 ┌ Menu ─────────────────────────────────────┐
 │  Sync                                     │
 │▸   1  Sync library to the player          │
 │    2  Preview (added / modified / removed)│
 │    r  Refresh the preview                 │
 │  Playlists                                │
 │    3  Playlists (view and pull)           │
 │  Likes & plays                            │
 │    5  Likes                               │
 │    6  Upload scrobbles                    │
 │  Player                                   │
 │    d  Choose player                       │
 │    e  Eject the player                    │
 │    w  Index the player                    │
 │    9  Clean up stale files                │
 │    b  Rebuild the iPod database           │
 │  Library                                  │
 │    i  Index library (changed folders)     │
 │    I  Re-index whole library              │
 │  Setup                                    │
 │    s  Settings                            │
 │    l  Accounts                            │
 │    q  Quit                                │
 └───────────────────────────────────────────┘
 ↑↓ move   ⏎ choose   r refresh preview   or a key   q quit
```

The menu is grouped by task, not by service: ListenBrainz, AudioMuse, Navidrome and MusicBee are set up under **Accounts** and feed these tasks. Greyed-out items do not apply to the active player (`b` is iPod-only).

Hotkeys: `1` sync, `2` preview, `r` refresh the preview (walks dest), `3` playlists (view, then pull AudioMuse — with Channels scores on Cinder — and, on an iPod, Navidrome), `5` likes, `6` upload scrobbles, `d` choose player, `e` eject the player (asks first; unmounts its internal volume and SD card — `diskutil eject` on macOS, `udisksctl` unmount + power-off on Linux, Explorer's Eject verb on Windows), `w` index the player, `9` clean up stale files, `b` rebuild the iPod database, `i` index library (changed folders), `I` re-index the whole library, `s` settings, `l` accounts (ListenBrainz / AudioMuse / Navidrome rows in Settings), `q` quit.

### Devices

`d` (or Settings ▸ Other players) lists every player: the ones plugged in now, then saved ones
that are not, greyed out. Each card shows an 8-bit picture of the model, its name, firmware,
where it is mounted, and free space:

| device kind | picture | card label |
|---|---|---|
| `ipod` | black iPod Classic | iPod · Rockbox |
| `cinder` | NW-A55 | NW-A55 · Cinder |
| `stock` | NW-WM1A | WM1A · stock |
| `android-walkman` | NW-ZX500 | ZX500 · Android |

The active player has a green ● and border. `←→` move, `⏎` makes a player active and rescans,
`r` looks for players again, `esc` goes back. Choosing an unplugged player makes it active so its
settings can be edited. Each card's last line (♪) is the music chosen for that player; `c` on
another player copies its chosen music to the active one (after a confirm). In a terminal shorter
than about 26 rows the cards become a one-line list.

With two or more marked volumes mounted (say an iPod and a Walkman), each is listed. An SD card is
paired with its player only through the card serial saved in that player's profile. A rescan keeps
the active player while it is plugged in; otherwise it binds the first one found.

### Main Menu

<img width="1113" height="625" alt="image" src="https://github.com/user-attachments/assets/e2e680d5-c4fb-4025-8115-660ae9c05965" />


### Transfer in progress 

<img width="1111" height="622" alt="image" src="https://github.com/user-attachments/assets/b66b0d37-4ef8-468d-9bef-222853344d28" />

### Settings

The screenshot predates the ListenBrainz / AudioMuse rows at the bottom of the list
(see [Settings rows](#settings-rows)).

<img width="1110" height="624" alt="image" src="https://github.com/user-attachments/assets/52fae09d-e5e7-444d-9a30-51e38e211ebf" />



## Tests

```
cargo test
```

Covered without live hardware: two serials dest-skip vs must-walk, `mp3h-` stability across an ID3-only change, enumerate-only vs enrich, nested `sync.json` migration, `--install-shortcut` IconLocation / macOS `.command` paths (temp dirs), and audio-only walks that skip cover art / nested playlists / AppleDouble while marking leftover dest sidecars stale.

Also covered: the credentials file (round trip, `0600` on macOS/Linux, first-run import only),
ListenBrainz listen payloads and feedback parsing, scrobble batching that keeps unsent rows,
the Devices screen (plugged vs saved players, sprite and list layouts), and the sprites themselves.
No test calls the live ListenBrainz or AudioMuse servers; set `SONY_SYNC_CREDENTIALS` to a scratch
path when running tests so your real credentials file is never read.

---

## Licence

Media Ferry is free software under the **GNU General Public License v3.0 or later**. See
[`COPYING`](COPYING).

Code written before the switch (up to commit `6aba6d2`) was MIT-licensed. That notice is kept in
[`LICENSES/MIT.txt`](LICENSES/MIT.txt). The iPod database support (`src/ipod/`) is
ported from [morgenman/RepriseOS-Sync-Tool](https://github.com/morgenman/RepriseOS-Sync-Tool)
(GPL-3.0); see [`docs/ipod-rockbox-plan.md`](docs/ipod-rockbox-plan.md).
