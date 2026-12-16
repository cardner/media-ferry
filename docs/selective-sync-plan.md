# Selective sync: choose tracks, artists, albums and playlists per player

Status: Phase 1 built (selection in `sync.json`, resolver in `src/selection.rs`, plan
integration, iPod sweep of app-copied files, expected removals exempt from the iPod guard).
Phase 2 built (keyboard-first picker in `src/picker.rs` on dashboard key 4 and in Settings,
music summary on the dashboard, typed "yes" for syncs removing over 10 % of the player).
Phase 3 built: remote playlist cache (`.sony-sync/remote_playlists.json`, `playlists::RemoteCache`),
Navidrome/AudioMuse playlists in the picker with `p` to pull, selection-aware playlist plans that
remove left-out playlists even when their source is unreachable, chosen Navidrome playlists written
to every Walkman kind with their tracks. Decided for open question 4: Cinder keeps its AudioMuse
import; Navidrome playlists are written as `.m3u8` when chosen. Phase 4 built: `c` on the Devices
screen copies another player's chosen music to the active one (cards show each player's music),
rules are tidied on save, `L` keeps liked songs on a player (`selection.likes`), and the catalog
reads album artist, genre and year (filled on `I`) for `genre:` / `year:` / `artist:` filters and
the Albums view. Covers what the engine (`src/sync.rs`, `src/playlists.rs`,
`src/catalog.rs`, `src/walkman.rs`) and the TUI (`src/tui.rs`) need so a user can pick
exactly what goes on each player, from the library and from playlist sources (library
`.m3u8` folder, Navidrome, AudioMuse).

---

## 1. What exists today

How a sync decides what to copy (`build_library_plan`, `src/sync.rs:789`):

