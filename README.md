<div align="center">

<img src="assets/logo.svg" alt="phonehop logo" width="120" height="120">

# phonehop

**Back up an Android phone to your computer, and restore it.**

[![CI](https://github.com/danlniel/phonehop/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/danlniel/phonehop/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/danlniel/phonehop?include_prereleases&label=release)](https://github.com/danlniel/phonehop/releases) [![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE) [![Platforms: macOS, Linux, Windows](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](#quick-start)

</div>

phonehop is one small command-line program for macOS, Linux and Windows. It copies your photos, files, apps and more from an Android phone to a folder on your computer, and puts them back on the same phone or another one. It is for anyone who is changing phones, resetting one, or wants a copy of their data that they control.

- **No root needed.** Before it starts, phonehop shows what it can copy from your phone, and the reason for anything it cannot.
- **Nothing to install on the phone.** It works over USB with Android's own debugging connection.
- **Your backups stay yours.** They are encrypted with a password you choose, in standard formats you can open without phonehop.
- **Copes with a pulled cable.** It waits for the phone to come back. A restore that was stopped carries on when you run it again.
- **Careful with what is already there.** It keeps the files your phone has, unless you ask to replace them. [How phonehop keeps your data safe](docs/how-phonehop-keeps-data-safe.md)
- **Complete apps.** The apps you installed come back with their split files and the permissions you had granted, still linked to their original store if the phone has it.
- **More on a rooted phone.** App data, Wi-Fi networks and device IDs too.

> [!WARNING]
> **phonehop is in pre-release. Do not use it as your only backup yet.**
>
> - **It needs more tests on real phones.** Version 0.2.1 was tested on one, shortly before its last fixes: Android 16, not rooted, from macOS. It backed up real WhatsApp media, and brought a deleted photo and voice note back to the same phone. The last fixes, restoring to another phone, locked phones, all root features, Linux and Windows have had only automated tests, with Android 9 to 17 emulators and simulated phones. Please [report](https://github.com/danlniel/phonehop/issues/new/choose) how it works on your phone.
> - **In rare cases a restore replaces a file it should keep,** for example one that an app saves while its folder is being sent. So leave the phone alone while a restore runs. [All known gaps](docs/how-phonehop-keeps-data-safe.md#known-gaps)

## Quick start

### 1. Get phonehop

Ready-made downloads come with the next release, on the [Releases](https://github.com/danlniel/phonehop/releases) page. Until then, build phonehop from source with [Rust](https://rustup.rs) 1.85 or newer and a C compiler:

```bash
cargo install --git https://github.com/danlniel/phonehop --locked phonehop
```

#### Ready-made downloads (from the next release)

Download the file for your computer from [Releases](https://github.com/danlniel/phonehop/releases) and unpack it:

| Computer | File ends in |
|---|---|
| Mac with Apple silicon | `aarch64-apple-darwin.tar.gz` |
| Mac with an Intel processor | `x86_64-apple-darwin.tar.gz` |
| Linux, Intel or AMD | `x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM | `aarch64-unknown-linux-musl.tar.gz` |
| Windows | `x86_64-pc-windows-msvc.zip` |

The downloads are not signed, so your computer may warn you the first time. To check a download first, compare its SHA-256 checksum with the one in `SHA256SUMS` on the release page: `shasum -a 256 FILE` on macOS, `sha256sum FILE` on Linux, `Get-FileHash FILE` in Windows PowerShell.

- **macOS** says it cannot check the program: run `xattr -d com.apple.quarantine phonehop` in the unpacked folder.
- **Windows** SmartScreen says it protected your PC: choose **More info**, then **Run anyway**.

Open a terminal in the unpacked folder and start the program with `./phonehop` (`.\phonehop.exe` on Windows), or move it to a folder on your `PATH`. The examples below just say `phonehop`.

### 2. Set up the phone (once)

1. Open Settings > About phone and tap **Build number** 7 times.
2. Open Settings > System > Developer options and turn on **USB debugging**.
3. Plug in the cable, unlock the phone and tap **Allow**.

Samsung: turn off Auto Blocker first. Xiaomi: also turn on **Install via USB** and **USB debugging (Security settings)**.

### 3. Back up and restore

```bash
phonehop check                         # what can be backed up, and how big it is
phonehop backup --to ~/PhoneBackups    # back up everything available; asks for a password
phonehop restore ~/PhoneBackups/phonehop_20261221-143000Z_Pixel-7
```

phonehop uses `adb`, Google's tool for talking to Android phones. If you don't have it, phonehop offers to download Google's official platform-tools, in a fixed version with a verified checksum. On ARM Linux, install `adb` from your distribution instead, because Google's Linux version is only for Intel and AMD.

## Sample output

From Android emulators, shortened where you see `…`:

```console
$ phonehop check
Google sdk_gphone16k_arm64 · Android 17 · not rooted (emulator-5554)

  Photos & videos                        ready          176.0 KB used on the phone
  Files & downloads                      ready          2.0 MB used on the phone
  Apps                                   ready          1 app, 286.1 MB
  App permissions                        ready          for 1 app
  App data (logins, chats, game saves)   locked         Needs a rooted phone
  Contacts                               locked         Coming in a later version of phonehop
  …
```

```console
$ phonehop backup --no-encrypt --to backups
Starting backup of Google sdk_gphone64_x86_64 (emulator-5554) (about 3.0 MB)
  skipped  appdata                      Needs a rooted phone
  skipped  wifi                         Needs a rooted phone
  …
  photos:DCIM (about 24.0 KB)
  done     photos:DCIM                  1 files, 0.0 MB
  …
  files:Download (about 2.9 MB)
  done     files:Download               1 files, 2.9 MB
  …
This version of phonehop does not copy contacts, messages, call history, calendar, an SD card, …
Backup saved in: backups/phonehop_20261222-105936Z_sdk-gphone64-x86-64
```

## What it backs up

| | Without root | With root |
|---|---|---|
| Photos and videos | Yes | Yes |
| Files and downloads | Yes | Yes |
| App media (`Android/media`, e.g. WhatsApp photos and voice notes) | Yes | Yes |
| Apps you installed, with their split files and original store | Yes | Yes |
| App permissions | Yes | Yes |
| App data (logins, chats, game saves), including `Android/data` and `Android/obb` | No, Android blocks it | Yes, in backups with a password |
| Wi-Fi networks | No, reading the passwords needs root | Yes, in backups with a password (restoring them needs Android 11 or newer, not root; hidden networks need Android 12 or newer) |
| Device ID (the Android ID each app sees) | No | Yes, in backups with a password, when you ask for it with `--only` |
| Contacts, messages, call history, calendar | [Planned](#roadmap) | [Planned](#roadmap) |

App data, Wi-Fi passwords and device IDs hold logins and secrets, so phonehop puts them only in backups that have a password.

`phonehop check` shows the exact list for your phone. A size "used on the phone" is the space that the files take there; the summary of a backup counts the bytes in the files, which is usually a little less.

This version of phonehop does not copy contacts, messages, call history, calendar, an SD card, a work profile, Samsung's Secure Folder, or apps that came with the phone (only their app media). `backup` and `verify` say so at the end.

## Commands

| Command | What it does |
|---|---|
| `phonehop devices` | Lists the connected phones |
| `phonehop check` | Shows what can be backed up, with sizes and reasons; `--apps` lists every app |
| `phonehop backup --to FOLDER` | Makes a new backup inside the folder |
| `phonehop restore BACKUP` | Restores a backup to the connected phone |
| `phonehop verify BACKUP` | Checks that a backup is undamaged and that it finished |
| `phonehop inspect BACKUP` | Shows what is inside a backup |

**Before you wipe a phone,** run `phonehop verify` on the backup. If the backup has a password, phonehop asks for it; without it, only part of the check is possible. If you set a password and `verify` says "not encrypted", somebody has replaced the backup. It says "Backup is OK" only when the backup is undamaged and finished; otherwise it names what is missing. Also read any warnings it lists, and check that the summary of `phonehop backup` shows nothing you need as `skipped`. Some things are not copied, even when the backup is OK: [what to check before you wipe a phone](docs/how-phonehop-keeps-data-safe.md#before-you-wipe-a-phone).

With more than one phone connected, choose one with `-d SERIAL`. phonehop runs one backup or restore per phone at a time; the same phone over USB and over Wi-Fi counts as two phones. `phonehop COMMAND --help` lists every option.

### Choosing what to copy

| Option | Works with | What it does |
|---|---|---|
| `--only photos,files` | backup, restore | Only these kinds: `photos`, `files`, `appmedia`, `apps`, `permissions`, `appdata`, `wifi`, `deviceid`. A kind named here that this phone cannot do (no root, too old an Android) counts as failed: exit code 2 |
| `--apps com.example.chat` | backup, restore | Only these apps, separated by commas: their app media, APK files, permissions and data. Photos and files are still included unless you leave them out with `--only` |
| `--exclude 'Download/*.iso'` | backup | Skips matching files; can be repeated. phonehop tells you when a pattern left nothing out |
| `--overwrite` | restore | Replaces files the phone already has. Without a terminal, or with `--json`, it also needs `--yes` |

### Scripts

Without a terminal to ask in, a restore starts right away, even without `--yes`; only `--overwrite` needs it.

| Option | Works with | What it does |
|---|---|---|
| `--json` | every command | Prints JSON instead of text, and never asks anything. A restore then starts right away |
| `--password-file FILE` | backup, restore, verify, inspect | Reads the password from the first line of a UTF-8 text file; or set `PHONEHOP_PASSWORD` |
| `--no-encrypt` | backup | Makes a backup without a password |
| `--yes` | restore | Answers yes to the restore questions, including replacing app data and restoring device IDs. Without it, scripts skip those two |
| `--pause-play-protect` | restore | Pauses Play Protect's check while apps install; `--yes` does not include this |
| `--download-adb` | every command | Downloads adb without asking if it is missing |

| Exit code | Meaning |
|---|---|
| 0 | Done |
| 1 | Failed |
| 2 | Finished, but some items failed. For `verify`: undamaged, but the backup is incomplete, or the password is needed to tell |
| 64 | The command was not used correctly |

**Password files.** A new backup refuses a password that starts or ends with a space, because you would not see the space when you type the password later. For an existing backup, phonehop tries the line without the invisible byte order mark that some Windows programs add, then the line exactly as it is, then without spaces around it, then with a byte order mark. So backups that an older phonehop made from such a file still open. Keep the file as it is while you have such a backup.

**A password for a backup that has none** is an error with `--password-file`, and a warning with `PHONEHOP_PASSWORD`. If you did make that backup with a password, somebody has replaced it, so do not restore it.

If the program that reads phonehop's output stops early, as in `phonehop backup --json | head -1`, the backup or restore still runs to its end.

## Apps

A backup keeps each app's APK files, its version and the store it came from. A restore installs the apps that the phone does not have or has in an older version. It never downgrades an app.

- **Play Protect** may ask about each app that is installed. phonehop can pause its "Verify apps over USB" check during a restore. It asks you first, and always puts the setting back as it was. If phonehop is stopped before it can do that, its next run does it.
- **App data** (root) replaces the data of the app on the phone, so phonehop asks first. It goes only into the same or a newer version of the app; an older app keeps its own data. Some apps tie their login to the phone's hardware, so you may have to log in again.
- **Stopped apps.** To copy an app's data (root), phonehop stops the app, and Android keeps it stopped until you open it: until then it gets no alarms or messages. After a backup with app data, open your alarm, chat and mail apps once. phonehop puts your keyboard and accessibility services back itself, as Android switches them off when it stops their app.
- **Device IDs** (root) are restored only when you ask for them. This restarts the phone's screen, so phonehop asks first.

## Your data stays readable without phonehop

A backup is a folder of standard files: tar archives compressed with [zstd](https://facebook.github.io/zstd/), and encrypted with [age](https://age-encryption.org) when you set a password. `README.txt` inside every backup has the commands to unpack it by hand. To check the files for damage without the password, run `phonehop verify` and press Enter when it asks for the password, or `sha256sum -c checksums.sha256` in the backup's folder.

An encrypted backup cannot be opened without its password, and phonehop cannot recover a lost one. Keep the password somewhere safe.

A restore keeps the files' original dates and refreshes the gallery when it is done.

## How phonehop compares

Two other good open-source tools, as of December 2026:

| | phonehop 0.2 | [DataBackup](https://github.com/XayahSuSuSu/Android-DataBackup) 2.0.12 | [Open Android Backup](https://github.com/mrrfv/open-android-backup) 1.2.4 |
|---|---|---|---|
| Runs on | Computer | The phone itself | Computer |
| Systems | macOS, Linux, Windows | Android | Linux, macOS, Windows (with WSL) |
| Root | Optional, adds more | Required | Not needed |
| Installs on the phone | Nothing | It is an app | A helper app, removed afterwards |
| Photos and files | Yes | Yes | Yes |
| Apps | Yes | Yes | Yes |
| App data | With root | Yes | No |
| App permissions | Yes | Yes | No |
| Contacts | Planned | No | Yes |
| Messages and call history | Planned | No | Saved to read, not restored |
| Encrypted backups | Yes, with age | No | Yes, with 7-Zip |
| Cloud or network storage | No | Yes: WebDAV, SMB, FTP, SFTP | Not documented |
| After the cable is pulled | Waits; a stopped restore carries on when run again | No cable needed | Can also work over Wi-Fi; resuming is not documented |

Choose DataBackup if your phone is rooted and you want backups without a computer, or to a cloud. Choose Open Android Backup if you need your contacts today. Something wrong or out of date here? Please [open an issue](https://github.com/danlniel/phonehop/issues/new/choose).

## Troubleshooting

**"No phone found", or the phone is "unauthorized".** Unlock the phone and tap **Allow** when it asks about USB debugging. If it doesn't ask, open Developer options, choose **Revoke USB debugging authorizations**, and plug the cable in again. Some cables only charge, so try another one.

**Linux: the phone has "no permissions".** Your user may not open the phone's USB connection. Install the udev rules for Android phones (on Debian and Ubuntu: `sudo apt install android-sdk-platform-tools-common`), then plug the phone in again.

**The phone is "offline", or in "recovery".** Offline: unplug the phone, plug it in again and unlock it. Recovery: restart the phone normally.

**"Wrong password", but you are sure it is right.** If the backup was made with `--password-file`, use the same file again. Its first line may hold a space that you do not see.

**Xiaomi, Redmi or POCO: apps don't install.** Turn on **Install via USB** in Developer options, and watch the phone during the restore, because it may ask about each app.

**Xiaomi, Redmi or POCO: no permission is granted, or Play Protect can't be paused.** Turn on **USB debugging (Security settings)** in Developer options, then run the same restore again.

**Samsung: USB debugging can't be turned on, or apps don't install.** Turn off **Auto Blocker** in Settings > Security and privacy. You can turn it on again afterwards.

**A restore seems stuck while it installs apps.** Look at the phone: Play Protect may be waiting for an answer. To avoid that, let phonehop pause it when it asks, or use `--pause-play-protect`.

**Not enough space.** Free up space on the phone and run the same restore again; files that are already there are skipped. For a backup, use another drive with `--to`, or copy less with `--only` or `--exclude`.

**An app does not show its restored photos (Android 16 or newer).** With apps made for Android 16 or newer, such a phone may treat the photos and videos in app media like those of another app, because phonehop wrote them. Allow the app to access photos and videos in the phone's settings.

**The cable was pulled.** Plug it back in within 2 minutes and phonehop carries on. If it stops anyway, run the same command again. A restore skips what is already on the phone and finishes the file it was writing; use the same computer and the same connection for that. A backup starts again in a new folder. Delete the unfinished one when the new one is done. [More about interruptions](docs/how-phonehop-keeps-data-safe.md#when-something-goes-wrong)

## Roadmap

| Version | What it adds | Status |
|---|---|---|
| 0.1 | Photos, videos and files, encrypted backups | Done |
| 0.2 | Apps and permissions; with root also app data, Wi-Fi networks and device IDs; ready-made downloads (with the next release) | Pre-release |
| 0.3 | Moving straight from one phone to another, and a terminal interface with an easy and an advanced mode | Next |
| 0.4 | Contacts, messages, call history and calendar | Planned |
| 0.5 | A graphical interface in your browser | Planned |
| 0.6 | iPhone to Android: photos, contacts, messages, call history and calendar | Planned |

Plans can change. Ideas are welcome as [issues](https://github.com/danlniel/phonehop/issues/new/choose).

## Contributing

Bug reports, phone test results and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build and test phonehop, and what personal data to remove from a report.

## Security

Please report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE)
