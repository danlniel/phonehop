//! Keeps the computer awake during a backup, a restore or a move: a computer that goes to sleep
//! stops the phones' streams. It uses the system's own tool, so no new dependency: `caffeinate`
//! on macOS, `systemd-inhibit` on Linux when it is there. Windows has no tool that a program can
//! start, so there phonehop only says it. Both tools end by themselves when phonehop ends.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::fake_setup::has_fake_phone;

/// The tool for `os` (`std::env::consts::OS`) that keeps the computer awake while the process
/// `pid` runs.
fn tool(os: &str, pid: u32) -> Option<(&'static str, Vec<String>)> {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    match os {
        // -i: no sleep when idle; -s: none on power either; -w: until phonehop ends.
        "macos" => Some(("caffeinate", args(&["-i", "-s", "-w", &pid.to_string()]))),
        "linux" => {
            let wait = format!("while kill -0 {pid} 2>/dev/null; do sleep 5; done");
            Some((
                "systemd-inhibit",
                args(&[
                    "--what=sleep:idle",
                    "--who=phonehop",
                    "--why=Backing up, restoring or moving a phone",
                    "--mode=block",
                    "sh",
                    "-c",
                    &wait,
                ]),
            ))
        }
        _ => None,
    }
}

/// While it lives, the computer does not go to sleep, where the system lets phonehop do that.
#[must_use = "dropped, it lets the computer sleep again"]
pub struct KeepAwake(Option<Child>);

impl KeepAwake {
    /// Starts the system's tool. Also says what the user has to know.
    pub fn start() -> (KeepAwake, &'static str) {
        let leave_on = "Keep this computer plugged in and on until phonehop is done: it cannot keep itself awake here.";
        // Tests with a fake phone change nothing on the computer.
        if has_fake_phone() {
            return (KeepAwake(None), leave_on);
        }
        let Some((program, args)) = tool(std::env::consts::OS, std::process::id()) else {
            return (KeepAwake(None), leave_on);
        };
        match keeps_running(program, &args) {
            Some(child) => (
                KeepAwake(Some(child)),
                "This computer stays awake until phonehop is done. Keep it plugged in, and a laptop open.",
            ),
            None => (KeepAwake(None), leave_on),
        }
    }
}

/// How long a tool that cannot do its work takes to end: `systemd-inhibit` without logind
/// (a container, WSL) starts, and ends at once.
const ENDS_AT_ONCE: Duration = Duration::from_millis(300);

/// The tool, started and still running a moment later; None when it cannot be started or has
/// ended already.
fn keeps_running(program: &str, args: &[String]) -> Option<Child> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    while started.elapsed() < ENDS_AT_ONCE {
        if !matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Some(child)
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            // It ends by itself with phonehop, too; this is only sooner.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// macOS and Linux keep the computer awake with their own tools, which end by themselves
    /// when phonehop does. Windows has none that a program can start.
    #[test]
    fn the_system_tool_of_each_computer() {
        let (program, args) = tool("macos", 42).unwrap();
        assert_eq!(program, "caffeinate");
        assert_eq!(args, ["-i", "-s", "-w", "42"]);
        let (program, args) = tool("linux", 42).unwrap();
        assert_eq!(program, "systemd-inhibit");
        assert!(args.contains(&"--what=sleep:idle".to_string()), "{args:?}");
        assert!(args.iter().any(|a| a.contains("kill -0 42")), "{args:?}");
        let why = "--why=Backing up, restoring or moving a phone";
        assert!(args.contains(&why.to_string()), "{args:?}");
        assert_eq!(tool("windows", 42), None);
    }

    /// A tool that ends at once keeps nothing awake: `systemd-inhibit` without logind, as in
    /// a container or WSL.
    #[cfg(unix)]
    #[test]
    fn a_tool_that_ends_at_once_does_not_count() {
        assert!(keeps_running("false", &[]).is_none());
        let mut runs = keeps_running("sleep", &["5".to_string()]).unwrap();
        let _ = runs.kill();
        let _ = runs.wait();
    }
}
