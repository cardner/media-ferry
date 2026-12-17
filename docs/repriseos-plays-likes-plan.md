# Plan: RepriseOS plays, scrobbles and likes ↔ ListenBrainz

Status: **phase 1 implemented** (2026-12-08, uncommitted on `ipod-itunesdb`), unit-tested, not tried
on hardware. What landed: `Listen::media_player` (fallback "Sony Walkman"); `likes::log_client`,
`log_time_zone_unknown` and `log_media_player`; `submit_scrobbles` takes the player label; an iPod-specific
`sync::missing_scrobble_message(&AppConfig)`; tests for listing the iPod log and round-tripping a
RepriseOS log; README.

**Phase 2 (§4) implemented** the same day, unit-tested, not tried on hardware: `ListenBrainz::recording_counts`
(top-1000 all-time stats, 204 = none yet) and `listens_since` (pages back with `max_ts`, 3 pages on
the first pull, 10 after); `src/ipod/remote.rs` (matching, `PlaysSource`); a `remote_plays` cache
table by track id (a separate table, not new columns, so `Cache::put` is unchanged) plus a
`remote_newest_listen` meta key; `sync_db` step 3b and the max in the track build; the per-device
`ipod_listenbrainz_plays` setting (default on). Differences from §4: no MusicBrainz-id tag matching
(tags would have to be re-read); stats rows with nothing to match are counted as unmatched in the
log. **§4b implemented** the same day, unit-tested, not tried on hardware: `src/ipod/scrobble.rs`, called
from the Play Counts merge when `ipod_listenbrainz_plays` is on. Differences from §4b: "ListenBrainz
match" means the track has a stored `remote_plays` row (from the previous pull), and the iPod's own
tags supply artist/title (no MBID is kept from the match). Uploaded iPod rows are copied to
`.walkman-sync/scrobbled.log` and deleted after each successful iTunesDB write, because the upload
removes them from `/.scrobbler.log` and the subtraction would otherwise miss them. The write time is
the `last_db_write` cache meta key.

**Phase 3 (§5) implemented** the same day, unit-tested, not tried on hardware: `src/ipod/ratings.rs`
(`read`, `queue_likes`, `apply_intents`), an iPod branch in `likes::gather`, `write_ipod_ratings` in
`apply_plan`, `sync::sync_library_with` (the TUI's Sync runs the likes sync just before the iPod
database write), plus README. Differences from §5: new ratings are **queued** in a `rating_intents`
table and applied by `sync_db` right after the `Play Counts` merge, not written into the cache
directly, because `Play Counts` carries the device's rating and the merge would overwrite a like
written earlier. `rating_before_like` is a `liked_by_sync` table (id → earlier rating), not a
column. iPod track keys are matched to existing like keys by primary artist when the exact key
differs. The device snapshot is the set of 5-star tracks after the queued ratings.

**Phase 4 (§6), On-The-Go half implemented** the same day, unit-tested, not tried on hardware:
`src/ipod/otg.rs` reads `OTGPlaylistInfo` and `OTGPlaylistInfo_<n>` (`mhpo` header, u32 track-list
index per entry, per libgpod). Every iTunesDB write now handles them: with the per-device
`ipod_on_the_go_likes` (default **off**) their tracks are rated 5 stars (treated as rated on the
iPod, so an unlike elsewhere does not clear them) and the files are deleted; with it off the files
are rewritten for the new track order. Before this, a rewrite that reordered tracks left
On-The-Go pointing at other songs. The likes sync counts pending On-The-Go tracks as 5 stars when
the setting is on.

**Phase 4, `playback-v3.tsv` half not done.** §6 said it would count Rockbox-only plays, but the
report is written by RepriseOS's Playback Log, so it only holds RepriseOS plays. What remains is
exact matching by `persistent_id` (if it equals our `dbid`) and scrobbling for users who chose the
Detailed format without the Scrobbler one. Not worth it until one of those is shown to matter.

Goal: the iPod (RepriseOS or stock Apple firmware, dual-booting Rockbox) takes part in the same
play and like tracking the Walkman already does:

1. plays made on the iPod go up to ListenBrainz as listens;
2. play counts from ListenBrainz come down into the iTunesDB, so the iPod shows plays made
   elsewhere (Walkman, desktop, Rockbox);
3. likes go both ways, with the iPod as one more likes source.

---

## 1. What RepriseOS records

Sources: `RepriseOS/extensions` (`extensions/playback-log` README and `main.c`, `main` branch),
repriseos.com/extensions/playback-log (v0.3.0, beta, needs RepriseOS ≥ 0.5.2), and
morgenman/RepriseOS-Sync-Tool (`ipodsync/playcounts.py`, `sync.py`, `ROADMAP.md`).

