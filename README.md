# phonehop

Back up an Android phone to your computer, restore it, and (soon) move everything straight to a new phone. One program for Windows, macOS and Linux. No root needed; a rooted phone unlocks more. phonehop tells you up front what can move and why.

> Early version (0.1): photos, videos and files. Coming next, in order: apps (and app data with root), phone-to-phone transfer with a terminal UI, contacts/messages/call history/calendar, a GUI, and iPhone → Android.

## What it backs up

| | Without root | With root |
|---|---|---|
| Photos & videos | yes | yes |
| Files & downloads | yes | yes |
| Apps, permissions, contacts, messages, call history, calendar | coming next | coming next |
| App data, Wi-Fi networks, device ID | needs root (coming) | coming next |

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
phonehop backup --to ~/PhoneBackups    # back up everything available (asks for a password)
phonehop restore ~/PhoneBackups/phonehop_20261221-143000Z_Pixel-7
phonehop verify  ~/PhoneBackups/phonehop_20261221-143000Z_Pixel-7
```

If adb is not installed, phonehop offers to download Google's official platform-tools (pinned version, checksum verified).

Scripts: `--only photos,files`, `--exclude 'Download/*.iso'`, `--password-file FILE` or `PHONEHOP_PASSWORD`, `--no-encrypt`, `--json` for machine-readable events. Exit codes: 0 done, 1 failed, 2 finished with some items failed, 64 usage error.

## Your data stays readable without phonehop

A backup is a folder of standard files: tar archives compressed with zstd, encrypted with [age](https://age-encryption.org) when you set a password. `README.txt` inside every backup shows the commands to unpack it by hand, and `sha256sum -c checksums.sha256` checks it without the password.

Restores never overwrite files already on the phone unless you pass `--overwrite`, keep the original dates, and refresh the gallery when done. If a restore stops part-way (the phone was unplugged, or ran out of space), free up space if needed and run the same restore again: files already there are skipped. A file that was being written when it stopped can be left cut short, and the next run keeps it as "the phone's own version". The report of the stopped run names such files, and every run lists each kept file with both sizes: delete a cut-short file on the phone and run the restore again. Or run it again with `--overwrite`, which replaces every file that differs from the backup (add `--only photos` or `--only files` to limit it).

## Build from source

```bash
cargo install --path crates/phonehop
```

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
