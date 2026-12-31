# Development

How to build phonehop, test it, and check a change.
Where the code is and why is in [architecture.md](architecture.md). How to send a change is in [CONTRIBUTING.md](../CONTRIBUTING.md).

## Build

You need [Rust](https://rustup.rs) 1.89 or newer and a C compiler.

```bash
cargo build                                    # target/debug/phonehop
cargo build --release                          # target/release/phonehop
cargo build -p phonehop --features fake        # with the fake phone, for tries by hand
```

A release never contains the fake phone: the feature `fake` is off unless you ask for it.

## The checks

These are the checks CI runs. Run them before every push:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy --workspace -- -D warnings
cargo test --workspace --all-features
```

CI uses the newest stable Rust. Its clippy can be stricter than the one you have. `rustup update stable` brings yours up to date.

Some lints also depend on the system. Clippy on macOS can pass code that it refuses on Linux or Windows: `drop_non_drop` did so for a lock. CI runs clippy on all three systems, and its answer counts.

Every test keeps its state in a temporary folder of its own, so several checkouts can run their tests at the same time. Older versions, up to 0.2.0, share one state folder below `TMPDIR`. If you test such a version next to another checkout, give each one its own `TMPDIR`.

## Tests

| Where | What | Run only these |
|---|---|---|
| Next to the code | One module | `cargo test -p phonehop-core --lib format::` |
| `crates/phonehop-core/src/engine/tests/` | Whole jobs on the fake phone | `cargo test -p phonehop-core --lib engine::tests` |
| `crates/phonehop/tests/` | The program. `cli.rs`: commands from start to end. `options.rs`: options and exit codes. `questions.rs`, `passwords.rs`, `output.rs`: what the names say | `cargo test -p phonehop --features fake --test cli` |
| `crates/phonehop/tests/backup_checks.rs` | What the program says about old, newer and swapped backups | `cargo test -p phonehop --test backup_checks` |
| `crates/phonehop/tests/gui.rs` | `phonehop gui`, spoken to as a browser would, and with bad requests | `cargo test -p phonehop --features fake --test gui` |
| `crates/phonehop/tests/iphone.rs` | Backups of an iPhone on the command line | `cargo test -p phonehop --features fake --test iphone` |
| `crates/phonehop/tests/sms_backup.rs` | Files of SMS Backup & Restore on the command line | `cargo test -p phonehop --features fake --test sms_backup` |
| `crates/phonehop-core/tests/compat.rs` | A backup made by 0.1.0 still opens | `cargo test -p phonehop-core --all-features --test compat` |
| `crates/phonehop-core/tests/layers.rs` | The layer rules | `cargo test -p phonehop-core --test layers` |
| `tests/by-hand.sh` | An encrypted backup opens with `age`, `zstd` and `tar` alone | see below |
| `tests/browser/gui.py` | The page in Chrome or Firefox | [see below](#the-page) |
| `tests/emulator/` | The program with a real Android | see below |

`test_support.rs` has the data and builders that several tests share: a phone with photos, a phone with apps, a full backup, a restore that is ready to run. Look there before you write your own.

The tests of the program share `crates/phonehop/tests/support/mod.rs`. `answering(&["y", "no"])` there starts the program as if somebody typed these answers in a terminal and then ended the input.

`crates/phonehop-core/tests/fixtures/api28` to `api37` hold what Android really answered, recorded from emulators. The backup that `compat.rs` opens was made by 0.1.0. Never make it again with a newer version: that would remove the point of the test.

Some tests are ignored on purpose. `work_factor_22_opens` needs about 4 GB of memory; run it by hand after a change to the encryption. `make_v010_fixtures` made the 0.1.0 backup. `the_pinned_downloads_are_still_there` downloads adb for all three systems; CI runs it once a week. `the_public_backup_converts` and `a_simulator_has_the_columns` need [files that Apple's programs wrote](#backups-of-an-iphone). The tests named `real_device_…` need an emulator, [see below](#emulator-tests).

A backup must open without phonehop. After a change to the format or the encryption, open one with the standard tools. You need `age`, `zstd` and Python 3:

```bash
cargo build -p phonehop --features fake
tests/by-hand.sh target/debug/phonehop
```

### Backups of an iPhone

The tests make their own: `TestBackup` in `iphone/test_backup.rs` writes a backup from SQL statements and files, encrypted or not, and `iphone/made_up.rs` has a whole iPhone with as many entries as you want. They show that phonehop reads what we think an iPhone writes. Two ignored tests look at what Apple's programs really wrote; the workflow `iphone.yml` runs them:

- `the_public_backup_converts` reads an encrypted backup of iOS 15.3.1 that [Digital Corpora](https://digitalcorpora.org) publishes for tests, and compares the counts. The address, the checksum and the password are in the workflow. It is 500 MB; unpack it outside the repository.
- `a_simulator_has_the_columns` looks whether the databases of an iPhone simulator have every table and column that phonehop reads. On a Mac with Xcode, `xcrun simctl list devices -j` says where a simulator has its `data` folder.

```bash
PHONEHOP_SIMULATOR=/path/to/data cargo test -p phonehop-core --lib a_simulator_has_the_columns -- --ignored --nocapture
```

Never put a backup of a real person's iPhone into a test, an issue or the repository.

### Files of SMS Backup & Restore

The tests make their own: `sms_backup/made_up.rs` writes files as the app does, with as many messages, pictures and calls as you want. They show that phonehop reads what the maker of the app documents.

Never put a file of a real person into a test, an issue or the repository, not even a part of one: it has their messages, and the names and numbers of others.

### The layer test

`layers.rs` reads every `crate::` and `super::` path in the library and compares it with the rules in [architecture.md](architecture.md#the-layers). When it fails, it names the file and the module it should not use. Usually the function belongs one layer down. If a rule itself should change, change the page and the test together.

## The fake phone

`FakeDevice` is a phone in memory. Tests of the library always have it. The program has it with the feature `fake`.

It compares whole commands, word by word. A command it does not know fails with `fake: unknown command`, so a new or changed phone command needs its answer there too:

| File in `fake_phone/` | What it answers |
|---|---|
| `files.rs` | `ls`, `du`, `df`, `find`, `mkdir` |
| `tar.rs` | `tar` |
| `packages.rs` | `pm`, `dumpsys package`, install sessions, permissions, app data folders |
| `helper.rs` | the phone helper, `content` (the counts of `check`), app ops, `pgrep` and `pkill` |
| `system.rs` | settings, Wi-Fi, device IDs, stopping and starting Android, root scripts |
| `tree.rs` | Nothing. It finds files the way Android does: links, and names in shared storage whatever their case |
| `faults.rs` | Nothing. It holds what can go wrong |
| `program.rs` | Nothing. `make_program` writes a small program that a test then runs, such as a stand-in for `adb`. Always use it for that: a program that the test writes itself sometimes does not start on Linux ("Text file busy") |

It is meant to be as strict as a real phone of its Android version, so `FakeDevice::android(29)` and `android(34)` can give different results for the same backup:

- `tar` clashes, miscounts and gives up like the one of that version: a file where the phone has a folder, a path below a file, a file of 2 GiB or a link to a name of 100 bytes on Android 9 and 10, an archive that ends early or has no entries. Where `tar` on Android 9 and 10 would wait for ever, the fake phone panics and says so.
- Shared storage has one file per name, whatever its case.
- `find -size` on Android 9 takes no unit after the number.
- `cmd wifi` answers in other words on Android 11.
- `am force-stop` switches off the app's keyboard and accessibility services, as Android does.
- From Android 13 on, `pm list packages` without `--user` is for every user.
- A folder below `/data` answers only to root. On a phone rooted with `su`, that is a command built with `.root()`.
- A locked phone shows an empty storage, and `ls` ends with 0.
- Android 17 says `RUNNING_UNLOCKED` 1 to 1.5 seconds before it takes new files in shared storage. Until then they fail with "Operation not permitted".
- `ls -1a` of shared storage shows no `.` and `..` from Android 11 on. So only an answer with nothing in it is a lost one.
- From Android 11 on, shared storage refuses a new file with a control character or one of `" * : < > ? \ |` anywhere in its path ("Operation not permitted"). A folder with such a name can be made, and what is there already can be read. Nothing is refused below `/data/media`.
- A name can hold everything but `/` and a NUL byte, line breaks too. So phonehop reads no list of names line by line: `find … -print0` ends each name with a NUL byte, and `stat -c '%s %Y %n//'` ends each path with `//`.

`faults.rs` is the way to test bad moments. Some examples:

| Call | What happens |
|---|---|
| `disconnect_next(1)` | The cable is out for the next command |
| `disconnect_on("pm path com.a.b", 1)` | The cable is out at exactly this command |
| `stay_gone()` | A lost phone does not come back |
| `lose_the_answer_to("pm grant")` | The phone runs the next command that starts like this, and is lost before it can answer |
| `come_back_locked()` | The next time it is lost, the phone restarts: files and app data are not there until `unlock()`, and adb has no root until `adb_root_again()` |
| `starts_slowly(3)` | After that restart, Android is still starting for three looks |
| `lock()` | The phone was restarted earlier, and nobody has unlocked it |
| `is_starting(3)` | The phone was restarted just now: Android is still starting for three looks |
| `unlocks_itself_after(1)` | A phone without a PIN: locked for one look after its start |
| `is_unclear_about_its_user(1, 224, "", "…")` | Asked once whether it is unlocked, the phone gives this answer instead |
| `unlocks_slowly(5)` | After `unlock()`, the files are not there yet for five looks |
| `restarts_in_the_next_backup(1)` | The phone restarts during the next `tar -c`, and tar notices it before adb does: it reads one file, names the others and ends by itself |
| `restarts_in_the_next_restore(600)` | The same during the next `tar -x`, after 600 bytes |
| `storage_stops_in_the_next_backup(1, 5)` | Like `restarts_in_the_next_backup`, but only the shared storage stops, and is back after five looks |
| `has_no_storage_for(5)` | The shared storage cannot be listed for five looks |
| `takes_no_new_files_for(3)` | The phone has just started and refuses new files in shared storage, until it was asked three times for its media |
| `vanishes_while_listed("/storage/…/a.jpg")` | The next listing of its folder finds this file gone half-way: `stat` says it is missing, and `find` ends with 1 |
| `vanishes_after_listing("/storage/…/a.jpg")` | The next listing of its folder still has this file; an app deletes it right after |
| `find_also_says("find: '…': Permission denied")` | The next listing of a folder's files also says this, and `find` ends with 1 |
| `clock_jumps_ahead(86_400)` | The phone's clock jumps a day ahead; files `tar` was still writing are dated by it |
| `su_answers_once_unlocked()` | The root app gives no root before the first unlock |
| `lose_the_phone_in_the_swap(LostSwap::Halfway)` | The phone is lost while the device IDs are put in place, and Android stays stopped. `DoneAfter(3)`: it finishes by itself, seen at the third look |
| `root_ends_after(4)` | Four more commands run as root, then root is refused |
| `cut_next_backup_after(5000)` | The next `tar -c` breaks after 5000 bytes, and the phone is lost |
| `end_next_backup_after(5000, 0)` | The same, but nobody says so: old versions of adb end with exit code 0 |
| `cut_next_restore_after(5000)` | The next `tar -x` breaks after 5000 bytes, in the middle of a file |
| `end_next_restore_after(5000, 1)` | The next `tar -x` gives up there, and the phone stays |
| `lose_next_restore_after(5000)` | Only 5000 bytes arrive, and adb says that all is well |
| `fail_next_restore_exit(1)` | The next `tar -x` extracts everything and ends with an error |
| `cut_next_answer_to("pm list", 100, 0)` | Only 100 bytes of the answer to this command arrive |
| `fail_next("du ", 1, "…")` | The next command that starts like this fails |
| `answer_next("ls ", 1, "a\n", "…")` | The next command that starts like this prints this, and ends with this code |
| `lose_next_install_commit()` | The cable is out while an app installs |
| `lose_next_install_write_after(10)` | Only 10 bytes of the next APK arrive, and adb says that all is well |
| `lose_next_file_write_after(10)` | The same for the next file written as root |
| `refuses_usb_security_settings()` | Like a Xiaomi phone with "USB debugging (Security settings)" off: no permission can be granted and no setting changed |
| `saves_wifi_after(3)` | Android writes a new Wi-Fi network to its store at the third look, and loses it if it is stopped before |
| `updates_app_at_next_read("com.a.b")` | The store updates this app during the next `tar -c`: new version, new folder. `removes_app_at_next_read`: the user removes it |
| `tar_cannot_open("/storage/…/a.jpg")` | `tar -c` may not read this file or folder, and answers as its Android version does |
| `link_vanishes_while_read("/data/…/link")` | On Android 9 and 10, a link to a long name is deleted between two commands that read it |
| `long_names_arrive_in_pieces()` | From now on `tar -x` on Android 9 and 10 gets a name of more than 100 bytes without its last byte at first, and does not wait for the rest |
| `name_is_no_text("/storage/…/a.jpg", b"\xe4.jpg")` | The last name of this path is no valid UTF-8: `tar -c` sends these bytes for it, and a listing shows them as adb hands them over, changed |
| `empty_after_restore("/storage/…/a.jpg")` | The next restore of this file leaves it empty, with the right date, and nobody says so |
| `empty_at_gallery_refresh("/storage/…/a.jpg")` | The same, but only when the gallery is refreshed |
| `grow_after_restore("/storage/…/a.jpg")` | An app adds to this file right after the next restore wrote it |
| `list_old_size("/storage/…/a.jpg", 0)` | Listings show a size that the file no longer has |
| `tar_miscounts_from(1024)` | 1 KiB stands for the 2 GiB that `tar` on Android 9 and 10 gets wrong, so the test needs no such file |

`helper.rs` has its own, for contacts, calls, calendars and messages. `set_phone_data` gives the phone its `PhoneData`:

| Call | What happens |
|---|---|
| `lose_import_after(2)` | The phone is lost in the next import, after two entries |
| `helper_goes_on(3)` | After that, the helper writes on with what has arrived. It is done after three looks for it, or when the next import writes; with `u32::MAX`, looks do not end it |
| `old_helper_runs_for(2)` | A helper of an earlier run is still there for two looks, with nothing left to write |
| `break_next_import_after(2)` | The pipe breaks after two lines, and the helper answers as if they were all |
| `cut_next_export()` | The next export ends before its last line |
| `helper_dies("…")` | The next start of the helper fails and says this |
| `refuses_app_ops()` | Like a Xiaomi phone with "USB debugging (Security settings)" off |
| `ignores_messages()` | The permission can be set, and messages are not written all the same |
| `shows_all_messages()` | The phone shows drafts and unsent messages, too |
| `sends_contacts_to_google()` | Android 16 with an account as the default for new contacts |
| `syncs_no_contacts()` | An Android right after its first start: nothing on it syncs contacts yet |

The calls for streams queue up: call one four times to break every try.

The fake phone's clock (`date +%s`) stands still at `PARTIAL_MTIME` (until `clock_jumps_ahead`), the date `tar -x` gives a file it was still writing when the stream broke. A test in which the user changes a file after a restore stopped gives it a later date.

`set_free_kb` in `files.rs` makes a phone nearly full. For the computer's disk, tests in the library have `SmallDisk` in `atomic_file.rs`. In `packages.rs`, `add_user(10)` adds a second user, `add_private_user(150)` one that adb may not ask about, and `FakeApp` has `for_users` and `sharing_user`.

### By hand

With the feature `fake`, the program takes a phone from environment variables:

| Variable | Meaning |
|---|---|
| `PHONEHOP_FAKE_DEVICE` | A folder that is the phone's shared storage |
| `PHONEHOP_FAKE_SDK` | Android version as an API level (default 34) |
| `PHONEHOP_FAKE_ROOT=adbd` | The phone has root |
| `PHONEHOP_FAKE_APPS` | A JSON file with the installed apps |
| `PHONEHOP_FAKE_PHONE_DATA` | A JSON file with contacts, calls, messages and calendars: `PhoneData` in `fake_phone/helper.rs`; `_2` for the second phone |
| `PHONEHOP_FAKE_DUMP_PHONE_DATA` | A file for what the phone holds of these afterwards; `_2` for the second phone |
| `PHONEHOP_FAKE_FILES` | A JSON file with files outside the shared storage: `{"/data/data/com.a.b/files/x": "text"}` |
| `PHONEHOP_FAKE_BROKEN_APP` | An installed app whose APK files cannot be read |
| `PHONEHOP_FAKE_LOCKED=1` | The phone was restarted and nobody has entered the PIN |
| `PHONEHOP_FAKE_UNLOCKS_AFTER=N` | The phone was restarted, and its user unlocks it after phonehop looked N times; `_2` for the second phone |
| `PHONEHOP_FAKE_STAYS_GONE=1` | The cable is pulled at the first copy, for good |
| `PHONEHOP_FAKE_LOCK_UNCLEAR=1` | The phone never says whether it is locked; its storage shows the user's folders. phonehop gives it the full wait once, then goes by its storage; `_2` for the second phone |
| `PHONEHOP_FAKE_SCAN_HANGS=1` | Android's media scan after a restore or a move never answers: phonehop stops waiting at once, as if its limit had passed; `_2` for the second phone |
| `PHONEHOP_FAKE_ANSWERS` | A text file with one answer per line. phonehop then asks as in a terminal |
| `PHONEHOP_FAKE_DUMP`, `PHONEHOP_FAKE_DUMP_APPS`, `PHONEHOP_FAKE_DUMP_COMMANDS` | A folder and two files for what the phone holds afterwards, and which commands it was sent. The last file is there as soon as a command opens the phone |
| `PHONEHOP_TEST_WORK_FACTOR=1` | Makes encryption fast, and weak. For tests only |
| `PHONEHOP_TEST_WAIT_MS=N` | How long `transfer` waits for a phone that is not ready, instead of 2 minutes. For tests only |

Always set `PHONEHOP_STATE_DIR` as well. Otherwise phonehop uses your real state folder with its journal.

```bash
mkdir -p /tmp/try/phone/DCIM /tmp/try/state
export PHONEHOP_FAKE_DEVICE=/tmp/try/phone PHONEHOP_STATE_DIR=/tmp/try/state
cargo run -p phonehop --features fake -- check
```

## The page

`crates/phonehop/tests/gui.rs` starts the real program as `phonehop gui --no-browser` with a fake phone, and talks to it as a browser would: whole jobs, presses that come late, Ctrl-C in a job, bad requests, connections that say nothing. The HTML of each screen is compared with a file in `crates/phonehop/tests/fixtures/gui/`. After you change a screen, write the files again and read the diff:

```bash
PHONEHOP_WRITE_GOLDEN=1 cargo test -p phonehop --features fake the_screens_are_as_written_down
git diff crates/phonehop/tests/fixtures/gui/
```

`tests/browser/gui.py` drives the page in a real browser through WebDriver, with nothing but Python's standard library: a backup with a password, then its export, at the width of a small phone. It needs `chromedriver` or `geckodriver`, on the `PATH` or in the folder that `CHROMEWEBDRIVER` or `GECKOWEBDRIVER` names, as on GitHub's runners:

```bash
cargo build -p phonehop --features fake
python3 tests/browser/gui.py target/debug/phonehop chrome      # or firefox
```

To look at the page yourself, start it with a fake phone. **Never without `PHONEHOP_FAKE_DEVICE`:** without it, the program looks for real phones, and uses one that is plugged in.

```bash
T=$(mktemp -d) && mkdir -p "$T/phone/DCIM/Camera" "$T/work" && head -c 3000000 /dev/urandom > "$T/phone/DCIM/Camera/a.jpg"
cargo build -p phonehop --features fake && P=$PWD/target/debug/phonehop
cd "$T/work" && PHONEHOP_STATE_DIR="$T/state" PHONEHOP_FAKE_DEVICE="$T/phone" "$P" gui
```

Backups go into `$T/work`, unless you pick another folder on the page. Delete `$T` afterwards.

## The phone helper

What it is and why it exists is in [architecture.md](architecture.md#the-phone-helper). After a change in `helper/src/`, build it again and commit `helper/helper.dex` with the source:

```bash
helper/build.sh helper      # needs ANDROID_HOME, JDK 21, platforms;android-36 and build-tools;36.0.0
```

These versions are fixed, because CI builds the helper too and compares every byte with the committed file. Another version of Java or of the build tools gives other bytes. If you do not have them, take the file from CI: when the two differ, the job `helper` keeps what it built for three days.

**To copy one more column,** add its name to the list in `category/phone_data/`: `COLUMNS` in `calls.rs`; `SMS`, `MMS`, `ADDRESS` or `PART` in `messages.rs`. The helper sends every column of these and needs no change. It leaves out a column that the phone it writes to does not have. A contact's rows go through `vcard.rs`, and an event's columns through `EVENT` in `CalendarsHelper.java` and `ical.rs`: there, also decide how the file says it. Then add the column to the tests of the same file, to `tests/emulator/personal_data.py`, and to [backup-format.md](backup-format.md).

Never put a value of a row into an error, a warning or a log. How many there are is all that phonehop says about them.

## Did the behavior change?

Green tests are not enough to prove that a refactor changes nothing. `tests/compare.sh` runs an old and a new program on the same fake phones. It compares every text, JSON event, exit code, backup file and restored phone:

```bash
git fetch origin && git worktree add --detach /tmp/phonehop-old origin/main &&
  (cd /tmp/phonehop-old && CARGO_TARGET_DIR=/tmp/phonehop-old/target cargo build -p phonehop --features fake) &&
  CARGO_TARGET_DIR=$PWD/target cargo build -p phonehop --features fake &&
  tests/compare.sh /tmp/phonehop-old/target/debug/phonehop target/debug/phonehop
git worktree remove /tmp/phonehop-old
```

**Give each build its own `CARGO_TARGET_DIR`.** With one folder for both, for example because the variable is set in your shell, the second build writes over the first. You would then compare a program with itself and find no difference. The script refuses two identical programs, but it cannot tell whether you built the right commits.

Do the same when you check by hand whether an older version still reads a new backup: check out its tag, such as `v0.2.0`, and give it a build folder of its own. The script does not check that.

| Exit code | Meaning |
|---|---|
| 0 | Same outputs: it prints `same: …` |
| 1 | The outputs differ: it prints the differences |
| 2 | It cannot compare: a program is missing, both are identical, one has no fake phone, one was killed or did not start, a step that later ones need failed, or `zstd` is missing |

A panic of phonehop counts as an output, so it shows as a difference unless both programs panic.

The `&&` matter: when a build fails, an older program can still be in its folder, and you would compare that one.

It needs `zstd`. It does not cover root, app data or a pulled cable; the tests of the engine do.

## Emulator tests

The fake phone shows that phonehop does what we think. Only a real Android shows that Android does. The scripts need an Android SDK with build-tools and a platform, a JDK, `adb` and `zstd`:

```bash
cargo build --release
tests/emulator/run.sh emulator-5554 ./target/release/phonehop    # files
tests/emulator/apps.sh emulator-5554 ./target/release/phonehop   # apps; set ANDROID_HOME first
tests/emulator/helper.sh emulator-5554                           # the phone helper alone
tests/emulator/personal.sh emulator-5554 ./target/release/phonehop   # contacts, calls, calendar and messages
cargo build --release -p phonehop-core --features fake --example made_up_iphone --example made_up_sms_backup
tests/emulator/iphone.sh emulator-5554 ./target/release/phonehop ./target/release/examples/made_up_iphone   # the backup of an iPhone
tests/emulator/sms_backup.sh emulator-5554 ./target/release/phonehop ./target/release/examples/made_up_sms_backup   # files of SMS Backup & Restore
tests/emulator/transfer.sh emulator-5556 emulator-5554 ./target/release/phonehop   # a move, old phone first
```

`helper.sh` reads and writes the four kinds with the helper alone, and looks at what only Android can answer, such as the permission to write messages. `personal.sh` makes up contacts, calls, events and messages (`personal_data.py`), then checks the counts, backs up, exports the backup and counts what is in the files, wipes, restores, and restores again: the second time adds nothing. It also kills a restore and starts it again at once: every entry must be there once. What both share is in `personal_lib.sh`. All of this deletes the contacts, calls, events and messages of the emulator.

`iphone.sh` restores the backup of a made-up iPhone twice: the second time adds nothing, photos keep their dates, and hidden photos are not in the gallery.

`sms_backup.sh` restores made-up files of the app SMS Backup & Restore, then again with the file of the night before beside them: the second time adds nothing. On Android 9, which gives adb neither messages nor calls, it checks that phonehop says so.

`transfer.sh` moves everything without root, with contacts, calls, events and messages if the old phone gives them, moves again, sends single files, replaces one, is killed in the middle and finishes, keeps a copy, and moves app data with `adb root`. In CI, `second-emulator.sh` starts the old phone beside the new one.

Where phonehop has a known bug, `apps.sh` leaves that part out and prints `KNOWN BUG, NOT CHECKED`. On GitHub the run shows it as a warning. Remove the skip together with the bug. There is none now.

`run.sh` compares size, date and SHA-256 of each file before the backup and after the restore. If they differ, or the restore fails, it prints what `ls` says and how many bytes can be read, in the shared storage and in `/data/media/0` below it, twice with 5 seconds between.

It also sends a file of more than 2 GiB, on Android 9 and 10 too, whose `tar` cannot unpack one: phonehop writes such a file with a command of its own. Some emulators on GitHub lose their connection during that, for phonehop and for plain `adb`. The script then prints the logs of both sides and tries again. It skips the file, with `NOT CHECKED` and a warning on the run, only when plain `adb` lost it more often than not. If plain `adb` gets the file and phonehop does not, the script fails.

**Android 15 is not in CI for that reason.** On GitHub we read files with plain `adb`, without phonehop, in December 2026. This many reads broke off:

| Emulator | File of 2.2 GB | File of 3 MB |
|---|---|---|
| Android 15, emulator 37.3.10 | 23 of 30 | 3 of 160 |
| Android 15, five other versions of the emulator (35.6 to 37.4) | 77 of 95 | 15 of 760 |
| Android 15, the images `default`, `aosp_atd` and `google_atd` | 47 of 60 | 5 of 480 |
| Android 16 | 10 of 10 | 1 of 80 |
| Android 11, 12, 13, 14 and 17 | 0 of 50 | 0 of 400 |

The older connection of the emulator (`-feature -VirtioVsockPipe`) does not help: Android 15, 16 and 17 never connect with it. We do not know the cause. Android 16 stays in CI because it depends on the machine there: most runs lose nothing. The same goes for Android 12: none of these reads broke, but CI has seen its emulator lose the connection. In CI, `again.sh` starts `helper.sh`, `personal.sh`, `iphone.sh` and `sms_backup.sh` over when adb itself lost the connection, up to three times in all, and the run shows a warning. If a job still fails with "was disconnected", run it again.

The library's own tests with a real Android are ignored elsewhere. One of them sends the same difficult archives to a real `tar` and to the fake phone's, and compares what they leave behind. CI does not run them. They need `adb root`:

```bash
adb -s emulator-5554 root
PHONEHOP_TEST_SERIAL=emulator-5554 cargo test -p phonehop-core --lib real_device_ -- --ignored --nocapture
```

> [!WARNING]
> Use an emulator you can throw away. The scripts and tests delete photos and files on the device they are given.

## CI

| Workflow | When | What |
|---|---|---|
| `ci.yml` | Every pull request, and every push to `main` | The three checks and a release build on Linux, Windows and macOS, the tests with Rust 1.89, `tests/by-hand.sh`, and the page in Chrome and Firefox. Builds the phone helper again and compares it with the committed one |
| `advisories.yml` | Every Monday, and a pull request that changes `Cargo.lock` | Known security problems in the crates phonehop uses. Whether Google still has the pinned downloads of adb |
| `emulator.yml` | Every pull request | `run.sh`, `apps.sh`, `helper.sh`, `personal.sh`, `iphone.sh` and `sms_backup.sh` on Android 9 to 17 (all but 12L and 15), with a program built like the Linux download; and `transfer.sh`, a move between two emulators, from Android 9 to 14 and from 14 to 16 |
| `iphone.yml` | Every Monday, and by hand | Every Monday, the databases of the newest iPhone simulator on GitHub's Mac. By hand also the public backup of a real iPhone |
| `release.yml` | A version tag, or a pull request that changes the build | Runs the tests and builds every download; a tag also adds them to its release |

A push to a branch without a pull request runs nothing. Open a draft pull request to see the checks early. If a macOS job finds no runner, run it again.

The macOS jobs of `ci.yml` and `release.yml` can run on a self-hosted Mac. The repository variable `MAC_RUNNER` holds that runner's labels as JSON, for example `["self-hosted","phonehop-mac"]`. Pull requests from forks still run on GitHub's Macs, and no workflow runs for an outside contributor before a maintainer approves it. While that Mac is offline, its jobs wait for it. Deleting the variable sends every macOS job back to GitHub.

When `advisories.yml` finds something, look whether phonehop uses the affected part. If it does, update the crate. If it does not, add the entry to `.cargo/audit.toml` with the reason.

Actions are pinned to a commit, with the version in a comment. Change both together.

A tag uploads its downloads only when the tests pass on the tagged commit and every target builds. The Mac's tests run in its build job, so a release needs only one macOS runner. If the tag has no release yet, the workflow makes a draft. Publishing it stays a person's step.

Each download has a `THIRD-PARTY-NOTICES.txt` with the licenses of the software inside it: the crates, scrcpy (parts of the phone helper follow it), Rust's standard library and, on Linux, musl. `scripts/third-party-notices.py` writes it during the build. It stops the build when a crate has no license file in its top folder, unless MIT is enough for that crate: then the script fills in the MIT text and the authors named in `Cargo.toml`. It cannot tell whether a crate brings every text it needs, so look at the license files of a new crate yourself. To see the file for one target:

```bash
python3 scripts/third-party-notices.py x86_64-pc-windows-msvc /tmp/notices.txt
```

The Linux targets need the file `/usr/share/doc/musl/copyright`, from Debian's and Ubuntu's package `musl`.

What to check before a release is in [release-checklist.md](release-checklist.md).