| Source | Written by | What it holds | Use |
|---|---|---|---|
| `iPod_Control/iTunes/Play Counts` | Apple firmware (always) | Per track, in iTunesDB order: play count delta, last played, bookmark, **rating 0–100** (or "unchanged"), skips, last skipped. No per-play times. | Already merged into `.walkman-sync/ipod.sqlite` by `ipod::sync_db` and then deleted (`src/ipod/mod.rs:414`, `:690`). |
| `/.scrobbler.log` | **Playback Log** extension (opt-in) | Audioscrobbler 1.1: `artist album title track length L/S start_utc`, 7 fields, no MBID. Header `#AUDIOSCROBBLER/1.1`, `#TZ/UTC`, `#CLIENT/RepriseOS`. `L` = more than half the track or 4 minutes, on tracks over 30 s. | One row per play, with its time. **This is the listen source.** |
| `/playback-v3.tsv` (or `-XXXXXXXX.tsv` / `.csv`) | Playback Log, "Detailed" format | One row per play: `start_utc`, `end_utc`, `utc_offset`, `listened_ms`, `ended`, `apple` (did the iPod's own counter move), tags, `rating`, `play_count`, `persistent_id`. | Optional. Not needed for phases 1–3. |

Rockbox writes the **same** `/.scrobbler.log` (same 1.1 format, its own `#CLIENT` header). Both
firmwares append to one file, so plays from either boot end up in the same log.

**Likes:** RepriseOS has no like, love or heart feature, and none of the ~40 catalog extensions
adds one. The only per-track opinion the device keeps is the Apple **star rating** (0–100 in steps
of 20). It is set from Now Playing and comes back through `Play Counts`. Ratings are how likes
will work (§5).

The sync tool does not scrobble ("deferred" in its ROADMAP). Nobody has written an uploader for us
to copy.

---

## 2. What the app already does

- `likes::upload_scrobbles` reads `.scrobbler.log` / `scrobble.logs` at each volume root
  (`sync::list_scrobble_files`), sends `L` rows to ListenBrainz in batches of 100, and removes the
  rows it sent from the log. The parser takes 7 or 8 fields, so RepriseOS rows parse as they are.
- `walkman::volume_root` already resolves an iPod music path to the volume root, and
  `tui::action_enabled` already allows "scrobbles" on an iPod. **Uploading the RepriseOS log may
  already work.** Phase 1 confirms it and fixes what is wrong.
- `ipod::sync_db` adds `Play Counts` to the cache (`playcount`, `skipcount`, `rating`,
  `last_played`, …) and writes those values into the next iTunesDB.
- Likes: `likes::gather` builds one `SourceView` per source (device TSV / stock playlist, MusicBee,
  ListenBrainz feedback). `build_plan` uses each source's snapshot to tell an unlike from "never
  seen". `apply_plan` writes `Music/Liked Songs.m3u8`, which the iTunesDB step turns into a
  playlist.

---

## 3. Phase 1: iPod plays → ListenBrainz (small)

1. **Make sure the iPod log is found.** Add a test: an iPod volume with `iPod_Control/` and
   `/.scrobbler.log` is listed by `list_scrobble_files`. Also check a RepriseOS header + row
   (7 fields, `#TZ/UTC`) round-trips through `parse_scrobbler_log` / `scrobble_log_body` with the
   header unchanged.
2. **Name the player.** `listen_json` hard-codes `media_player: "Sony Walkman"`
   (`src/listenbrainz.rs:290`). Add `media_player` to `Listen` and fill it from the log header's
   `#CLIENT/` line: `RepriseOS` → "iPod (RepriseOS)", `Rockbox …` → "iPod (Rockbox)", otherwise
   the device kind. Since both firmwares share one file and only the first writer's header is
   kept, the label is a best guess. Add a short code comment saying so.
3. **Timezone.** RepriseOS writes `#TZ/UTC`. Rockbox writes `#TZ/UNKNOWN` and local time when its
   clock is set to local time. Today we treat every timestamp as UTC. Keep that, but when the header
   says `UNKNOWN`, log a one-line warning in the upload log. Do not try to correct the times.
4. **Missing log message.** When the device is an iPod and there is no log, replace "No scrobble
   log on the Walkman." with: *Install the Playback Log extension (Settings ▸ Playback Log ▸
   Format: Scrobbler) or enable Rockbox's scrobbler.*
5. README: an iPod scrobbling section.

Listens built from `Play Counts` (for iPods without Playback Log) come in phase 2b, because they
need the ListenBrainz match from phase 2.

