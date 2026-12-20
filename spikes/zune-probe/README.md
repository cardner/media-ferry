# zune-probe (spike)

Answers whether media-ferry can talk to a Zune: for each Zune on USB it reports what the device says about itself, whether it asks for MTPZ, and whether the MTPZ handshake succeeds. It is built on [squirt-mtp](https://github.com/abbyfluoroethane/squirt) (MIT), pinned to one commit.

```
cargo run -- [--keys PATH | --no-keys] [--write-test]
```

- Keys come only from `--keys PATH` or `~/.mtpz-data`. They are never printed and never committed.
- `--write-test` creates one empty folder, `media-ferry-probe`, at the root of the player and deletes it, once before the handshake and once after.
- macOS: quit Image Capture/Photos if they grab the player. Windows: the player needs the WinUSB driver (Zadig). Linux: udev rules for 045e:063e and 045e:0710.

Not part of the media-ferry build.

## Results

| Player | USB | Firmware | Asks for MTPZ | Write before handshake | Handshake | Write after |
|---|---|---|---|---|---|---|
| Zune classic, 128 GB storage | 045e:0710 | 03.30.00039.00 | yes | refused (0x200F AccessDenied) | OK | allowed (folder created and deleted) |
| Zune HD | 045e:063e | | | | | |
