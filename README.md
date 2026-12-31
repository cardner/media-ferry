# Media Ferry

One `media-ferry` binary (Windows `.exe`, macOS) that ferries your music library, playlists, likes and ListenBrainz scrobbles to and from Sony Walkmans, iPods, Zunes and Android players.

<p align="center">
  <img src="assets/players/ipod.png" height="96" alt="iPod Classic">
  &nbsp;
  <img src="assets/players/nw-a55.png" height="96" alt="NW-A55 (Cinder)">
  &nbsp;
  <img src="assets/players/nw-wm1a.png" height="96" alt="NW-WM1A (stock)">
  &nbsp;
  <img src="assets/players/nw-zx500.png" height="96" alt="NW-ZX500 (Android)">
</p>

<table>
  <tr>
    <td width="50%"><img src="assets/screens/home.png" alt="Media Ferry dashboard: storage, this sync, the menu, and the active player"><br><sub>Dashboard</sub></td>
    <td width="50%"><img src="assets/screens/preview.png" alt="Preview: changes grouped by why"><br><sub>Preview</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screens/choose-music.png" alt="Choose music: artists with what is chosen and what is on the player"><br><sub>Choose music</sub></td>
    <td width="50%"><img src="assets/screens/devices.png" alt="Devices: two players plugged in, one saved, each shown with a picture of the player"><br><sub>Devices</sub></td>
  </tr>
</table>

## Contents