Done when an iPod with a RepriseOS log uploads its `L` rows, keeps its `S` rows, and the
listens show "iPod (RepriseOS)" on ListenBrainz.

---

## 4. Phase 2: ListenBrainz play counts → iTunesDB

The iTunesDB counts only plays made in Apple/RepriseOS mode. Rockbox, Walkman and desktop plays
are missing. ListenBrainz already has all of them once they're uploaded.

**Source.** `GET /1/stats/user/{user}/recordings?range=all_time&count=…&offset=…` returns
`artist_name`, `track_name`, `release_name`, `recording_mbid` and `listen_count`, paged. Stats are
recomputed about once a day, so a play shows up on the iPod a sync or two after it is uploaded.
Check the page size and that `all_time` covers the whole history before relying on it. If it
doesn't, fall back to paging `/1/user/{user}/listens` with `min_ts` from a saved high-water mark
and keeping our own per-track tally (more calls, but always current).

**Never double-count.** Keep the device's own tally and the ListenBrainz figure apart and take the
larger:

- Cache migration (`src/ipod/cache.rs`): add `lb_playcount INTEGER DEFAULT 0` and
  `lb_last_played INTEGER DEFAULT 0` with `ALTER TABLE … ADD COLUMN` when they are missing.
- `row.playcount` keeps adding up `Play Counts` exactly as it does now.
- When building tracks (`src/ipod/mod.rs:569`): `t.playcount = max(r.playcount, r.lb_playcount)`,
  `t.last_played = max(r.last_played, r.lb_last_played)`.

`max` is idempotent: running the pull twice, or uploading a play that `Play Counts` already
counted, never inflates the number. The cost: a track played 3× on RepriseOS (before upload) and
5× elsewhere shows 5 until the 3 are uploaded and the stats refresh, then 8.

**Matching** stats rows to cache rows:
1. `recording_mbid` against the file's MusicBrainz recording id tag, if `ipod::tags` reads it
   (add it if not: `MUSICBRAINZ_TRACKID` / `----:com.apple.iTunes:MusicBrainz Track Id`);
2. otherwise `likes::track_key(artist, title)`, using `release_name` vs album to choose when
   several files share the key; if still tied, give the count to all of them.

**Where it runs.** A new step in `sync::write_ipod_database`, before `ipod::sync_db`, when a
ListenBrainz token is set and a new `ipod_pull_playcounts` setting (default on) allows it. It writes
only the `lb_*` columns. A failed or offline pull leaves the old values and logs one line.
`--dry-run` reports how many tracks would change.

Walkman targets have no play-count database, so this phase is iPod only.

### 4b. `Play Counts` → listens, for tracks ListenBrainz knows (decided §7, Q1)

Plays counted in `Play Counts` become listens **only for tracks that match a ListenBrainz stats
row** (the phase 2 match: MBID, or `track_key` + album). The match supplies the recording MBID and
the canonical artist/title for the listen. Other tracks still add to the iPod's count but are not
scrobbled.

This has to happen inside `ipod::sync_db` step 1, because that step deletes `Play Counts` once it
has merged it:

1. For each entry with `plays > 0` whose cache row has a ListenBrainz match, read `/.scrobbler.log`
   and count the `L` rows for the same track since the previous iTunesDB sync (new cache meta key
   `last_db_sync`). Those plays are already logged by Playback Log or Rockbox.
2. Synthesize `plays − already_logged` listens (never fewer than 0):
   - the newest is at `last_played`, which is exact;
   - earlier ones go back to back before it, one track length apart, and are never earlier than
     `last_db_sync`. If they don't fit, drop the oldest and log how many were dropped.
3. **Append** them to `/.scrobbler.log` as normal 8-field `L` rows carrying the MBID, creating the
   file with a `#CLIENT/walkman-sync (Play Counts)` header if it doesn't exist. The existing uploader
   then sends them and removes them like any other row. No second upload path is needed, and a
   failed upload keeps them on the device for next time.
4. Not in dry-run. Report "N plays from Play Counts queued as scrobbles (M approximate times)".

The approximate times only matter when a track was played more than once between syncs. Say so in
the README.

---

## 5. Phase 3: likes ↔ star ratings

The iPod becomes a likes source that reads and writes star ratings.

**Read (device → likes).** In `likes::gather`, when the device kind is `ipod`:
- open `.walkman-sync/ipod.sqlite` (read-only) and, if a `Play Counts` file is still waiting,
  apply its ratings in memory first, so a rating changed since the last iTunesDB sync is not
  missed;
- the device view is every row with `rating == 100` (**5 stars only**; decided §7, Q2, so there
  is no setting), keyed with `track_key` from the cached tags;
