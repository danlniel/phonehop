//! Opens the page in the browser of this computer, with the system's own tool.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

/// The program and its arguments; None: there is no screen to open a browser on, or no way to
/// be sure of the program.
fn opener<'a>(
    os: &str,
    display: bool,
    system_root: Option<&Path>,
    link: &'a str,
) -> Option<(PathBuf, Vec<&'a str>)> {
    match os {
        "macos" => Some(("/usr/bin/open".into(), vec![link])),
        // - By its name, Windows would look for `cmd` in the folder of phonehop.exe first, and
        //   that can be Downloads.
        // - The link has no character that `cmd` acts on: digits, letters, `:`, `/`, `.`, `#`.
        "windows" => {
            let cmd = system_root?.join("System32").join("cmd.exe");
            Some((cmd, vec!["/C", "start", "", link]))
        }
        _ => display.then(|| ("xdg-open".into(), vec![link])),
    }
}

/// The folder of Windows, such as `C:\Windows`.
fn system_root() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from);
    root.filter(|r| r.is_absolute())
}

/// Whether it seems to open.
pub fn open(link: &str) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let display = set("DISPLAY") || set("WAYLAND_DISPLAY");
    let root = system_root();
    let Some((program, args)) = opener(std::env::consts::OS, display, root.as_deref(), link) else {
        return false;
    };
    let mut command = Command::new(program);
    command.args(args);
    started(command, Duration::from_secs(3))
}

/// Whether the tool is there, and has not failed within `wait`. Some tools only end when the
/// browser does.
fn started(mut command: Command, wait: Duration) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (done, result) = channel();
    std::thread::spawn(move || {
        let _ = done.send(command.status().is_ok_and(|s| s.success()));
    });
    result.recv_timeout(wait).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn each_system_has_its_own_way() {
        let link = "http://127.0.0.1:5/#ab";
        let of = |os, display| opener(os, display, None, link);
        assert_eq!(
            of("macos", false),
            Some(("/usr/bin/open".into(), vec![link]))
        );
        assert_eq!(of("linux", true), Some(("xdg-open".into(), vec![link])));
        // Without a display it could start a text browser in this terminal.
        assert_eq!(of("linux", false), None);
    }

    /// By its name alone, Windows would first look beside phonehop.exe: in Downloads, where any
    /// website can put a `cmd.exe`.
    #[test]
    fn windows_starts_its_own_cmd_and_no_other() {
        let link = "http://127.0.0.1:5/#ab";
        let of = |root: Option<&Path>| opener("windows", false, root, link);
        let (program, args) = of(Some(Path::new("ROOT"))).unwrap();
        assert_eq!(program, Path::new("ROOT").join("System32").join("cmd.exe"));
        // `start` takes its first quoted argument for a title.
        assert_eq!(args, ["/C", "start", "", link]);
        assert_eq!(of(None), None, "then the link on the terminal is there");
        #[cfg(windows)]
        assert!(of(system_root().as_deref()).unwrap().0.is_file());
    }

    /// Some tools only end when the browser does: nobody waits for that.
    #[test]
    fn a_tool_that_fails_is_no_browser_and_a_slow_one_is() {
        let shell = |line: &str| {
            let (program, option) = if cfg!(windows) {
                ("cmd", "/C")
            } else {
                ("sh", "-c")
            };
            let mut c = Command::new(program);
            c.arg(option).arg(line);
            c
        };
        let long = Duration::from_secs(60);
        assert!(started(shell("exit 0"), long));
        assert!(!started(shell("exit 1"), long));
        assert!(!started(Command::new("phonehop-has-no-such-program"), long));
        let began = Instant::now();
        let slow = if cfg!(windows) {
            "ping -n 8 127.0.0.1"
        } else {
            "sleep 7"
        };
        assert!(started(shell(slow), Duration::from_millis(200)));
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
    }
}
