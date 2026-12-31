# Architecture

phonehop backs up an Android phone to a computer and restores the backup to a phone, over a cable or Wi-Fi. It also turns a backup into files that other programs open. Both can start from the backup of an iPhone, too, and an export from the files of the Android app SMS Backup & Restore.
It is one program for the computer. It talks to the phone through `adb` and installs nothing on it; for personal data it runs [a small helper](#the-phone-helper) from a temporary file.

This page is for people who want to change the code. It says where things are, what may use what, and where new code goes.
What a backup looks like on disk is in [backup-format.md](backup-format.md).
What must hold for the user when a cable is pulled or a disk is full, and the known gaps, are in [how-phonehop-keeps-data-safe.md](how-phonehop-keeps-data-safe.md).

## Two crates

| Crate | What it is |
|---|---|
| `crates/phonehop-core` | A library that does all the work: phone, backup format, backup, restore, export |
| `crates/phonehop` | The program: commands, a terminal UI and a page in the browser. It reads options, asks questions and prints. It makes no decision about your data |

A **face** is a way to use the library. There are three: the commands, the terminal UI, the page. Everything that more than one of them needs belongs in the library, or for the two UIs in `flow`.

## The layers

A module uses only modules below it.

```
   crates/phonehop            commands, the two UIs, questions, output
          |
   engine, survey             whole jobs: plan, run the steps, report
          |
      category                how photos, apps, Wi-Fi … are read and written
      /      \
 journal    iphone,           what to undo after a crash | the backup of an iPhone,
     |      sms_backup,         the files of SMS Backup & Restore,
     |      format,             the backup on disk,
     |      export_dir          the folder of an export
     |         |
  device       |              the phone: commands, adb, what it answers
      \       /
       model                  plain types: categories, reports, events
          |
   small helpers              errors, time, local time, files, checksums, XML
```

The rules:

1. `format`, `iphone`, `sms_backup` and `export_dir` never use `device`. A backup can be read, checked and exported with no phone connected.
2. `journal`, `format` and `export_dir` do not know each other. `iphone` uses only `format`, for its passwords. `sms_backup` uses only the small helpers.
3. `model` holds data and simple rules. It opens no file and sends no command.
4. Only `device`, `journal` and `category` build phone commands. `engine` calls them.
5. A category never uses another category. What two of them need goes one layer down.
6. The command line does not use `category`. It asks `engine` or `survey`. The compiler sees to this one: `category` is private to the library.
7. No released code uses the fake phone.
8. New texts in the library do not name commands or options, because another face may not have them. A few older texts still do.

The test `crates/phonehop-core/tests/layers.rs` checks rules 1, 2, 4, 5 and 7, and which modules `model` may use.

## The library, module by module

```
crates/phonehop-core/src/
  error.rs            the one error type
  time.rs             UTC timestamps
  local_time.rs       what the clock of this computer showed at a moment (the crate `jiff`)
  state_dir.rs        phonehop's own folder on the computer
  stop.rs             stopping a job on the user's word
  atomic_file.rs      write to .partial, sync, rename; remove what is not finished
  checksum.rs         SHA-256
  counting_reader.rs  a reader that reports progress
  private.rs          files and folders only their owner can open
  secret.rs           random keys
  html.rs             text for a page
  xml.rs              a small XML reader and writer
  plist.rs            Apple's property lists, as XML and binary
  base64.rs           base64
  export_dir.rs       the folder of an export: names that every system takes, no file over another

  model/
    category.rs       the categories, and which folder belongs to which
    capability.rs     what a phone can give or take, and why not
    phone.rs          model, Android version, root
    package_name.rs   what a valid app id is
    report.rs         the result of a job, item by item
    event.rs          what a running job tells its face
    source.rs         where a restore's data comes from: a backup, or in a move the old phone
    storage_name.rs   when two names are one file in shared storage
    clean.rs          how a name is shown: nothing in it can hide a part of it, or turn it around

  device/
    mod.rs            the Device trait
    cmd.rs, quote.rs  build phone commands safely
    adb.rs            Device through adb
    adb_program.rs    find adb, or download it
    clock.rs          the phone's own time
    parse.rs          read the output of small commands
    listing.rs        ask for the names in a folder, whole and with any character in them
    packages.rs       the installed apps
    storage.rs        free space
    settings.rs       read and write a system setting
    framework.rs      stop and start Android's upper half, and wait for it
    root_shell.rs     run as root, read and write system files
    app_ops.rs        what adb's shell may do, such as writing messages
    helper_process.rs waits for a helper that an earlier try or run left running

  format/
    header.rs         header.json, readable without the password
    crypto.rs         passwords and encryption
    backup_dir.rs     the backup folder
    manifest.rs       what the backup holds
    series.rs         names of part series
    tar_entry.rs      one file or folder inside a part
    tar_guard.rs      refuses tar headers that phonehop never writes
    part_writer.rs    writes a series, split into parts
    part_reader.rs    checks and opens the parts of a series
    safe_path.rs      refuses paths that leave their folder
    verify.rs         is a backup undamaged and complete?

  iphone/             the backup of an iPhone, which is only read. Everything in it can be made up by
                      somebody else: each reader has limits, and nothing in it names a file here
    mod.rs            what the backup is, and its files by domain and path
    places.rs         where Finder, iTunes and the Apple Devices app keep backups
    keys.rs           from the password to the key of each file
    stored_file.rs    reads a file of the backup and decrypts it on the way
    record.rs         what the backup says of one file
    database.rs       reads an SQLite database from memory, never from a file
    wal.rs            what SQLite had not yet put into the database
    styled_text.rs    the text of a message and the places of its files, as newer iPhones keep them
    test_backup.rs, made_up.rs   write a backup, only in tests

  sms_backup/         the files of the Android app SMS Backup & Restore, which are only read. They
                      can be made up by somebody else, too, and can have many GB
    mod.rs            finds the files, also inside a ZIP file, and says which of them nobody can read
    tags.rs           a reader for XML that keeps only the attributes somebody asked for, each up
                      to a limit, and goes on after damage
    records.rs        the entries: texts, picture messages, calls
    made_up.rs        writes such files, only in tests

  journal/
    mod.rs            the journal: changes on a phone that must be undone
    phone_lock.rs     one job per phone, and one page, at a time
    restore_log.rs    the files a restore was writing
    undo.rs           undo entries, now or at the next start

  category/
    phone_tar/        the phone's tar: copy (reading), send (writing), check (sizes afterwards), names (as stored), pattern (--exclude)
    shared_storage/   photos, files and app media (one folder of Android/media per app);
                      export: the same as plain files, photos by month;
                      iphone: which photos of an iPhone go where
    apps/             APK files, installing, Play Protect
    app_data/         app data (root); long_links reads what tar on Android 9 and 10 cannot;
                      kept_settings puts back what Android switches off when it stops an app
    phone_data/       contacts, calls, calendar and messages: helper (runs it), one file per kind,
                      vcard and ical (the files in a backup), keys (what is there already),
                      count (how many, without the helper); export/ (.vcf and .ics files, and
                      pages of calls and messages with the names from the contacts);
                      from_iphone/ (the databases of an iPhone, one file per kind, written as
                      the files of a backup); from_sms_backup/ (the same from the files of SMS
                      Backup & Restore); converted (what these two share)
    permissions.rs
    wifi.rs
    device_id.rs

  engine/
    job_run.rs        a running job: items, events, retries, waiting for the phone
    ticker.rs         the progress events of one item, not too many of them
    any_backup.rs     opens what a restore or an export reads: a backup of phonehop or of an iPhone,
                      or files of SMS Backup & Restore
    iphone_source.rs  the backup of an iPhone as the source of the same steps
    sms_backup_source.rs   files of SMS Backup & Restore as the source of the same steps
    temp_parts.rs     parts that pass through this computer, encrypted, one series at a time
    selection.rs      which categories run
    backup/           run_backup, one file per category
    restore/          plan_restore and run_restore, one file per category;
                      parts.rs: where the steps get their parts: a backup, the old phone, or the
                      backup of an iPhone
    transfer.rs       plan_transfer and run_transfer: phone to phone, through the restore steps
    export/           run_export: a backup as files for other programs. It has no phone, so it
                      does not use job_run; plan.rs decides what is exported, readme.rs writes
                      its README.txt
  survey.rs           what a phone holds, with sizes
  fake_phone/         a phone in memory, for tests
  test_support.rs     test data and builders, only in tests
```

## The command line

```
crates/phonehop/src/
  main.rs         parse, run, exit code
  cli.rs          commands and options, and the lists of `--only` and `--apps`
  phones.rs       list phones and pick one
  adb_setup.rs    find adb, or ask to download it
  fake_setup.rs   use a folder as the phone (feature `fake`)
  prompt.rs       every question
  output.rs       everything phonehop writes; only clap (help, wrong options) and rpassword write by themselves
  password.rs     where the password comes from
  render.rs       what the output looks like, as text and as JSON
  awake.rs        keeps the computer awake during a backup, a restore or a move, with the
                  system's own tool
  commands/       one file per command
  flow/           what the terminal UI and the page share: mod (the screens, what is picked and
                  agreed to), progress, words, worker (the phones and the jobs, in a thread),
                  work (what the worker is doing), samples (for the tests of both)
  tui/            `phonehop` alone in a terminal: model (keys), view (drawing)
  web/            `phonehop gui`: mod (threads, connections), http (the server), door (who may
                  use it), actions (what a press does), html (the screens), folders, browser
```

`web/` at the top of the repository has the page's fixed files. They are built into the program.

Neither UI holds engine logic: both turn what somebody does into actions of `flow`, which builds the same jobs as the commands and shows the same events. What they can do, a command can do.

Four rules hold for everything phonehop prints and asks:

- **Names are not trusted.** An app, a file or a backup can carry characters that a terminal acts on, that turn the reading direction, or that nobody sees. `clean.rs` shows each of them as its code point, such as `<U+202E>`, in the commands, the terminal UI, the page and the `README.txt` of an export. It leaves those that an emoji, a kanji or a word needs. `--json` has the names as they are. A lint refuses `println!` and `eprintln!` outside `output.rs`.
- **Nobody has to read the output.** When its reader has gone, a job goes on to its end: stopping there would leave a broken backup or a changed phone. A command that only prints ends quietly. Both keep their normal exit code.
- **Only a clear yes is a yes.** `prompt.rs` takes `y`, `yes`, `n`, `no` or an empty line, which means the default. It asks again after anything else. The end of the input (Ctrl-D) means no. With `--json`, or without a terminal, nothing is asked.
- **A page shows names only through `escape`, or as text.** A name can be written like HTML or a script. `web/html.rs` sends every text through `phonehop_core::html::escape`, and the page's script sets the texts of a running job as text, never as HTML. Each piece that is read from right to left is isolated (`<bdi>`), so it cannot turn the text around it.

## The page

`phonehop gui` serves one page to the browser of this computer, from a small HTTP server of phonehop's own on the standard library. Any website in that browser, and any program on the computer, can send requests to it, so `web/http.rs` and `web/door.rs` are security code: a change there needs a test that sends the bad request.

- **One request per connection,** at most 32 connections at a time. What follows a request on its connection is never read as a second one.
- **The order is fixed:** the head of the request, then the door (`Host`, `Origin`, `Content-Type` and the key), then the body, then the action. Nothing of a request that the door refuses is read further or done.
- **`step`:** each screen of `flow` has a number, and a press names the screen it was meant for. A press for an earlier screen is not done: the answer is the screen of now. That covers a double click, and a second tab that is a screen behind.
- **`draw`:** the server writes each screen as HTML and counts its changes. The page says which one it has, and gets the HTML only when there is a newer one. Start is done only when the page has the newest: a second tab on the same screen, or a press that got lost, can leave an older choice in sight. After a press that failed or was refused, the page asks for the whole screen again. While a job runs, only its texts change (`live`), so the focus stays where it is.
- **The script decides nothing.** `web/app.js` sends what was pressed and shows the answer, and asks again from time to time. Every rule is in `flow` or in `web/actions.rs`.

A new screen goes into `flow` first, then into a match arm in `tui/view.rs` and one in `web/html.rs`, then into a golden file in `crates/phonehop/tests/fixtures/gui/` ([development.md](development.md#the-page)).

## Words used in the code

| Word | Meaning |
|---|---|
| category | A kind of data: `photos`, `files`, `appmedia`, `apps`, `permissions`, `appdata`, `contacts`, `messages`, `calls`, `calendar`, `wifi`, `deviceid` |
| item | One line of the report: `photos:DCIM`, `apps:com.example.chat`, `wifi` |
| part | One file of a backup: a tar archive, compressed, and encrypted if there is a password |
| series | The parts that belong together, such as `media/DCIM` |
| manifest | The list of everything in the backup |
| journal | A file on the computer with the changes on the phone that must be undone |

## How a backup runs

| Step | Module |
|---|---|
| 1. Read the options, pick the phone, ask for a password | command line |
| 2. Lock the phone; undo what an interrupted job left on it | `journal` |
| 3. Decide which categories run, and why others do not | `engine/selection`, `model/capability` |
| 4. List folders and apps, with sizes | `category`, `device/packages` |
| 5. Check the free space, create the backup folder, reserve room for step 10 | `engine/backup`, `format/backup_dir` |
| 6. Contacts, calls, calendar, messages: small, and hard to replace, so they come first | `engine/backup/phone_data` |
| 7. Photos and files: one series per top-level folder. App media: one per app | `engine/backup/shared_storage` |
| 8. Each app: APK files, permissions, data | `engine/backup/apps` |
| 9. Wi-Fi networks, then device IDs | `engine/backup/wifi`, `device_id` |
| 10. Give the reserved room back; write the manifest, the checksums, the report | `format/backup_dir` |

The bytes flow through memory in small pieces. No copy is made on the phone:

```
tar on the phone → adb → category/phone_tar → format/part_writer → .partial file → final name
```

The report is written last. A backup without one was interrupted.

## How a restore runs

| Step | Module |
|---|---|
| 1. Read the manifest, pick the phone, ask what needs a yes | command line, `engine/restore/plan` |
| 2. Lock the phone; undo what an interrupted job left on it | `journal` |
| 3. Plan: what goes to this phone, what is skipped, why | `engine/restore/plan` |
| 4. Check the free space | `engine/restore` |
| 5. Install apps | `engine/restore/apps`, `category/apps/install` |
| 6. Grant permissions, then restore app data | `engine/restore/permissions`, `app_data` |
| 7. Photos, files and app media, then refresh the gallery. App media needs its app first: Android deletes the folder with the app | `engine/restore/shared_storage` |
| 8. Contacts, calls, calendar, messages: contacts first, so that the others show names | `engine/restore/phone_data` |
| 9. Wi-Fi networks; before device IDs, wait until Android has saved them | `engine/restore/wifi` |
| 10. Device IDs, last, because Android restarts for them | `engine/restore/device_id` |

```
part file → format/part_reader (checksum, decrypt, unpack) → category/phone_tar → adb → tar on the phone
```

`plan_restore` changes nothing. The command line calls it to know what to ask, and `run_restore` calls it again to do the work.

## How an export runs

It needs no phone, so nothing is locked and nothing has to be undone. The backup is only read.

| Step | Module |
|---|---|
| 1. Read the manifest, decide what is exported | `engine/export/plan` |
| 2. Check the free space, make a new folder | `engine/export`, `export_dir` |
| 3. Contacts, calendar, calls, messages | `category/phone_data/export` |
| 4. Photos, files, app media | `category/shared_storage/export` |
| 5. README.txt, last: an export without it is unfinished | `engine/export/readme` |

```
part file → format/part_reader (checksum, decrypt, unpack) → category/…/export → export_dir → .partial file → final name
```

A damaged part costs what it held. The item fails and names the part, and the others are exported: the phone may be gone, so what is left counts. A restore sends nothing of such a folder instead.

## How the backup of an iPhone is read

Restore and export run the steps above. Only where the parts come from is different:

| Step | Module |
|---|---|
| 1. Find the backup: the folder itself, or the only one in Finder's folder. With several, or one that cannot be read, phonehop lists them and asks | `iphone/places`, `engine/any_backup` |
| 2. Make the keys from the password. A wrong one is known here | `iphone/keys` |
| 3. Read the list of files, and count what each category has | `iphone`, `engine/iphone_source` |
| 4. Contacts, calls, calendar, messages: read their database from memory, write the same series that a backup has | `category/phone_data/from_iphone`, `engine/temp_parts` |
| 5. Photos go straight from the backup to the phone or into the export | `category/shared_storage` |

```
database in the backup → decrypt → memory → SQLite → vCards, iCalendar, JSON → an encrypted part → the restore steps
```

A restore cannot tell these parts from those of a phone. So what is there already, what belongs to an account and what fails is decided in one place.

## How files of SMS Backup & Restore are read

An export runs the steps above. A restore refuses these files so far. Only where the parts come from is different:

| Step | Module |
|---|---|
| 1. Find the files: the one that was named, or all in a folder. The first tag says what a file is, and it must come within the first 1 MiB. A file without it is another program's, unless its name or its first lines say that the app wrote it: then it is damaged, and named | `sms_backup`, `engine/any_backup` |
| 2. Read all of them once, and choose. Most people have many files, and each holds nearly all of the one before: every entry comes once. This also counts what comes, and says what stays behind and why | `category/phone_data/from_sms_backup` (`Survey`) |
| 3. Read them a second time, and write what was chosen as the same series that a backup has. A file that changed since the first reading ends the job | `category/phone_data/from_sms_backup` (`copy`), `engine/temp_parts` |
| 4. The names for the pages of the export stand beside the numbers in the files | `engine/sms_backup_source` |

The memory holds one message with its files at a time, and up to 300 bytes for each entry. So files of many GB can be read.

Whatever does not come is counted or named. People join files (`cat sms.xml calls.xml`), and all of them are read: such a file is whole when each first tag has its end. Of a ZIP file with several XML files only the first is read, and phonehop says so. What several files repeat is a note and no warning, because nothing is missing then.

## How a move runs

A move is a restore whose parts come from the old phone (`engine/transfer.rs`).

| Step | Module |
|---|---|
| 1. Pick both phones; the direction is never guessed | command line |
| 2. Lock both phones; undo what an earlier run left on either | `journal`, `engine/job_run` |
| 3. Plan: what the old phone gives and the new one takes, and why not (`transfer_states`) | `engine/transfer`, `model/capability` |
| 4. Check the space on the new phone and, for the largest app, on the computer | `engine/restore/shared_storage`, `engine/transfer` |
| 5. The restore steps, in their order: apps, permissions, app data, photos, files and app media, contacts, calls, calendar and messages, Wi-Fi, device IDs | `engine/restore` |

```
photos, files, app media:  tar -c on the old phone → category/shared_storage → tar -x on the new phone
apps, app data, contacts,
messages, …, Wi-Fi, IDs:   old phone → an encrypted temporary part (key only in memory) → the restore code → deleted
```

Only what the new phone lacks is read: the old phone's tar gets those files by name, in batches, and their folders are made first. A file the old phone cannot open is left out and named. On Android 9 and 10 its tar has sent the file's header by then, so the bytes that follow arrive as its data, and the archive nearly always breaks right after them. The move then gives the stream up without waiting for what tar says. What the new phone got for that file is noted in the restore log as not whole (`SendLog::not_theirs`) and deleted once the new phone's tar is done, and the rest of the batch is read again without it. The same goes for any file this job sent that tar says it cannot open. With `--overwrite`, a file of the new phone would be lost that way, so the old phone is first asked whether it can open what would replace it (`cannot_open`). A lost phone is named in the error; the job waits for it, and for the other phone too, then tries again (`JobRun::with_peer`).

## The phone helper

Contacts, calls, events and messages are rows that only Android's own code can read and write in full. The command `content` prints them as text that cannot be read back safely, and it cannot send a photo with a contact. So phonehop has a helper: `helper/helper.dex`, about 34 KB, built from the Java files in `helper/src/`. phonehop carries it inside itself, puts it into `/data/local/tmp/phonehop/`, and adb's shell runs it with Android's `app_process`. It is never an installed app. After the job phonehop deletes the whole folder, because Android 9 puts a compiled copy of the helper beside it.

- **Why Java:** `app_process` runs Android code, and only from there can the content providers be reached. How `Phone.java` gets to them follows [scrcpy](https://github.com/Genymobile/scrcpy).
- **Why the built file is in the repository:** building phonehop then needs no Android SDK. CI builds the helper again and compares every byte, so the file cannot hold anything that the source does not.
- **Why it decides nothing:** it only moves rows. What a backup holds, what is there already and what is left out is decided in Rust, where the fake phone can test it. The exceptions are what only the phone knows or can do, such as its time zones, and making a photo smaller that Android would not take.

It is started with `export` or `import` and a kind: `contacts`, `calls`, `calendar` or `messages`. An export with `no-files` leaves photos and attachments out. Both directions use one JSON object per line. A line with `"bytes": N` is followed by N raw bytes.

| Kind | Line | Holds |
|---|---|---|
| contacts, export | `{"about": {"local_type", "synced", "copies"}}` | First: the phone's own account, the accounts whose contacts something on the phone syncs, and those of them that only copy its contacts for an app. A contact of any other account is the phone's own: no sign-in brings it back. Google's and Xiaomi's clouds count as synced even when the list lacks them, as it can right after a phone's first start |
| contacts, import | `{"account": "phone"}` or `"default"` | First: only on the phone, or where new contacts go |
| contacts | `{"account_type", "starred", "groups", "data", "bytes"}` | One contact with its rows; the bytes are its photo. An import has no `account_type` |
| calls | `{"row"}` | One call |
| calls and messages, export | `{"sim"}` | First: one SIM; `null` when the phone does not say |
| messages | `{"sms"}` | One text message |
| messages | `{"mms", "thread", "addrs", "parts", "files"}` | One picture message; then `files` times a line `{"part", "bytes"}` with the bytes of that part. An export has `error` in place of `bytes` for a file it could not read |
| calendar | `{"calendar"}` | A calendar; its events follow |
| calendar, export | `{"zone", "text"}` | The rules of a time zone, as a `VTIMEZONE` |
| calendar | `{"event"}` | One event, with its times as text and time zone |
| every export | `{"end": {"count"}}` | Last |
| every import | `{"end": {"written", "failed", "why", "without_photo"}}` | The answer: how many, the first five reasons without anybody's data, and how many of the written contacts have lost their photo |

Without its last line, an answer is cut: the phone counts as lost, and the job tries again. The next try reads what the phone has now, so an entry that arrived is not sent twice.

Calls and text messages are written many at once. Android takes about 1 MB in one call, and says nothing when it was more: then none of them is written. So the helper writes after 500 rows or 200 KB, whichever comes first.

**The helper can outlive phonehop.** When the cable comes out, or phonehop is killed, it still writes what it has received, for up to about 20 seconds in our tests. Somebody who looks at the phone in that time does not see all of it, and would add the rest twice. So `device/helper_process.rs` waits for it before the next try, before the job takes the helper away, and before an earlier run's changes are undone. It waits for at most a minute, then it ends the helper. It finds the helper by its exact command line, so nothing else on the phone is touched.

## Changes that must be undone

Some steps change the phone for a short time. Examples: an open install session, the helper's folder, the permission to write messages (the app op `WRITE_SMS` of adb's shell), a paused Play Protect check, a stopped Android, a keyboard or accessibility service that Android switched off when phonehop stopped its app.

The rule: **write the journal entry first, then change the phone, then undo, then remove the entry.** If phonehop is killed in between, the entry is still there, and the next backup, restore or move of that phone undoes it before anything else. It starts an Android that was left stopped, waits until the phone can be used, then undoes the rest: a phone that is still starting cannot change a setting.

A new kind of change needs three things: an entry in `journal/mod.rs`, its undo in `journal/undo.rs`, and a test that stops the job in the middle.

## The phone: `Device`

All access to a phone goes through one trait in `device/mod.rs`:

| Method | For |
|---|---|
| `info` | Model, Android version, root |
| `run` | A short command with its output |
| `run_within` | A short command that may take longer than it is worth waiting for, such as Android's media scan: given up after a time limit. A phone that is gone by then is a lost phone |
| `read_stream` | A command whose output is read while it runs |
| `write_stream` | A command that is fed while it runs |
| `root_answers` | Ask for root. A question that nobody answers on the phone counts as no after 15 seconds |
| `wait_until_back` | Wait for the same phone after the cable was pulled |

There are two phones behind it:

- **`AdbDevice`** starts `adb`.
- **`FakeDevice`** (`fake_phone/`) is a phone in memory. It has files, apps, settings and root. It can lose its connection at a chosen moment, fill up, or refuse a command.

The fake phone knows only the exact commands that phonehop sends, and it fails on any other. When you change a phone command, change its answer there too, and check the command on an emulator. The fake phone shows that phonehop does what you think. Only a real Android shows that Android does.

Build commands with `Cmd`, never by joining strings. `Cmd` quotes every argument, so a file called `it's; rm -rf` stays a file name.

## Events, reports, exit codes

A job does not print. It sends **events** to an `EventSink` and returns a **report**.

| Event | When |
|---|---|
| `started` | The plan is ready: items and total size |
| `item_started`, `progress`, `item_finished` | For one item |
| `counted` | For one item without a size, such as `contacts`: how many entries are done, and of how many. In a move the number runs twice: while they are read, and while they are written |
| `waiting` | The phone is gone, starting or locked, or the user must do something on it |
| `notice` | Something to know that is not an item, such as a lost phone that is back |
| `finished` | The report, and the folder of the backup (`backup`) or of the export (`export`, only there) |

With `--json`, each event is one line. Scripts read these lines, and `report.json` in a backup has the same report. So names and fields in `model/event.rs` and `model/report.rs` are a promise: add fields, do not rename or remove them.

Every item ends as **done**, **skipped** (with a reason) or **failed** (with an error), and gets one `item_finished` for it, also when the job stopped before it. Nothing is left out silently.

| Exit code | Meaning |
|---|---|
| 0 | Everything was done |
| 1 | The job failed or stopped early |
| 2 | The job finished, but some items failed |
| 64 | The command was not used correctly |

`Report::exit_code` decides between 0, 1 and 2 for a job. `verify` has its own rule in `format/verify.rs`: 1 for a damaged backup, 2 for one that is incomplete or cannot be judged without its password.

## Errors

- There is one error type, `Error` in `error.rs`. Each message says what happened and, where possible, what to do.
- **An error in one item does not stop the job.** The item is reported as failed, and the next one starts.
- **Some errors end the job,** because every later item would fail too: the phone stayed away or locked, a disk is full, the password is wrong. `Error::ends_job` lists them.
- **A lost phone is not an error at first.** `engine/job_run.rs` waits for it, then tries the step again from its start: `MAX_TRIES_PER_ITEM` tries in all, for a copy and for a short command (`retry`) alike. So a step must do no harm when it runs twice. No other module tries again. A phone that restarts stops its storage first and adb last, so after a `tar` that failed, in a backup or a restore, phonehop asks once whether the phone can still be used (`is_going_away` in `phone_tar/copy.rs`); if not, or if tar says itself that the storage stopped, it is a lost phone, and not a phone with files that cannot be read. Only the switch to new device IDs waits by itself, because Android may be stopped then.
- **A phone that answers is not yet a phone that can be used.** After a restart it is locked, and to adb its storage looks like an empty folder. `wait_until_usable` in `device/framework.rs` waits until Android has started, the user has unlocked the phone, its storage can be listed and, if the job needs it, root answers. Every job calls it before it begins and after each lost phone. A phone that restarts again during the wait gets its time again. If the phone stays locked, the job stops. A phone that answers something unknown is asked until the time is up; then its storage decides: the user's folders show only after the unlock. If only root stays away, the items that need it fail and the rest goes on.
- **A restore looks at the phone once more, right before it writes.** It first checks the checksums of a folder or of an app's data. That can take minutes, and nothing notices when the phone restarts meanwhile. So `takes_files` in `device/framework.rs` comes between the check and the first change. A phone that is not usable then counts as lost. And for a moment after its start Android refuses new files in its shared storage, although it says that it is unlocked. From Android 11 on, `takes_files` waits until the phone has its media, for at most 20 seconds.
- **What is kept goes by the folder as it is right before it is sent,** not as it was when the job began. Meanwhile apps were installed, or the phone was lost and used, and an app may have made files under names that the backup has too. So `restore` in `category/shared_storage/restore.rs` lists the folder after `takes_files`, in every try until a file was sent. When `find` calls something missing, a second `find` follows, and only what both miss is missing: a storage that stopped for a moment looks the same. One gap stays: from that look until the folder is sent, or the phone is lost, a file that an app makes there under a name of the backup can be replaced.
- A problem that does not spoil the item is a warning in its report.
- Never ignore an error without a comment that says why it is safe.

## Names

- Files are named after what the user knows: `app_data`, `device_id`, `shared_storage`.
- A category has the same file name in `category/`, `engine/backup/` and `engine/restore/`.
- `backup` reads the phone and writes parts. `restore` does the opposite. `list_…` asks the phone. `parse_…` only reads text. `plan_…` changes nothing. `run_…` is a whole job.
- A type's name makes sense without its module.
- Constants say their unit: `_BYTES`, `_TIMEOUT`.
- Words in the command line, in JSON and in backups are fixed, even where the code uses another spelling: `appdata`, `deviceid`.

## Where new code goes

| You want to add | Put it here |
|---|---|
| A category | Its id in `model/category.rs`, where it also leaves the list `NOT_COPIED`; when it is available in `model/capability.rs`; its series name in `format/series.rs`; reading and writing in `category/<name>.rs`; its steps in `engine/backup/<name>.rs` and `engine/restore/<name>.rs`; its size in `survey.rs`; in `engine/export/plan.rs`, whether it can be exported or why it stays in the backup |
| A phone command | `device/` if it is about the phone in general, `category/` if one category needs it. Then its answer in `fake_phone/` |
| A command or option | `cli.rs` and `commands/`. The work itself goes into the library |
| A question to the user | `prompt.rs`. Also say what happens without a terminal and with `--json` |
| A check of a backup | `format/verify.rs` |
| A change on the phone that must be undone | `journal/` (see above) |
| Something in the backup's files | `format/`. Old backups must still open: add optional fields, and never change the meaning of an old one |

## Tests

| Where | What |
|---|---|
| Next to the code | One module: parsing, tar, paths, encryption |
| `engine/tests/` | Whole jobs on the fake phone, with pulled cables and full disks |
| `crates/phonehop/tests/` | The real program with a fake phone: options, texts, JSON, exit codes |
| `crates/phonehop-core/tests/compat.rs` | Backups made by older versions still open |
| `crates/phonehop-core/tests/layers.rs` | The layer rules on this page |
| `tests/browser/` | The page in Chrome and Firefox |
| `tests/emulator/` | The real program with a real Android |

How to run them is in [development.md](development.md).

Test data comes from emulators only, never from a real phone.
