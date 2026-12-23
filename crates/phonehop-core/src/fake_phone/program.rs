//! Small programs that a test writes and then runs, such as a stand-in for adb.

use std::path::Path;
use std::process::Command;

/// Writes `script` to `path`, as a program that can be started at once.
///
/// A shell writes the file, never the test itself. Tests run at the same time, and a program
/// that another test starts just then holds, for a moment, every file that this process has
/// open. While somebody can still write to a program, Linux does not start it: "Text file busy".
pub fn make_program(path: &Path, script: &str) {
    let made = Command::new("/bin/sh")
        .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(script)
        .status()
        .unwrap();
    assert!(made.success(), "{}: {made}", path.display());
}

// Only Linux refuses to start such a program, and a Mac takes long to start each new one.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_program_starts_at_once_while_other_tests_start_programs() {
        let tmp = tempfile::tempdir().unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        Command::new("/bin/sh").args(["-c", ":"]).status().unwrap();
                    }
                });
            }
            let started: Vec<_> = (0..100)
                .map(|n| {
                    let path = tmp.path().join(format!("p{n}"));
                    make_program(&path, "#!/bin/sh\nprintf '%s' \"it's $1\"\n");
                    Command::new(&path).arg("me").output()
                })
                .collect();
            done.store(true, Ordering::Relaxed);
            for out in started {
                assert_eq!(out.unwrap().stdout, b"it's me");
            }
        });
    }
}
