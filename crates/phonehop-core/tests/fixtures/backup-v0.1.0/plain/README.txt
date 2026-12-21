This folder is a phonehop backup of an Android phone.

Restore it with:   phonehop restore "<this folder>"

Without phonehop: every part is a standard tar archive compressed with zstd,
and encrypted with age (passphrase) when its name ends in .age:

  age -d media/DCIM.0001.tar.zst.age | zstd -d | tar -x     (encrypted)
  zstd -d < media/DCIM.0001.tar.zst | tar -x                 (not encrypted)

Check integrity without the password:   sha256sum -c checksums.sha256

header.json says whether the backup is encrypted. manifest.json(.age) lists
everything inside. report.json(.age) says what was backed up, skipped or failed.
