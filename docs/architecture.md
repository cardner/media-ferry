# How Media Ferry scans and identifies files

The first index is slow if every MP3 is hashed end to end, and the dashboard is slow if every launch walks the Walkman over USB. So the library is indexed once and read from the catalog after that. No AcoustID, and no MP3 hash on the player over USB.

## File identity

- A file is identified by a canonical relative path plus a content key.
- The path key is NFC, `/`-separated and ASCII-lowercased on both Windows and macOS, so a backslash manifest row matches a Mac listing. Display paths keep their original case.
- `flac-` / `flacraw-` / `mp3h-` keys are unchanged from the Python app. Legacy `mp3-` rows stay until the file size changes.
- WAV, AIFF, DSF, DFF and M4A/ALAC/AAC get a header key (`wav-`, `aiff-`, `dsf-`, `dff-`, `m4a-`, `aac-`) that ignores tags and reads at most the first 64 KB of audio. A stored manifest key is kept; the header is read only when that key is empty.

## Enumerate, then enrich

- The walk reads `rel/size/mtime` without opening any audio. Headers are opened only for new or changed source files, and for player files that still have an empty key.
- On a UNC path, mapped drive or other network mount, size alone marks a row unchanged, so SMB timestamps do not re-key an existing library.
- A copy is skipped when the keys match, or when either key is empty and the size matches. Mtime never forces a recopy.
- Enrichment runs in parallel (rayon) on a local source disk, and serially on UNC, other network mounts, ADB and the player over USB.

## A library of several folders

- `library::Library` (`src/library.rs`) is the music folder and `extra_source_dirs`. Ask it for the library's songs, not the catalog: each folder is a `source` volume there, and `Library::rows` makes one list of them.
- A song goes by its path inside its folder, so rules, playlists and player files do not say which folder it is from. `folder` in `FileRow`, `FileEntry` and `likes::Entry` does, and `Library::path` opens it.
- A path in two folders (folded) is the first folder's; `Library::doubles` lists the others.
- `library_problem` and `library_music` want music in every folder, as one that is away would read as deleted.
- Pulled playlists (`remote_playlists.json`) are kept under the first folder, so adding one keeps them.

## When the library is walked

- **Launch** opens from the catalog. The library is walked only if the catalog has none yet. The dashboard asks for `i` once the library index is a day old.
- `i` re-indexes changed folders. Sync, Preview and Cleanup walk first so the copy plan matches the disk.
- **Fast walk:** each library folder's modified time and path are saved in the catalog (`dirs` table). A walk goes one level at a time in parallel (8 at once on a network share) and stats files only in folders whose time changed. Adding, removing or renaming a file or subfolder changes its folder's time; editing a file in place does not, so `I` (re-index whole library) reads every file.
- **Unchanged folders are not listed:** once a walk has saved every folder (`dirs_complete:<volume>` in `meta`), a folder whose time is unchanged is only stat'd: its subfolders come from the saved list. On a 4,000-folder SMB library this took the walk from ~35–50 s to ~2–5 s. Every folder seen is saved, so the list stays complete; one too new to trust, one that could not be listed, and case twins (below) and their parent are saved with time 0, so they are always looked at again.
- **Case twins:** a share can hold two folders whose names differ only in capitals (`CAKE` and `Cake`). They have one folded key.
  - **Told apart** (two file ids): both are read. Of two songs with the same path in each, the index has one, always the same.
  - **Not told apart** (one file id for both names, `take_case_twins` in `src/storage.rs`): a Mac's SMB client ignores case, so both names open one of the two folders. Which one is whichever name was asked for first after its cache ran out, and it was seen to change within a minute. Waiting or reading without the cache does not bring up the other. Windows gives no file id without opening the folder, so twins there count as not told apart.
  - Folders that are not told apart are not read. Their songs stay in the catalog as they were, so scans agree; new ones are not added, and `I` does not read their tags. The names are kept in `meta` (`case_twins:<volume>`).
  - A song on the player from such a folder that the index lacks is not removed, unless the player's selection leaves that folder out (`keep_case_twins` in `src/sync/scan.rs`). A playlist's track there that the index lacks is not looked for on the disk.
  - Indexing the library and Preview name the folders and say how many of their songs are indexed. A sync does too when a copy failed, as a song in the folder not shown cannot be opened. Renaming or merging them on the server ends it at the next scan.
