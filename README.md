<div align="center">

<img src="assets/logo.svg" alt="phonehop logo" width="120" height="120">

# phonehop

**Back up an Android phone to your computer, restore it, or move straight to a new phone.**

[![CI](https://github.com/danlniel/phonehop/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/danlniel/phonehop/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/danlniel/phonehop?include_prereleases&label=release)](https://github.com/danlniel/phonehop/releases) [![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE) [![Platforms: macOS, Linux, Windows](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](#quick-start)

<p>
<picture>
<source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/page-home-dark.png">
<img src="assets/screenshots/page-home-light.png" alt="The start of phonehop's page: Back up a phone, Restore a backup to a phone, Move to a new phone, Export a backup to files. Below it, two connected phones, both ready." width="700">
</picture>
</p>

</div>

phonehop is one small program for macOS, Linux and Windows, with a page in your browser, a full-screen terminal interface and commands. It copies your photos, files, contacts, messages, apps and more from an Android phone to a folder on your computer, and puts them back on the same phone or another one. With both phones plugged in, it can also copy straight from the old one to the new one. From an [iPhone](#coming-from-an-iphone) it takes contacts, messages, photos and more, out of a backup that Finder or the Apple Devices app made. It also reads the [files of the Android app SMS Backup & Restore](#files-of-sms-backup--restore). It is for anyone who is changing phones, resetting one, or wants a copy of their data that they control.

- **No root needed.** Before it starts, phonehop shows what it can copy from your phone, and the reason for anything it cannot.
- **Nothing to install on the phone.** It works over USB with Android's own debugging connection. For contacts, messages, calls and the calendar it puts one small file on the phone, and deletes it right after.
- **Your backups stay yours.** They are encrypted with a password you choose, in standard formats you can open without phonehop.
- **Copes with a pulled cable.** It waits for the phone to come back. A restore or a move that was stopped carries on when you run it again.
- **Careful with what is already there.** It keeps the files your phone has, unless you ask to replace them. [How phonehop keeps your data safe](docs/how-phonehop-keeps-data-safe.md)
- **Complete apps.** The apps you installed come back with their split files and the permissions you had granted, still linked to their original store if the phone has it.
- **More on a rooted phone.** App data, Wi-Fi networks and device IDs too.

> [!WARNING]
> **phonehop is in pre-release. Do not use it as your only backup yet.**
>
> - **It needs more tests on real phones.** Version 0.2.1 was tested on one, shortly before its last fixes: Android 16, not rooted, from macOS. It backed up real WhatsApp media, and brought a deleted photo and voice note back to the same phone. Reading the files of SMS Backup & Restore (0.7) and the backup of an iPhone (0.6), the page in the browser (0.5), everything new in 0.4 (contacts, messages, call history, calendar, and exporting a backup) and in 0.3 (moving from phone to phone, the full-screen interface), the last fixes of 0.2.1, restoring to another phone, locked phones, all root features, Linux and Windows have had only automated tests, with simulated phones and emulators of Android 9 to 14, 16 and 17. The backup of an iPhone was tested with made-up ones and with one real, encrypted backup of iOS 15 that is published for tests, not yet with a newer iOS. The files of SMS Backup & Restore were all made-up ones. The page has run only in Chrome and Firefox on macOS and Linux, not yet in Safari or Edge, on Windows, or with a screen reader. So compare the numbers of contacts and messages on both phones before you wipe one. Please [report](https://github.com/danlniel/phonehop/issues/new/choose) how it works on your phone.
> - **In rare cases a restore replaces a file it should keep,** for example one that an app saves while its folder is being sent. So leave the phone alone while a restore runs. [All known gaps](docs/how-phonehop-keeps-data-safe.md#known-gaps)

## Quick start

### 1. Get phonehop

From version 0.2.1 on, there are ready-made downloads on the [Releases](https://github.com/danlniel/phonehop/releases) page. Or build phonehop from source with [Rust](https://rustup.rs) 1.89 or newer and a C compiler:

```bash
cargo install --git https://github.com/danlniel/phonehop --locked phonehop
```

#### Ready-made downloads (from version 0.2.1 on)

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

Open a terminal in the unpacked folder and start the program with `./phonehop` (`.\phonehop.exe` on Windows), or move it to a folder on your `PATH`. The examples below just say `phonehop`. On Windows, a double click on `phonehop page.cmd` in that folder opens the page of step 3.

### 2. Set up the phone (once)

1. Open Settings > About phone and tap **Build number** 7 times.
2. Open Settings > System > Developer options and turn on **USB debugging**.
3. Plug in the cable, unlock the phone and tap **Allow**.

Samsung: turn off Auto Blocker first. Xiaomi: also turn on **Install via USB** and **USB debugging (Security settings)**.

### 3. Back up, restore or move

Run `phonehop gui`. It opens a page in your browser: pick what to do and follow it. Leave the terminal open meanwhile.

<p>
<picture>
<source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/page-choose-dark.png">
<img src="assets/screenshots/page-choose-light.png" alt="The page with what to back up: photos, files, app media, apps, permissions, contacts, messages, call history and calendar are ticked, each with its size or number. App data, Wi-Fi networks and device ID need a rooted phone." width="49%" align="top">
</picture>
<picture>
<source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/page-running-dark.png">
<img src="assets/screenshots/page-running-light.png" alt="The page during a backup: a progress bar, how much is copied, the speed, the time left, and a Stop button." width="49%" align="top">
</picture>
</p>

The page is only for this computer and for you. Nothing goes to the internet, and phonehop prints a link with a secret code: do not share it. If no browser opens, open that link yourself.

Prefer the terminal? Run `phonehop` on its own and pick with the arrow keys, Space and Enter. Press `a` for single apps, folders and options, and `?` for every key of a screen.

<img src="assets/screenshots/terminal-choose.png" alt="The same choices in the terminal, as a list with [x] for what is ticked. The last line names the keys." width="49%"> <img src="assets/screenshots/terminal-running.png" alt="A backup in the terminal: a progress bar, how much is copied, the speed and the time left." width="49%">

Or use the commands:

```bash
phonehop check                         # what can be backed up, and how big it is
phonehop backup --to ~/PhoneBackups    # back up everything available; asks for a password
phonehop restore ~/PhoneBackups/phonehop_20261221-143000Z_Pixel-7
phonehop devices                       # with both phones plugged in: shows their serials
phonehop transfer --from OLD_SERIAL --to NEW_SERIAL
phonehop iphone                        # the iPhone backups on this computer
```

phonehop uses `adb`, Google's tool for talking to Android phones. If you don't have it, phonehop offers to download Google's official platform-tools, in a fixed version with a verified checksum. On ARM Linux, install `adb` from your distribution instead, because Google's Linux version is only for Intel and AMD.

## Sample output

From Android emulators, shortened where you see `…`:

```console
$ phonehop check
Google sdk_gphone64_arm64 · Android 17 · not rooted (emulator-5554)

  Photos & videos                        ready          57.5 MB used on the phone
  Files & downloads                      ready          308.0 KB used on the phone
  …
  App data (logins, chats, game saves)   locked         Needs a rooted phone
  Contacts                               ready          40 contacts
  Messages                               ready          50 messages
  Call history                           ready          40 calls
  Calendar                               ready          40 events
  …
```

```console
$ phonehop backup --no-encrypt --to backups
Starting backup of Google sdk_gphone64_x86_64 (emulator-5554) (about 3.0 MB)
This computer stays awake until phonehop is done. Keep it plugged in, and a laptop open.
  skipped  appdata                      Needs a rooted phone
  skipped  wifi                         Needs a rooted phone
  …
  photos:DCIM (about 24.0 KB)
  done     photos:DCIM                  1 files, 0.0 MB
  …
  files:Download (about 2.9 MB)
  done     files:Download               1 files, 2.9 MB
  …
This version of phonehop does not copy RCS chats (the messaging app keeps them for itself), …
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
| Contacts and calendar | Yes. A restore adds the phone's own; those of an account, such as Google, come back when you sign in | The same |
| Messages (SMS and MMS, with pictures) | Yes, on Android 10 or newer | The same |
| Call history | Yes, on Android 12 or newer | The same |
| App data (logins, chats, game saves), including `Android/data` and `Android/obb` | No, Android blocks it | Yes, in backups with a password |
| Wi-Fi networks | No, reading the passwords needs root | Yes, in backups with a password (restoring them needs Android 11 or newer, not root; hidden networks need Android 12 or newer) |
| Device ID (the Android ID each app sees) | No | Yes, in backups with a password, when you ask for it with `--only` |

App data, Wi-Fi passwords and device IDs hold logins and secrets, so phonehop puts them only in backups that have a password.

**An old phone with Android 9, 10 or 11** does not let phonehop read its call history, and with Android 9 not its messages either. The app SMS Backup & Restore can save them on that phone, and phonehop [reads the app's files](#files-of-sms-backup--restore).

`phonehop check` shows the exact list for your phone. A size "used on the phone" is the space that the files take there; the summary of a backup counts the bytes in the files, which is usually a little less.

This version of phonehop does not copy RCS chats (the messaging app keeps them for itself), message drafts and messages that were not sent, voicemail, blocked numbers, an SD card, a work profile, Samsung's Secure Folder, or apps that came with the phone (only their app media). `backup`, `transfer` and `verify` say so at the end.

RCS chats are the messages that Google Messages sends over the internet. That app keeps them for itself, so it has to move them itself. Android's shared message database can have a part of them, mostly some that you received. phonehop copies what Android shows of these, so a chat can arrive with gaps or with one side only. Where Android lists a group under a long address in place of its people, phonehop takes the people from the group's messages; your own number can be among them when nothing in the backup says which number is yours. Do not count on it.

## Commands

| Command | What it does |
|---|---|
| `phonehop gui` | Opens a page in your browser to back up, restore, move and export; `--no-browser` only prints its link |
| `phonehop devices` | Lists the connected phones |
| `phonehop check` | Shows what can be backed up, with sizes and reasons; `--apps` lists every app |
| `phonehop backup --to FOLDER` | Makes a new backup inside the folder |
| `phonehop restore BACKUP` | Restores a backup to the connected phone |
| `phonehop export BACKUP --to FOLDER` | Writes what is in a backup as files for other programs, inside the folder; needs no phone |
| `phonehop transfer --from OLD --to NEW` | Copies straight from one phone to another; the old phone is only read |
| `phonehop check --from OLD --to NEW` | Shows what a move would copy, with sizes and reasons, and moves nothing |
| `phonehop iphone [FOLDER]` | Lists the iPhone backups on this computer, or in a folder. `restore`, `export` and `inspect` take the folder of one as BACKUP |
| `phonehop verify BACKUP` | Checks that a backup is undamaged and that it finished |
| `phonehop inspect BACKUP` | Shows what is inside a backup, or inside files of SMS Backup & Restore |

`restore`, `export` and `inspect` also take [files of SMS Backup & Restore](#files-of-sms-backup--restore) as BACKUP: one file, or the folder with all of them. `verify` does not, because these files have no checksums.

**Before you wipe a phone,** run `phonehop verify` on the backup. If the backup has a password, phonehop asks for it; without it, only part of the check is possible. If you set a password and `verify` says "not encrypted", somebody has replaced the backup. It says "Backup is OK" only when the backup is undamaged and finished; otherwise it names what is missing. Also read any warnings it lists, and check that the summary of `phonehop backup` shows nothing you need as `skipped`. Some things are not copied, even when the backup is OK: [what to check before you wipe a phone](docs/how-phonehop-keeps-data-safe.md#before-you-wipe-a-phone).

With more than one phone connected, choose one with `-d SERIAL`. phonehop runs one job per phone at a time; the same phone over USB and over Wi-Fi counts as two phones. `phonehop COMMAND --help` lists every option.

**The computer stays awake** while a backup, a restore or a move runs, on macOS and on Linux with systemd. On Windows, and where systemd does not let it (in most containers and in WSL), phonehop cannot do that and says so: set the computer not to sleep yourself. Keep a laptop plugged in and open.

### Choosing what to copy

| Option | Works with | What it does |
|---|---|---|
| `--only photos,files` | backup, restore, transfer, export | Only these kinds: `photos`, `files`, `appmedia`, `apps`, `permissions`, `appdata`, `contacts`, `messages`, `calls`, `calendar`, `wifi`, `deviceid`. A kind named here that this phone cannot do (no root, too old an Android) counts as failed: exit code 2. An export takes only `photos`, `files`, `appmedia`, `contacts`, `messages`, `calls` and `calendar` |
| `--apps com.example.chat` | backup, restore, transfer | Only these apps, separated by commas: their app media, APK files, permissions and data. Photos and files are still included unless you leave them out with `--only` |
| `--exclude 'Download/*.iso'` | backup, transfer | Skips matching files; can be repeated. `*` stands for any characters and `?` for one; `\*` and `\?` stand for the character itself. phonehop tells you when a pattern left nothing out |
| `--skip-folder Movies` | restore | Leaves out one folder: a top-level one, or `Android/media/APP` for one app's media; can be repeated |
| `--overwrite` | restore, transfer | Replaces files the phone already has. Without a terminal, or with `--json`, it also needs `--yes` |
| `--contacts-to-google` | restore, transfer | On Android 16 or newer, when new contacts go to an account such as Google: puts the phone's own contacts there too, which uploads them. phonehop asks first; `--yes` does not include it. Without a yes, the contacts are skipped. When `--only` names them and nobody could be asked, as in a script or with `--yes`, they count as failed: exit code 2 |
| `--hidden-photos` | restore, export | From the backup of an iPhone: also the photos of the Hidden album. On the phone they go to `Pictures/iPhone hidden`, which the gallery does not show |
| `--keep-copy FOLDER` | transfer | Also keeps a normal backup on this computer. It is made first, then restored, so the move takes longer |

### Scripts

Without a terminal to ask in, a restore or a move starts right away, even without `--yes`; only `--overwrite` needs it.

| Option | Works with | What it does |
|---|---|---|
| `--json` | every command | Prints JSON instead of text, and never asks anything. A restore or a move then starts right away |
| `--password-file FILE` | backup, restore, export, verify, inspect, transfer with `--keep-copy` | Reads the password from the first line of a UTF-8 text file; or set `PHONEHOP_PASSWORD` |
| `--no-encrypt` | backup, transfer with `--keep-copy` | Makes a backup without a password; app data, Wi-Fi networks and device IDs then stay out of it. Contacts and messages are in it, and anyone who gets the folder can read them |
| `--yes` | restore, transfer | Answers yes to the questions, including replacing app data and moving or restoring device IDs. Without it, scripts skip those two. When `--only` names them and nobody could be asked, they count as failed: exit code 2. A no in the terminal skips them |
| `--pause-play-protect` | restore, transfer | Pauses Play Protect's check while apps install; `--yes` does not include this |
| `--download-adb` | every command | Downloads adb without asking if it is missing |

| Exit code | Meaning |
|---|---|
| 0 | Done |
| 1 | Failed |
| 2 | Finished, but some items failed. For `verify`: undamaged, but the backup is incomplete, or the password is needed to tell |
| 64 | The command was not used correctly |

**Password files.** A new backup refuses a password that starts or ends with a space, because you would not see the space when you type the password later. For an existing backup, phonehop tries the line without the invisible byte order mark that some Windows programs add, then the line exactly as it is, then without spaces around it, then with letters such as `ü` spelled the other way (see below), then with a byte order mark. So backups that an older phonehop made from such a file still open. Keep the file as it is while you have such a backup.

**Letters such as `ü` or `é`** can be stored in two ways that look the same. If the password that you give does not open a backup, phonehop tries the other one, too, before it says "wrong password". Other programs, such as `age`, need the one that the backup was made with.

**A password for a backup that has none** is an error with `--password-file`, and a warning with `PHONEHOP_PASSWORD`. If you did make that backup with a password, somebody has replaced it, so do not use it.

If the program that reads phonehop's output stops early, as in `phonehop backup --json | head -1`, the job still runs to its end.

## Moving to a new phone

Plug both phones into the computer and run `phonehop gui` or `phonehop`, or `phonehop transfer --from OLD --to NEW`. A move needs no backup and no password. Photos, files and app media go straight from one phone to the other and never touch the computer's disk; apps and their data, contacts, messages, calls and the calendar pass through an encrypted temporary folder, one at a time, and are deleted right after. With `--keep-copy`, everything goes through a normal backup on the computer instead.

- **Only what the new phone lacks is sent.** If a move stops, run it again: it sends the rest and finishes the file it was writing.
- **A file the old phone cannot read is not moved, and the report names it.** Copy it another way before you wipe the old phone.
- **What can move:** photos, files, app media, contacts, the calendar, apps and their permissions always. Messages need Android 10 or newer on both phones, and call history Android 12 or newer. If only the old phone is too old for that, the app SMS Backup & Restore can save them there, and phonehop [reads its files](#files-of-sms-backup--restore). App data and device IDs need root on both phones, and device IDs move only when you choose them; Wi-Fi networks need root on the old one and Android 11 or newer on the new one. `phonehop check --from OLD --to NEW` shows it before anything moves.
- **Don't open the moved apps until phonehop is done.** Chat apps look for their backup in their media when they first start.
- **Afterwards:** sign in to your apps; move two-step login codes with the app's own export; open your chat apps and check the chats. If an app asks you to get it from Google Play, install it from there. With app data moved, don't use the same app on both phones. **Keep the old phone until all of this works.**
- If a phone is lost during a move, plug it back in and **unlock it**: with Android's USB protection, a locked phone does not connect again.

The full-screen interface works with the keyboard only. Every state is a word or a mark, so it also reads without colour (`NO_COLOR=1`). It puts the cursor on the selected row and draws no spinner. With a screen reader, the commands are easier to follow, and they can do everything that the screens can.

The page works with the keyboard alone, and each field and button has a name that a screen reader can read. Nobody has tried it with one yet.

## Coming from an iPhone

phonehop reads a backup that Finder, iTunes, the Apple Devices app or `idevicebackup2` made of an iPhone, and puts what is in it on an Android phone. It can also [export](#your-data-stays-readable-without-phonehop) it to files. It only reads the backup, and it does not talk to the iPhone.

1. Connect the iPhone to this computer. Open it in Finder on a Mac, or in the Apple Devices app or iTunes on Windows.
2. Choose to back up everything on the iPhone to this computer. Switch on **Encrypt local backup** and set a password: only an encrypted backup has the call history. Then press **Back Up Now**.
3. Run `phonehop iphone`. It lists the backups with their folders. On a Mac, macOS first wants "Full Disk Access" for your terminal, or a copy of the backup's folder in another place; phonehop says so.
4. Connect the Android phone and run `phonehop restore FOLDER`, or pick the folder in `phonehop gui`.

| From the iPhone | On the Android phone |
|---|---|
| Photos and videos | As they are, HEIC and HEVC too, with their dates. An edited photo comes as you see it, with the original in `Pictures/iPhone originals`. A Live Photo becomes a photo and a short video |
| Contacts | Those of iCloud and of the iPhone itself, with pictures and groups. Those of Google come back when you sign in |
| Calendars | The same. Subscribed calendars are named, so that you can subscribe again |
| Call history | From an encrypted backup, with FaceTime calls that have a phone number |
| Messages | iMessage, SMS and MMS, with pictures and files. Android 10 or newer. Reactions and effects are left out |
| Apps, their data, Wi-Fi, passwords, notes, health | No |

- **What is only in iCloud is not in the backup.** With "Optimize iPhone Storage" most photos are only there. phonehop says how many are missing. To get them: Settings, your name, iCloud, Photos, Download and Keep Originals, then back up again.
- **Turn off iMessage before you move the SIM,** and FaceTime too. Otherwise texts from other iPhones may still go to the iPhone.
- **WhatsApp and other apps move their chats themselves.** Look in the app before you wipe the iPhone.
- **Nothing comes twice,** also from a newer backup of the same iPhone. [What is left out, and why](docs/how-phonehop-keeps-data-safe.md#from-an-iphone)

## Files of SMS Backup & Restore

[SMS Backup & Restore](https://www.synctech.com.au/sms-backup-restore/) is an Android app that saves messages and calls as files. phonehop shows what is in these files, puts it on an Android phone, or [exports](#your-data-stays-readable-without-phonehop) it as pages for your browser. phonehop and SyncTech, the maker of the app, are not connected.

1. Get the files onto this computer, into one folder. By default the app keeps them where a computer cannot see them. There are three ways:
   - **With the USB cable:** in the app, open Menu > Settings > Backup location > Local backup folder and choose a folder. Make a new backup, connect the phone and copy that folder. Finder on a Mac does not show Android phones, so one of the other ways is easier there.
   - **Send them:** open Menu > View backups, choose the tab **Local**, tap the three dots and then **Send File**. Messages and calls are separate files, so send both.
   - **From the cloud:** if the app saves to Google Drive, Dropbox, OneDrive or WebDAV, download the files from there.
2. Run `phonehop inspect FOLDER`. It says how many files it reads and lists the newest 20; with `--json` all of them: look whether the number is right. It also says what comes, and what stays behind and why.
3. Connect the Android phone and run `phonehop restore FOLDER`, or pick the folder in `phonehop gui`. For pages instead, run `phonehop export FOLDER --to DIR`, which needs no phone.

In place of the folder you can name one file, `.xml` or `.xml.zip`.

| In the files | On the Android phone |
|---|---|
| Messages: SMS, and MMS with pictures and groups | Android 10 or newer |
| Call history | Android 12 or newer |

- **Nothing comes twice.** All files of a folder are read together, but not those in folders inside it. Most people have many files that repeat each other: each message and each call comes once, and a second restore adds nothing.
- **Pictures come only when the app saved them.** It can also make backups without them.
- **RCS chats come as far as the app saved them,** and that can be only a part. Sent ones are missing from about May or June 2026 on, because [the app can no longer read them](https://www.synctech.com.au/faqs/why-are-my-outgoing-rcs-messages-not-being-backed-up/). End-to-end encrypted ones can be missing, too, unless the app was the phone's messaging app while it made the backup: [what its maker says](https://www.synctech.com.au/faqs/why-are-some-messages-missing-from-the-backup/).
- **A damaged file is named,** and what can still be read of it comes. If several files were joined into one, all of them are read.
- **Unpack a file with a password first,** for example with 7-Zip. Do the same with a ZIP file that has several XML files, into a folder: phonehop reads only the first one, and says so.
- **The files are not encrypted.** Anyone who gets them can read your messages. Delete them when you no longer need them.
- **No real file has been tried yet, only made-up ones.** So compare the numbers with those that the app shows, and keep the files until you have looked at the new phone. [What is left out, and why](docs/how-phonehop-keeps-data-safe.md#from-files-of-sms-backup--restore)

## Apps

A backup keeps each app's APK files, its version and the store it came from. A restore installs the apps that the phone does not have or has in an older version. It never downgrades an app.

- **Play Protect** may ask about each app that is installed. phonehop can pause its "Verify apps over USB" check during a restore. It asks you first, and always puts the setting back as it was. If phonehop is stopped before it can do that, its next run does it.
- **App data** (root) replaces the data of the app on the phone, so phonehop asks first. It goes only into the same or a newer version of the app; an older app keeps its own data. Some apps tie their login to the phone's hardware, so you may have to log in again.
- **Stopped apps.** To copy an app's data (root), phonehop stops the app, and Android keeps it stopped until you open it: until then it gets no alarms or messages. After a backup with app data, open your alarm, chat and mail apps once. phonehop puts your keyboard and accessibility services back itself, as Android switches them off when it stops their app.
- **Device IDs** (root) are restored only when you ask for them. This restarts the phone's screen, so phonehop asks first.

## Contacts, messages, calls and calendar

- **Nothing comes twice.** A restore adds only what the phone does not have yet. It changes and deletes nothing that is there. [What counts as already there](docs/how-phonehop-keeps-data-safe.md#contacts-messages-calls-and-calendar)
- **What belongs to an account stays with it.** Contacts and events of Google or another account are in the backup, but a restore leaves them out: they come back when you sign in. On Android 16 or newer, a phone can be set to put every new contact into an account. Then phonehop asks before it uploads yours.
- **Unsent messages and drafts stay on the old phone.** Android shows them only to the messaging app. phonehop never sends a message.
- **Android keeps only the last 500 calls of a SIM,** so older ones can go away with the next call. They stay in the backup.
- **Open your messaging app once afterwards.** Many picture messages take a while: about 15 a second on an emulator, and a phone may be slower. With more than 5,000, phonehop says how long it will take.

## Your data stays readable without phonehop

`phonehop export BACKUP --to FOLDER` turns a backup into files that you can use without phonehop and without a phone: photos and videos in the phone's folders and by month, contacts as `.vcf`, calendars as `.ics`, and messages and calls as pages for your browser. Photos and other files keep their dates. The page of `phonehop gui` and the full-screen interface do the same with "Export a backup to files".

```
FOLDER/phonehop_20261221-143000Z_Pixel-8_export/
  Contacts/Phone.vcf                       the phone's own contacts
  Contacts/com.google.vcf                  one file for each account
  Calendar/Home.ics                        one file for each calendar
  Calls.html                               newest first
  Messages/index.html                      the conversations, the latest first
  Messages/Ada.html                        one page for each, the oldest message first
  Messages/files/000001-1.jpg              the attachments
  Photos/DCIM/Camera/2026-03/IMG_1.jpg     the phone's folder, then the month
  Files/Download/doc.pdf                   as on the phone
  App media/com.example.chat/…             as on the phone
  README.txt
```

**An export is not encrypted, also when the backup is.** Anyone who can open its folder can read your messages. Delete it when you no longer need it.

Apps, app data and Wi-Fi passwords stay in the backup. Import only `Contacts/Phone.vcf` into an account that already has its own contacts. Google Calendar takes `.ics` files of up to 1 MB.

A backup is a folder of standard files: tar archives compressed with [zstd](https://facebook.github.io/zstd/), and encrypted with [age](https://age-encryption.org) when you set a password. `README.txt` inside every backup has the commands to unpack it by hand. Contacts are vCard files and calendars are iCalendar files, which other programs can import. Messages and calls are JSON lines. To check the files for damage without the password, run `phonehop verify` and press Enter when it asks for the password, or `sha256sum -c checksums.sha256` in the backup's folder.

An encrypted backup cannot be opened without its password, and phonehop cannot recover a lost one. Keep the password somewhere safe.

A restore keeps the files' original dates and refreshes the gallery when it is done.

## Troubleshooting

**"No phone found", or the phone is "unauthorized".** Unlock the phone and tap **Allow** when it asks about USB debugging. If it doesn't ask, open Developer options, choose **Revoke USB debugging authorizations**, and plug the cable in again. Some cables only charge, so try another one.

**Linux: the phone has "no permissions".** Your user may not open the phone's USB connection. Install the udev rules for Android phones (on Debian and Ubuntu: `sudo apt install android-sdk-platform-tools-common`), then plug the phone in again.

**The phone is "offline", or in "recovery".** Offline: unplug the phone, plug it in again and unlock it. Recovery: restart the phone normally.

**"Wrong password", but you are sure it is right.** If the backup was made with `--password-file`, use the same file again. Its first line may hold a space that you do not see.

**Xiaomi, Redmi or POCO: apps don't install.** Turn on **Install via USB** in Developer options, and watch the phone during the restore, because it may ask about each app.

**Xiaomi, Redmi or POCO: no permission is granted, messages can't be written, or Play Protect can't be paused.** Turn on **USB debugging (Security settings)** in Developer options, then run the same restore again.

**Samsung: USB debugging can't be turned on, or apps don't install.** Turn off **Auto Blocker** in Settings > Security and privacy. You can turn it on again afterwards.

**A restore seems stuck while it installs apps.** Look at the phone: Play Protect may be waiting for an answer. To avoid that, let phonehop pause it when it asks, or use `--pause-play-protect`.

**Not enough space.** Free up space on the phone and run the same restore again; files that are already there are skipped. For a backup, use another drive with `--to`, or copy less with `--only` or `--exclude`.

**An app does not show its restored photos (Android 16 or newer).** With apps made for Android 16 or newer, such a phone may treat the photos and videos in app media like those of another app, because phonehop wrote them. Allow the app to access photos and videos in the phone's settings.

**Old messages don't show in the messaging app.** Close it, open it again and give it a minute. phonehop's report says how many were added.

**The contacts were not added, because new contacts go to an account.** Answer yes when phonehop asks, or use `--contacts-to-google`; this uploads them. To keep them on the phone only, choose "Device" for new contacts in the Contacts app. Then run the same command again.

**An app asks you to get it from Google Play** after a restore or a move. Some apps check that the Play Store installed them. Install the app from Google Play; phonehop cannot do that for you.

**The computer went to sleep during a job.** Run the same command again. A restore or a move sends only what is missing; a backup starts again in a new folder.

**The cable was pulled.** Plug it back in within 2 minutes and unlock the phone, and phonehop carries on. If it stops anyway, run the same command again. A restore or a move skips what is already on the phone and finishes the file it was writing; use the same computer and the same connection for that. A backup starts again in a new folder. Delete the unfinished one when the new one is done. [More about interruptions](docs/how-phonehop-keeps-data-safe.md#when-something-goes-wrong)

**No page opens.** Open the link that `phonehop gui` shows in the terminal yourself. On a computer you reach with `ssh`, forward the link's port under the same number, `ssh -L PORT:127.0.0.1:PORT HOST`, and open the link on your own computer.

**Safari says that the connection is not secure.** The page is plain `http://` because it does not leave your computer. Use another browser, or turn off "Warn before connecting to a website over HTTP" in Safari's settings. phonehop has not been tried in Safari yet.

**The page says "This page is closed".** The link that phonehop gives the browser works only once, and only for a minute, and its tab is closed when you open the link that the terminal shows. A tab from an earlier start of phonehop is closed too. Open the terminal's link: it opens the page again, where it was.

## Contributing

Bug reports, phone test results and pull requests are welcome. Ideas are welcome as [issues](https://github.com/danlniel/phonehop/issues/new/choose). [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build and test phonehop, and what personal data to remove from a report.

## Security

Please report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE)
