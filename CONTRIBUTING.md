# Contributing to phonehop

Thank you for helping. Reports of how phonehop works on your phone are as useful as code.

## Reporting a bug

Use the [bug report form](https://github.com/danlniel/phonehop/issues/new/choose). Running `check` or `backup` again with `--json` gives more detail. Don't do that with `restore`: with `--json` it starts without asking.

```bash
phonehop check --json > output.jsonl
```

Issues are public. Before you post any output, remove:

- the phone's serial number (`serial`, and the text in brackets after the phone's name);
- your user name in folder paths, such as `/Users/NAME/…` or `C:\Users\NAME\…`;
- names of files, apps and Wi-Fi networks you don't want to share.

Never post a password, and never attach a backup.

Security problems go through [SECURITY.md](SECURITY.md), not a public issue.

## Building

You need [Rust](https://rustup.rs) 1.88 or newer and a C compiler.

```bash
git clone https://github.com/danlniel/phonehop
cd phonehop
cargo build --release
./target/release/phonehop --version
```

The code has two parts: `crates/phonehop-core` does the work, and `crates/phonehop` is the command line on top of it.

Three pages help you find your way:

- [docs/how-phonehop-keeps-data-safe.md](docs/how-phonehop-keeps-data-safe.md): what must hold when a cable is pulled, a disk is full or phonehop is killed. Read it before you change a backup or a restore.
- [docs/architecture.md](docs/architecture.md): where things are, and where new code goes.
- [docs/development.md](docs/development.md): how to test a change, with the fake phone and with emulators.

## Testing

Most tests run against a fake phone, so you need no real one:

```bash
cargo test --workspace --all-features
```

You can use the fake phone by hand too. Any folder can be its storage:

```bash
mkdir -p /tmp/fake-phone/DCIM /tmp/fake-phone/Download
PHONEHOP_FAKE_DEVICE=/tmp/fake-phone cargo run --features fake -- check
```

The end-to-end tests need an Android emulator, an Android SDK with build-tools and a platform, a JDK, `adb` and `zstd`:

```bash
cargo build --release
tests/emulator/run.sh emulator-5554 ./target/release/phonehop    # files
tests/emulator/apps.sh emulator-5554 ./target/release/phonehop   # apps; set ANDROID_HOME first
tests/emulator/transfer.sh emulator-5556 emulator-5554 ./target/release/phonehop   # old phone, new phone
```

> [!WARNING]
> Run these scripts only on emulators you can throw away. They delete photos and files on the device they are given.

For every pull request, CI runs the first two on Android 9 to 17 (without 12L and 15), and the third from Android 9 to 14 and from 14 to 16.

## Pull requests

1. For anything bigger than a small fix, open an issue first so we can agree on the approach.
2. Create a branch from `main`.
3. Add or change a test together with the behavior.
4. Run the checks that CI runs:

   ```bash
   cargo fmt --all --check
   cargo clippy --workspace --all-targets --all-features -- -D warnings
   cargo clippy --workspace -- -D warnings
   cargo test --workspace --all-features
   ```

5. Write commit messages and the pull request title as [Conventional Commits](https://www.conventionalcommits.org), for example `fix: keep the date of restored files`.
6. Open the pull request and say how you tested it. CI must be green on macOS, Linux and Windows.

Some ground rules:

- Add a dependency only when it is really needed, and say why in the pull request.
- `unsafe` code is not allowed.
- Capture test data from emulators, never from a real phone.

By contributing you agree that your work is licensed under [GPL-3.0-or-later](LICENSE).
