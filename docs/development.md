# Development

How to build phonehop, test it, and check a change.
Where the code is and why is in [architecture.md](architecture.md). How to send a change is in [CONTRIBUTING.md](../CONTRIBUTING.md).

## Build

You need [Rust](https://rustup.rs) 1.85 or newer and a C compiler.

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
cargo test --workspace --all-features
```

CI uses the newest stable Rust. Its clippy can be stricter than the one you have. `rustup update stable` brings yours up to date.

Every test keeps its state in a temporary folder of its own, so several checkouts can run their tests at the same time. Older versions, up to 0.2.1, share one state folder below `TMPDIR`. If you test such a version next to another checkout, give each one its own `TMPDIR`.

## Tests

| Where | What | Run only these |
|---|---|---|
| Next to the code | One module | `cargo test -p phonehop-core --lib format::` |
| `crates/phonehop-core/src/engine/tests/` | Whole jobs on the fake phone | `cargo test -p phonehop-core --lib engine::tests` |
| `crates/phonehop/tests/` | The program. `cli.rs`: commands from start to end. `options.rs`: options and exit codes. `questions.rs`, `passwords.rs`, `output.rs`: what the names say | `cargo test -p phonehop --features fake --test cli` |
| `crates/phonehop/tests/backup_checks.rs` | What the program says about old, newer and swapped backups | `cargo test -p phonehop --test backup_checks` |
| `crates/phonehop-core/tests/compat.rs` | A backup made by 0.1.0 still opens | `cargo test -p phonehop-core --all-features --test compat` |
| `crates/phonehop-core/tests/layers.rs` | The layer rules | `cargo test -p phonehop-core --test layers` |
| `tests/emulator/` | The program with a real Android | see below |

`test_support.rs` has the data and builders that several tests share: a phone with photos, a phone with apps, a full backup, a restore that is ready to run. Look there before you write your own.

The tests of the program share `crates/phonehop/tests/support/mod.rs`. `answering(&["y", "no"])` there starts the program as if somebody typed these answers in a terminal and then ended the input.

`crates/phonehop-core/tests/fixtures/api28` to `api37` hold what Android really answered, recorded from emulators. The backup that `compat.rs` opens was made by 0.1.0. Never make it again with a newer version: that would remove the point of the test.

Two tests are ignored on purpose. `work_factor_22_opens` needs about 4 GB of memory; run it by hand after a change to the encryption. `make_v010_fixtures` made the 0.1.0 backup.

### The layer test

`layers.rs` reads every `crate::` and `super::` path in the library and compares it with the rules in [architecture.md](architecture.md#the-layers). When it fails, it names the file and the module it should not use. Usually the function belongs one layer down. If a rule itself should change, change the page and the test together.

## The fake phone

`FakeDevice` is a phone in memory. Tests of the library always have it. The program has it with the feature `fake`.

It compares whole commands, word by word. A command it does not know fails with `fake: unknown command`, so a new or changed phone command needs its answer there too:

| File in `fake_phone/` | What it answers |
|---|---|
| `files.rs` | `ls`, `du`, `df`, `find`, `mkdir`, `tar` |
| `packages.rs` | `pm`, `dumpsys package`, install sessions, permissions, app data folders |
| `system.rs` | settings, Wi-Fi, device IDs, stopping and starting Android, root scripts |
| `faults.rs` | Nothing. It holds what can go wrong |

`faults.rs` is the way to test bad moments. Some examples:

| Call | What happens |
|---|---|
| `disconnect_next(1)` | The cable is out for the next command |
| `disconnect_on("pm path com.a.b", 1)` | The cable is out at exactly this command |
| `stay_gone()` | A lost phone does not come back |
| `cut_next_restore_after(5000)` | The next `tar -x` breaks after 5000 bytes, in the middle of a file |
| `fail_next_restore_exit(1)` | The next `tar -x` ends with an error |
| `lose_next_install_commit()` | The cable is out while an app installs |

`set_free_kb` in `files.rs` makes a phone nearly full. For the computer's disk, tests in the library have `SmallDisk` in `atomic_file.rs`.

### By hand

With the feature `fake`, the program takes a phone from environment variables:

| Variable | Meaning |
|---|---|
| `PHONEHOP_FAKE_DEVICE` | A folder that is the phone's shared storage |
| `PHONEHOP_FAKE_SDK` | Android version as an API level (default 34) |
| `PHONEHOP_FAKE_ROOT=adbd` | The phone has root |
| `PHONEHOP_FAKE_APPS` | A JSON file with the installed apps |
| `PHONEHOP_FAKE_FILES` | A JSON file with files outside the shared storage: `{"/data/data/com.a.b/files/x": "text"}` |
| `PHONEHOP_FAKE_BROKEN_APP` | An installed app whose APK files cannot be read |
| `PHONEHOP_FAKE_STAYS_GONE=1` | The cable is pulled at the first copy, for good |
| `PHONEHOP_FAKE_ANSWERS` | A text file with one answer per line. phonehop then asks as in a terminal |
| `PHONEHOP_FAKE_DUMP`, `PHONEHOP_FAKE_DUMP_APPS`, `PHONEHOP_FAKE_DUMP_COMMANDS` | A folder and two files for what the phone holds afterwards, and which commands it was sent. The last file is there as soon as a command opens the phone |
| `PHONEHOP_TEST_WORK_FACTOR=1` | Makes encryption fast, and weak. For tests only |

Always set `PHONEHOP_STATE_DIR` as well. Otherwise phonehop uses your real state folder with its journal.

```bash
mkdir -p /tmp/try/phone/DCIM /tmp/try/state
export PHONEHOP_FAKE_DEVICE=/tmp/try/phone PHONEHOP_STATE_DIR=/tmp/try/state
cargo run -p phonehop --features fake -- check
```

## Did the behavior change?

Green tests are not enough to prove that a refactor changes nothing. `tests/compare.sh` runs an old and a new program on the same fake phones. It compares every text, JSON event, exit code, backup file and restored phone:

```bash
cargo build -p phonehop --features fake && cp target/debug/phonehop /tmp/old   # on main
cargo build -p phonehop --features fake                                        # on your branch
tests/compare.sh /tmp/old target/debug/phonehop
```

It prints `same: …` or the differences. It needs `zstd`. It does not cover root, app data or a pulled cable; the tests of the engine do.

## Emulator tests

The fake phone shows that phonehop does what we think. Only a real Android shows that Android does. The two scripts need an Android SDK with build-tools and a platform, a JDK, `adb` and `zstd`:

```bash
cargo build --release
tests/emulator/run.sh emulator-5554 ./target/release/phonehop    # files
tests/emulator/apps.sh emulator-5554 ./target/release/phonehop   # apps; set ANDROID_HOME first
```

> [!WARNING]
> Use an emulator you can throw away. The scripts delete photos and files on the device they are given.

One test in the library, `real_device_probe_and_stream`, talks to a real `adb` device. It does nothing until you set `PHONEHOP_TEST_SERIAL` to the serial of an emulator.

## CI

| Workflow | When | What |
|---|---|---|
| `ci.yml` | Every push and pull request | The three checks and a release build on Linux, Windows and macOS |
| `emulator.yml` | Every pull request | Both emulator scripts on Android 9, 12, 14, 16 and 17 |
| `release.yml` | A version tag, or a pull request that changes the build | Builds every download; a tag also adds them to its release |

If a macOS job finds no runner, run it again.
What to check before a release is in [release-checklist.md](release-checklist.md).
