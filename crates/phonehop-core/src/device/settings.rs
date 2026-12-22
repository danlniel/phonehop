//! Android's system settings: `settings get`, `put` and `delete`.

use crate::Result;
use crate::device::Device;
use crate::device::cmd::Cmd;

/// `settings get`: None when unset (Android prints `null`).
pub fn get_setting(dev: &dyn Device, namespace: &str, key: &str) -> Result<Option<String>> {
    let cmd = Cmd::new("settings").args(["get", namespace, key]);
    let v = dev.run(&cmd)?.check(&cmd)?.text().trim().to_string();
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
    dev.run(&cmd)?.check(&cmd)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    const KEY: &str = "verifier_verify_adb_installs";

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
