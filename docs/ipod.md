# iPod with Rockbox (Apple iTunesDB)

The player type **iPod** (Settings ▸ Player ▸ **Type**) is an iPod Classic 6G/6.5G/7G that dual-boots Rockbox and Apple firmware. A volume with an `iPod_Control/` folder is detected as one. There is no SD card, so music always goes to the iPod.

Not done yet: iPod Video 5G (no hash) and FAT 8.3 short names.

## Before the first sync

- The iPod needs an iTunesDB of its own: restore or set it up once in Finder / iTunes.
- Media Ferry reads the FireWire GUID from `iPod_Control/Device/SysInfo` (or the USB serial on macOS). If neither works, set `ipod_guid` in the device's `sync.json` entry.

## Where music goes

- Music goes in **`iPod_Control/Music/F00`–`F49/`** under short names (`F12/K7Q2ZP.flac`), the way Finder and iTunes store it. Apple's firmware and RepriseOS play only from `iPod_Control/Music`, and RepriseOS skips tracks with long paths (its budget shrinks as the library grows; at 1,300 tracks, paths over ~55 characters failed).
- A library file always gets the same short name, so re-syncs find it.
- Files already on the iPod under long paths (an older sync, Rockbox tools) are renamed into this layout on the next sync or rebuild, keeping their play counts. Playlists are pointed at the new names.
- Rockbox plays them too: browse by its Database view (tags), since its file browser only shows the short names.
- The tag cache lives on the iPod in `.walkman-sync/ipod.sqlite`.

## The iTunesDB

- After the copy, Media Ferry rebuilds `iPod_Control/iTunes/iTunesDB` and signs it (hash58) for this iPod, so the Apple firmware lists every track under Artists / Albums / Songs, with scroll letters.
- iPods of the 1st to 3rd generation (known by the model number in `SysInfo`) need no signature or GUID, and get no pictures. Tested on a 3rd-generation iPod with software 2.3.
- Podcasts iTunes or Finder put on the iPod stay where they are: in the Podcasts menu, in Songs and Artists if they were there, and in playlists that hold them.
- On those early iPods, which have no Podcasts menu, each podcast this app copied gets a playlist and stands as the composer of its episodes. `"ipod_podcasts_by_show": true` on the device in `sync.json` (or the row in Settings) does the same for podcasts iTunes put there. It only changes the iTunesDB, and turning it off takes both away at the next sync. While on, playlists made in iTunes that hold exactly one show's episodes are removed, as they would repeat its playlist; turning it off does not bring them back. An episode stopped partway left no `Play Counts` file on the iPod tested, so its place stays on the iPod and is not known here.
- If the iTunesDB can't be written, because it isn't signed for this iPod, the sync stops before it copies or removes anything, and Preview says so.
- The same song stored twice (say, copied once by another tool under another name) is listed once in the Apple menus. Playlists naming either copy get it.
- Plays, skips and ratings made on the Apple side (`Play Counts`) are merged and kept.
- Each sync keeps `iTunesDB.bak` (first run) and `iTunesDB.prev` (last run), and refuses to drop more than 10 % of known tracks at once. Files the sync itself removed (music no longer chosen for the iPod) do not count toward that limit.
- Files in `iPod_Control/Music/Fnn/` that this app did not copy (Finder's, iTunes') are never removed. The ones it copied are removed when no longer wanted.
- Menu **b — iPod: rebuild iTunesDB from its Music folder** rewrites the database from the music already on the iPod, copying nothing. Use it after adding files to `iPod_Control/Music/` by hand or from Rockbox, or when the Apple menus are out of date.

### Formats

When the iPod has a `Reprise/` folder (RepriseOS firmware), FLAC, Opus, Vorbis and hi-res WAV are listed in the Apple menus too. Without it, the stock firmware plays MP3, AAC, ALAC and 16-bit WAV; other files are copied for Rockbox but left out of the Apple menus. Set `"ipod_firmware"` to `"stock"` or `"repriseos"` on the device in `sync.json` to override.

### Album art

Each album folder's cover (`cover.jpg`, `folder.jpg`, … or else the art embedded in its first track) is rendered into `iPod_Control/Artwork` (ArtworkDB and `.ithmb` files) on every sync and rebuild. Only new or changed covers are rendered; the first run on a large library takes a few minutes. Albums without art are listed in the log. Set `"ipod_artwork": false` on the device to skip it.

### Artists

The Apple menus list artists by album artist, so `Drake feat. Rihanna` does not get its own entry beside `Drake`. A track whose album artist is set shows under it, and the credit moves into the title in the iTunesDB: `Song (feat. Rihanna)`, `(with …)` for `&`, `,` or `x`, `(vs. …)`, or `[Other Artist]` when the artist does not start with the album artist. Titles that already name the credit stay as they are, and compilations (and `Various Artists` albums) keep their track artists. Your files' tags, scrobbles and play matching are unaffected. Set `"ipod_album_artists": false` on the device to list track artists instead.

## Playlists

Library playlists, AudioMuse mixes and Navidrome playlists are planned together and written to **`/Playlists/<name>.m3u8`** with absolute `/iPod_Control/Music/...` paths, so Rockbox opens them and the iTunesDB lists them. The preview of a sync reads them all first, so it shows the songs that come and go with a playlist that changed; the sync then writes the playlists it showed.