- **An empty library is not believed:** when a walk finds no audio at all, the catalog keeps its rows, and no plan is made (`library_problem` in `src/sync/index.rs`, `build_library_plan` in `src/sync/library_plan.rs`), so Sync and Cleanup remove nothing. A drive that is not mounted often leaves an empty folder behind.
- **Removals are held to the preview:** a run scans again after the yes. If it would remove a file the preview did not list (`unconfirmed_removals`), it stops and shows the new preview.
- A walk is saved whole or not at all (`src/catalog/refresh.rs`), so the next one finds what a failed one missed.
- A folder that cannot be listed (a share refusing a request) keeps its catalog rows instead of reading as deleted.
- **Tags:** besides artist, title, album and track number, the catalog keeps album artist, genre and year (FLAC/Ogg Vorbis comments, MP3 ID3). An older catalog gains the columns on start; `I` fills them in.

## Where a sync may write

- `target::Guard` (`src/storage/target.rs`) is the one check. It refuses a target that is the library or playlist folder, is in one or holds one; is on a network share; or is on the library's own drive without `allow_same_volume`. Paths are compared with links followed and by file id, so the disk decides whether case matters. `adb://`, `mtp://` and `zune://` pass.
- What changes a player takes a `Target`, and only the check makes one: `AppConfig::checked_target` for the folder music goes to, `checked` for another folder on the player. A new step that forgets does not compile, as `storage` writes, copies and removes only through a `Target`. The modules that write with `std::fs` themselves (`ipod`, `playlists`, `podcast::sync`) and the ones that write to a Zune take a `Target` in the functions others call; a new one must too.
- Every step makes its own `Target` just before it writes, and again after something slow, as a drive can be swapped: copies, removals, playlists, likes, podcasts, the iPod database and artwork, AudioMuse files, scrobble logs. It cannot be cloned, and it is not kept for a later step.
- A `Target` writes only on the volume that was checked, so a path planned for another drive, or read from a record on the player, is refused.
- `target_refusal` and `refusal_for` say why not, for what only reads or shows. They are no check before a write.
- Without a folder on a player (none found, or an SD card that is not there) `checked_target` refuses too: paths on it would be ones in the folder the app was started from. The plan is still made and shown, but no sync is offered.
- Saved folders that can never be right are forgotten when the app looks for players (`drop_refused_drives`), and the user is told.
- A folder in the library that holds `.sony-sync-manifest.tsv` was written by a sync. It is left out of the library and pointed out, never deleted.

## What is cataloged

- **Audio only** in the list of songs. Nested album playlists, AppleDouble `._*` files and recycle / `@eaDir` trees are not cataloged. Playlists come from the playlist folder, rewritten onto the music root.
- **Pictures, `artist.nfo` and `album.nfo`** (`storage::is_companion`) have a table of their own, `companions`. The library walk fills it as it lists folders, so an unchanged folder is not listed for them either. A catalog from before the table has every folder listed once (`companions_complete:<volume>` in `meta`).
- A Walkman gets those in the folders of its planned songs and in the folders above them, but not those in the library folder itself (`add_companions` in `src/sync/library_plan.rs`). The music has its room first, then the `.nfo` files, then pictures already on the player. Until the library was walked for them, those on the player are not listed as left over. They have no content key: one is copied again when its size changes. iPods and Zunes get none.
- The player catalog is audio-only too. Sync and Cleanup also list leftover nested sidecars (pictures, `artist.nfo` and `album.nfo` files the plan does not have, `.cue`, other `.nfo`, nested `.m3u8`, `.partial`) for deletion. Root playlists, `cinder_*`, likes and scrobble logs stay.

## When the player is walked

- The player walk is **skipped** when the plugged serial already has a catalog (`volume_for_root(kind, live_path).file_count > 0`). The first plug of a new player always walks.
- It walks on Index player (`w`), Sync, Preview, Cleanup, and `r` after `i` / `w`. After `i` / `w` the report rebuilds from sqlite.
- An SD card and an `adb://` / `mtp://` mount of the same player are different serials.

