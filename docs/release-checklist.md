# Release checklist (real phones)

Run on at least one non-rooted and one rooted phone, on macOS and Windows.

- [ ] `phonehop devices` lists the phone; with two phones, `backup` without `-d` stops and lists both serials
- [ ] `phonehop check` sizes roughly match Settings > Storage. The summary of a backup shows a little less for the same files
- [ ] A phone from a maker (e.g. Samsung, Xiaomi), unlocked: `phonehop check` runs without a note about the lock state. Locked after a restart: `phonehop check` says so and shows no sizes, and `phonehop backup` waits and says to unlock it
- [ ] `phonehop backup` with a password; pull the cable mid-way, plug back within 2 minutes: the backup continues
- [ ] `phonehop verify` with the password says OK; without it, it says the parts are intact and asks for the password (exit 2)
- [ ] `phonehop backup`, pull the cable and leave it out until the backup stops: `phonehop verify` names what is missing (exit 2)
- [ ] Unpack one part by hand with `age -d | zstd -d | tar -x`
- [ ] Restore to a second phone (or after deleting a test folder): photos show in the gallery right away with their original dates
- [ ] Restore twice: second run reports files "already there", nothing duplicated
- [ ] A path with spaces, quotes and non-Latin characters survives the round trip
- [ ] Non-rooted Android 11+ phone: `adb shell ls /sdcard/Android/data` and `adb shell ls /sdcard/Android/obb` each list other apps' folders or say "Permission denied" (note the result and the Android version; it decides a non-root "app files" follow-up)
- [ ] Rooted phone (Magisk/KernelSU): `adb shell su -c id` prints `uid=0(root)` after granting root to Shell once, and `phonehop check` then says "rooted"
- [ ] Apps: back up a phone with a few Play Store apps (one with split APKs), restore to a second phone: each app is installed, App info says "App installed from Google Play", granted permissions (camera, location, notifications) are granted again; a second restore says "already has version"
- [ ] Play Protect: restore with the pause and without it on a Play-certified phone; note whether a prompt appears either way; Settings > Security > Play Protect > "Scan apps with Play Protect"/"Verify apps over USB" is back as it was afterwards
- [ ] Pull the cable during a restore of apps, plug it back in, run the restore again: no half-installed app, and the next run reports nothing left open
- [ ] Rooted phone (Magisk/KernelSU): back up and restore one app's data (a chat app): the app opens logged in, or says why not (keystore-bound logins cannot move)
- [ ] Rooted phone, app data restore onto a nearly full phone: the app's data is left as it is, with the space message. Then, with enough space, once with the cable pulled mid-way: the next run names the half-replaced app, and running the restore again finishes it
- [ ] Rooted phone, advanced restore with device IDs: pull the cable while the screen restarts, plug it back within 2 minutes: the screen comes back (phonehop starts the framework), or phonehop says what to do (`phonehop check` or restart the phone); `phonehop check` afterwards reports nothing left open
- [ ] Rooted phone: Wi-Fi networks back up; on a second Android 11+ phone (rooted or not) they appear in saved networks
- [ ] App media, no root: back up a phone with WhatsApp, restore to a second phone, open WhatsApp there: the old photos and voice notes show in the chats once WhatsApp has restored its own chat backup
- [ ] The same in the other order: `phonehop restore BACKUP --only appmedia` first (it warns that the app is not on this phone), then install WhatsApp, then open it
- [ ] The same on Android 16 or newer: WhatsApp photos restored on Android 16+ show in WhatsApp. If they do not, allow WhatsApp to access photos and videos, look again, and note which of the two it was. The rule behind this is only for apps made for Android 16 or newer: `adb shell "dumpsys package com.whatsapp | grep targetSdk"` says 36 or more. If it says less, use another app that keeps photos in `Android/media`
- [ ] A phone with a very large `Android/media` (a chat app used for years): note how long `phonehop check` takes, how long `phonehop backup` takes until it copies the first file, and how many files and GB there are
- [ ] Restart the phone during a backup, with the cable left in, then unlock it within 2 minutes: the backup goes on. Meanwhile phonehop says to leave the cable in if the phone is restarting, and then that the phone is back
- [ ] Rooted phone, app data restore: restart the phone while phonehop still checks an app's backup, before it replaces the data (a big game gives you the time), and unlock it. phonehop still has root afterwards and the restore goes on, or phonehop says that root is gone, or that it cannot read the app's folder, and the app keeps its old data
- [ ] A phone with a work profile or a Samsung Secure Folder: `phonehop check --apps` and the backup name no app that is only in there, and after a restore the apps and files in there are as before
- [ ] Android 11, a backup with a password from a rooted phone that knows a hidden Wi-Fi network: the restore says that Android 11 cannot add it and to add it by hand, `wifi` counts as failed (exit 2), and the other networks are in saved networks