- snapshot key `ipod:<guid>`. As with the stock-firmware playlist, a track that drops below the
  threshold since the last snapshot is an **unlike**, and one that was never above it is not.

**Write (likes → device).** In `apply_plan`, for an iPod:
- liked and below 5 stars → set `rating = 100` in the cache, **overwriting any lower rating**
  (decided §7, Q4). Remember the old value in a `rating_before_like` column;
- unliked and at 5 stars → restore `rating_before_like` (0 if there was none), but only when *we*
  raised it. A 5-star rating the user gave by hand is never cleared because of an unlike made
  somewhere else; it is reported instead;
- then save the snapshot. The new ratings reach the device on the next iTunesDB write.

**When it runs** (decided §7, Q3), in both cases followed by an iTunesDB write:
- **Inside "Sync library"**: for an iPod, `sync_library` runs the likes sync after copying and
  before `write_ipod_database`, so a single iTunesDB write carries files, play counts and ratings.
  Skip it when no likes source is set up.
- **Manually from the existing Likes menu item**: on an iPod, after `apply_plan` it calls
  `sync::write_ipod_database` itself, so the new ratings show on the device without a full
  library sync.
- `Liked Songs.m3u8` stays as it is: a playlist to browse, read-only on the device.

**Conflicts** follow the existing `LikesConfig::conflict` setting ("liked" wins by default), so a
rating on the iPod and an unlike on ListenBrainz resolve the same way as every other pair of
sources.

**ListenBrainz loves** already flow through the existing ListenBrainz source. Nothing new is
needed beyond adding the iPod source.

---

## 6. Phase 4 (optional): detailed report and On-The-Go

- **`playback-v3.tsv`**: its `persistent_id` should match the iTunesDB `dbid` (check on hardware).
  That would let us match plays to files exactly, and use the `apple` column to count Rockbox-only
  plays into `row.playcount` without waiting for ListenBrainz stats. Worth doing only if phase 2's
  lag bothers anyone.
- **On-The-Go as a "like" button**: Apple firmware saves the OTG list to
  `iPod_Control/iTunes/OTGPlaylistInfo` (format per libgpod). Adding a track to On-The-Go could count
  as a like, which is quicker than rating it. Not implemented in ipodsync either; parse it, add the
  tracks as likes (additive only), then clear it.

---

## 7. Decisions (2026-12-08)

1. **Play Counts as listens:** yes, for tracks that match a ListenBrainz play-count row, with
   Playback Log/Rockbox rows subtracted so no play is sent twice (§4b).
2. **Like threshold:** 5 stars only.
3. **When likes run:** inside "Sync library" just before the iTunesDB write, and from the existing
   Likes menu item, which then rewrites the iTunesDB itself (§5).
4. **Ratings:** a like made elsewhere sets 5 stars on the iPod, overwriting a lower rating. The old
   rating comes back if the track is unliked.

## 8. Verify on hardware

- RepriseOS Playback Log and Rockbox both appending to `/.scrobbler.log`, header as written above.
- A rating set in RepriseOS Now Playing shows up in `Play Counts` (rating field not `0xFFFFFFFF`).
- A rating we write into the iTunesDB shows on the device after a sync.
- Whether the firmware writes the current rating in every `Play Counts` entry or `0xFFFFFFFF` when
  unchanged. Either works with queued ratings; the second also keeps the iPod view right when the
  cache is stale.
- `Play Counts` last-played times are taken as UTC (Mac epoch minus 2082844800). libgpod treats
  iPod times as local time; compare a queued row with the Playback Log row for the same play, and
  shift by the UTC offset if they differ.
- Plays queued from `Play Counts` and Playback Log rows for the same play are not both uploaded.
- On-The-Go: the firmware writes `OTGPlaylistInfo` in the libgpod layout, entry indices follow
  the iTunesDB track list, and after a sync On-The-Go still shows the same songs (setting off) or
  is empty with those songs at 5 stars (setting on).
- `persistent_id` in `playback-v3.tsv` equals the track's iTunesDB `dbid` (phase 4 only).

## 9. Files touched

`src/likes.rs` (iPod source, rating writes, scrobble label), `src/listenbrainz.rs`
(`media_player`, stats pull), `src/ipod/cache.rs` (`lb_playcount`, `lb_last_played`, `rating_before_like`, `last_db_sync`
meta + migration), `src/ipod/mod.rs`
(max of counts, pending Play Counts reader for likes), `src/ipod/tags.rs` (MB recording id),
`src/sync.rs` (pull step, likes before the iTunesDB write, iPod log message), `src/tui.rs` (Likes
menu rewrites the iTunesDB on an iPod), `src/walkman.rs` (`ipod_pull_playcounts`), README, tests in each.