## What the screens show of the drives

- Screens never ask a drive anything. A thread asks every 2 seconds, when another player is chosen and when a task ends, and `App` keeps the answer (`src/tui/drives.rs`): the folders, free space, label and serial, whether the player is there, an iPod's firmware. A screen draws the last answer.
- That answer is for showing only. A sync asks the drives itself, just before it writes.
- A task has the player to itself. The thread asks nothing while one runs, and a task waits for a question already on its way: a Zune can be open only once.
- While a task runs, a thread of its own reads the free space for the progress screen (`src/tui/space.rs`), and only of a drive: a player over adb or MTP, or a Zune, is left to the task.
- A scan comes with all the screens show of it: the list of changes, the plays and the podcasts are read by the task that scanned (`src/tui/scanned.rs`).
- In tests, a screen that asks a drive panics, and so does taking in a scan (`storage::Drawing`).

## Player id

- FAT/exFAT volumes keep the 8-hex Windows volume serial. macOS reads that serial from the boot sector before falling back to a diskutil UUID.
- On a Mac, `diskutil info` tells a volume's serial and whether it is a card, and takes about 90 ms. One look for players asks it once per volume (`storage::volume::OneLook`). The next look asks again: another player may be there under the same name. Only tasks and the thread that reads the drives ask, never the one that draws.
- `.sony-sync-serial` is written only when missing, and only with that 8-hex id, so an existing `sync.json` device is not replaced.
- `adb-` and `mtp-` ids are left as they are.

## Shared small pieces

`src/util` holds what any part of the app may use. It knows nothing about players or music:

- `atomic`: writes a file whole or not at all: beside the old one, flushed to the disk (on a network share, to the server), then put in its place. Some writers keep their own way: the credentials (`private_file`: only the user may read them), the RockWheel cover inbox (its firmware deletes `.tmp` files), and copies of music (`copy.rs`: large, with progress);
- `clock`: now, a file's date, the calendar. `format`: sizes, rates, times and "5 min ago";
- `http`: every web request starts from `http::agent`, which sets the app's name and the time limits. Podcast addresses go through `podcast::http`, which also decides where a key may be sent.

`src/id3.rs` reads the frames of an MP3's tag for the content keys (`keys.rs`) and the cover art (`art.rs`).

`src/player.rs` has the kinds of player (`PlayerKind`). `sync.json` holds them by name. A name this version does not know, as from a later one, makes that player unreadable: Sync stops and says so, and the file is never saved over. Where every kind needs an answer, `match` on it without `_`, so that a new kind does not compile until it has one.

Several modules fold names before they compare them, each by its own rule (`target::caseless_path`, `storage::fold_rel`, `ipod::tag_key`, `zune::library::letters_and_digits`). They are not duplicates: the rule decides which files count as the same.

## What screens are made of

Every screen is drawn from the same pieces, in `src/ui`, which knows nothing about players or music:

- `text.rs` cuts, pads and wraps words by the columns they take, so Japanese titles and emoji stay in line. No screen counts characters itself.
- `theme.rs` names every colour. Only the artwork (`sprites`, `ferry`, `night`, `rain`, `badge`) mixes its own. The Devices screen keeps the terminal's own background and colours on purpose.
- `widgets.rs` has the page layout, keycaps and key rows, panels, popups, the field to type in, bars and check boxes.

`src/tui.rs` has `App`, the main loop and which screen gets the keys. What a screen shows, the keys it takes and what its tasks lead to are in its own file in `src/tui`:

- `dashboard`, `preview`, `devices`, `likes_screen`, `settings_screen` (with `accounts` and `updates`), `welcome`, `progress` and `text`, a page of lines. `actions` has what the menu does without a screen of its own. Choose music and Podcasts draw themselves (`src/picker.rs`, `src/podcast`); `choose` and `podcasts` open them.
- `task` starts a background task and takes in its result, `confirm` asks for a yes, and `prompt` asks for something typed.
- A row of Settings, what a prompt asks for and a task are enums (`settings::SettingId`, `settings::PromptKind`, `TaskKind`), so a new one does not compile until it has its value and its action.

