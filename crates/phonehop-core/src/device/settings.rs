//! Android's system settings: `settings get`, `put` and `delete`.

use crate::device::Device;
use crate::device::cmd::{CONFIRMATION, Cmd};
use crate::{Error, Result};

/// Runs a `settings` command that the phone confirms: adb before 35.0.1 ends with 0 when it
/// loses the phone, and an empty answer would look like an unset setting or a change made.
fn confirmed(dev: &dyn Device, cmd: Cmd) -> Result<String> {
    let cmd = cmd.confirmed();
    let out = dev.run(&cmd)?.check(&cmd)?;
    if !out.is_confirmed() {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let text = out.text();
    let answer = text
        .trim_end()
        .strip_suffix(CONFIRMATION)
        .unwrap_or_default();
    Ok(answer.to_string())
}

/// `settings get`: None when unset (Android prints `null`).
pub fn get_setting(dev: &dyn Device, namespace: &str, key: &str) -> Result<Option<String>> {
    let cmd = Cmd::new("settings").args(["get", namespace, key]);
    let v = confirmed(dev, cmd)?.trim().to_string();
    Ok((v != "null" && !v.is_empty()).then_some(v))
}

/// `settings put`, or `settings delete` for None.
pub fn put_setting(
    dev: &dyn Device,
    namespace: &str,
    key: &str,
    value: Option<&str>,
) -> Result<()> {
    let cmd = match value {
        Some(v) => Cmd::new("settings").args(["put", namespace, key, v]),
        None => Cmd::new("settings").args(["delete", namespace, key]),
    };
    match confirmed(dev, cmd.clone()) {
        // A Xiaomi phone without "USB debugging (Security settings)" refuses the shell; root
        // may still do it.
        Err(Error::Command { .. }) if dev.info().rooted() => confirmed(dev, cmd.root()),
        other => other,
    }
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    const KEY: &str = "verifier_verify_adb_installs";

    /// adb before 35.0.1 ends with 0 when it loses the phone, and the answer is empty: an
    /// unset setting, or a change that never happened, if nothing confirms it.
    #[test]
    fn a_settings_answer_that_old_adb_lost_is_a_lost_phone() {
        let dev = FakeDevice::android(34);
        dev.set_setting("global", KEY, "1");
        for (command, call) in [
            ("settings get", 0),
            ("settings put", 1),
            ("settings delete", 2),
        ] {
            dev.cut_next_answer_to(command, 0, 0);
            let result = match call {
                0 => get_setting(&dev, "global", KEY).map(|_| ()),
                1 => put_setting(&dev, "global", KEY, Some("0")),
                _ => put_setting(&dev, "global", KEY, None),
            };
            assert!(
                matches!(result, Err(crate::Error::DeviceGone(_))),
                "{command}: {result:?}"
            );
        }
    }

    /// A Xiaomi phone without "USB debugging (Security settings)" refuses the shell; root
    /// may still change the setting.
    #[test]
    fn a_setting_the_shell_may_not_change_is_changed_as_root() {
        let dev = FakeDevice::android(34).with_root(crate::model::phone::RootMode::Su);
        dev.refuses_usb_security_settings();
        put_setting(&dev, "global", KEY, Some("0")).unwrap();
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("0"));
        put_setting(&dev, "global", KEY, None).unwrap();
        assert_eq!(dev.setting("global", KEY), None);
        let unrooted = FakeDevice::android(34);
        unrooted.refuses_usb_security_settings();
        assert!(put_setting(&unrooted, "global", KEY, Some("0")).is_err());
    }

    #[test]
    fn settings_helpers() {
        let dev = FakeDevice::android(34);
        assert_eq!(get_setting(&dev, "global", KEY).unwrap(), None);
        put_setting(&dev, "global", KEY, Some("1")).unwrap();
        assert_eq!(
            get_setting(&dev, "global", KEY).unwrap().as_deref(),
            Some("1")
        );
        put_setting(&dev, "global", KEY, None).unwrap();
        assert_eq!(get_setting(&dev, "global", KEY).unwrap(), None);
    }
}
