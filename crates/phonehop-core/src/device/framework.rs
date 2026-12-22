//! Android's upper half (the framework): start it again and wait until it is usable. And
//! wait until a phone that restarted can be used.

use std::time::{Duration, Instant};

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::parse::is_root_id;
use crate::device::root_shell::run_root;
use crate::model::phone::RootMode;
use crate::{Error, Result};

/// How long the Android framework may take to come back after `start` (real phones are
/// much slower than emulators).
pub const FRAMEWORK_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to let the phone settle before stopping its framework. The package manager
/// writes what just changed some seconds later (package restrictions 10 s after a change;
/// a grant was still lost ~3 s after `pm grant` on API 31), and `stop` loses what it
/// holds only in memory. There is no shell command that writes it now.
pub const SETTLE_BEFORE_STOP: Duration = Duration::from_secs(15);

/// Why a phone that answers adb is of no use yet, in the order of a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Blocker {
    /// While Android starts, adb can lose the phone once more.
    Gone,
    Starting,
    /// Nobody has entered the PIN since the restart, so photos and app data are encrypted. To
    /// adb the shared storage looks like an empty folder then.
    Locked,
    /// Root through adb ends with a restart.
    NoRoot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Usable {
    Fully,
    /// Root was asked for, and did not come back.
    WithoutRoot,
}

/// What Android says about the user of the phone. `ls` cannot tell a locked phone from an
/// empty one (Android 17 emulator, 2026-12-23: exit 0 and no names until the PIN is entered;
/// all names are there once this says RUNNING_UNLOCKED).
fn user_state() -> Cmd {
    Cmd::new("am").args(["get-started-user-state", "0"])
}

fn blocker(dev: &dyn Device, with_root: bool) -> Result<Option<Blocker>> {
    let boot = dev.run(&Cmd::new("getprop").arg("sys.boot_completed"))?;
    if boot.text().trim() != "1" {
        return Ok(Some(Blocker::Starting));
    }
    let user = dev.run(&user_state())?;
    match user.text().trim() {
        "RUNNING_LOCKED" => return Ok(Some(Blocker::Locked)),
        // UNLOCKING: the PIN is right, but the files are not there yet.
        "BOOTING" | "RUNNING_UNLOCKING" | "STOPPING" | "SHUTDOWN" => {
            return Ok(Some(Blocker::Starting));
        }
        text if text.starts_with("User is not started")
            || user.stderr.contains("Can't find service") =>
        {
            return Ok(Some(Blocker::Starting));
        }
        // A phone that answers something else is not kept waiting for ever.
        _ => {}
    }
    if with_root && !is_root_id(&dev.run(&Cmd::new("id").root())?.text()) {
        return Ok(Some(Blocker::NoRoot));
    }
    Ok(None)
}

impl Blocker {
    /// What to tell the user while phonehop waits.
    fn waiting(self, root: RootMode, timeout: Duration) -> String {
        let what = match self {
            Blocker::Gone => "The phone is not connected. Plug it in.",
            Blocker::Starting => "The phone is still starting.",
            Blocker::Locked => {
                "The phone was restarted and is locked. Unlock it with its PIN, pattern or password: until then nobody can read its files."
            }
            Blocker::NoRoot if root == RootMode::Adbd => {
                "The phone was restarted, and adb has no root access any more. Run `adb root`."
            }
            Blocker::NoRoot => {
                "The phone does not give root access any more. Look at its screen, or at its root app, and allow it."
            }
        };
        format!("{what} Waiting up to {} seconds.", timeout.as_secs())
    }

    /// The time is up. Without root a job can still do a part of its work.
    fn gave_up(self, serial: &str) -> Result<Usable> {
        let what = match self {
            Blocker::Gone => return Err(Error::DeviceGone(serial.into())),
            Blocker::NoRoot => return Ok(Usable::WithoutRoot),
            Blocker::Starting => "the phone has not finished starting: wait until it has",
            Blocker::Locked => {
                "the phone is locked since it was restarted, so its files cannot be read: unlock it"
            }
        };
        Err(Error::PhoneNotReady(format!("{what}, then run this again")))
    }
}

/// Waits until the phone has started, its user has unlocked it once and, if asked for, root
/// answers. A phone that was only unplugged is ready at once. Every stage gets `timeout`;
/// `waiting` is called once for each.
pub fn wait_until_usable(
    dev: &dyn Device,
    with_root: bool,
    timeout: Duration,
    waiting: &mut dyn FnMut(String),
) -> Result<Usable> {
    let mut deadline = Instant::now() + timeout;
    let mut said: Option<Blocker> = None;
    loop {
        let found = match blocker(dev, with_root) {
            Ok(None) => return Ok(Usable::Fully),
            Ok(Some(found)) => found,
            Err(Error::DeviceGone(_)) => Blocker::Gone,
            Err(e) => return Err(e),
        };
        if said.is_none_or(|before| found > before) {
            said = Some(found);
            deadline = Instant::now() + timeout;
            waiting(found.waiting(dev.info().root, timeout));
        } else if Instant::now() >= deadline {
            return found.gave_up(&dev.info().serial);
        }
        let pause = (timeout / 100).clamp(Duration::from_millis(1), Duration::from_secs(1));
        std::thread::sleep(pause);
    }
}