`src/sync.rs` has the order of a whole sync, and the names the rest of the app uses. `sync_library_with` checks that it may write, then chooses `sync_walkman`, `sync_ipod` or `sync_zune` by the kind of player. The first two share `sync_files`, as those players are drives. On all three, the likes come after the music. The steps are in `src/sync`:

- `index` brings the catalog up to date, `library_plan` chooses the music, and `scan` compares it with the player. `plan` has the types they fill.
- `jobs` makes the list of files to copy, and `diff` counts what would change, for Preview and the dashboard. `preview` says it line by line.
- `copy` copies and removes files on a player that is a drive, and `playlists` writes a Walkman's playlists.
- `ipod` and `zune` have what only those players need.

The iTunesDB of an iPod is written by `ipod::sync_db` (`src/ipod/sync_db.rs`). `index_and_write` lists its steps in order: merge what was played, rated and liked on the device; scan the disk; update the cache; build the new database and its artwork; report and write. Each step is a method of `Run`, which holds the cache and the songs known on the iPod.

What tells that two songs are the same (`song_key`) and the format of `.scrobbler.log` (`scrobble_log`) have files of their own, as likes, ListenBrainz, iPods and Zunes all need them.

What a yes to a sync, a cleanup or new playlists then does is in `src/sync/confirmed.rs`, without any screen. It scans again first, and removes nothing that the preview did not show.

The preview of a sync is there too (`preview`). On an iPod it reads the playlists first, from Navidrome and AudioMuse as well when they are on in Settings, and plans the music for the iPod as it will be with them (`playlists::SyncPlaylists`). A yes then writes those same playlists, so one that changes on its server in between does not make the sync ask again.

ListenBrainz takes seconds to list the loved tracks, so a sync asks for them at its start, on a thread of their own (`likes::AskedLoves`), and uses the answer once the songs are copied. What is on the player is always read when the likes are synced.

What is made from the library's catalog rows, such as the index that matches likes to songs, is kept until a row changes (`Catalog::library_version`). A scan that finds nothing new writes no rows.

The catalog writes accented letters one way (NFC), while a network share may hold a name the other way and not find it by ours. So a library file named by the catalog is opened by `storage::on_disk`, which gives the path as its disk spells it. It asks the disk, so it is called just before a file is read, not while planning.

## What the tests cover

All without live hardware or live servers:

- two serials: player walk skipped vs required;
- `mp3h-` stability across an ID3-only change; enumerate-only vs enrich;
- nested `sync.json` migration;
- `--install-shortcut` IconLocation and macOS `.command` paths (in temp dirs);
- case twins on a share, with a stand-in for a Mac's view of it (`storage::stand_in`): scans and plans agree whichever folder is shown;
- audio-only walks that skip cover art, nested playlists and AppleDouble files while marking leftover player sidecars stale;
- the credentials file (round trip, `0600` on macOS/Linux, first-run import only, never saved over when damaged, a saved secret only sent to its saved server, the old file's removal);
- the secret stores (`src/secrets.rs`): moves between the file, a keychain kept in memory and a stand-in for 1Password's `op` (`tests/fake_op.py`, needs `python3`), with refusals, hangs and lost items. Tests never touch the real ones;
- `.env` setting account variables only;
- ListenBrainz listen payloads and feedback parsing, and scrobble batching that keeps unsent rows;
- a confirmed sync or cleanup: it stops when it would remove a file the preview did not show, or when the library is gone;
- likes: what counts as an unlike on each kind of player, and a whole Walkman sync with them (`tests/walkman_likes.rs`);
- what a sync does today, written down whole, for a Cinder, stock and Android Walkman, an iPod with Apple's software and one with RockWheel, and a Zune in memory (`src/sync/today_tests.rs`): every removal, move and copy, and what is on the player afterwards. Moving sync code never changes these;
- how every screen looks, words and colours, at two window sizes (`src/ui/snapshot.rs`, saved in `tests/screens`). They are drawn with the clock stopped (`src/util/clock.rs`) and only on a Mac;
- the Devices screen (plugged vs saved players, sprite and list layouts, rows and pages in `src/tui/tiles.rs`) and the sprites themselves.

Set `SONY_SYNC_CREDENTIALS` to a scratch path when running tests so your real credentials file is never read.
