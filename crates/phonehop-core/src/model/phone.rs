//! What phonehop knows about a phone.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub model: String,
    pub manufacturer: String,
    pub android_release: String,
    pub sdk: u32,
    pub abi: String,
    pub root: RootMode,
}

impl DeviceInfo {
    pub fn rooted(&self) -> bool {
        self.root != RootMode::None
    }
    /// The same phone, if it had root.
    pub fn with_root(&self) -> DeviceInfo {
        DeviceInfo {
            root: RootMode::Su,
            ..self.clone()
        }
    }
    pub fn display_name(&self) -> String {
        format!("{} {}", self.manufacturer, self.model)
    }
}

/// How root commands are run on a phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RootMode {
    None,
    /// adbd itself runs as root (emulators, `adb root` on userdebug builds).
    Adbd,
    /// A root manager's `su -c` (Magisk, KernelSU, APatch).
    Su,
}
