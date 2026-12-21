//! Fake phone: settings, phonehop's temp folder and the Android framework.

use std::collections::BTreeMap;

use super::FakeDevice;
use crate::cmd::Cmd;
use crate::device::CmdOutput;

#[derive(Debug)]
pub(super) struct SysState {
    settings: BTreeMap<String, String>,
    framework_running: bool,
}

impl Default for SysState {
    fn default() -> Self {
        SysState {
            settings: BTreeMap::new(),
            framework_running: true,
        }
    }
}

impl FakeDevice {
    pub fn setting(&self, namespace: &str, key: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .sys
            .settings
            .get(&format!("{namespace}/{key}"))
            .cloned()
    }

    pub fn set_setting(&self, namespace: &str, key: &str, value: &str) {
        self.state
            .lock()
            .unwrap()
            .sys
            .settings
            .insert(format!("{namespace}/{key}"), value.to_string());
    }

    pub fn framework_running(&self) -> bool {
        self.state.lock().unwrap().sys.framework_running
    }

    /// Removes `path` and everything under it.
    pub(super) fn remove_tree(&self, path: &str) {
        let prefix = format!("{path}/");
        self.state
            .lock()
            .unwrap()
            .fs
            .retain(|p, _| p != path && !p.starts_with(&prefix));
    }
}

pub(super) fn run(dev: &FakeDevice, cmd: &Cmd, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        ["settings", "get", ns, key] => {
            let v = dev.setting(ns, key).unwrap_or_else(|| "null".into());
            FakeDevice::out(0, format!("{v}\n"), "")
        }
        ["settings", "put", ns, key, value] => {
            dev.set_setting(ns, key, value);
            FakeDevice::out(0, "", "")
        }
        ["settings", "delete", ns, key] => {
            let gone = dev
                .state
                .lock()
                .unwrap()
                .sys
                .settings
                .remove(&format!("{ns}/{key}"))
                .is_some();
            FakeDevice::out(0, format!("Deleted {} rows\n", u8::from(gone)), "")
        }
        ["rm", "-rf", path] => {
            dev.remove_tree(path);
            FakeDevice::out(0, "", "")
        }
        ["stop"] if cmd.is_root() => {
            dev.state.lock().unwrap().sys.framework_running = false;
            FakeDevice::out(0, "", "")
        }
        ["start"] if cmd.is_root() => {
            dev.state.lock().unwrap().sys.framework_running = true;
            FakeDevice::out(0, "", "")
        }
        ["getprop", "sys.boot_completed"] => {
            let up = dev.framework_running();
            FakeDevice::out(0, if up { "1\n" } else { "\n" }, "")
        }
        ["cat", path] => match dev.file(path) {
            Some((data, _)) => FakeDevice::out(0, data, ""),
            None => FakeDevice::out(1, "", &format!("cat: {path}: No such file or directory")),
        },
        ["abx2xml", path, "-"] => match dev.file(path) {
            Some((data, _)) if data.starts_with(b"ABX\0") => {
                FakeDevice::out(0, data[4..].to_vec(), "")
            }
            _ => FakeDevice::out(1, "", "abx2xml: not binary XML"),
        },
        _ => return None,
    };
    Some(out)
}