- Every `.m3u8` in `/Playlists/` becomes an iPod playlist. Lines other tools wrote for the old `/Music/` folder are pointed at `/iPod_Control/Music/` on each sync.
- `Liked Songs.m3u8` stays in `iPod_Control/Music/` (the likes sync writes it). It lists the liked tracks on the iPod and never brings tracks by itself: a liked song goes on when you choose it, when a chosen playlist has it, or with *liked songs always on* (`L` in Choose music).
- A track any other playlist names is copied even if its folder is excluded or did not fit (while the budget allows), so no playlist points at a missing file. After an AudioMuse pull (or a likes apply with *liked songs always on*), the missing tracks are copied straight away (nothing is removed) and the iTunesDB is rebuilt.
- Playlists with no track in the library are left out.

### No playlist goes on twice

The stock Walkman uses the same plan, recorded in `.walkman-sync/playlists.json`.

- Two playlists are the same when their **names** match (ignoring case, punctuation, dashes and AudioMuse's `_automatic` / `_instant` / `_radio` suffixes, so Navidrome's `Late_automatic` is the AudioMuse pull's `Late`), or, from different sources, when about **80 % of their tracks** match (both with at least 5).
- One source's differently named playlists are all kept.
- The first source wins: library playlists, then AudioMuse mixes, then Navidrome. Within a source, the one with more tracks found wins. The log says what each skipped playlist matched.
- A playlist its source no longer has is removed, but only when that source was read this time. A playlist folder that is not mounted, Navidrome being down, or AudioMuse not being pulled keeps its files.
- Files Media Ferry did not write (another tool's, Liked Songs) are never changed and block a duplicate. The exception is a `/Playlists` file named like a library playlist or AudioMuse mix, which an older version of this app wrote: it is taken over (a `Mix.m3u` becomes `Mix.m3u8`).

### When playlists are pulled

- **Sync library** plans library playlists, plus Navidrome playlists and AudioMuse mixes when their switches are on (Settings ▸ Sync), before it copies.
- **Playlists** (`3`) first shows the plan without going online: the iPod's playlists by source with track counts, AudioMuse and Navidrome as last pulled, other tools' files, what the next sync writes or removes, and every skipped playlist with what it matched. It then offers to pull AudioMuse and Navidrome now (whichever are set up). A pull previews the new plan; on yes it writes the playlists, copies the tracks the iPod lacks and rebuilds the iTunesDB. A service that does not answer keeps its playlists on the iPod.

### Navidrome playlists

With a Navidrome URL and an API key (or, before Navidrome 0.65, a user and password) saved, **Sync library** and **Playlists** (`3`) pull every Navidrome playlist into the plan.

- Songs are matched to library files by the path Navidrome reports (its music folder prefix is dropped), else by artist and title. Songs not in the library are listed and left out.
- A track is copied once however many playlists name it, and not at all when the iPod already has it.
- With AudioMuse configured, AudioMuse's mixes stored in Navidrome are skipped, since the AudioMuse pull writes them.
- If Navidrome cannot be reached, its playlists on the iPod are kept.

## Plays and scrobbles

### ListenBrainz play counts

With a ListenBrainz token saved, each sync pulls your ListenBrainz play counts, so plays from Rockbox, a Walkman or a computer show on the iPod.

- Each track shows the **larger** of its own count and ListenBrainz's, never the sum, so a play counted in both places is not doubled.
- ListenBrainz computes all-time counts only for your top 1000 recordings, about once a day. Other tracks keep the iPod's own count, and new plays appear a day or so after upload.
- Last-played times come from your recent listens. Tracks are matched by artist and title (`feat.` and remaster notes ignored), preferring the same album. If the fetch fails, the last counts are kept.
- Turn it off with Settings ▸ Sync ▸ *ListenBrainz play counts* (`"ipod_listenbrainz_plays": false`).

### Uploading scrobbles

Scrobbles (`6`) upload to ListenBrainz from `/.scrobbler.log` at the iPod's root. Both firmwares can write it, to the same file:

- RepriseOS: install the **Playback Log** extension (Settings ▸ Playback Log ▸ Format: Scrobbler).
- Rockbox: Settings ▸ Playback Settings ▸ Last.fm Log.

Listens are labelled "iPod (RepriseOS)" or "iPod (Rockbox)" after the `#CLIENT` line in the log header, which names whichever firmware created the file. A log whose header says `#TZ/UNKNOWN` (Rockbox) has its times sent as UTC, and the upload log warns that plays may be off by your UTC offset. AudioMuse scores (Channels) are not used.

### Apple-side plays without a Playback Log

Plays the Apple side only counts in `Play Counts` are added to `/.scrobbler.log` on the next sync and uploaded with the rest, **for tracks ListenBrainz already has plays of** (this is off when ListenBrainz play counts are off).

- Plays a log already holds are subtracted, including rows uploaded since the last sync (kept in `.walkman-sync/scrobbled.log` until the next iTunesDB write), so a play is sent once.
- `Play Counts` keeps a count and the last play time, not one row per play. The last play keeps its exact time; earlier ones are placed back to back before it, one track length apart, and plays that would fall before the previous sync are left out.
- A Rockbox play of the same track since the last sync is also subtracted, so the Apple-side play may be skipped.

## Likes

On an iPod a like is a 5-star rating. See [likes.md](likes.md#on-an-ipod).
