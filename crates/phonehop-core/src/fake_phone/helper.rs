//! The fake phone's side of phonehop's helper.

use std::collections::BTreeMap;

use super::FakeDevice;
use crate::device::CmdOutput;

/// What the content providers hold.
#[derive(Debug, Clone, Default)]
pub struct PhoneData {
    /// The app ops of adb's shell that somebody has set.
    pub ops: BTreeMap<String, String>,
    // How the phone behaves. Use the methods of `FakeDevice`. (`pub`, so that a test can write
    // `..PhoneData::default()`.)
    pub refuses_ops: bool,
}

/// Only Android 17 has it, and there adb's shell may do it from the start.
const READ_RESTRICTED: &str = "READ_RESTRICTED_MESSAGES";

impl PhoneData {
    /// The mode of an app op of adb's shell.
    pub fn op(&self, op: &str) -> &str {
        let untouched = match op {
            READ_RESTRICTED => "allow",
            _ => "ignore",
        };
        self.ops.get(op).map_or(untouched, String::as_str)
    }
}

impl FakeDevice {
    pub fn phone_data(&self) -> PhoneData {
        self.state.lock().unwrap().data.clone()
    }

    /// A Xiaomi phone with "USB debugging (Security settings)" off.
    pub fn refuses_app_ops(&self) {
        self.state.lock().unwrap().data.refuses_ops = true;
    }
}

/// The answers of an Android 17 emulator (2026-12-26). Older ones differ in the unknown op.
pub(super) fn app_ops(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    let ["appops", _, _, op, ..] = a else {
        return None;
    };
    if *op == READ_RESTRICTED && dev.info.sdk < 37 {
        let why = format!("Error: Unknown operation string: {op}\n");
        return Some(FakeDevice::out(255, "", &why));
    }
    let data = &mut dev.state.lock().unwrap().data;
    Some(match a {
        ["appops", "get", _, op] => {
            let answer = match data.ops.get(*op) {
                Some(mode) => format!("{op}: {mode}; time=+3m2s15ms ago\n"),
                None if *op == READ_RESTRICTED => format!("Uid mode: {op}: allow\n"),
                None => "No operations.\nDefault mode: ignore\n".into(),
            };
            FakeDevice::out(0, answer, "")
        }
        ["appops", "set", ..] if data.refuses_ops => FakeDevice::out(
            255,
            "",
            "\nException occurred while executing 'set':\njava.lang.SecurityException: uid 2000 does not have android.permission.MANAGE_APP_OPS_MODES.\n",
        ),
        ["appops", "set", _, op, mode] => {
            data.ops.insert(op.to_string(), mode.to_string());
            FakeDevice::out(0, "", "")
        }
        _ => return None,
    })
}
