# How phonehop keeps your data safe

A backup or a restore can take an hour. In that time a cable can come out, a phone can restart, a disk can fill up. This page says what phonehop does then, what is left on the phone and the computer, and [where the protection ends](#known-gaps).

The short version:

- **Run the same command again.** That is the answer to nearly every interruption. The next run first puts right what the last one left on the phone.
- **A restore keeps the files your phone already has,** unless you use `--overwrite`.
- **The summary at the end says what was not copied.** Every folder and app is done, skipped with a reason, or failed with an error.
- **Before you wipe a phone, run `phonehop verify`** on its backup.

## When something goes wrong

| What happens | What phonehop does | What you do |
|---|---|---|
| The cable comes out | Waits up to 2 minutes for the same phone, then tries the step again, up to 4 times in all | Plug it back in |
| The phone restarts | The same. It also waits until Android has started, you have unlocked the phone and its files can be read. Each of these gets up to 2 minutes | Unlock the phone |
| The phone stays away or locked | Stops, and lists what is done and what is not | Run the same command again |
| phonehop is killed, or the computer goes off | The next run on this phone puts right what it can | Run the same command again |
| The computer's disk fills up during a backup | Removes the folder or app it was writing, and stops. What was done before that stays usable | Make room, then make a new backup |
| The phone fills up during a restore | Stops before a file that does not fit | Make room, then run the same restore again |

A locked phone looks empty to a computer. So phonehop asks Android whether the phone is unlocked before it copies anything, and again after every interruption.

Only one backup or restore runs per phone at a time. A second one stops at once and says so. The same phone over USB and over Wi-Fi counts as two phones.

## Backups

**A backup only reads your photos, files and apps.** With root and a password it also copies app data. For that it stops each app, and Android then switches off that app's keyboard and accessibility services. phonehop puts those back afterwards. Alarms and messages of a stopped app wait until you open it. Thumbnails, the phone's trash and the caches of apps are left out on purpose.

**Space is checked first.** A backup starts only when the computer has room for everything, counted without compression, and 16 MB more. The 16 MB are kept free for the list of contents and the report, so these still fit on a full disk.

**A file in a backup is a whole file.** phonehop writes to a name that ends in `.partial` and gives the file its real name when it is safely on the disk. When the phone is lost while it sends a folder, the unfinished folder is thrown away and read again from its start.

**The report comes last,** so phonehop can tell what became of a backup:

| The backup | What you have |
|---|---|
| Finished | `verify` says "Backup is OK", or names what failed |
| Stopped early, and said so | You can restore what is in it. `verify` and `restore` name what is missing |
| phonehop was killed | Nearly always its list of contents is missing, and phonehop cannot restore it. Make a new one, then delete it. If it is all you have, unpack its finished parts by hand, as its `README.txt` says |

A backup does not carry on where it stopped. The next one starts in a new folder, and an older backup is never changed.

## Restores

### Files your phone already has

phonehop compares name, size and date:

- **The same:** the file is left alone and counted as "already there".
- **Different:** your phone's file stays, and a warning names it. With `--overwrite` the backup's file takes its place. Your phone's version is then gone for good.

It looks at each folder right before it sends it. So a file that an app made while the restore was busy with something else is kept, too.

### After a restore that stopped

The phone writes one file after the other, so at most the file it was writing is cut short. phonehop notes on the computer which file it sends. The next restore of the same backup:

- finishes that one file;
- skips the files that arrived;
- keeps any file you changed in the meantime.

**Use the same computer, and the same kind of connection,** USB or Wi-Fi. Only there does phonehop find its notes. Anywhere else, it takes the cut-short file for your own and keeps it, with a warning that names both sizes. Then delete that file on the phone and run the restore again. The same can happen after the computer lost power, because the last notes may not have reached its disk.

### Is it all there?

This is about photos, files and app media. Before phonehop sends a folder, it checks the checksums of that part of the backup. A damaged part is never sent. After sending, it compares the size of each file on the phone, and once more when the gallery has been refreshed. A file that is not whole is named and counts as failed, and the next restore replaces it. phonehop does not read the contents back from the phone.

If the phone has none of the files yet, phonehop starts only when all of them fit. Otherwise it decides file by file. Either way it leaves 100 MB free.

### Apps

Android installs an app whole or not at all. An install that was cut off is cancelled by the next try or the next run. An app is never replaced by an older version. If you let phonehop pause Play Protect, it switches it back on at the end of the installs, or in its next run.

### App data (root)

This step deletes before it writes: the app's data on the phone makes way for the backup's. phonehop asks before it starts. Then, before it deletes anything, it checks for each app that:

- its part of the backup is undamaged and can be read to the end;
- the app is installed, in the same version or a newer one;
- the data fits;
- the phone is unlocked and ready.

If the phone is lost after that and does not come back, the app may have only a part of its data. The next run names the app. Restore it again, or clear its data in the phone's settings. **The old data cannot be brought back,** so if you still need it, back up that phone first.

### Device IDs (root)

Android has to stop for a moment, and the screen goes black. The new IDs are written to a file of their own first. Stopping Android, swapping the files and starting Android is then one command, which the phone finishes even without the cable. If the screen stays black, connect the phone and run `phonehop check`, or restart the phone.

## What phonehop keeps on your computer

| System | Folder |
|---|---|
| macOS | `~/Library/Application Support/phonehop` |
| Linux | `~/.local/state/phonehop`, or `phonehop` in `$XDG_STATE_HOME` |
| Windows | `%LOCALAPPDATA%\phonehop` |

It holds the **journal**, a list of changes on a phone that must be undone, and the notes about restores that stopped. phonehop writes an entry before it makes the change and removes it when the change is undone. `backup`, `restore` and `check` look there first. adb is there too if phonehop downloaded it.

The notes hold serial numbers of phones, names of files and apps, and the settings to put back, but no passwords and nothing from inside your files. Do not delete the folder while a restore is unfinished. If the journal is damaged, `backup` and `restore` stop and name the file, because they can no longer tell what needs undoing.

## Known gaps

In these cases a restore can replace a file that it should keep. All of them are rare.

- **An app saves a file while its folder is being sent.** From phonehop's look at a folder until all of it is sent, which can take minutes, an app can save a file under a name that is also in the backup. phonehop does not see it, and the backup's file replaces it.
- **An app writes the cut-short file anew.** A restore stopped in the middle of a file. The next restore is interrupted, too, and while phonehop waits, an app saves its own file under that name. The backup's file replaces it.
- **One name, written in two ways.** An accented letter such as `é` can be stored as one character or as `e` and an accent. From Android 11 on, both can be the same file for the phone, but not for phonehop. If the backup has one and the phone the other, the backup's file replaces the phone's.
- **You change the cut-short file at once.** If you change exactly that file within 30 seconds of the interruption, and it does not get larger than the backup's, phonehop can take it for its own and finish it.

**To avoid the first two, leave the phone alone while a restore runs,** and do not open the apps whose files are being restored.

phonehop is in pre-release. What has been tested on real phones, and what has not, is in the [README](../README.md).

## For developers

Where each part is, and tests that show it. All paths are below `crates/phonehop-core/src/`.

| What | Code | Tests |
|---|---|---|
| Journal, one job per phone, undo | `journal/mod.rs`, `journal/phone_lock.rs`, `journal/undo.rs` | in the same files |
| Four tries (`MAX_TRIES_PER_ITEM`), 2 minutes (`RECONNECT_TIMEOUT`) | `engine/job_run.rs`, `engine/mod.rs` | `engine/tests/interrupted.rs` |
| Is the phone started, unlocked, readable? | `device/framework.rs`: `wait_until_usable`, `takes_files` | `engine/tests/phone_not_ready.rs` |
| Whole files, a full disk | `atomic_file.rs`, `format/backup_dir.rs` | `engine/tests/disk_full.rs` |
| An archive that ends early is a lost phone | `category/phone_tar/copy.rs` | `engine/tests/interrupted.rs` |
| What the phone has, right before a folder is sent | `category/shared_storage/restore.rs` | `engine/tests/changed_meanwhile.rs` |
| Which file was cut short | `journal/restore_log.rs`, `category/shared_storage/resume.rs` | `engine/tests/resumed_restore.rs` |
| Sizes after a restore | `category/phone_tar/check.rs`, `category/shared_storage/sent.rs` | `engine/tests/interrupted.rs` |
| App data | `category/app_data/restore.rs` | in the same file |

The rule for changes that must be undone is in [architecture.md](architecture.md#changes-that-must-be-undone). What a reader of a backup must refuse is in [backup-format.md](backup-format.md#reading-a-backup-safely).

### The restore log

A restore that sends files has a log next to the journal, one JSON value per line. Each line is written before its file goes out. It is not synced to the disk: it has to outlive phonehop, not the computer.

```json
{"stream":"DCIM","from":1767323040}
{"path":"DCIM/Camera/a.mp4","size":6000000,"mtime":1767000000}
{"until":1767323045}
{"path":"DCIM/Camera/b.mp4","size":3000000,"mtime":1767000100,"was":[1200,1766000000]}
```

| Line | Meaning |
|---|---|
| `stream`, `from` | A new stream into this folder, and the phone's time when it began |
| `path`, `size`, `mtime`, `was` | The next file, as the backup has it. `was`: size and date of the phone's file that it replaces |
| `until` | The phone still took data at this time of its own clock |
| `whole` | The stream ended, and every file has its size |

After a stream without `whole`, `resume` in `category/shared_storage/resume.rs` goes back from the last file in the log to the last one the phone's `tar` got to. That file was cut short if it is not whole, is not larger than the backup's, is not what `was` says, and has a date between `from` and `until`, with 30 seconds to spare on both sides. `tar` gives a file its date after the last byte, so a file with the backup's date but fewer bytes was cut short as well. Every other file that differs belongs to the user.

The log goes away when a restore ends with nothing cut short. Files that turned out not to be whole stay in a new one.
