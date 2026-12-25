# Zune (classic and Zune HD)

The player type **Zune** (Settings ▸ Player ▸ **Type**) is a Microsoft Zune. It isn't a drive: Media Ferry talks to it over USB (MTP), and signs in with the Zune's MTPZ handshake before writing anything. A plugged-in Zune shows on the Devices screen (`d`) with its model, picture and free space.

Checked on a classic Zune (it reports 127.8 GB) and a 16 GB Zune HD.

## Before the first sync

- **MTPZ key file.** A Zune only takes writes from software that completes its handshake, and Media Ferry doesn't ship the keys. Put the key file at `~/.mtpz-data`, or set its path in Settings ▸ Player ▸ **Key file**. Settings ▸ Player ▸ **Test the connection** checks the file and the handshake. Without the key file, Preview still works; Sync doesn't.
- **macOS:** close Image Capture and Photos, or anything else that grabs cameras and players. If one of them holds the Zune, Media Ferry says so ("could not open … exclusive access").
- **Windows:** the Zune needs the WinUSB driver in place of the Zune software's own: [set it up with Zadig](#windows-the-winusb-driver). This isn't tested on hardware yet.
- **ffmpeg**, for anything the Zune doesn't play (below). On a Mac: `brew install ffmpeg`. On Windows and Linux, the first sync that needs ffmpeg downloads an LGPL build from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds), checks it against the release's checksums and keeps it in the app's data folder. Set `MEDIA_FERRY_NO_FFMPEG_FETCH=1` to stop the download, or set Settings ▸ Player ▸ **ffmpeg** to the one to use.

## Windows: the WinUSB driver

Media Ferry can't talk through the Zune software's driver (Windows lists it as `WUDFRd`). Until the Zune is on WinUSB it still shows on the Devices screen, but without its space, and Settings ▸ Player ▸ **Test the connection** names the driver it has now.

