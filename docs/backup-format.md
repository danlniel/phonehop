# Backup format, version 1

This page describes the files in a phonehop backup: what they are called, what is in them, and what a program that reads them has to know.

Everything uses common formats: tar, zstd, [age](https://age-encryption.org), JSON and SHA-256. You can open a backup without phonehop. The `README.txt` in every backup says how.

## The folder

A backup is one folder, `phonehop_<date>-<time>Z_<model>`, for example `phonehop_20260102-030405Z_Pixel-7`. The time is UTC. Every character of the model other than `A-Z a-z 0-9 -` becomes `-`. When that folder exists already, the backup goes into `…-2`, then `…-3`, and so on.

```
phonehop_20260102-030405Z_Pixel-7/
  header.json                               format, version, encrypted or not
  README.txt                                how to unpack by hand
  media/<folder>.0001.tar.zst               photos and files, one series per top-level folder
  media/<number>.0001.tar.zst.age           the same in an encrypted backup
  appmedia/<app>.0001.tar.zst               what one app keeps in Android/media (from 0.2.1 on)
  appmedia/<number>.0001.tar.zst.age        the same in an encrypted backup
  apps/<key>/apk.0001.tar.zst[.age]         the APK files of one app
  apps/<key>/data.0001.tar.zst.age          the data of one app
  contacts.0001.tar.zst[.age]               contacts (from 0.4.0 on, like the next three)
  calls.0001.tar.zst[.age]                  the call history
  calendar.0001.tar.zst[.age]               calendars
  messages.0001.tar.zst[.age]               SMS and MMS
  wifi.0001.tar.zst.age                     Wi-Fi networks
  deviceid.0001.tar.zst.age                 device IDs
  manifest.json[.age]                       what the backup holds
  checksums.sha256                          a checksum for every part, the manifest and the report
  report.json[.age]                         the result of every item
```

On macOS and Linux, only the owner of a new backup can open its folder (mode 700) and its files (600).

`.age` is there only in an encrypted backup. App data, Wi-Fi networks and device IDs hold passwords and logins, so they are only ever written to an encrypted backup.

The files are written in this order: `header.json`, `README.txt`, the parts, `manifest.json`, `checksums.sha256`, `report.json`. **A backup without a report was interrupted.** What it is still good for is in [How phonehop keeps your data safe](how-phonehop-keeps-data-safe.md#backups).

Every file except `README.txt` is first written under a name that ends in `.partial`, then synced to the disk, then renamed. A file with its final name is a whole file. When a series cannot be finished, for example because the disk is full, all its parts are removed.

While a backup runs, `reserve.partial` takes 16 MB of the disk. It is deleted before the manifest is written, so that the last files still fit when the parts have filled the disk. A backup that was killed may still have it, or another `.partial` file; no reader needs them.

## `header.json`

Never encrypted, so a program can tell what it has before it asks for a password.

```json
{
  "format": "phonehop-backup",
  "version": 1,
  "encrypted": true,
  "created_by": "phonehop 0.2.0"
}
```

A reader refuses a `format` it does not know and a `version` higher than its own.

## Parts and series

A **part** is one file: a tar archive, compressed with zstd, then encrypted with age if the backup has a password. Each part can be opened on its own.

A **series** is all the parts that belong together. Its name is usually the path without the number and the endings: the series `media/DCIM` has the parts `media/DCIM.0001.tar.zst`, `media/DCIM.0002.tar.zst`, and so on. A reader must take both from the manifest (`series` and `path` of each part) and never work out one from the other.

| Series | Holds | Paths inside the tar |
|---|---|---|
| `media/<folder>` | One top-level folder of the phone's shared storage | From the storage's root: `DCIM/Camera/a.jpg` |
| `appmedia/<app>` | App media: one folder of `Android/media`, usually named after an app | From the storage's root: `Android/media/<app>/…` |
| `apps/<key>/apk` | One app's APK files | `base.apk` and its split APKs |
| `apps/<key>/data` | One app's data | `ce/…`, `de/…`, `ext/…`, `obb/…` (see below) |
| `contacts` | Contacts | `contacts/0001.vcf`, … |
| `calls` | The call history | `calls/0001.jsonl`, …, `sims.json` |
| `calendar` | Calendars | `calendar/0001.ics`, … |
| `messages` | SMS and MMS | `sms/0001.jsonl`, …, `mms/000001/message.json` and its files, …, `sims.json` |
| `wifi` | Wi-Fi networks | `wifi.json` |
| `deviceid` | Device IDs | `ssaid.json` |

- **Key.** `<key>` is the package name in a plain backup, and a number (`0001`, `0002`, …) in an encrypted one. The manifest says which app each number is.
- **Folder names.** In an encrypted backup, the files of `media/DCIM` are not called `DCIM`: they have a number (`media/0001.0001.tar.zst.age`), because the names of folders tell which apps someone uses. The same goes for `appmedia/<app>`, with numbers of its own. The series keeps its name in the manifest. Backups made by 0.2.0 and older have the folder's name in both.
- **Photos or files.** `DCIM`, `Pictures` and `Movies` belong to the category `photos`, every other folder to `files`. Of `Android`, only `Android/media` is read in shared storage: it belongs to the category `appmedia`.
- **App media is not secret-only.** Like photos, it is also in backups without a password. It needs no root.
- **Contacts, calls, calendars and messages are not secret-only either.** Without a password, anyone who gets the folder can read them. A kind that the phone has nothing of has no part.
- **Splitting.** A new part starts when the current one already holds 2 GiB of tar data, counted as 512 bytes per entry plus the content rounded up to 512. It also starts when the next file would take the part to nearly 4 GiB, because FAT32 drives hold no larger file. One file is never split, so a part with a very big video can still be larger. On a FAT32 drive that folder fails, and the report names the file.
- **File names.** Part names must also work on Windows. Characters that Windows refuses (`< > : " \ | ? *` and control characters) become `_`, and so does a dot or space at the end. If two folders then share a name, the second one gets `~2`. The real name is in the manifest, in `series`.

### Inside the tar

- GNU headers. Names longer than a header holds are in `L` and `K` headers.
- Date and mode are kept (APK files always get mode 644). User and group are always 0, and SELinux labels are not stored: a restore takes both from the target phone.
- Folders, files and links only. Anything else on the phone is skipped with a warning, and so is a link that may point outside its folder (see [Reading a backup safely](#reading-a-backup-safely)).
- Paths and link targets are UTF-8. On a phone a name can be any bytes: what is not valid UTF-8 is stored as U+FFFD (`�`). When that name is taken, a number comes before its extension (`�� (2).jpg`), and a name of more than 255 bytes is shortened. What is in a folder that gets another name goes along. The report has a warning with the real bytes and the new name.

### App data

| Prefix | Folder on the phone |
|---|---|
| `ce/` | `/data/data/<package>` |
| `de/` | `/data/user_de/0/<package>` |
| `ext/` | `Android/data/<package>` in the shared storage |
| `obb/` | `Android/obb/<package>` in the shared storage |

The folders `cache`, `code_cache` and `lib` are left out; in `ext` and `obb` also `Cache` or any other spelling of the first two, because shared storage takes it for the same folder. A `lib` folder in `ext` or `obb` can hold the user's own files, so the report of the backup names it.

### Contacts

`contacts/0001.vcf`, `0002.vcf`, …: vCard 3.0, UTF-8, lines of at most 75 bytes. A new file starts after about 8 MiB; a card is never cut in two. There is one card per contact and account, as Android keeps them. phonehop reads only cards that it wrote.

| Property | Holds |
|---|---|
| `FN` | The name that is shown. A contact without a name has its company, number or address here, and `N:;;;;` |
| `N`, `X-PHONETIC-FIRST-NAME`, `X-PHONETIC-MIDDLE-NAME`, `X-PHONETIC-LAST-NAME` | The name in its parts |
| `TEL`, `EMAIL`, `ADR`, `URL` | With `TYPE=` for the types that vCard has, and `PREF` for the first choice |
| `ORG`, `TITLE`, `NICKNAME`, `NOTE` | As in vCard. `ORG` is company and department |
| `BDAY` | A birthday. Without a year, as Apple writes it: `BDAY;X-APPLE-OMIT-YEAR=1604:1604-04-15` |
| `X-ABDATE`, `X-ABRELATEDNAMES` | Other dates and related people, with Apple's names |
| `item1.X-ABLabel` | The label of the property with the same `item1.`: the user's own word, or one of Apple's such as `_$!<Mother>!$_` |
| `CATEGORIES` | The titles of the contact's groups |
| `PHOTO;ENCODING=b;TYPE=JPEG` or `PNG` | The photo in its full size |
| `X-PHONEHOP-STARRED` | `1` for a favourite |
| `X-PHONEHOP-ACCOUNT` | The type of the account it belongs to, such as `com.google`, never its name. Absent: the phone's own, also those that a maker keeps under a name of its own and those of a SIM. Only those are restored |
| `X-PHONEHOP-TYPE=8` (a parameter) | Android's number of a type that vCard has no word for |
| `X-PHONEHOP-ROW` | A row of Android's own that vCard has no property for, such as a SIP address, as JSON with Android's column names |

Copies that apps such as WhatsApp keep of the phone's contacts are left out, and so are rows that apps add to a contact.

### Calls and messages

JSON lines: one JSON object per line, UTF-8, with Android's column names (`CallLog.Calls`, `Telephony.Sms`, `Telephony.Mms`). A column without a value is left out. A new file starts after about 8 MiB; a line is never cut in two.

`calls/0001.jsonl`, without voicemail:

```json
{"number":"+15550100","date":1767000000000,"duration":60,"type":1,"presentation":1,"new":0,"is_read":1,"subscription_id":"1"}
```

`sms/0001.jsonl`, received (`type` 1) and sent (`type` 2) messages only:

```json
{"address":"+15550100","date":1767000000000,"date_sent":1766999999000,"type":1,"read":1,"seen":1,"body":"Hello","sub_id":1}
```

Dates are milliseconds since 1970, except in an MMS: its `date` and `date_sent` are seconds.

**A picture message** has a folder of its own, `mms/000001/`, `mms/000002/`, …, after all SMS. `message.json` comes first in the tar, then the files it names:

```json
{
  "mms": { "date": 1767000000, "msg_box": 1, "m_type": 132, "m_id": "abc@example", "read": 1 },
  "thread": ["+15550100", "+15550101"],
  "addrs": [{ "address": "+15550100", "type": 137, "charset": 106 }],
  "parts": [
    { "seq": 0, "ct": "text/plain", "text": "Look!" },
    { "seq": 1, "ct": "image/jpeg", "cl": "a.jpg", "file": "1.jpg" }
  ]
}
```

| Field | Meaning |
|---|---|
| `mms` | The columns of the message. `msg_box` is 1 (received) or 2 (sent) |
| `thread` | The others in the conversation |
| `addrs` | Who it is from and to. `type` 137 is the sender, 151 a receiver. `insert-address-token` stands for the phone's own number |
| `parts` | Text and attachments in their order. `file` is the name of a file beside `message.json`: the place in this list, and an ending that goes by `ct`, `bin` when phonehop knows no other. The name that the sender gave is only in `cl`, `fn` or `name` |
| `group_name` | Optional: the name of a group chat, which only an iPhone or SMS Backup & Restore knows. A restore leaves it out, an export shows it |

**`sims.json`** is the last file of `calls` and of `messages`. It lists the SIMs that the phone knows, so that `subscription_id` and `sub_id` can be understood:

```json
[{ "_id": 1, "icc_id": "8900000000000000001", "sim_id": 0, "display_name": "Example", "carrier_name": "Example", "number": "", "mcc": "001", "mnc": "01" }]
```

`null` instead of a list: the phone did not say. No file: the phone has no SIM, or there is no call or message. No version uses it for a restore yet.

### Calendars

`calendar/0001.ics`, `0002.ics`, …: iCalendar, one file per calendar that has events. phonehop reads only files that it wrote.

| Property | Holds |
|---|---|
| `X-WR-CALNAME`, `X-APPLE-CALENDAR-COLOR`, `X-WR-TIMEZONE` | Name, color and time zone of the calendar |
| `X-PHONEHOP-ACCOUNT` | The type of the calendar's account. `LOCAL`: the phone's own. Only those are restored |
| `VTIMEZONE` | The rules of the time zones that the events name, from the phone |
| `UID` | The event's own. Without one: made from the calendar, title, start and rule, so that every backup of the event has the same |
| `DTSTART`, `DTEND` or `DURATION` | With `TZID`, in UTC (`Z`), or `VALUE=DATE` for a whole day. A repeated event has a duration |
| `RRULE`, `RDATE`, `EXRULE`, `EXDATE` | How it repeats. A cancelled date is an `EXDATE` |
| `RECURRENCE-ID` | A changed date of a repeated event, right after that event and with its `UID` |
| `SUMMARY`, `DESCRIPTION`, `LOCATION`, `STATUS`, `TRANSP`, `CLASS` | As in iCalendar |
| `ATTENDEE` | Guests. They are not restored, so that nobody gets an invitation |
| `VALARM` | A reminder, `TRIGGER:-PT15M` before the start |

A reader should take at most 256 MiB for one `.vcf`, `.jsonl`, `.ics` or `message.json`. An attachment has at most 64 MiB.

### `wifi.json` and `ssaid.json`

```json
{
  "networks": [
    { "ssid": "Home", "security": "wpa2", "passphrase": "example", "hidden": false }
  ],
  "skipped": ["Office: an enterprise or other network (WPA_EAP); add it by hand"]
}
```

`security` is `open`, `owe`, `wpa2` or `wpa3`. The first two have no `passphrase`.

```json
[{ "package": "com.example.chat", "value": "0123456789abcdef" }]
```

Each of these two files may be at most 16 MiB.

Wi-Fi passwords and device IDs are only in these parts, never in the manifest or the report.

## `manifest.json`

| Field | Meaning |
|---|---|
| `format_version` | 1 |
| `created_at` | When the backup started, UTC |
| `tool_version` | The phonehop version that made it |
| `source` | The phone: `serial`, `model`, `manufacturer`, `android_release`, `sdk`, `abi`, `root` (`None`, `Adbd` or `Su`) |
| `categories` | One entry per category: `category`, `included`, and why it could not be backed up: `reason` or `newer_reason`. For contacts, calls, calendar and messages also `count`, how many there are in the backup, and for messages `picture_messages`, how many of them are MMS (both from 0.4.0 on) |
| `newer_categories` | The same for categories that 0.2.0 and older do not know: `appmedia`. Absent in their backups |
| `parts` | One entry per part, in the order they were written |
| `options` | `compression_level` and `excludes` |
| `apps` | One entry per app. Absent when there is none |

**A part:** `path`, `series`, `category`, `sha256` and `bytes` of the file on disk, `entries` in the tar, `uncompressed_bytes`. A part of app media also has `newer_category`, and that one counts: see below.

**An app:**

| Field | Meaning |
|---|---|
| `package`, `key` | The package name, and its folder below `apps/` |
| `version_code`, `version_name`, `min_sdk`, `target_sdk` | From the installed app |
| `installer` | The package name of the store it came from. Absent when unknown, or when the phone named something that is no package name (from 0.2.1 on) |
| `apks`, `apk_bytes` | The files in the `apk` series, `base.apk` first, and their size |
| `permissions` | The permissions granted at backup time. Empty when permissions were not backed up |
| `data_bytes` | Size of the app data. 0 when it was not backed up |

**`reason` and `newer_reason`:** phonehop 0.1.0 cannot read a manifest with a reason it does not know. So `reason` only holds the five it knows (`needs_root_here`, `target_not_rooted`, `made_without_root`, `not_selected_at_backup`, `not_yet_supported`), and every later one goes into `newer_reason`. A reader must expect values it does not know in both, and in `category`.

**`newer_categories` and `newer_category`:** 0.2.0 and older cannot read a manifest with a category they do not know. So the entry for app media is in a list of its own, and each of its parts says:

```json
{ "path": "appmedia/com.example.chat.0001.tar.zst", "series": "appmedia/com.example.chat",
  "category": "apps", "newer_category": "appmedia", … }
```

`apps` is there for the old versions only: it is a category from which they restore nothing in this series. 0.1.0 restores no apps at all, and 0.2.0 goes by the name of the series. With `files`, 0.1.0 would write the parts to the phone.

## `report.json`

The result of the backup, item by item.

```json
{
  "job": "backup",
  "device": "Google Pixel 7 (SERIAL)",
  "started_at": "2026-01-02T03:04:05Z",
  "finished_at": "2026-01-02T03:14:05Z",
  "items": [
    { "item": "photos:DCIM", "category": "photos", "outcome": "done", "detail": "812 files, 3021.4 MB" },
    { "item": "wifi", "category": "wifi", "outcome": "skipped", "reason": "Needs a rooted phone" }
  ]
}
```

- `outcome` is `done` (with `detail`), `skipped` (with `reason`) or `failed` (with `error`).
- An item can also have `warnings`, a list of texts.
- `stopped` is there only when the job ended early, and says why. Items it did not reach are `skipped` with the reason `the job stopped before this item`. `verify` looks for exactly this text.

## Checksums

`checksums.sha256` has one line per part, one for the manifest and one for the report, in the format of `sha256sum`. The checksum is made over the file on disk, so anyone can check a backup without its password:

```bash
sha256sum -c checksums.sha256
```

The report is listed before it has its final name. If the list names a report that is not there, the backup was interrupted at that moment; it is not damaged.

phonehop 0.2.0 and older listed the parts only. For such a backup, `verify` without the password says that the manifest and the report were not checked.

A restore does not use this file. It checks each part against the `sha256` in the manifest before it opens it. In an encrypted backup nobody can change the manifest without the password.

## Encryption

- Every part, the manifest and the report are encrypted one by one with age, using the password (age's scrypt recipient). The JSON files are not compressed.
- age picks the cost of guessing a password (the work factor) for the speed of the computer. phonehop opens files with a work factor of up to 22, which needs about 4 GiB of memory.
- There is no way to open an encrypted backup without its password.

**What an encrypted backup still shows** to someone without the password:

- the phone's model and the date, in the folder's name;
- how many top-level folders the phone's shared storage has, but not their names (up to 0.2.0, the parts were named after them, such as `media/WhatsApp`);
- how many apps there are, and how many have app media, but not which: their folders are numbers;
- whether there are contacts, calls, calendars, messages, app data, Wi-Fi or device IDs;
- the number, the sizes and the checksums of the parts;
- the phonehop version, in `header.json`.

## Reading a backup safely

A backup may come from anyone, or be damaged. phonehop's reader follows these rules, and another reader should too:

- A part's `path` must stay inside the backup folder. An absolute path or one with `..` is refused.
- The same goes for every path inside a tar.
- A link must not lead outside its folder. In its target, `..` may only come first, before any name, and may not go above the folder. An absolute target must be in the app's own folders, `/data/data/<package>`, `/data/user/0/<package>` or `/data/user_de/0/<package>`, without any `..`. phonehop skips other links with a warning. (Versions up to 0.2.0 skip every absolute link.)
- Nothing goes through a link: an entry below or in the place of a link of the same backup is skipped.
- When a path comes twice, or below or above a file of the same backup, the first entry counts. The later one is skipped with a warning.
- Extended (`x`, `g`) and sparse (`S`) tar headers are refused: phonehop never writes them. `L` and `K` headers may hold at most 64 KiB.
- Package names go into commands on the phone, so an app whose `package` is not a valid package name is not restored. An `installer` that is no valid package name is left out with a warning, and the app is installed without a store. (Versions up to 0.2.0 do not restore such an app.)
- The parts of a series must name the category that belongs to the series.

## Compatibility

**The promise: a newer phonehop opens every backup an older one made.** A backup made by 0.1.0 is part of the tests, and `crates/phonehop-core/tests/compat.rs` checks and restores it on every change.

The other way round works as far as possible. An older phonehop ignores manifest fields it does not know, skips a series it does not know with a warning, and restores the rest. So 0.1.0 and 0.2.0 check a backup with app media and restore all but that. 0.2.0 names what it skips. 0.1.0 does not, as with apps.

A backup made by 0.2.0 or older has no app media, and those versions did not say so. phonehop says it when it checks, shows or restores such a backup.

Contacts, messages, calls and calendars came with 0.4.0. Their names were in the format from the start, so 0.1.0 and 0.2.0 can read such a manifest. 0.3.1 checks such a backup, skips the four with "made by a newer phonehop; update phonehop to restore it", and restores the rest.

For a change to the format this means:

- Add optional fields with a default. Never rename a field, remove one or change what it means.
- New data gets a new series name. A new file in the series of contacts, messages, calls or calendars is possible, too: 0.4.0 passes over a file whose folder and ending it does not know.
- `category` and `reason` in the manifest only take values that 0.1.0 knows, or it cannot read the manifest at all. A new category goes into `newer_categories` and `newer_category`, next to a `category` from which the old versions restore nothing in the new series. 0.2.0 fails in the same way on a new value in `newer_reason`. From 0.2.1 on, a reader takes a value it does not know as "other": it skips that data with a warning and restores the rest.
- Raise `version` only when an old reader would do something wrong with the new backup. It then refuses the backup and asks for an update.
