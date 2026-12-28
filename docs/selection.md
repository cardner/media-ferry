# Choosing music: the `sync.json` format

The **Choose music** screen (`4`) saves its choice in the device's `sync.json` entry, so it can also be written by hand:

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

## Rules

- `"mode": "all"` is the whole library minus `exclude`. `"chosen"` is only what `include` names.
- An **artist** is a top-level library folder and an **album** is a track's folder, both relative to the library root. With two music folders, an artist in both is one artist, and a rule covers both. A **track** is a path under the library root; give its content `key` too and a moved file is found again.
- Rules stay live: a new album by a chosen artist is synced next time.
- The most specific rule wins (track › playlist › album › artist). On a tie, `exclude` wins. A chosen playlist brings its tracks even from an excluded artist, so it never points at a missing file.
- `playlist` is `library`, `navidrome` or `audiomuse`. A Navidrome `id` finds the playlist again after it is renamed. Only the chosen library playlists are written (in `"all"` mode, all but the excluded ones).
- A Navidrome or AudioMuse playlist rule needs a pull first. Until then, the sync log says it has nothing cached for it. Every pull is kept in `.sony-sync/remote_playlists.json`, so the list works offline.
- When the budget is too small, whole-artist choices are cut before albums, playlists and single tracks. The sync log says what was left out and names any rule that matches nothing.
- Global *excluded albums* (Settings) apply first.

## Playlists per player

- **iPod:** every playlist goes on unless you leave it out (in "only chosen music" mode, only the chosen ones). A playlist left out is removed from the iPod even when its server cannot be reached.
- **Walkman (stock, Cinder, Android):** a Navidrome playlist goes on only when you choose it. The sync writes it as `<name>.m3u8` beside the library playlists (Cinder: also in `cinder_playlists/`), with its tracks, and removes it once you unchoose it. AudioMuse mixes keep their own way onto a Walkman (Cinder's import, the stock Walkman's AudioMuse pull); choosing one there brings its tracks.

## Other device options

Set these on the device in `sync.json`. They work on any player.

- `"sample_gb": 25` syncs a random sample of whole albums totalling up to 25 GB. Albums are ranked by a seed (by default derived from the player), so every sync keeps the same sample and a newly added album joins only if it ranks in. Set `"sample_seed"` to another number to draw a different sample. Playlist tracks are still added on top. Not used while music is chosen.
- `"keep_existing": true` never removes or moves files on the player: a sync only adds and updates, and the stale-file cleanup finds nothing to delete.