1. Close the Zune software, plug the Zune in and turn it on.
2. Get Zadig from [zadig.akeo.ie](https://zadig.akeo.ie) and run it (it asks for administrator rights).
3. Tick Options ▸ **List All Devices**, then pick the Zune. Check its USB ID: `045E 063E` is a Zune HD, `045E 0710` any other Zune. Replacing the driver of the wrong device stops that device working.
4. Choose **WinUSB** as the new driver and press **Replace Driver**.
5. Unplug the Zune and plug it back in, then try Settings ▸ Player ▸ **Test the connection**.

The Zune software can't see the Zune while it is on WinUSB. To go back: Device Manager ▸ the Zune ▸ Uninstall device, tick the box that removes the driver, then replug it.

If the Zune stops answering, Media Ferry can reset it on a Mac. WinUSB has no reset, so on Windows unplug it and plug it back in.

## What a sync does

In order:

1. **Plays.** It reads every track's play count, and the plays since the last sync are queued for ListenBrainz ([below](#plays-and-hearts)).
2. **Music.** It converts what needs converting, uploads the new and changed tracks, and removes the ones no longer planned. Each track goes in `Music/<album artist>/<album>/` with its album and cover, so the Zune's Artists, Albums and Songs menus list it. Album art is set from the file's own picture or the folder's image, at 240 × 240.
3. **Likes.** It swaps hearts with your likes ([below](#plays-and-hearts)).
4. **Playlists.** It writes your library playlists ([below](#playlists)).
5. **Artist pictures**, on a Zune HD ([below](#artist-pictures-zune-hd)).

Each sync's log is saved in `.sony-sync/logs/` (the newest 30 are kept).

## Formats

| In the library | On the Zune |
|---|---|
| MP3, AAC in `.m4a` | as they are |
| WMA | as it is |
| FLAC, ALAC (`.m4a`), WAV, AIFF | converted to AAC 256k (`.m4a`), or to WMA Lossless if you choose it |
| bare `.aac` | converted to AAC 256k (`.m4a`) |
| DSD (`.dsf`, `.dff`) | converted the same way (not checked on a Zune yet) |

Converted files are stereo, at 44.1 or 48 kHz (higher rates come down). Apple's AAC encoder is used when ffmpeg has it. A few files are converted at once, one per CPU core, while the earlier ones are sent.

**Lossless.** Settings ▸ Player ▸ **Lossless music goes on as** switches this Zune between AAC 256k (the default) and WMA Lossless. Media Ferry encodes it itself, so any ffmpeg will do.

- 16-bit files at 44.1 or 48 kHz arrive bit for bit. Hi-res and DSD come down to 16-bit, 44.1 or 48 kHz.
- A track takes about the space of its FLAC, some three to four times the AAC copy.
- Turning it on also replaces the AAC copies Media Ferry sent, while there is room. The ones that don't fit stay AAC. Turning it off sends them again as AAC.
- **Checked on a 16 GB Zune HD:** tracks at 586, 1,013 and 1,079 kb/s all play, though the published limit is 768 kb/s. Not tried on a classic Zune yet: send one album first.

Converted files, podcast episodes too, are kept in `.sony-sync/zune-convert/` (up to 4 GB, oldest out first), so a retried upload or a second Zune doesn't convert again. Settings ▸ Player ▸ **Converted music kept, in GB** changes how much, for every Zune; a lower number deletes what is over it at once, and 0 keeps none. It is saved in `sync.json` as `zune_keep_gb`. A file already on the Zune and unchanged is never converted again: the plan skips it. Converting stops while the computer's disk has less than 3 GB free.

For planning, a file still to convert counts at its converted size: AAC 256k comes to about 32 KB a second, so the estimate is the track's length times that (within about 1%). The length is read by a full library index (`I`); a file the index hasn't read yet counts at half its size, on the safe side, and DSD at a twentieth. The budget is the Zune's free space, and what is on it already costs nothing.

## What is on it already

The first listing after plugging the Zune in reads every track: about a minute for 3,400 songs on a first generation Zune. Later ones, while it stays plugged in, take a few seconds.

Listing the Zune (Preview, Refresh, Index the player) matches its tracks to your library by their tags: album and title, then artist, then track number. A matched track counts as that library file, so a sync doesn't send it again. Tracks that match nothing (podcasts, music not in your library) are left alone.

A matched track that is its library file copied over without converting (an ALAC or FLAC file put on as it is, by other software) won't play: the Zune skips it. Media Ferry spots these by their size, and the next sync sends a converted copy in their place.

With the whole library chosen for the Zune, matched tracks stay and the rest of the space is filled. With **music chosen for the player** (`4`), the Zune holds exactly that: a sync removes every other track it can tie to your library, including ones that were there before Media Ferry. Only the unmatched ones stay.

## Plays and hearts

- **Plays.** The Zune keeps a running total of plays per track, with no dates. Each sync queues the plays since the last one, dated at the sync, one track length apart. **Upload scrobbles** (`6`) sends them, with the player named "Zune". They wait in `.sony-sync/zune/<serial>/.scrobbler.log` on this computer. The first sync only records the totals: plays from before Media Ferry are not sent. Podcast episodes are left out.
- **Hearts.** A heart on the Zune is a like. In the likes sync (`5`, and every Sync), the Zune's hearts go to ListenBrainz (and MusicBee, on Windows), and likes from them become hearts on the Zune. A heart comes off when you unlike the track elsewhere. A broken heart is never overwritten.

## Playlists

Each library playlist in the plan, and each Navidrome playlist you choose for the Zune, goes on it as a playlist, holding the tracks of it that are on the Zune, in order. A sync keeps them up to date, makes one again if you delete it on the Zune, and removes the ones no longer planned. Playlists made on the Zune, or by other software, are left alone. Emoji are left out of the names.

With music chosen for the player, a playlist goes on only if you choose it too (the Playlists view in `4`).

## Artist pictures (Zune HD)

The Zune HD can show a picture behind an artist. Media Ferry uses, in this order:

1. The artist's library folder, when it has an `artist.nfo` with the artist's MusicBrainz id (Jellyfin, Kodi and Lidarr write these) and a `backdrop.jpg` or `fanart.jpg` (numbered ones count too).
2. A download by MusicBrainz id, from fanart.tv and then TheAudioDB. The id comes from `artist.nfo` or from the tags of the artist's songs. An artist with neither is skipped, and so is a song tagged with several artists' ids.

Downloads happen during a sync, only for artists on the HD. They are kept in `.sony-sync/artist-pictures/`; your music folder is not changed. An artist neither site has is looked up again after 30 days.

- fanart.tv needs a free personal API key: create one on its site and put it in Settings ▸ Accounts ▸ **fanart.tv**. Without it only TheAudioDB is asked. Add it before a sync if you can: the HD keeps the first picture it takes.
- Only artist ids are sent to the two sites. Settings ▸ Sync ▸ **Missing artist pictures** turns the downloads off.

The HD fetches the pictures itself: after each restart it goes on to its next 5 artists in the alphabet, whether or not they need one. So at the very end of a sync, once music, playlists and likes are done, Media Ferry restarts the HD until it has every picture. A restart and its pictures take about a minute; a Zune with 70 artists needs at most 15. Later syncs restart it only when an artist without a picture is new.

You can unplug it during this: what was sent is kept, and the next sync goes on from there. Artists the HD never asks for are left alone until another one is new.

## Not on a Zune

The iPod database (`b`), AudioMuse mixes (written as files on the player), and eject (unplug the Zune when no task is running).

## Troubleshooting

| Message | What to do |
|---|---|
| could not open … exclusive access | Quit Image Capture, Photos, or another app holding the Zune, and try again |
| the handshake did not run / the key file was refused | Check Settings ▸ Player ▸ Test the connection and the key file |
| N file(s) skipped — they need converting: there's no ffmpeg | Install ffmpeg, or set Settings ▸ Player ▸ ffmpeg |
| stopped after 3 failures in a row | The Zune stopped taking files: unplug it, plug it back in and sync again. What was sent is kept. |
| its songs could not be listed | Media Ferry can't tell what is on the Zune, so it plans and changes nothing. Do what the rest of the message says, then preview again. |
| the computer sees the Zune but can't connect to it | It was plugged in, but the computer did not set up its connection. Media Ferry resets it on USB and tries again by itself; this message means that didn't help. Unplug it and plug it back in. |
| the Zune stopped answering on USB, even after a reset | A Zune HD left plugged in for a while can stop answering (macOS error 0xe00002ed). Media Ferry resets it on USB and tries again by itself, as a replug would; this message means the reset didn't help. Unplug it and plug it back in. |

## For developers

Hardware checks are ignored tests in `tests/zune_hardware.rs`, one at a time:

```bash
cargo test --test zune_hardware <name> -- --ignored --nocapture --test-threads=1
```

The read-only ones list the formats and properties the Zune offers, its tracks, and what a sync would do. The ones that write say so in their doc comment.
