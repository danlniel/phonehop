//! Keeps the computer awake during a backup, a restore or a move: a computer that goes to sleep
//! stops the phones' streams. It uses the system's own tool, so no new dependency: `caffeinate`
//! on macOS, `systemd-inhibit` on Linux when it is there. Windows has no tool that a program can
//! start, so there phonehop only says it. Both tools end by themselves when phonehop ends.

use std::process::{Child, Command, Stdio};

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
        let started = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match started {
            Ok(child) => (
                KeepAwake(Some(child)),
                "This computer stays awake until phonehop is done. Keep it plugged in, and a laptop open.",
            ),
            Err(_) => (KeepAwake(None), leave_on),
        }
    }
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
}
