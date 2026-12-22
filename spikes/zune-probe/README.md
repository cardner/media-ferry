# zune-probe (spike)

Answers whether media-ferry can talk to a Zune: for each Zune on USB it reports what the device says about itself, whether it asks for MTPZ, and whether the MTPZ handshake succeeds. It is built on [squirt-mtp](https://github.com/abbyfluoroethane/squirt) (MIT), pinned to one commit.

```
cargo run -- [--keys PATH | --no-keys] [--write-test]
```

- Keys come only from `--keys PATH` or `~/.mtpz-data`. They are never printed and never committed.
- `--write-test` creates one empty folder, `media-ferry-probe`, at the root of the player and deletes it, once before the handshake and once after.
- macOS: quit Image Capture/Photos if they grab the player. Windows: the player needs the WinUSB driver (Zadig). Linux: udev rules for 045e:063e and 045e:0710.

## zune-link

```
cargo run --bin zune-link [-- [--track TITLE]... [--more | --picture UUID JPEG... | --ids | --reboot | --set-id ARTIST UUID | --make-artist NAME UUID]]
```

Brings up a Zune HD's network link over USB, answers as the internet, and logs every name and page it asks for. Nothing reaches the internet. It never sends 0x9227 (writes Wi-Fi settings) or 0x9230(2) (may clear wireless pairing). Results: the HD asks for pictures only on the first link after a restart, for the next 5 artists in the alphabet (`src/zune/artists.rs`).

- `--picture` gives a JPEG as an artist's background. The HD asks on the first link after a restart.
- `--reboot` restarts the HD (about 35 s).
- `--ids` lists the artist objects and the ids on them.
- `--set-id` sets the id of one artist object. **Changes the library.**
- `--make-artist` makes an artist object with an id, and `--live MP3 UUID` adds a song to the write test's album while the link is up. **Both change the library.**
- `--more` refreshes its database first; `--track` also registers a track for lookup. Neither turned out to be needed.
- `LINGER=30` stays that many seconds after the HD says it is done.

Not part of the media-ferry build.

## Results

| Player | USB | Firmware | Asks for MTPZ | Write before handshake | Handshake | Write after |
|---|---|---|---|---|---|---|
| Zune classic, 128 GB storage | 045e:0710 | 03.30.00039.00 | yes | refused (0x200F AccessDenied) | OK | allowed (folder created and deleted) |
| Zune HD | 045e:063e | | | | | |
