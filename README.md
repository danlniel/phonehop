# phonehop

Back up an Android phone to your computer, restore it, and (soon) move everything straight to a new phone. One program for Windows, macOS and Linux. No root needed; a rooted phone unlocks more. phonehop tells you up front what can move and why.

> Version 0.2: photos, videos, files, apps (with their store and permissions), and with root app data, Wi-Fi networks and device IDs. Coming next: phone-to-phone transfer with a terminal UI, contacts/messages/call history/calendar, a GUI, and iPhone → Android.

## What it backs up

| | Without root | With root |
|---|---|---|
| Photos & videos | yes | yes |
| Files & downloads | yes | yes |
| Apps (with their split files and original store) | yes | yes |
| App permissions | yes | yes |
| App data (logins, chats, game saves), incl. `Android/data` and `Android/obb` | no: Android blocks it | yes, encrypted backups only |
| Wi-Fi networks | no: passwords need root | yes, encrypted backups only (restore works on any Android 11+ phone) |
| Device ID (per-app Android ID) | no | yes, encrypted backups only, when asked for (`--only …,deviceid`) |
| Contacts, messages, call history, calendar | coming next | coming next |

`phonehop check` shows the exact list for your phone, with sizes, and the reason for anything locked.

## Set up the phone (once)

1. Settings > About phone > tap **Build number** 7 times.
2. Settings > System > Developer options > turn on **USB debugging**.
3. Plug in the cable, unlock the phone, tap **Allow**.

Samsung: turn off Auto Blocker. Xiaomi: also turn on "Install via USB".

## Use it

```bash
phonehop devices                       # is the phone connected?
phonehop check                         # what can be backed up, and how big
phonehop check --apps                  # the same, with every app and its size
phonehop backup --to ~/PhoneBackups    # back up everything available (asks for a password)
phonehop restore ~/PhoneBackups/phonehop_20261221-143000Z_Pixel-7
phonehop verify  ~/PhoneBackups/phonehop_20261221-143000Z_Pixel-7
```

If adb is not installed, phonehop offers to download Google's official platform-tools (pinned version, checksum verified).

Scripts: `--only photos,files` (also `apps`, `permissions`, `appdata`, `wifi`, `deviceid`), `--apps com.example.chat`, `--exclude 'Download/*.iso'`, `--password-file FILE` or `PHONEHOP_PASSWORD`, `--no-encrypt`, `--pause-play-protect`, `--yes`, `--json` for machine-readable events. Exit codes: 0 done, 1 failed, 2 finished with some items failed, 64 usage error.

## Apps

`phonehop check --apps` lists every app with its size. A backup keeps each app's APK files, its version and the store it came from; a restore installs apps the phone does not have, or has in an older version (it never downgrades one), gives back the permissions you had granted, and on a rooted phone puts back the app data. Pick single apps with `--apps com.example.chat,org.example.notes`.

Before installing, phonehop can pause Play Protect's "Verify apps over USB" so it does not ask about every app; it asks you first (in scripts: `--pause-play-protect`), and always puts it back as it was, even after a crash (the next phonehop run does it). Replacing app data and restoring device IDs (which restarts the phone's screen) are asked for too; `--yes` answers yes to those in scripts.

App data goes only into the same or a newer version of the app: an older app on the phone keeps its data.

App data, Wi-Fi passwords and device IDs are only put into backups that have a password.

phonehop runs one backup or restore per phone at a time (the same phone over USB and over Wi-Fi counts as two).

## Your data stays readable without phonehop

A backup is a folder of standard files: tar archives compressed with zstd, encrypted with [age](https://age-encryption.org) when you set a password. `README.txt` inside every backup shows the commands to unpack it by hand, and `sha256sum -c checksums.sha256` checks it without the password.

Restores never overwrite files already on the phone unless you pass `--overwrite`, keep the original dates, and refresh the gallery when done. If a restore stops part-way (the phone was unplugged, or ran out of space), free up space if needed and run the same restore again: files already there are skipped, and files the stopped run was writing are written again, because phonehop keeps a list of them on your computer.

## Build from source

```bash
cargo install --path crates/phonehop
```

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
