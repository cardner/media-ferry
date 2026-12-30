# The likes sync

Likes move between the player, ListenBrainz and MusicBee (Windows). A Cinder Walkman does not call ListenBrainz itself. Cinder writes a file and Media Ferry carries it, the same way scrobbles work:

```
device  /contents/cinder_liked.conf        object ids   (the real store, meaningless off-device)
        /contents/cinder_loved.tsv         artist ⇥ title   ← Cinder exports on every change
        /contents/cinder_liked_import.tsv  artist ⇥ title   → likesync writes, Cinder consumes
        /contents/MUSIC/Liked Songs.m3u8   the playable list on the device
listenbrainz  feedback score 1 (get-feedback / recording-feedback)
musicbee an exported playlist (and optionally file-tag ratings)
```

## Setting it up

1. **ListenBrainz**: paste your user token (listenbrainz.org ▸ Settings ▸ User token) into **Settings ▸ Accounts ▸ ListenBrainz** (or press `l`).
2. **MusicBee** (Windows only): export a Loved/Liked playlist as `.m3u` into the playlists folder.
3. **The device**: nothing to configure. `Liked Songs.m3u8` works on any Cinder build; the hearts on the device update only on a build that has the liked-import.

**Sync library** syncs the likes of every kind of player, after the music is on it. Turn that off in Settings ▸ Sync ▸ *Likes*; **5 Likes** does it by itself.

## Why it keeps state

A three-way set comparison cannot tell "just loved over here" from "just unliked over there". So the likes sync keeps a snapshot of each source (`.likesync/state.json`) and diffs each source against **its own** previous snapshot. The device snapshot is keyed `device:<serial>`. The rules that follow:

- **The first run is additive:** the union of all three. Nothing is removed. (ListenBrainz starts with no history, so what it already has loved is only added.)
- **A source that is not available contributes nothing.** An unplugged Walkman or a ListenBrainz outage is not evidence that anything was unliked.
- **While an import is pending** (Cinder has not merged it yet), the device is additive-only. Its export still shows the pre-push list, and treating that as removals would push the difference back out as unloves.
- **On a Walkman, only a song that is still there can be unliked.** Cinder's import keeps only the songs it finds, so its list lacks the likes that are not on the Walkman. A song missing from the list counts as unliked only when the file that was liked at the last likes sync is still on the Walkman: not when a sync took it off or swapped it for another copy. The files are remembered in `.likesync/state.json` (`ipod_files`, shared with iPods). So a like sent from elsewhere can be taken off on the Walkman once a likes sync has seen it there, and the first sync after an update from a version without this unlikes nothing from it.
- **Over Wi-Fi the list is a playlist.** On a Walkman with musicOS, Media Ferry writes `Liked Songs.m3u` and reads it back, as on a stock Walkman; there too, only a song that is still on it can be unliked. By cable and over Wi-Fi it is the same list with one snapshot. If the Walkman has Cinder by cable, or another SD card is in, that list gets a snapshot of its own. A list that cannot be read, because the Walkman went away, is not written over. Nor is one that was changed on the Walkman after it was read: the next likes sync takes in the change. The Walkman's own screens only rename or delete a playlist; one that musicOS's web service saved, with the Walkman's full paths in it, is read too. Reading the likes lists every file on the Walkman first, which takes 20 seconds or more on a full card. For ten minutes after that the same list is used again, unless the free space or the top folder shows a change. A song then only counts as unliked after the Walkman was asked whether its file is still there.
- **No list, no unlikes.** If Cinder has not written `cinder_loved.tsv`, or it cannot be read, the device only adds. An empty list means that everything was unliked.
- **A conflict keeps the like** by default (`conflict: liked`): losing a hand-curated like to an ambiguity is worse than keeping one you meant to drop. `conflict: latest` does the opposite.

## Matching

Everything is keyed on `artist + title`, normalised: case, curly punctuation, `feat.` credits and re-issue suffixes (`- Remastered 2009`, `(2021 Mix)`, `(Deluxe Edition)`) fold away. Anything that marks a *different recording* (live, remix, acoustic, demo) stays distinct.

## What it writes

| File | When |
|---|---|
| `<device>\MUSIC\Liked Songs.m3u8` | always, per player drive, listing only that drive's tracks |
| `<device>\cinder_liked_import.tsv` | when `device_import` is on (internal volume only) |
| `<playlists>\Liked Songs.m3u8` | when `musicbee_export_playlist` is on |
| ListenBrainz | `recording-feedback` score 1 / 0, one call per change. A love needs a MusicBrainz match (`metadata/lookup`); a track with no match is remembered in the likes state and tried again after 30 days, not every run (each try is a lookup). |

Other players differ:

- **Android Walkman:** `Liked Songs.m3u8` in `Music/`. Hearts inside W. Music live in Sony's private database and are not written.
- **Stock Walkman:** likes round-trip through `MUSIC/Liked Songs.m3u` (a playlist, not a bookmark heart). A missing file does not unlike anything, and neither does a file that still matches the last write.

## On a Cinder Walkman

Cinder's import (`likes.rs`) replaces the liked set with the resolved rows and renames the file to `.tsv.done`. It refuses a file with no `# artist` header, or one whose rows resolve to nothing; in both cases the file stays for the next boot. An empty file *with* the header is honoured: it means "everything was unliked".

## On an iPod

On an iPod (RepriseOS, Apple firmware or RockWheel) a like is a **5-star rating**: the firmware has no like button, and 4 stars or fewer is not a like.

- Rate a track 5 stars in Now Playing to like it; lower the rating to unlike it.
- The likes sync reads the ratings the iPod will have after its next sync (including a `Play Counts` file it has not merged yet).
- Tracks liked elsewhere are set to 5 stars, overwriting a lower rating. The old rating is remembered and put back if the track is unliked later.
- A 5-star rating you gave on the iPod is never cleared by an unlike made elsewhere (the log says so).
- New ratings reach the iPod with the next iTunesDB write: **Sync library** runs the likes sync just before writing the iTunesDB, and **5 Likes ▸ apply** rewrites it straight after.
- Only lowering the stars of a file that had 5 unlikes a track. One that a sync takes off, or swaps for another copy of the song, stays liked: a new file starts with no stars. The files that had 5 stars are remembered in `.likesync/state.json` (`ipod_files`). The first sync after an update from a version without it unlikes nothing from the iPod.
- `Liked Songs.m3u8` is still written as a playlist to browse. It lists the liked tracks on the iPod; it copies none unless *liked songs always on* (`L` in Choose music) is on for that iPod.

**On RockWheel:** there is no iTunesDB, so ratings live in RockWheel's own library database (`/.rockbox/database_idx.tcd`, 0–10 half stars; 10 is 5 stars). The likes sync reads them from there (`ipod::tagcache`) and writes 5-star likes straight back, at once, as the firmware itself marks a change. The same rules as above apply. The ratings it raised are remembered in `.walkman-sync/rockwheel_likes.json`, and a copy of the database from before each write is kept in `.walkman-sync/rockwheel/database_idx.tcd.prev`. RockWheel picks the new ratings up when it leaves USB mode. `Liked Songs.m3u8` goes to `/Music`. On-The-Go likes do not apply.

**On-The-Go as a like button:** set `"ipod_on_the_go_likes": true` on the device in `sync.json`. Tracks you add to On-The-Go (hold the center button) are rated 5 stars, and so liked, on the next sync, and On-The-Go is then cleared. With it off (the default), On-The-Go is kept, and each iTunesDB rewrite points it at the same songs again: its file lists tracks by position, which a rewrite changes.
