# How phonehop keeps your data safe

A backup, a restore or a move can take an hour. In that time a cable can come out, a phone can restart, a disk can fill up. This page says what phonehop does then, what is left on the phone and the computer, and [where the protection ends](#known-gaps).

The short version:

- **Run the same command again.** That is the answer to nearly every interruption. The next run first puts right what the last one left on the phone. A restore or a move then carries on; a backup starts from the beginning.
- **A restore keeps the files your phone already has,** unless you use `--overwrite`.
- **"Backup is OK" does not mean that everything on the phone is in the backup.** Read the next part before you wipe a phone.

## Before you wipe a phone

1. Read the summary at the end of the backup. Every folder and app that phonehop can copy is done, skipped with a reason, or failed with an error. Look at the `skipped` lines and the warnings, too. The sizes there are the bytes in the files. `phonehop check` shows the space used on the phone, which is usually a little more for the same files.
2. Run `phonehop verify` on the backup, with its password. "Backup is OK" means that the backup finished and is undamaged. It also says so when app data was skipped because the phone is not rooted.
3. Compare the numbers of contacts, messages, calls and events in the summary with those of `phonehop check`. The summary counts those of accounts, such as Google, among them; `check` shows them on their own. For contacts, compare those of the phone itself: the number for accounts can be higher in `check`, because apps such as WhatsApp keep copies of your contacts, and a backup leaves these copies out.
4. Save by other means what this version of phonehop does not copy. The summary and "Backup is OK" name these, whether your phone has them or not:
   - RCS chats (the messaging app keeps them for itself);
   - message drafts and messages that were not sent;
   - voicemail and blocked numbers;
   - an SD card;
   - everything in a work profile or in Samsung's Secure Folder;
   - apps that came with the phone (only their app media): not the apps, and not their data.

Two words used on this page: **root** is full access to the phone, which you only have if somebody set it up. **App media** is what apps keep in `Android/media`, such as the photos and voice notes of WhatsApp.

## When something goes wrong

| What happens | What phonehop does | What you do |
|---|---|---|
| The cable comes out | Waits up to 2 minutes for the same phone, then says that it is back and tries the same folder or app again, up to 4 times in all | Plug it back in |
| The phone restarts | The same. It also waits until Android has started, you have unlocked the phone and its files can be read. Each of these gets up to 2 minutes | Leave the cable in, and unlock the phone |
| The phone stays away or locked | Stops, and lists what is done and what is not | Run the same command again |
| phonehop is killed, also by Ctrl+C on a command or on `phonehop gui`, or by closing its window, or the computer goes off | The next run from the same computer and [connection](#after-a-restore-that-stopped) puts right what it can | Run the same command again |
| The phone is still writing contacts or messages that it got before the interruption | Waits up to a minute for it, and says so. Otherwise the next try would not see them, and add them twice. If the phone does not finish, phonehop stops that and says so; a picture message may then be missing its picture | Nothing |
| You stop a restore or a move with `q` in the full-screen interface, or with Stop on the page | Ends after the current file; with contacts, messages, calls and events, after the current entry | Run the same command again |
| You close the page's tab during a job | The job goes on | Open the link in the terminal again: the page is where it was |
| The computer's disk fills up during a backup | Removes the folder or app it was writing, and stops. What was done before that stays usable | Make room, then make a new backup |
| The phone fills up during a restore | Stops before a file that does not fit | Make room, then run the same restore again |
| An export was stopped or interrupted | The files that are there are whole; one may end in `.partial`. There is no `README.txt`. The backup is only read | Delete the folder and export again |

After a restart, a phone looks empty to a computer until you unlock it once. A screen that locks later does no harm. So phonehop asks Android whether the phone is unlocked before it copies anything, and again after every interruption.

On macOS and on Linux with systemd, phonehop keeps the computer awake while a backup, a restore or a move runs. Elsewhere, and where the system's tool ends at once (systemd in most containers and in WSL), it says that it cannot: set the computer not to sleep yourself.

Only one backup, restore or move runs per phone at a time. A second one stops at once and says so. But phonehop cannot see a job on another computer, or one over Wi-Fi while it uses the cable. Do not run two of them.

## Backups

**A backup only reads your photos, files and apps.** With root and a password it also copies app data. For that it stops each app, and Android then switches off that app's keyboard and accessibility services. phonehop puts those back afterwards. Alarms and messages of a stopped app wait until you open it. Thumbnails, the phone's trash and the caches of apps are left out on purpose.

**For contacts, messages, calls and the calendar,** phonehop puts one file of about 34 KB on the phone, runs it over the debugging connection, and deletes it. Nothing is installed. On Android 17 it also makes sure that it may read every message, and takes a permission back that it had to ask for. `phonehop check` counts them without that file.

**Space is checked first.** A backup starts only when the computer has room for everything, counted without compression, and 16 MB more. The 16 MB are kept free for the list of contents and the report, so these still fit on a full disk.

**The backup's own files are whole.** phonehop writes to a name that ends in `.partial` and gives the file its real name when it is safely on the disk. When the phone is lost while it sends a folder, the unfinished folder is thrown away and read again from its start.

**The report comes last,** so phonehop can tell what became of a backup:

| The backup | What you have |
|---|---|
| Finished | `verify` says "Backup is OK", or names what failed |
| Stopped early, and said so | You can restore what is in it. `verify` and `restore` name what is missing |
| phonehop was killed | Nearly always its list of contents is missing, and phonehop cannot restore it. Make a new backup, then delete the unfinished one. If it is all you have, unpack its finished parts by hand, as its `README.txt` says |

A backup does not carry on where it stopped. The next one starts in a new folder, and an older backup is never changed.

## Restores

### Files your phone already has

phonehop compares name, size and date:

- **The same:** the file is left alone and counted as "already there".
- **Different:** your phone's file stays, and a warning names it. With `--overwrite` the backup's file takes its place. Your phone's version is then gone for good.

It looks at each folder right before it sends it. So a file that an app made while the restore was busy with something else is kept, too.

### Names that your phone refuses

Android 11 and later take no new file with a line break, another control character or one of `" * : < > ? \ |` in its name, or in the name of its folder. Android 9 and 10 do. So on a phone with Android 11 or later:

- **The file gets another name, and the report says which:** `10:30.jpg` is then `10_30-C53EB117.jpg`. A folder gets one, too, and is named once.
- **Two such files stay two files.** The end of the name is made from the old name, so `10:30.jpg` and `10?30.jpg` do not meet.
- **The next restore finds it again,** because the new name is always the same.
- **A phone that was updated from Android 10 or older can still have the old name.** The same file there counts as "already there". A different one stays, even with `--overwrite`: the backup's file then comes under the new name, beside it.
- **In one case only one of two files comes.** Such an updated phone can then have both `10:30.jpg` and `10_30-C53EB117.jpg`. If you back it up and restore that to a third phone, both would get the same name there. The first one comes, and a warning names the other, which stays in the backup.

### After a restore that stopped

The phone writes one file after the other, so at most the file it was writing is cut short. phonehop notes on the computer which file it sends. The next restore of the same backup:

- sends that one file again;
- skips the files that arrived;
- keeps the files you changed in the meantime, apart from rare cases (see [known gaps](#known-gaps)).

**Use the same computer and the same connection:** the USB cable, or Wi-Fi with the same address (`phonehop devices` shows it). Only then does phonehop find its notes. Otherwise it takes the cut-short file for your own and keeps it, with a warning that names both sizes. The same can happen after the computer lost power, because the last notes may not have reached its disk.

The warning looks the same for a file that you changed yourself. So if a file named there does not open and you did not change it, move it to another folder on the phone and run the restore again. Delete it only when the new one is fine.

### Is it all there?

This is about photos, files and app media. Before phonehop sends a folder, it checks that this part of the backup is undamaged. If it is not, nothing of that folder is sent, and the folder counts as failed. After sending, it compares the size of each file on the phone, and once more when the gallery has been refreshed. A file that is not whole is named and counts as failed, and the next restore replaces it. phonehop does not read the contents back from the phone.

If these folders are empty on the phone, phonehop starts only when all photos, files and app media fit. Otherwise it decides file by file. Either way it leaves 100 MB free. Apps are not counted, and they go first, so the phone can still fill up on the way.

### Apps

Android installs an app whole or not at all. An install that was cut off is cancelled by the next try or the next run. An app is never replaced by an older version. If you let phonehop pause Play Protect, it switches it back on at the end of the installs, or in its next run.

### Contacts, messages, calls and calendar

phonehop only adds what the phone does not have yet. **It never changes or deletes an entry that is there.** This is what counts as "already there":

| | The phone has one with |
|---|---|
| Contact | the same name, and a phone number or an e-mail address in common. Without any number and address on both sides, the name is enough |
| SMS | the same time, the same number, the same text, and the same direction (received or sent) |
| Picture message | the same direction and the same ID, from the network or from the iPhone. Only when one of the two has no ID: the same direction, time, numbers and text |
| Call | the same time, number, kind (such as missed) and length |
| Event | the same ID; or the same calendar, start and title. For a changed date of a repeated event, also the same date of the series |

Two phone numbers are the same when the longer one ends with the shorter one. Spaces, signs and zeros in front do not count, and the shorter one needs at least 7 digits: `+49 170 5551234` is `0170 5551234`, but not `+49 30 5551234`. Two numbers that both start with a country code must be equal. phonehop also knows some other ways to write one number, such as `+49 (0)170 …`, or `8 912 …` for `+7 912 …`. When it cannot be sure, it adds the entry: one that is there twice is better than one that is missing.

- **Contacts and events of an account** are left out: they come back when you sign in to it. On Android 16 or newer a phone can be set to put every new contact into an account. phonehop then adds no contact before you agree, because that uploads it.
- **Very large contact photos** are made smaller, to the size at which Android itself keeps them: it takes at most 1 MB at once. If Android cannot read a photo, the contact is added without it, and the summary says so.
- **Messages need a permission** that Android gives only to the messaging app. phonehop takes it for the time of the restore and then puts it back as it was. **No message is ever sent.** Drafts and messages that were not sent are never copied, so the new phone cannot send an old one.
- **Calls:** Android keeps only the last 500 of a SIM.
- **SIMs:** the backup notes which SIM a call or a message belongs to. A restore does not use that yet.

### App data (root)

This step deletes before it writes: the app's data on the phone makes way for the backup's. phonehop asks once for all apps, or not at all with `--yes`. Before it deletes anything, it checks for each app that:

- its part of the backup is undamaged and can be read to the end;
- the app is installed, in the same version or a newer one;
- the data fits;
- the phone is unlocked and ready.

If phonehop is stopped after that, for whatever reason, the app may have only a part of its data. The next run names the app. Restore it again, or clear its data in the phone's settings. **The old data cannot be brought back,** so if you still need it, back up that phone first. As in a backup, the apps are stopped: open your alarm, chat and mail apps once afterwards.

### Device IDs (root)

Android has to stop, and the screen goes black for about a minute. The new IDs are written to a file of their own first. Stopping Android, swapping the files and starting Android is then one command, which the phone finishes even without the cable. If the screen stays black, connect the phone and run `phonehop check`, or restart the phone.

## Moves

- **The old phone is only read.** The exceptions are those of a backup: with root, an app is stopped while its data is copied, and its keyboard and accessibility settings are put back afterwards.
- **The new phone is treated as in a restore.** Files it has are kept unless you ask to replace them, and even then it keeps its own version of a file that the old phone cannot open. The exception is a file that stops opening between phonehop's check and the copy: the new phone's own version of it is then lost, and the report names it. A move that stopped is finished by the next move between the same phones.
- **A file the old phone cannot read is not moved, and the report names it.** The same goes for a file that was deleted on the old phone while the move ran.
- **Android 9 and 10 send other data in place of a file they cannot open.** For a moment, the new phone then has a file with the right name, size and date and the wrong content. phonehop nearly always sees this right after that file. It makes a note, deletes the file on the new phone, and reads the rest of the folder again. If the move stops after the note, the next move deletes the file.
- **One gap is left there.** If phonehop is killed in the second or so before the note, the next move counts the wrong file as already there. Rarely, the other data fits exactly in place of the file. Then phonehop learns of it only when that part of the folder has been read. If it is killed before that, or the old phone is lost and does not come back, the next move counts the wrong file as already there, too. So if a move from Android 9 or 10 ended like that, open the files of the folder it was moving when it was cut off, before you wipe the old phone.
- **Nothing readable stays on the computer,** unless you ask for a copy without a password (`--keep-copy` with `--no-encrypt`). Without `--keep-copy`, photos, files and app media go straight from phone to phone. Apps, their data, contacts, messages, calls, the calendar, Wi-Fi networks and device IDs pass through a temporary folder in phonehop's own folder, encrypted with a key that is only in memory, one at a time, and deleted right after. A folder left by a crash cannot be read, and the next move from that phone deletes it as soon as it starts. Without enough room there for the messages, only they fail, and the rest moves.
- **Both phones are locked for the move** and put right first: what an earlier run left open on either phone is undone before anything else.

## Exports

- **An export is not encrypted, also when the backup is.** It is made for other programs, so anyone who can open its folder can read your messages. phonehop says so when it starts, at the end, and in the export's `README.txt`. On macOS and Linux, other users of the computer cannot open the folder, unless it is on a drive without permissions, such as most USB sticks. Delete it when you no longer need it.
- **The backup is only read,** and no phone is needed. phonehop refuses to export into the backup's own folder. Only beside files of SMS Backup & Restore an export may lie: it gets a folder of its own there, too.
- **Nothing is written over.** Each export gets a new folder, and two files that would have the same name on your drive get a number: `a.jpg`, `a (2).jpg`. A name that your drive does not take is written with `_` for each character that is not plain ASCII, and cut to 100 bytes if it is longer. If the drive does not take that either, the file is called `file`, with its ending, and a folder `folder`. phonehop lists the names it changed.
- **A damaged part of a backup costs only what it held.** phonehop checks each part before it opens it. The rest is exported, and the summary and `README.txt` name what is missing. A file that your drive does not take, because of its size or its long path, costs only itself, too.
- **The pages are safe to open.** They run no scripts and load nothing from the network, whatever is in a message. A message can still hold a dangerous address or attachment, as on the phone.
- **Wi-Fi passwords, app data and device IDs stay in the backup.**

## From an iPhone

A restore and an export can read a backup that Finder, iTunes, the Apple Devices app or `idevicebackup2` made of an iPhone. phonehop only reads that backup. It does not talk to the iPhone.

- **Only an encrypted backup has the call history.** Switch on "Encrypt local backup" before you make it. phonehop asks for that password; it is not the passcode of the iPhone. Nobody can recover a lost one.
- **What is only in iCloud is not in the backup.** With "Optimize iPhone Storage", most photos are only in iCloud. phonehop says how many are missing, and how to get them into the next backup.
- **What belongs to an account that Android has stays with it:** contacts and calendars of Google come back when you sign in. Those of iCloud and other servers go to the phone itself, because nothing on Android brings them back. phonehop names such a server: signing in to it on the new phone would bring them a second time. It says so, too, when the backup does not tell whose they are, because they can be Google's.
- **What is left out is counted and named:** photos in Recently Deleted and in shared albums, photo files that the library does not name (such as the RAW file beside a JPEG), entries of contacts that phonehop does not know, subscribed calendars, reminders at a fixed time or after the start of an event, guests without an e-mail address, FaceTime calls with an e-mail address, calls and events without a date. An event that repeats by several rules keeps the first one. Of the messages: reactions; notes, such as who joined a group; those in Recently Deleted or Junk; those that never left the iPhone, or that the sender took back; those of apps, such as games; those without any text or file, without a date, or without a number or an address (in a group also when the backup does not say who wrote it); and those that are too long for Android. A restore also says when a whole kind is missing, such as the call history.
- **A message comes without a file that is not in the backup,** often because it is only in iCloud, and without files of more than 64 MB together. When it was nothing but such files, it is left out. Files that the iPhone itself hides, such as the picture of a link, stay out, too. phonehop counts all of them.
- **Messages in iCloud** may keep the messages out of the backup. When it has none, phonehop says so.
- **Turn off iMessage before you move the SIM.** Otherwise texts from other iPhones may still go to the iPhone. phonehop says how when it copies messages.
- **Hidden photos stay out unless you choose them.** Android has no locked album. If you choose them, they go into `Pictures/iPhone hidden`, which the gallery does not show. Anybody with a file manager can open it. If the photo library of a backup cannot be read, nobody can tell hidden and deleted photos from the others: then all of them go into `Pictures/iPhone unsorted`, which the gallery does not show either, and phonehop says so.
- **Nothing comes twice,** as with [every restore](#contacts-messages-calls-and-calendar). A newer backup of the same iPhone adds only what is new. For that, a photo that the iPhone stores under a long number goes to `DCIM/iPhone` under its first name and the start of that number, such as `IMG_0001-3F2A91C0.HEIC`: many photos can be called `IMG_0001`, but each has this name in every backup.
- **Nothing of an encrypted backup is stored in the open.** phonehop reads the iPhone's databases in memory. What has to pass through this computer is encrypted with a key that is never written down, and deleted right after. The files of messages can be many GB: phonehop looks for room first, and without it copies everything but the messages. An export to the same disk needs that room beside its own files. It asks for both before it starts, and without them writes nothing.

**Keep the iPhone, or its backup, until you have looked at the new phone.** An iPhone backup has no checksums, so phonehop cannot tell whether every photo in it is undamaged. It says which files it could not read.

## From files of SMS Backup & Restore

A restore and an export can read the files of the Android app SMS Backup & Restore: one file, or all of them in a folder. phonehop only reads these files and never changes them.

- **What is left out is counted, with the reason.** `phonehop inspect` says it before anything is copied. Of the messages: drafts and those that were never sent; picture messages that the old phone never downloaded; reports that a message was delivered or read; those without a date, a type, or a number or an address; those without any text or file; and those that are too long for Android (over 256 KB of text, or over 1,000 files or people). Of the calls: those without a date or a type, or with something too long to be a number. Of both: entries that nobody can read, because the file is damaged there.
- **A message comes without a file that is not in the backup,** because the app can leave pictures out, and without files that are damaged or have more than 64 MB together. When it was nothing but such files, it is left out. phonehop counts all of them.
- **Nothing comes twice,** as with [every restore](#contacts-messages-calls-and-calendar). Most people have many files, and each repeats the one before: every message and every call comes once. When one file has the pictures of a message and another does not, the one with the pictures counts. What a backup of phonehop has already brought to the phone is not added again.
- **A file that may not hold everything is named:** one that ends early or is damaged, one with fewer entries than it says, one with a password, one that is packed in a way that phonehop cannot read, and a ZIP file with several XML files, of which only the first is read. What can be read comes, also what stands after the damage. If none of the files can be read, phonehop stops and says why. Files that somebody joined into one are all read.
- **Files of other programs are passed over without a word.** A damaged file of the app looks like one of them when its beginning is lost and its name does not start with `sms-` or `calls-`. `phonehop inspect` says how many files it reads and lists the newest 20; with `--json` all of them: look whether the number is right.
- **A file that changes while phonehop reads it** is not used half old and half new. phonehop reads each file twice. If it is not the same the second time, then all messages, or all calls, count as failed, and phonehop says to run the command again. So wait until a download or a sync is done.
- **Keep the files of two people in two folders.** phonehop finds out from the files which number is the phone's own. With two people's files in one folder, one of them can, in rare cases, be missing from a group that both were in.
- **Names stay on the pages of an export.** The app writes a name beside each number. A restore does not make contacts of them.
- **Nothing that passes through this computer is readable.** Messages and calls go through phonehop's own folder, encrypted with a key that is never written down, and are deleted right after. phonehop looks for room for the messages first. Without it, a restore still brings the calls and says how much room the messages need. An export to the same disk asks for the room of both before it starts, and without it writes nothing. But the files of the app themselves are **not encrypted**: delete them when you no longer need them.
- **There are limits,** because such a file can come from anybody. Of a folder, phonehop reads up to 5,000 files, the last ones by name, and says when there are more. It does not look into folders inside it. With more than 5,000,000 different messages, or as many calls, it stops before it copies anything.

**Keep the old phone, or the files, until you have looked at the new phone.** The files have no checksums, so phonehop cannot tell whether everything in them is undamaged, and `phonehop verify` does not take them.

## The page in your browser

`phonehop gui` shows phonehop as a page in the browser of this computer. Any website that is open in that browser can send requests to the page's address, and so can every program and every user of the computer. So the page checks who asks:

| Who might try | What stops them |
|---|---|
| Another computer | phonehop answers only on this computer's own address, 127.0.0.1, on a port that is new at each start |
| A website that you have open, sending requests in your name | Every action needs a key that only the page has, in a header that a website can send only after asking phonehop, and phonehop never says yes. The request must also come from the page's own address. phonehop sends no header that lets another site in |
| A website whose name leads to your computer | phonehop answers only requests that are meant for 127.0.0.1 and its port, not for a name |
| A website that shows the page inside its own | The page may not be shown in a frame |
| Another user of the computer, who guesses or reads the link | Each link holds a code of 256 random bits. phonehop shows the link with the terminal's code only in the terminal. A browser that opens it keeps it in its history, code included; the code is worthless once phonehop ends. Others can see the arguments of a program, so the browser gets a link of its own, which works once, within a minute. If it is used twice, the page that it opened is closed too: somebody else may have been first. The same happens when no browser could be started, and when you open the terminal's link |
| Another program of the computer that serves pages too | phonehop sets no cookie, because a browser sends cookies to every server on 127.0.0.1, whatever its port. The key stays in the tab |
| A name from a phone or a backup that is written like HTML or a script | It is shown as text. The page runs no script but its own |
| A name with hidden characters, which can make `photoexe.jpg` out of a program | They are shown as their code point: `photo<U+202E>gpj.exe`. The terminal shows names the same way |
| Requests that are huge, slow or malformed | At most 32 KB of headers and 64 KB of body, and 5 seconds for a whole request. Who sends it is checked before its body is read |
| Another program that takes the port after phonehop has ended | After three requests in a row that fail, the page says that phonehop has ended and asks nothing more |

**Passwords** that you type into the page travel only inside requests to 127.0.0.1. They are never in an address, in the page's HTML, in an answer or in phonehop's output.

**Folders.** A browser does not tell a page where a folder is, so phonehop lists folders itself: their names only, and no hidden folders. Of files it lists only those whose names end in `.xml` or `.xml.zip`, where it asks for a backup, because they can be of SMS Backup & Restore. It opens none of them for the list. It does all this only on the two screens that ask for a folder or a file.

**One page at a time.** A second `phonehop gui` says that one is open, and ends.

**The end.** Ctrl-C in the terminal ends phonehop, as for a command. "Quit phonehop" on the page ends it too, but it is not offered during a job. Closing the tab never stops a job. After 30 minutes without a page phonehop ends by itself, but not while a job runs or its result waits.

What the page does **not** protect from:

- **A program that runs as you** can read everything you can, the link in the terminal too.
- **Another user of the computer** can keep the page busy, for example by holding all of its connections, but cannot read it or stop a job. The page may then say that phonehop has ended while the job goes on. Open the link in the terminal again.

## What phonehop keeps on your computer

| System | Folder |
|---|---|
| macOS | `~/Library/Application Support/phonehop` |
| Linux | `~/.local/state/phonehop`, or `phonehop` in `$XDG_STATE_HOME` |
| Windows | `%LOCALAPPDATA%\phonehop` |

It holds the **journal**, a list of changes on a phone that must be undone, and the notes about restores that stopped. phonehop writes the entry first (for an app install, right after it began) and removes it when the change is undone. `backup`, `restore`, `transfer` and `check` look there first. adb is there too if phonehop downloaded it. While `phonehop gui` runs, it holds `page.lock` there, an empty file, so that a second one does not start. While a restore or an export reads the backup of an iPhone or files of SMS Backup & Restore, what passes through is in the folder `iphone` there, encrypted. If phonehop is stopped, the next run that reads one of these deletes what is left.

For contacts, messages, calls and the calendar, the journal has an entry for the file on the phone, and one for the permission to write messages. If phonehop is stopped, its next run takes both away.

The notes hold serial numbers of phones, names of files and apps, and the settings to put back, but no passwords and nothing from inside your files. Do not delete the folder while a restore is unfinished. If the journal is damaged, `backup`, `restore` and `transfer` stop and name the file, because they can no longer tell what needs undoing. `check` still runs. Look at the file, then move it away to go on.

## Known gaps

In the first two cases a restore can replace a file that it should keep. Both are rare.

- **An app saves a file while its folder is being sent.** phonehop looks at a folder, then sends it, which can take minutes. If an app saves a file there in that time, under a name that is also in the backup, the backup's file can replace it. After an interruption phonehop looks again.
- **phonehop takes your file for an unfinished one.** After a restore that stopped, it finds the cut-short file by size and date. It is wrong when you make a restored file smaller and the file keeps its date, as some photo compressors do, or when you change the cut-short file within 30 seconds of the interruption. The same goes for a file that phonehop called not whole, if you put an older copy of your own in its place. The next restore of that backup then sends the backup's file again. A file that is larger than the backup's is always kept.

**To avoid the first one, leave the phone alone while a restore runs,** do not open the apps whose files are being restored, and pause cloud sync.

**A file can also stay in the backup.** `é` can be stored as one character or as `e` and an accent. From Android 11 on, phonehop takes both for one name, as phones made for Android 11 do. If a backup has both names in one folder, it restores only the first one, and a warning names the other. Some phones that were updated from an older Android could hold both.

**A contact is not filled up.** It counts as there when its name and one number or address are the same. So what only the backup's version has, such as an old street address, is not added. A contact that you renamed after the backup comes back under its old name, beside yours.

**An entry can miss a part** when the phone is lost, or phonehop is killed, while it is written: a picture message without its picture, an event without its reminder. The next restore adds the whole picture message beside it; the event stays as it is.

phonehop is in pre-release. What has been tested on real phones, and what has not, is in the [README](../README.md).

## For developers

Where each part is, and tests that show it. Paths are below `crates/phonehop-core/src/`, unless they begin with `crates/phonehop/` or `tests/`.

| What | Code | Tests |
|---|---|---|
| Journal, one job per phone, undo | `journal/mod.rs`, `journal/phone_lock.rs`, `journal/undo.rs` | in the same files |
| Four tries (`MAX_TRIES_PER_ITEM`), 2 minutes (`RECONNECT_TIMEOUT`) | `engine/job_run.rs`, `engine/mod.rs` | `engine/tests/interrupted.rs` |
| Is the phone started, unlocked, readable? | `device/framework.rs`: `wait_until_usable`, `takes_files` | `engine/tests/phone_not_ready.rs` |
| Whole files, a full disk | `atomic_file.rs`, `format/backup_dir.rs` | `engine/tests/disk_full.rs` |
| An archive that ends early is a lost phone | `category/phone_tar/copy.rs` | `engine/tests/interrupted.rs` |
| What the phone has, right before a folder is sent | `category/shared_storage/restore.rs` | `engine/tests/changed_meanwhile.rs` |
| Which names are one file for the phone (`A` and `a`, `é` in both spellings) | `model/storage_name.rs` | `device/storage.rs`, `fake_phone/tree.rs`, `engine/tests/restore_files.rs` |
| Names that Android 11 and later refuse, and the new ones | `category/shared_storage/names.rs` | in the same file, `engine/tests/restore_files.rs`, `engine/tests/transfer.rs`, and `tests/emulator/run.sh` with a real Android |
| Which file was cut short | `journal/restore_log.rs`, `category/shared_storage/resume.rs` | `engine/tests/resumed_restore.rs` |
| Sizes after a restore | `category/phone_tar/check.rs`, `category/shared_storage/sent.rs` | `engine/tests/interrupted.rs` |
| App data | `category/app_data/restore.rs` | in the same file |
| Contacts, messages, calls and calendar: what is there already, one file per kind | `category/phone_data/` | in the same files, `engine/tests/phone_data.rs`, and `tests/emulator/personal.sh` with a real Android |
| Names of exported files that every system takes, no file over another | `export_dir.rs` | in the same file |
| Damaged parts and full disks in an export | `engine/export/` | `engine/tests/export.rs` |
| A phone that still writes for an earlier try or run | `device/helper_process.rs`, called in `engine/job_run.rs` and `journal/undo.rs` | `engine/tests/phone_data.rs` |
| The page: limits of a request, who may use it | `crates/phonehop/src/web/http.rs`, `crates/phonehop/src/web/door.rs` | in the same files, and `crates/phonehop/tests/gui.rs` with the real program |
| The backup of an iPhone: hostile files, wrong passwords, what is left out | `iphone/`, `category/phone_data/from_iphone/`, `category/shared_storage/iphone.rs` | in the same files, `engine/tests/iphone.rs`, and `tests/emulator/iphone.sh` with a real Android |
| Files of SMS Backup & Restore: damage at every place, limits, each entry once, what is left out | `sms_backup/`, `category/phone_data/from_sms_backup/`, `engine/sms_backup_source.rs` | in the same files, `engine/tests/sms_backup.rs`, `crates/phonehop/tests/sms_backup.rs`, and `tests/emulator/sms_backup.sh` with a real Android |
| Hidden characters in names | `crates/phonehop/src/clean.rs` | in the same file, `crates/phonehop/src/web/actions.rs`, `crates/phonehop/src/tui/view.rs` |
| The page in a real browser | `web/` at the top of the repository | `tests/browser/gui.py`, in Chrome and Firefox |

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

After a stream without `whole`, `resume` in `category/shared_storage/resume.rs` goes back from the last file in the log to the last one the phone's `tar` got to. That file was cut short if it is not whole, is not larger than the backup's, is not what `was` says, and has a date between `from` and `until`, with 30 seconds to spare on both sides. `tar` gives a file its date after the last byte, so a file with the backup's date but fewer bytes was cut short as well. Every other file that differs belongs to the user. A file that a later stream got to is judged by that stream alone. When the phone did not tell its time, only the order of the files counts.

The log goes away when a restore ends with nothing cut short. Files that turned out not to be whole stay in a new one.
