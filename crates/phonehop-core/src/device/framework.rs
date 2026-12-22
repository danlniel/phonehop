//! Android's upper half (the framework): start it again and wait until it is usable.

use std::time::{Duration, Instant};

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::root_shell::run_root;
use crate::{Error, Result};

/// How long the Android framework may take to come back after `start` (real phones are
/// much slower than emulators).
pub const FRAMEWORK_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to let the phone settle before stopping its framework. The package manager
/// writes what just changed some seconds later (package restrictions 10 s after a change;
/// a grant was still lost ~3 s after `pm grant` on API 31), and `stop` loses what it
/// holds only in memory. There is no shell command that writes it now.
pub const SETTLE_BEFORE_STOP: Duration = Duration::from_secs(15);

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