/// Waits until `sys.boot_completed` is 1, the package manager answers and the settings
/// provider is installed (after `stop` the property stays 1, so the services are what
/// tell). The package manager answers a moment before settings do; until then
/// `dumpsys package` prints only an exception and settings cannot be put back.
pub fn wait_for_framework(dev: &dyn Device, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let settings = Cmd::new("settings").args(["get", "global", "device_provisioned"]);
    loop {
        let booted = dev
            .run(&Cmd::new("getprop").arg("sys.boot_completed"))?
            .text()
            .trim()
            == "1";
        if booted
            && dev.run(&Cmd::new("pm").args(["path", "android"]))?.code == 0
            && dev.run(&settings)?.code == 0
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Phone(format!(
                "the phone's Android framework did not come back within {} seconds; restart the phone",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(200).min(timeout));
    }
}

/// The device IDs, which the settings provider writes from memory while Android runs. The
/// new file waits next to the old one; the journal removes one that was left there.
pub const SSAID_PATH: &str = "/data/system/users/0/settings_ssaid.xml";
pub const SSAID_NEW: &str = "/data/system/users/0/settings_ssaid.xml.phonehop-new";

/// Moves file 1 over file 2 while Android is stopped. All in one command, so that a pulled
/// cable or a refused root cannot leave the phone with a black screen: without adb the phone
/// still finishes it (Android 17 emulator, 2026-12-23; without the `trap` it did not).
pub const SWAP_SCRIPT: &str = "trap '' HUP PIPE; echo @stopping; stop; r=$?; i=0; while [ $r = 0 ] && pidof system_server >/dev/null; do i=$((i+1)); if [ $i -gt 10 ]; then echo 'Android did not stop' >&2; r=75; else sleep 1; fi; done; if [ $r = 0 ]; then mv \"$1\" \"$2\"; r=$?; fi; start && echo @started; exit $r";

pub fn swap_cmd(from: &str, to: &str) -> Cmd {
    Cmd::new("sh")
        .args(["-c", SWAP_SCRIPT, "sh", from, to])
        .root()
}

#[derive(Debug)]
pub enum Swap {
    /// Android runs. Ok: the file is in its place.
    Finished(Result<()>),
    /// The phone was lost, or its answer: Android may be stopped.
    Unknown,
}

pub fn swap_while_stopped(dev: &dyn Device, from: &str, to: &str) -> Swap {
    let cmd = swap_cmd(from, to);
    let Ok(out) = dev.run(&cmd) else {
        return Swap::Unknown;
    };
    let text = out.text();
    // Refused before it began, or finished. An older adb ends with 0 when it loses the phone.
    let refused = out.code > 0 && !text.contains("@stopping");
    if refused || text.contains("@started") {
        return Swap::Finished(out.check(&cmd).map(|_| ()));
    }
    Swap::Unknown
}

/// Starts the framework, also when the cable was pulled meanwhile: a phone left without it
/// shows a black screen. Starting one that runs changes nothing. `waiting` is called before
/// the wait for a lost phone.
pub fn start_framework(
    dev: &dyn Device,
    reconnect: Duration,
    waiting: &mut dyn FnMut(),
) -> Result<()> {
    run_root(dev, &["start"]).or_else(|e| {
        if matches!(e, Error::DeviceGone(_)) {
            waiting();
        }
        dev.wait_until_back(reconnect)?;
        run_root(dev, &["start"])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
    use crate::model::phone::RootMode;

    /// After `start` the package manager answers a moment before the settings provider is
    /// installed; until then `dumpsys package` prints only an exception and settings
    /// cannot be read or put back (API 37 emulator, 2026-12-22; much longer on CI).
    #[test]
    fn the_framework_is_back_only_when_settings_answer_too() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.settings_late_after_start(3);
        dev.run(&Cmd::new("stop").root()).unwrap();
        dev.run(&Cmd::new("start").root()).unwrap();
        wait_for_framework(&dev, Duration::from_secs(5)).unwrap();
        let get = Cmd::new("settings").args(["get", "global", "device_provisioned"]);
        assert_eq!(dev.run(&get).unwrap().code, 0, "{:?}", dev.log());
    }

    #[test]
    fn a_framework_that_does_not_come_back_is_an_error() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.run(&Cmd::new("stop").root()).unwrap();
        let err = wait_for_framework(&dev, Duration::from_millis(50))
            .unwrap_err()
            .to_string();
        assert!(err.contains("restart the phone"), "{err}");
    }
}
