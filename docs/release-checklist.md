# Release checklist (real phones)

Run on at least one non-rooted and one rooted phone, on macOS and Windows.

- [ ] `phonehop devices` lists the phone; with two phones, `backup` without `-d` stops and lists both serials
- [ ] `phonehop check` sizes roughly match Settings > Storage
- [ ] `phonehop backup` with a password; pull the cable mid-way, plug back within 2 minutes: the backup continues
- [ ] `phonehop verify` OK, also without the password (checksums only)
- [ ] Unpack one part by hand with `age -d | zstd -d | tar -x`
- [ ] Restore to a second phone (or after deleting a test folder): photos show in the gallery right away with their original dates
- [ ] Restore twice: second run reports files "already there", nothing duplicated
- [ ] A path with spaces, quotes and non-Latin characters survives the round trip
- [ ] Non-rooted phone: `adb shell ls /sdcard/Android/data` and `adb shell ls /sdcard/Android/obb` each list app folders or say "Permission denied"; note the result and the Android version (spec S3, decides slice 1b)
- [ ] Rooted phone (Magisk/KernelSU): `adb shell su -c id` prints `uid=0(root)` after granting root to Shell once, and `phonehop check` then says "rooted" (spec S6)