- [What goes where](#what-goes-where)
- [Install](#install)
- [Quick start](#quick-start)
- [While it works](#while-it-works)
- [Keys](#keys)
- [Supported players](#supported-players)
- [Choosing music](#choosing-music)
- [Podcasts](#podcasts)
- [Accounts and settings](#accounts-and-settings)
- [Likes, scrobbles and mixes](#likes-scrobbles-and-mixes)
- [Several players](#several-players)
- [Files and environment variables](#files-and-environment-variables)
- [Upgrading](#upgrading)
- [Development](#development)
- [Licence](#licence)

## What goes where

```mermaid
flowchart LR
  L[(Music library)] -->|music + playlists| P[Player]
  P -->|scrobbles| LB[ListenBrainz]
  P <-->|likes| LB
  LB <-->|likes| MB[MusicBee]
  AM[AudioMuse] -->|mixes| P
  ND[Navidrome] -->|playlists| P
```

## Install

Paste one line. It installs Media Ferry for your user, adds an icon to your Desktop and opens the app. There is no administrator password to type, and nothing else to install first.

**On a Mac** (macOS 11 or later), open Terminal: press `⌘ space`, type `Terminal`, press `⏎`. Then paste:

```
curl -fsSL https://github.com/cardner/media-ferry/releases/latest/download/install.sh | sh
```

**On Windows** (64-bit), open PowerShell: press the Windows key, type `PowerShell`, press `⏎`. Then paste:

```
irm https://github.com/cardner/media-ferry/releases/latest/download/install.ps1 | iex
```

You can read [`install.sh`](scripts/install.sh) or [`install.ps1`](scripts/install.ps1) first.

- **First start:** it asks for your music folder, the one with a folder for each artist. Choose it in the system's folder window, type it, or drag it into the terminal. It is checked for songs, then indexed.
- **Open it later** from the Media Ferry icon: on the Desktop, and in the Start Menu on Windows or `~/Applications` on a Mac, from where you can drag it to the Dock.
- **Update:** when a new version is out, the menu says so: press `u`, then `⏎`. It is downloaded, checked against the release's signed checksums and run once before it replaces the old one, and your settings are kept. Pasting the same line again, with Media Ferry closed, also updates it.
- **Uninstall:** paste the line for your system. It removes the program and its icons, keeps your settings and says where they are.

  ```
  "$HOME/Library/Application Support/Media Ferry/app/media-ferry" --uninstall
  ```

  ```
  & "$env:LOCALAPPDATA\Programs\Media Ferry\media-ferry.exe" --uninstall
  ```

Good to know:

- The program is not signed. Install it with the line above rather than downloading it in a browser, which brings up security warnings. Smart App Control, antivirus or a computer managed by your work can still block it.
- A Zune needs a key file that you supply, ffmpeg to convert music it cannot play, and on Windows also a different USB driver. See [Zune](#zune-classic-and-zune-hd).

## Quick start

1. Plug in your player. Media Ferry recognises it by its volume serial.
2. Press `s` and check **Device** is the right kind (see [Supported players](#supported-players)).
3. Press `i` to index your library, then `2` to preview what would change.
4. Press `1` to sync.

The preview groups changes by why: newly chosen, changed, pictures and info files, no longer chosen, left over (hidden files, and pictures the library no longer has), kept. Every file is in one group, so the groups add up to the counts at the top.

<img src="assets/screens/preview.png" width="840" alt="Preview: changes grouped by why">

A sync shows player space before and after, transfer progress, recent files, and the cover of the album being copied:

<img src="assets/screens/syncing.png" width="840" alt="A sync under way: player space before and after, transfer progress, recent files, and the album cover filling in">

A sync that would remove more than 10 % of the songs on the player asks you to type `yes`.

## While it works

The panel beside the log is never empty while a task runs. Everything is drawn in pixels made of terminal characters, so it works in any terminal with true colour.

<table>
  <tr>
    <td width="50%"><img src="assets/screens/track-rain.gif" width="320" alt="An album cover raining down in bands, one band per track"><br><sub><b>Track rain</b>, while a sync copies music. The album's cover rains in from the bottom, one band per track, and the band for the track being copied fills with its bytes. Not-yet-copied parts stay a grey ghost. When the next album starts, the old cover falls away.</sub></td>
    <td width="50%"><img src="assets/screens/night-music.gif" width="320" alt="A lighthouse at night with stars joining into musical notes, a ferry crossing and waves"><br><sub><b>Night music</b>, for every other task: cleanup, ejecting, scrobbles, playlists, the iPod database, scans. Each step lights a star, and the stars join into musical notes that fill with progress. The lamp flashes on each log line, and the ferry crosses and swells roll in now and then.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screens/likes-ferry.gif" width="320" alt="The ferry towing a barge of album covers between two cranes, with hearts for smoke"><br><sub><b>The ferry</b>, while likes are applied: it carries the covers of the albums being liked, with hearts for smoke. While indexing it carries crates, with notes for smoke.</sub></td>
    <td width="50%"><img src="assets/screens/header-ferry.gif" width="120" alt="A tiny ferry with smoke streaming from its stack"><br><sub><b>The header ferry</b> sits beside the title on the dashboard of a terminal 30 or more rows tall, smoking away.</sub></td>
  </tr>
</table>

## Keys

| Key | Action |
|---|---|
| `1` | Sync library |
| `2` | Preview what a sync would change (`r` refreshes it by walking the player) |
| `3` | Playlists: view, then pull AudioMuse (and Navidrome on an iPod) |
| `4` | Choose music for this player |
| `5` | Likes |
| `6` | Upload scrobbles |
| `7` | Podcasts for this player (iPods with RockWheel or RepriseOS, 1st to 3rd generation iPods, and Zunes) |
| `9` | Clean up stale files |
| `b` | Rebuild the iPod database (iPod only) |
| `d` | Choose player |
| `e` | Eject the player and its SD card (asks first) |
| `w` | Index the player |
| `i` / `I` | Index library (changed folders) / re-index the whole library |
| `s` / `l` | Settings, where you left it / its accounts |
| `u` | Go to the update, when there is one |
| `q` | Quit |

Greyed-out menu items do not apply to the active player. Choose one to see why.

Sync and Clean up remove music that is not in the library or not chosen for the player, after showing you what goes. Two checks guard this:

- If a music folder is missing or has no music in it (a drive that is not connected, say), nothing is planned and nothing is removed. With [two music folders](#two-music-folders), both must be there. The same goes for the playlist folder when playlists from it are chosen.
- If a file you were not shown would be removed, the run stops, says which, and asks again with a new preview.

## Supported players

Set the kind in Settings ▸ Player ▸ **Type**. Media Ferry detects most of them on its own.

| | Kind | Detected by | Music goes in | Playlists | Likes | Scrobbles |
|---|---|---|---|---|---|---|
| <img src="assets/players/nw-a55.png" width="48" alt="NW-A55"> | `cinder` (default) | Cinder files | `MUSIC/` | via Cinder's import, into `cinder_playlists/` | `Liked Songs.m3u8` + hearts via import | `.scrobbler.log` |
| <img src="assets/players/nw-wm1a.png" width="48" alt="NW-WM1A"> | `stock` (`wm1a`) | `DevIcon.fil` / `DevLogo.fil` | `MUSIC/` | relative `.m3u` | `Liked Songs.m3u` | `.scrobbler.log`, if a recorder writes it |
| <img src="assets/players/nw-zx500.png" width="48" alt="NW-ZX500"> | `android-walkman` | set by hand | `Music/` | relative `.m3u8` | `Liked Songs.m3u8` | not used (the player has WiFi) |
| <img src="assets/players/ipod.png" width="48" alt="iPod Classic"> | `ipod` (`rockbox`) | `iPod_Control/` | `iPod_Control/Music/Fnn/` | `/Playlists/*.m3u8` + iTunesDB | 5-star rating | `/.scrobbler.log` |
| <img src="assets/players/zune-80.png" width="48" alt="Zune 80"> <img src="assets/players/zune-hd.png" width="48" alt="Zune HD"> | `zune` | USB (MTP) | `Music/` objects over MTP; lossless converted to AAC 256k | playlist objects | hearts | play counts, queued on this computer |

After a copy, unplug and let the player rebuild its library (on Android: W. Music ▸ Update Database).

A Walkman, of any of the three kinds below, also gets the pictures (`.jpg`, `.png`, `.webp`, `.gif`, `.bmp`) and the `artist.nfo` and `album.nfo` files in the artist and album folders of the music on it. They are kept as in the library: one that is gone there comes off the player. If the player is short of room, the music goes first, and a new picture does not push out one that is already there.

### Cinder Walkman (NW-A50 series)

Mounts as `WALKMAN` (`/Volumes/WALKMAN` on a Mac). AudioMuse mixes and Channels scores reach it through Cinder's next-boot import; see [Likes, scrobbles and mixes](#likes-scrobbles-and-mixes).

### Stock Walkman (NW-WM1A)

Written for the NW-WM1A. The NW-A55, ZX300 and WM1Z use the same code but are not checked yet. Cinder files win if both are present, and a card with only `MUSIC/` does not downgrade a saved profile.

- Playlists and AudioMuse mixes are written as `.m3u` in `MUSIC/`, using the same no-duplicates plan as the iPod ([details](docs/ipod.md#no-playlist-goes-on-twice)).
- AudioMuse scores are not written (the WM1A has no Channels screen).
- Plays upload from `.scrobbler.log` at the internal volume root. Stock firmware does not create it; the on-device recorder is a separate package. Plug in the player itself, not its card.

### Walkman with musicOS, over Wi-Fi

A Walkman that runs [musicOS](https://musicos.ntzyz.io/musicos/connectivity) can be synced without its cable. Music, pictures, playlists, likes and forgetting the Walkman are checked on an NW-ZX300A, with a few songs on its internal storage and on an SD card; other models are not checked yet.

1. On the Walkman, turn on Wi-Fi and set Settings ▸ **Web & Sync Service** to LAN. It has to be on the same network as this computer.
2. In Media Ferry, press `d`, then `w`, and choose the Walkman. If it is not listed, press `t` and type the address that its Settings show. If the address does not work either on a Mac, macOS may be blocking your terminal app: turn it on in System Settings ▸ Privacy & Security ▸ **Local Network**, then quit it and open it again.
3. Open the page that Media Ferry shows, compare the code, and allow read, write and delete.
4. If you synced this Walkman by cable before, say which saved player it is. It then keeps its chosen music.

From then on it is found by itself when it is not plugged in, also at a new address. Sync, Preview and the other keys work as by cable.

> [!IMPORTANT]
> The connection is not encrypted. Others on the same network could read the approval and then change the music and playlists on the Walkman, so use this on your home network only.

| | Over Wi-Fi |
|---|---|
| Music, pictures, playlists | Yes. Playlists are written as `.m3u` |
| Likes | Yes, as the playlist `Liked Songs.m3u` |
| Scrobbles, AudioMuse mixes | By cable only: Wi-Fi reaches nothing but the music folder |
| Speed | About 2 MB/s on the NW-ZX300A: 100 GB takes half a day, so do a first sync by cable |

- **Songs a sync removes go to the Walkman's trash** and take space there until you empty it on the Walkman's web page. Media Ferry never empties it.
- **If the Wi-Fi drops,** a sync waits up to two minutes and goes on where it was. If it takes longer, the sync stops and says so; preview and sync again for the rest.
- **To stop a sync,** press `q`. Media Ferry leaves out the rest, tells the Walkman that the sync is over, and then quits; press `q` again to quit at once. If the app was closed in another way, it ends that sync the next time it finds the Walkman. What was done stays; preview and sync again for the rest.
- **An approval lasts 30 days.** Then Media Ferry asks for a new one.
- **To end it,** press `d`, choose the Walkman and press `f`, or use Settings ▸ Player ▸ **Forget it on Wi-Fi**. This withdraws the approval on the Walkman and removes it here. If the Walkman does not answer, withdraw it on its web page. A Walkman that was also plugged in before keeps its chosen music and settings here; for one that never was, they are forgotten too.
- After a sync the Walkman looks for the new songs. Just after it was unplugged it is still busy with a scan of its own; Media Ferry waits for that first, for up to 15 minutes. If its library shows far fewer than are on it, Media Ferry says so. The files are there all the same.

### Android Walkman (ZX500 / A100, WM1AM2, A300 / ZX700)

Stock W. Music. DSD and AIFF copy with the rest of the library. Keep the folder name `Music/`. Hearts inside W. Music are Sony's private database and are not written; likes land as the **Liked Songs** playlist instead.

<details>
<summary>Connecting: microSD reader, ADB or MTP</summary>

1. **microSD in a USB reader** (the usual way on a 16 GB ZX505): set destination to **sd**. On a Mac the card is `/Volumes/<label>/Music`.
2. **ADB** (USB debugging enabled and this computer authorized): the player shows as `adb://SERIAL/sdcard/Music`. Media Ferry downloads Google's platform-tools the first time it sees such a player, so `adb` does not need to be on PATH (see [environment variables](#files-and-environment-variables)).
3. **MTP** (Windows only): used when ADB is locked. Slower, and it skips files by size only.

</details>

### iPod Classic with Rockbox

iPod Classic 6G/6.5G/7G dual-booting Rockbox and Apple firmware (stock or RepriseOS). Media Ferry copies the music, rebuilds and signs the iTunesDB so the Apple menus list everything, renders album art, and merges plays and ratings both ways. There is no SD card.

> [!IMPORTANT]
> Before the first sync, set the iPod up once in Finder or iTunes so it has an iTunesDB of its own.

The rest (playlists, play counts, scrobbles, artwork) is in [`docs/ipod.md`](docs/ipod.md).

### Zune (classic and Zune HD)

Not a drive: Media Ferry works over USB (MTP) and signs in with the Zune's MTPZ handshake, so it needs a key file you supply (`~/.mtpz-data`, or Settings ▸ Player ▸ **Key file**). FLAC, ALAC, WAV and the like are converted to AAC 256k with ffmpeg, or to WMA Lossless if you choose it (checked on the Zune HD). Plays are queued for ListenBrainz, hearts sync with your likes, and library playlists become Zune playlists. Checked on a classic Zune (Zune 80) and a 16 GB Zune HD.

> [!IMPORTANT]
> On a Mac, quit Image Capture and Photos before a sync: either can hold the Zune.

Setup, formats, plays, hearts and troubleshooting are in [`docs/zune.md`](docs/zune.md).

## Choosing music

Each player holds the whole library (the default) or only the music chosen for it. Press `4` (or Settings ▸ Player ▸ Music on this player):

<img src="assets/screens/choose-music.png" width="840" alt="Choose music: artists with what is chosen and what is on the player">

| Key | Action |
|---|---|
| `↑↓` / `jk` | Move |
| `space` / `x` | Choose or unchoose / leave out |
| `⏎` `→` / `←` `⌫` | Open (artist › albums › tracks) / go back up |
| `a`, `shift+↑↓` (`J`/`K`) | Mark all rows / mark rows one by one; `space` and `x` then act on all of them |
| `tab`, `1`–`4` | Artists, Albums, Tracks, Playlists |
| `/` | Filter. Tags work too: `genre:jazz`, `year:195`, `artist:trio` |
| `L` | Always put liked songs on this player (♥) |
| `p` | Pull Navidrome and AudioMuse playlists again (Playlists view) |
| `m` | Switch between whole library and only chosen music |
| `v` | List the rules (`d` deletes one) |
| `s` / `esc` / `?` | Save / back / all keys |

`[x]` all chosen, `[~]` some, `[ ]` none, `[-]` left out. The bottom line shows what the next sync copies and removes, and the space budget. Genre, year and album artist come from the catalog; an older library gets them after `I`.

The choice is saved in `sync.json` and can be edited by hand; see [`docs/selection.md`](docs/selection.md) for the format, the rules, `sample_gb` and `keep_existing`.

## Podcasts

On an iPod with RockWheel or RepriseOS, a 1st to 3rd generation iPod, or a Zune, press `7` to follow podcasts and choose what goes on it. `+` finds one by name or by its feed's address, and `o` brings in another app's OPML list. Each podcast has a rule for this player, such as "3 newest unplayed", and you can pick or leave out single episodes. Press `s` to save; nothing is copied until you sync.

A sync then checks the feeds, downloads what is missing and copies it to the player, which lists it under **Podcasts** with its cover. On RockWheel the files go to `/Podcasts/<podcast>/`; on RepriseOS they go among the music in `iPod_Control/Music/` and the iTunesDB says they are podcasts. Podcasts take their space before music does. Episodes you finished, or deleted on the iPod (RockWheel only), come off at the next sync and do not return. Only episodes Media Ferry copied are ever removed.

1st to 3rd generation iPods have no Podcasts menu. There each podcast gets a playlist (`Podcast: <name>`, newest episode first) and is listed under **Composers**, also newest first; its episodes are also in Songs, Artists and Albums. Podcasts iTunes put there can be listed the same way: turn on **List iTunes podcasts by show** in Settings ▸ Player. A playlist from iTunes that holds just the same episodes as a show's is then removed; the episodes stay. An episode played to the end counts as played at the next sync, if the iPod recorded it; one stopped partway may not be recorded. Tested on a 3rd generation iPod.

On a Zune, episodes other software put there are used if your rules choose them, and are never removed. On other iPod firmware you can follow podcasts, but they are not copied yet. Podcasts Finder put on an iPod stay where they are.

## Accounts and settings

Settings (`s`) has five sections: Library, Player, Accounts, Sync and About. The highlighted setting shows what it does, and settings that are of no use to your player are hidden. A section turns amber when something in it needs you.

<img src="assets/screens/settings.png" width="840" alt="Settings: the sections on the left, the Player section's rows on the right">

| Key | Action |
|---|---|
| `↑` `↓` | Move |
| `←` `→`, `tab` or `1`–`5` | Change section |
| `⏎` | Change the highlighted setting |
| `/` | Search all sections; `⏎` goes to the results, `esc` clears |
| `esc` | Back to the menu |

ListenBrainz, AudioMuse, Navidrome and Podcast Index are set up once in Settings ▸ **Accounts** (press `l`) and shared by every player. Credentials, and the approval of a Walkman on Wi-Fi, are saved per computer user, never on the player:

| OS | File |
|---|---|
| Windows | `%APPDATA%\Media Ferry\credentials.json` |
| macOS | `~/Library/Application Support/Media Ferry/credentials.json` |
| Linux | `~/.config/Media Ferry/credentials.json` |

| Row | What it does |
|---|---|
| ListenBrainz token | Paste your token (hidden). It is checked with the server; offline, it is saved as *not verified*. |
| ListenBrainz server | Only for a server of your own. Cleared, it is the public one. |
| AudioMuse server / token | Your AudioMuse server and its token, if it needs one. |
| Navidrome server | Your Navidrome (or other OpenSubsonic) server, for iPod playlists. |
| Navidrome API key | Navidrome 0.65+: create a key in Navidrome and paste it. No password is stored. |
| Navidrome user / password | Only for servers without API keys. Sent only as a salted token. |
| Podcast Index key / secret | Optional. Podcast searches then cover Podcast Index as well as Apple's directory. Both are free from [api.podcastindex.org](https://api.podcastindex.org/). |
| fanart.tv key | Optional. More pictures for a Zune HD's artists ([docs/zune.md](docs/zune.md)). A personal key is free from [fanart.tv](https://fanart.tv/). |
| Keep secrets in | Where tokens, keys and passwords are saved: the credentials file (the default), the system keychain or 1Password. See below. |

**Sync** has a switch for each extra step of **Sync library**:

| Switch | What it does |
|---|---|
| Likes | Syncs likes with every player, after the music. On by default. |
| Navidrome playlists (iPod) | Pulls them during sync. On by default. |
| AudioMuse mixes (iPod) | Pulls them during sync. Off by default. |
| ListenBrainz play counts (iPod) | Shows them on the iPod. On by default. |
| Check podcast feeds (iPod, Zune) | Looks for new episodes. On by default. |
| Missing artist pictures (Zune HD) | Downloads pictures for artists the library has none for, by MusicBrainz id. On by default. |

**About** shows the version and looks for updates. Once a day, after it has opened, the installed copy asks GitHub for the latest version. Nothing about you, your music or your players is sent, and nothing is installed until you say so. A copy you built yourself does not look by itself.

**Where secrets are kept.** Pick the place at **Keep secrets in**; Media Ferry asks before it moves anything. Saved secrets are written to the new place, read back and compared before the old copy goes, and if any step fails they stay where they were. Addresses and user names stay in the credentials file. A secret is read when a task first needs it, and stays in memory until you close the app. If you refuse, the steps that need it are skipped and the log says so; the music still syncs.

- The system keychain is macOS Keychain, Windows Credential Manager, or the Linux Secret Service (needs `secret-tool`, from `libsecret-tools` or `libsecret`). macOS asks for permission again after each update of Media Ferry, because the app is not signed.
- 1Password needs [1Password's command-line tool](https://www.1password.dev/cli/) and, in the 1Password app, Settings ▸ Developer ▸ **Integrate with 1Password CLI**. On macOS 27, also allow the terminal you start Media Ferry from: System Settings ▸ Privacy & Security ▸ Files & Folders ▸ your terminal ▸ **Data shared by 1Password**, then quit and reopen the terminal. Media Ferry makes an item called *Media Ferry*. It asks for the vault: leave it empty for the usual one, or type `Vault@my.1password.com` if you have several accounts. To use an item you already have, copy a field's secret reference in 1Password and paste it (`op://…`) as the token, key or password. Media Ferry never changes those items.

These protect backups and copied files. They give less protection from a harmful program running as you.

Secrets show only as *saved*. A server whose address starts with `http://` is marked *not encrypted* when a secret is sent to it. If the credentials file is damaged, Settings says so and nothing is saved over it until you fix or delete it. The same goes for `sync.json`, and nothing is synced until then. A library or playlist folder must exist and not be on the player; one on a network share or removable drive can be saved while it is not connected. Type `-` in a prompt to clear a value. A switch that cannot run says why (*Navidrome is not set up*). The switches are saved in `sync.json` as `sync_steps` once one is changed.

## Likes, scrobbles and mixes

### Likes

Likes go between the player, ListenBrainz and MusicBee (Windows). The first run only adds. An unplugged player or an offline server never counts as an unlike, and a conflict keeps the like. On an iPod a like is a 5-star rating; on a stock Walkman, and one with musicOS on Wi-Fi, it is a line in the playlist `Liked Songs.m3u`. See [`docs/likes.md`](docs/likes.md).

### Scrobbles

Press `6` to upload plays from the player's `.scrobbler.log` to ListenBrainz, in batches of 100. A Walkman has to be plugged in for this. Sent rows are removed; a failed batch and everything after it stay for next time. Plays dated before 2002 (an unset clock) are kept and reported, since ListenBrainz rejects them.

### AudioMuse mixes

**Playlists** (`3`) pulls them when AudioMuse is set up. A Walkman has to be plugged in. On a Cinder Walkman it writes `cinder_playlist_import.tsv` (mixes) and `cinder_audiomuse_import.tsv` (Channels scores) at the volume root; unplug and let Cinder boot to apply them. If AudioMuse is down, or takes longer than a minute over an answer, the previous files stay. On Walkmans, Navidrome playlists come from listen_pull; on an iPod, Media Ferry pulls them.

## Two music folders

Settings ▸ Library ▸ **Second music folder** adds music from another folder, such as one on another drive. It has a folder for each artist, like the first, and the two are one library for every player:

- An artist with music in both is one artist in **Choose music** and on the player.
- If both have a song at the same path, the first folder's is used. Indexing the library and Preview list these.
- While either folder is missing or empty, nothing is synced or removed.
- One folder may not be in the other.
- Type `-` to take the second folder out again. The next sync then removes its songs from the player.

It is saved in `sync.json` as `extra_source_dirs`, a list that can hold more folders if you edit it by hand. Versions of Media Ferry before this one do not know it: they see the first folder only, so a sync with one would remove the other folder's songs.

## Several players

The library and excluded albums are shared. Each player has its own profile, keyed by volume serial: mounts, destination (internal or SD), device kind, space budget, catalog and likes snapshot. Syncing a ZX505 cannot sweep an A50. A new player shows a `new Walkman: …` toast; rename it in Settings.

Press `d` to see every player, plugged in or saved:

<img src="assets/screens/devices.png" width="840" alt="Devices: two players plugged in, one saved, each shown with a picture of the player">

Terminals that show pictures draw each player's own artwork: iTerm2 and WezTerm (inline images), kitty and Ghostty (the kitty graphics protocol). Other terminals, and tmux or screen, get the same players as pixel sprites made of text. Podcast covers work the same way. Set `MEDIA_FERRY_IMAGES` to `iterm`, `kitty` or `off` to choose by hand.

Up to four players stand in a row and eight on a page, fewer in a small window. When there are more, an arrow at the side shows there is another page.

`←→` move, `↑↓` go to the row above or below, `pgup` `pgdn` turn the page, `⏎` makes a player active, `r` looks again, `c` copies another player's chosen music to the active one, `w` finds a Walkman on Wi-Fi, `f` forgets one, `esc` goes back. The active player has a green ●. A rescan keeps the active player while it is plugged in or answers over Wi-Fi, otherwise it picks the first one found. With one player plugged in, a drive counts as its SD card only if it is on the player's own USB device, its serial is saved in the player's profile, it is labelled as a card, or it is removable media. If several fit equally well, none is used and you are asked to type the right one in Settings. With two or more players, an unmarked card is paired only through its saved serial.

**Where a sync may write:** never to a network share, nor to your music or playlist folder, a folder in one, or a folder that holds one. A folder on the same drive as your library is refused too, unless you switch on **Settings ▸ Player ▸ Allow the library's own drive** (`allow_same_volume` on the device in `sync.json`). The preview shows the full target path and volume, and the confirmation repeats it on the first sync to a new place.

## Files and environment variables

<details>
<summary>Files</summary>

`sync.json`, `.env` and the dot folders are in this repo when you run a build from its `target` folder. An installed copy uses `~/Library/Application Support/Media Ferry` on macOS, `%LOCALAPPDATA%\Media Ferry` on Windows and `~/.local/share/Media Ferry` on Linux. Set `SONY_SYNC_ROOT` to use another. The folder you start the app from, and those around the program, are never used, as these files choose servers and programs to run.

| What | Where |
|---|---|
| Settings and per-player profiles | `sync.json` (a `devices` map keyed by volume serial) |
| File catalog: names, tags and sizes of your music | `.sony-sync/catalog.sqlite` |
| Likes state: liked songs and the last likes sync | `.likesync/state.json` |
| Pulled playlists (offline copy) | `.sony-sync/remote_playlists.json` |
| Task logs, with file names (newest 30) | `.sony-sync/logs/` |
| Changes of a Wi-Fi sync that was cut off, until the next one | `.sony-sync/unsaved/` |
| Zune plays waiting for ListenBrainz | `.sony-sync/zune/` |
| Converted music, artist pictures, podcast episodes | `.sony-sync/zune-convert/`, `artist-pictures/` and `podcasts/` beside it |
| Accounts, and podcast subscriptions | `credentials.json` and `podcasts.json`; see [Accounts and settings](#accounts-and-settings) |
| On the player | `.walkman-sync/` (playlist plan, iPod tag cache); over Wi-Fi `.walkman-sync-playlists.json` in the music folder |
| Downloaded ADB tools | `%LOCALAPPDATA%\Media Ferry\platform-tools` or `~/Library/Application Support/Media Ferry/platform-tools` |

On macOS and Linux, only your user can open these files; the app sees to that each time it starts. On Windows they have the rights of the folder they are in. Nothing here is encrypted (secrets moved to a keychain or 1Password are not here), so an unencrypted backup of these folders can be read.

To delete it all, quit the app, then delete `sync.json`, `likesync.json`, `.env`, `.sony-sync/`, `.likesync/` and the folder that holds `credentials.json`. Before that, set **Keep secrets in** to `file` if you moved them, so no copy stays in the keychain. Upload waiting plays first: deleting `.sony-sync/` loses them. Forget Walkmans on Wi-Fi first too (`d`, then `f`), so that their approval ends. Your music and what is on the players stay. To let go of an account, also revoke its token or key on that service's site.

</details>

<details>
<summary>Environment variables</summary>

| Variable | Effect |
|---|---|
| `SONY_SYNC_ROOT` | Folder for `sync.json`, `.env`, the catalog and likes state |
| `SONY_SYNC_CREDENTIALS` | Path to `credentials.json` |
| `SONY_SYNC_ADB` | Path to `adb` (a `platform-tools` folder next to the exe is also used) |
| `MEDIA_FERRY_NO_UPDATE_CHECK=1` | Do not look for a new version when the app opens. Same as turning off Settings ▸ About ▸ **Check when it opens** |
| `SONY_SYNC_NO_ADB_FETCH=1` | Do not download platform-tools. Google's Android SDK license applies to the download. |
| `LISTENBRAINZ_TOKEN`, `LISTENBRAINZ_URL`, `AUDIOMUSE_URL`, `AUDIOMUSE_TOKEN`, `NAVIDROME_URL`, `NAVIDROME_API_KEY`, `NAVIDROME_USER`, `NAVIDROME_PASSWORD`, `PODCASTINDEX_KEY`, `PODCASTINDEX_SECRET`, `FANART_KEY` | Used when the matching Settings row is empty (environment or `.env`). A server's address is not used when its token, key or password is saved in Settings. |

`.env` sets only the account variables in the last row.

</details>

On a Mac, a Windows library path like `\\server\share` is tried as `/Volumes/<share>`.

## Upgrading

From the Python app (Walkman Sync): `sync.json`, the catalog and likes state use the same format, so your library is not re-hashed. An old `credentials.json` is moved to the new folder, and deleted once the new file holds everything in it; if the two differ, Settings offers to delete it. Downloaded platform-tools are picked up automatically, and `.walkman-sync/` on each player keeps its name.

From the Last.fm version: likes and scrobbles now go to ListenBrainz.

- Set your ListenBrainz token once in Settings (`l`).
- `LASTFM_*` in `.env` and `lastfm_*` in `listen_sources.conf` are ignored. `lastfm_enabled` in `likesync.json` is read as `listenbrainz_enabled`.
- On the first run, AudioMuse settings from `.env`, and the ListenBrainz token and AudioMuse settings from a player's `listen_sources.conf`, are copied into the credentials file once. After that the player is never read for credentials.

MusicBee likes stay Windows-only. The scripts `audit_scrobbles.py`, `paste_lastfm.py` and `tracklist_scrobbler.py` are still Python, still use Last.fm, and are not part of the app. They share `lastfm_common.py`, which must be in the same folder.

## Development

Build and run it with [Rust](https://rustup.rs):

```
cargo build --release
target/release/media-ferry
```

A build made on your computer is **Media Ferry Dev**: it has a blue icon, title and shortcuts of its own, so it sits beside the installed app and never replaces it. Only builds made in GitHub Actions, such as the published releases, are Media Ferry with the amber icon. The build decides by itself, from the `GITHUB_ACTIONS` variable that GitHub sets ([`src/channel.rs`](src/channel.rs)); to build the production app locally, run `GITHUB_ACTIONS=true cargo build --release`.

A build keeps its settings and catalog in this repo, apart from an installed copy's; only the accounts are shared. To carry your settings over to an installed copy, copy `sync.json`, `likesync.json`, `.env`, `.sony-sync/` and `.likesync/`, whichever exist, to its [data folder](#files-and-environment-variables) while the app is closed.

`target/release/media-ferry --install-shortcut` adds Media Ferry Dev icons for your build to the Desktop, and to the Start Menu or `~/Applications`. On Windows they open in Windows Terminal when `wt.exe` is on PATH, otherwise in a plain console.

To release, set the version in `Cargo.toml` and push a matching tag (`v0.5.0`). [`release.yml`](.github/workflows/release.yml) builds both systems, tests the installers and leaves a draft release to publish by hand.

Then run `scripts/sign-release.sh v0.5.0` on your own computer, and publish the draft. It checks that GitHub built the files from that tag, then signs their checksums with a key kept in 1Password. Installed copies only accept an update signed by a key in [`src/release-keys.pub`](src/release-keys.pub), and a tag without both keys there does not build.

```
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

No test needs hardware or calls a live server. Set `SONY_SYNC_CREDENTIALS` to a scratch path so your real credentials are never read. Scanning, file identity, player ids and test coverage are in [`docs/architecture.md`](docs/architecture.md).

On a Mac the tests also compare every screen with its saved copy in [`tests/screens`](tests/screens). After a change that is meant to be seen, save them again with `SAVE_SCREENS=1 cargo test screens_look` and read the difference.

Screenshots and animations are drawn from the real screens and widgets with a made-up demo library; `scripts/readme-shots.sh` (macOS) rebuilds them.

## Licence

Media Ferry is free software under the **GNU General Public License v3.0 or later**. See [`COPYING`](COPYING).

Code written before the switch (up to commit `6aba6d2`) was MIT-licensed; that notice is kept in [`LICENSES/MIT.txt`](LICENSES/MIT.txt). The iPod database support (`src/ipod/`) is ported from [morgenman/RepriseOS-Sync-Tool](https://github.com/morgenman/RepriseOS-Sync-Tool) (GPL-3.0), at commit `477c54f`. The WMA Lossless encoder and its file writer (`src/zune/wmal.rs`, `src/zune/asf.rs`) are ported from [an ffmpeg fork](https://github.com/magicisinthehole/FFmpeg-with-WMA-Lossless-Enc) by Andrew Moe and from FFmpeg (LGPL-2.1 or later), and are distributed here under the GPL.
