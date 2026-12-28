# Security

## Reporting a problem

Please report security problems privately, not in a public issue:

1. Open the [Security tab](https://github.com/danlniel/phonehop/security) of this repository.
2. Choose **Report a vulnerability**.

Say which version you used (`phonehop --version`), what an attacker could do, and how to reproduce it. Use made-up data: do not send a real backup, a password or a phone's serial number.

phonehop is a small volunteer project, so there is no guaranteed response time.

## Supported versions

Fixes go into the newest release only. phonehop is still in pre-release.

## What to look for

Reports about these are especially useful:

- a backup with a password that leaks its contents, or can be changed without a restore, or `phonehop verify` with the password, noticing;
- a crafted backup that writes outside the folders it should restore to, on the phone or on the computer;
- file or app names that make phonehop run commands on the phone or the computer;
- a phone setting, such as Play Protect, that phonehop changes and does not put back;
- the download of Google's platform-tools accepting a changed file;
- a way for a website, or for another user of the computer, to use the page of `phonehop gui` or to read from it.

A backup made with `--no-encrypt` can be read by anyone who has the folder. That is what the option does, not a vulnerability.