| mechanism | scope | granularity | where set |
|---|---|---|---|
| whole library | per player | every top-level folder ("artist") that fits the budget, alphabetically | default |
| `excluded_albums` | **global** (all players) | top-level folder names (despite the name) | Settings, free text |
| `sample_gb` / `sample_seed` | per player | random whole albums (a file's parent folder) | `sync.json` only |
| playlist tracks | per player, **iPod only** | tracks named by library / device playlists are added even when their folder is excluded (`add_playlist_tracks`) | automatic |
| `internal_max_gb` / `sd_max_gb` | per player | budget cap; folders that don't fit are skipped whole | Settings |
| `keep_existing` | per player | never remove | `sync.json` only |

Playlists:

* **iPod and stock Walkman** — `playlists::plan_device` plans library playlists, AudioMuse
  mixes and Navidrome playlists together, with an ownership record
  (`.walkman-sync/playlists.json`). Every playlist with at least one track in the library is
  written; there is no way to leave one out.
* **Cinder / Android** — `write_playlist_files` writes library playlists, trimmed to the tracks
  being synced. Playlist tracks are *not* pulled in, so a playlist whose folders are excluded
  ends up empty or short. Navidrome is not offered on these kinds.

Data available for a picker:

* `catalog.sqlite` `files` has `rel`, `size`, `artist`, `title`, `album`, `track_no`, `suffix`,
  `content_key` per source file. **No album artist, genre or year.** (`album_artist` exists only
  in the iPod tag cache, `src/ipod/cache.rs`.)
* `likes::LibraryIndex` already loads every source row into memory with artist/title/folder
  lookups; Navidrome and AudioMuse sources resolve to library files through it.
* Remote playlist lists (Navidrome, AudioMuse) are **not cached on the computer**. "As last pulled"
  in the Playlists screen means "the files this app wrote to the iPod".

The TUI is ratatui/crossterm: a `Screen` enum, one `handle_*`/`draw_*` pair per screen, a
`Prompt` overlay for text input, keyboard only. Hotkeys `4`, `7`, `8` are free.

### Gaps that matter for this feature

1. **Nothing below a top-level folder can be chosen**, and the one exclusion list is shared by
   every player.
2. **iPod files are never swept.** `collect_stale_files` skips anything in the `Fnn/` short
   layout ("may be Finder's"). Today that is harmless because only playlist-pulled or newly-
   excluded tracks would be removed; with selective sync, *deselecting music on an iPod would do
   nothing*. Removal needs an ownership record of the files this app copied.
3. **The iPod's 10 % drop guard** (`write_ipod_database` refuses to drop >10 % of known tracks)
   will block any meaningful narrowing of a selection.
4. **Playlist pull-in is iPod-only**; selecting a playlist must pull its tracks on every kind.
5. **No offline list of Navidrome/AudioMuse playlists** to pick from.

---

## 2. Model

### 2.1 Selection, per player

Add to `DeviceProfile` (`src/walkman.rs`), omitted from `sync.json` while default:

```jsonc
"selection": {
  "mode": "all",            // "all": library minus excludes (today's behaviour)
                            // "chosen": only what `include` names
  "include": [
    { "artist":   "Radiohead" },
    { "album":    "Boards of Canada/Geogaddi" },
    { "track":    "Bjork/Post/03 Hyperballad.flac", "key": "flac-9f…" },
    { "playlist": "library", "name": "Road Trip" },
    { "playlist": "navidrome", "id": "a1b2c3", "name": "Late" },
    { "playlist": "audiomuse", "name": "Focus" }
  ],
  "exclude": [
    { "album": "Radiohead/Kid A Mnemonic" },
    { "track": "Radiohead/OK Computer/12 The Tourist.flac" }
  ]
}
```

* Rules are **live**: `{artist}` picks up a newly added album; `{playlist}` follows the
  playlist as it changes at its source.
* `mode: all` + `exclude` replaces the per-player use of `excluded_albums`. The global
  `excluded_albums` stays as a library-wide filter applied before any selection (e.g. "never sync
  Audiobooks"), so no migration is forced.
* `include` in `mode: all` is meaningful only to override an `exclude` higher up (exclude an
  artist, include one album of it).

### 2.2 Identity: what "artist" and "album" mean

Two candidates:

| | folder keys (recommended for v1) | tag keys |
|---|---|---|
| artist | top-level folder (what `resolve_source_folders` and `excluded_albums` already use) | album artist tag, else artist |
| album | a file's parent folder (what `add_album_sample` already uses) | (album artist, album) |
| robust to tag edits | yes | no |
| works for a flat or "Compilations/" layout | poorly | yes |
| needs catalog changes | no | `album_artist` column + re-read of tags |

Recommendation: **store folder keys**, display tag names (most common `artist`/`album` in the
folder, from the catalog). That keeps rules consistent with the exclusion list and the sample,
and needs no re-index. Tag grouping can come later as a browse view whose selections are still
stored as the folders/tracks they resolve to (or as a new `{tag_artist}` rule).

Track rules store the folded rel path **and** the content key, so a file moved or renamed in the
library is found again by key (the catalog has `files_key`); a rule that resolves to nothing is
reported, not silently dropped.

Playlist rules store `origin` + the planner's `name_key` (and Navidrome's id, since names can
change), so they line up with the duplicate rules in `src/playlists.rs`.

### 2.3 Resolution and precedence

New module `src/selection.rs`:

```rust
pub struct Selection { mode: Mode, include: Vec<Rule>, exclude: Vec<Rule> }
pub enum Rule { Artist(String), Album(String), Track { rel: String, key: String },
                Playlist { origin: Origin, id: String, name: String } }

pub struct Resolved {
    pub files: Vec<FileEntry>,                 // in budget priority order
    pub why: HashMap<String, Reason>,          // folded rel -> the rule that chose it
    pub playlists: HashSet<(Origin, String)>,  // playlists to write
    pub unresolved: Vec<Rule>,                 // rules that matched nothing
}
pub fn resolve(sel: &Selection, lib: &LibraryTree, playlists: &[Source]) -> Resolved
```

Precedence, most specific wins; on a tie, exclude wins:

1. track include/exclude
2. playlist include — its tracks are forced in even past an artist/album exclude, as
   `add_playlist_tracks` already does on the iPod, so no playlist points at a missing file
3. album include/exclude
4. artist include/exclude
5. mode default (`all` → in, `chosen` → out)

Budget: fill in that priority order (tracks, playlists, albums, artists, then the rest in `all`
mode) and report every rule cut by the budget, instead of today's silent per-folder skip.

`sample_gb` applies only to the "rest of library" bucket in `mode: all`; it is ignored in
`chosen` mode (say so in Settings).

---

## 3. Engine changes

### 3.1 Library tree for browsing — `src/catalog.rs`, new `LibraryTree`

* Build once per screen visit from `files_for(KIND_SOURCE, …)` (audio only): artist folder →
  album folder → tracks, with track counts, total size, display names (most common tag value).
  ~50k rows is a few MB in memory; build on the worker thread used by `Loading`.
* Share with `LibraryIndex` where possible (same rows, same audio filter).
* Optional, later: add `album_artist`, `genre`, `year` columns (schema `ALTER TABLE … ADD
  COLUMN`, filled during normal enrich; existing rows get them on the next tag read). Do not
  force a whole-library re-read over SMB.

### 3.2 Planning — `build_library_plan`

* After `excluded_albums`, branch on the active profile's selection:
  * `mode: all` with no rules → today's code path, unchanged.
  * otherwise → `selection::resolve`, then put the result into `plan.desired_files` /
    `plan.extra_files` the way `add_album_sample` does (`build_copy_jobs` already copies
    `extra_files`, and stale detection already uses `desired_files`).
* Generalise `add_playlist_tracks` to every device kind, fed from the selected playlists.
* Library playlists written by `write_playlist_files`: only selected ones in `chosen` mode; in
  `all` mode, all except excluded ones.
* Keep the `why` map on `LibraryPlan` so Preview can say "added by: album Geogaddi" /
  "removed: no longer selected".

### 3.3 Playlist sources — `src/playlists.rs`, `src/navidrome.rs`, `src/audiomuse.rs`

* **Cache remote lists** on the computer (`.sony-sync/remote_playlists.json`: origin, id, name,
  track list as library rels, fetched_at) on every pull, so the picker works offline and shows
  "as of 2 days ago". `p` in the picker refreshes.
* Filter `Source`s by the selection before `plan_device`. A playlist that is deselected but
  still exists at its source must be **removed** from the device: today removal only happens
  when "the source no longer has it", so add a `deselected` set to the plan input rather than
  dropping the playlist from the source (which would read as "source not read").
* Navidrome/AudioMuse playlists on Cinder/Android: write them as `.m3u8` through
  `write_playlist_files` (Cinder keeps its import path for AudioMuse; Navidrome rows stay with
  listen_pull unless the user selects them here). Decide per kind — see open questions.

### 3.4 Removal and safety

* **Ownership of copied files.** Record every file this app copies to a player (iPod: a
  `copied_by_app` flag or table in `.walkman-sync/ipod.sqlite`; others: the existing dest
  `Manifest`). `collect_stale_files` may then sweep `Fnn/` files the app owns and are no longer
  desired, while still never touching Finder's.
* **Shrink guard.** Replace the iPod's blanket 10 % refusal with: Preview shows the drop, Sync
  asks to confirm when the plan removes more than 10 % (or > N GB) of the player's music, and the
  guard only blocks drops the plan didn't intend (catalog/walk failures).
* `keep_existing: true` still wins: deselected music stays, and the picker says so.
* Likes: `Liked Songs` lists only tracks on the device, so deselecting a liked track drops it
  from that playlist, not from ListenBrainz. Optional switch later: "always include liked
  tracks" as an implicit playlist rule.

### 3.5 Config & persistence — `src/walkman.rs`

* `DeviceProfile.selection: Selection` with `#[serde(default, skip_serializing_if = …)]`.
* Normalise on save: drop rules made redundant by a parent (track include under an included
  album), drop an include and exclude of the same item that cancel out.
* "Copy selection from another player" helper for the Devices screen.

---

## 4. UI

### 4.1 Entry points

* Dashboard menu, **Sync** group: `4  Choose music for this player`.
* Settings row: **Music on this player** — `whole library` / `whole library, 3 left out` /
  `chosen: 12 artists, 40 albums, 3 playlists, 18 tracks`. `⏎` opens the picker.
* Dashboard *This sync* panel: one line with the selection summary and the budget it uses.
* Devices card: small "chosen music" badge; action to copy a selection from another player.

### 4.2 The picker (`Screen::Picker`)

```
 CHOOSE MUSIC — iPod · Rockbox                 mode: chosen   (m to switch)
 ┌ Artists ─ Albums ─ Tracks ─ Playlists ─────────────────────────────────┐
 │ / filter: radio                                                        │
 │ [x] Radiohead                          9 albums   121 trk   4.1 GB  ●  │
 │ [~] Radio Dept., The                   3 albums    34 trk   1.0 GB  ◐  │
 │ [ ] Radiolaris                         1 album      8 trk   290 MB     │
 └────────────────────────────────────────────────────────────────────────┘
  Selected 1,204 tracks · 38.2 GB of 64.0 GB  [██████████░░░░░]  +2.1 GB −0.4 GB
  space toggle  ⏎ open  ⌫ up  tab view  / filter  x exclude  v rules  s save  esc back
```

* **Tabs**: Artists → Albums → Tracks drill down (`⏎` into, `⌫` up); each tab also works flat
  (Albums tab without an artist = all albums). Playlists tab grouped by source: Library,
  Navidrome, AudioMuse, each row `42/50 in library`, duplicates the planner would skip shown
  dimmed with what they match.
* **Tri-state boxes** computed from the resolved set, not from the rules: `[x]` all, `[~]` some,
  `[ ]` none, `[-]` explicitly excluded. Space on `[~]` makes it `[x]` and clears child rules
  beneath it (confirm if that discards more than a few).
* **Device column**: `●` on the player, `◐` partly, blank not; `+`/`−` when the next sync
  changes it. Comes from the current `ScanReport` (dest catalog), so no USB walk.
* **Filter** `/`: incremental, matches folder and tag names, folded like `storage::fold_rel`.
  Reuses the prompt cursor logic, drawn inline instead of as an overlay.
* **Budget footer** recomputes on every toggle from the in-memory tree (no I/O); turns amber over
  90 %, red over budget with "N GB won't fit — lowest priority skipped".
* **Rules view** `v`: the raw include/exclude list, with unresolved rules flagged; `d` deletes.
* **Save** `s` writes `sync.json` and runs `refresh_plan` so Preview/This sync update; `esc`
  with unsaved changes asks "Discard changes?" via the existing `Confirm` overlay.
* Performance: render only the visible slice (ratatui `List` + `ListState`); the Tracks tab
  is only flat when filtered.
* Narrow terminals (< 80 cols): drop the size column, then the counts.

### 4.3 Preview and sync output

* Preview (`2`) groups changes by reason: *newly selected*, *deselected*, *playlist pulled in*,
  *over budget*.
* Sync log lists unresolved rules and budget-cut rules up front.

---

## 5. Phases

| # | scope | done when |
|---|---|---|
| 1 | `selection.rs` model + resolver, `DeviceProfile.selection`, plan integration, `why` in Preview, file ownership + sweep on iPod, confirm-instead-of-refuse shrink guard. Editable by hand in `sync.json`. | A hand-written selection syncs exactly that music to each kind, and narrowing it removes the rest (iPod included). |
| 2 | `LibraryTree`, `Screen::Picker` with Artists/Albums/Tracks, filter, budget footer, Settings row, menu `4`, dashboard summary. | Selection can be built and saved without touching JSON. |
| 3 | Playlists: remote list cache, Playlists tab, selection-aware `plan_device` with deselect removal, playlist track pull-in on every kind, Navidrome/AudioMuse `.m3u8` on Cinder/Android if chosen. | Picking a Navidrome playlist on a Walkman puts it and its tracks on the player. |
| 4 | Polish: copy selection between players, "always include likes", optional tag-based browse (`album_artist`/genre/year columns). | — |

Phase 1 alone is useful (power users edit `sync.json`) and de-risks the removal changes before
any UI exists.

## 6. Tests

* `selection::resolve`: precedence table (track > playlist > album > artist > mode, exclude wins
  ties), budget order, unresolved rules, renamed track found by content key.
* `build_library_plan` in `chosen` mode for each kind (stock/cinder/android/ipod), alongside the
  existing `keep_existing` / `excluded_albums` tests in `src/sync.rs`.
* iPod sweep: app-owned `Fnn/` file deselected → stale; Finder-owned `Fnn/` file → kept.
* Playlist planner: deselected-but-present playlist removed; unread source still kept.
* `sync.json` round-trip: default selection not serialised; old files load unchanged.
* TUI: tri-state computation, toggle on partial, filter, dirty-exit confirm (the `tui.rs` test
  module already drives screens without a terminal).

## 7. Open questions

1. **Folder vs tag identity** for artists/albums in v1 (recommendation: folders, tag names shown).
2. Should a selected playlist **override an exclude** (recommended, matches the iPod today) or
   should excludes always win?
3. **Default for new players**: `all` (today) or `chosen` with nothing selected?
4. Navidrome/AudioMuse on **Cinder**: keep the boot-time import path, or write `.m3u8` when the
   user picks a playlist here?
5. Should the global `excluded_albums` eventually move into each player's `exclude` list?
