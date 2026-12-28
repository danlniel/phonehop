//! The fake phone, and a user who answers questions, set up from environment variables
//! (feature `fake`, for tests).

use phonehop_core::Result;

use crate::phones::Phone;

#[cfg(feature = "fake")]
pub fn fake_phone() -> Option<Phone> {
    fake_phone_number("")
}

/// The second fake phone, FAKE02: its variables end in `_2` (`PHONEHOP_FAKE_DEVICE_2`,
/// `PHONEHOP_FAKE_SDK_2`, `PHONEHOP_FAKE_ROOT_2`, `PHONEHOP_FAKE_APPS_2`,
/// `PHONEHOP_FAKE_PHONE_DATA_2`).
#[cfg(feature = "fake")]
pub fn second_fake_phone() -> Option<Phone> {
    fake_phone_number("_2")
}

/// A fake phone is set up: tests change nothing on the computer then.
pub fn has_fake_phone() -> bool {
    cfg!(feature = "fake") && std::env::var_os("PHONEHOP_FAKE_DEVICE").is_some()
}

#[cfg(feature = "fake")]
fn fake_phone_number(n: &str) -> Option<Phone> {
    use phonehop_core::fake_phone::{FakeApp, FakeDevice};
    use phonehop_core::model::phone::RootMode;
    let var = |name: &str| format!("PHONEHOP_FAKE_{name}{n}");
    let dir = std::env::var_os(var("DEVICE"))?;
    let sdk = std::env::var(var("SDK"))
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(34);
    let mut d = FakeDevice::from_dir(dir.as_ref(), sdk).expect("fake device dir");
    if !n.is_empty() {
        d = d.with_serial("FAKE02");
    }
    if std::env::var(var("ROOT")).as_deref() == Ok("adbd") {
        d = d.with_root(RootMode::Adbd);
    }
    // Restarted and locked, and unlocked by its user after so many looks.
    if let Ok(looks) = std::env::var(var("UNLOCKS_AFTER")) {
        d.unlocks_itself_after(looks.parse().expect("a number of looks"));
    }
    // It never says whether it is locked (a maker changed that answer); its storage shows the
    // user's folders.
    if std::env::var_os(var("LOCK_UNCLEAR")).is_some() {
        d.is_unclear_about_its_user(u32::MAX, 0, "ODD_STATE", "");
    }
    // Android's media scan never answers (an Android 11 emulator in CI, once).
    if std::env::var_os(var("SCAN_HANGS")).is_some() {
        d.media_scan_never_answers();
    }
    if let Some(f) = std::env::var_os(var("APPS")) {
        let apps: Vec<FakeApp> = serde_json::from_slice(&std::fs::read(f).expect("fake apps file"))
            .expect("fake apps json");
        for app in apps {
            d.install_app(app);
        }
    }
    // Contacts, calls, messages and calendars: `phonehop_core::fake_phone::PhoneData`.
    if let Some(f) = std::env::var_os(var("PHONE_DATA")) {
        let data = std::fs::read(f).expect("fake phone data file");
        d.set_phone_data(serde_json::from_slice(&data).expect("fake phone data json"));
    }
    // An app whose APKs are no plain files, so its backup fails.
    if let Ok(package) = std::env::var("PHONEHOP_FAKE_BROKEN_APP") {
        let app = d.app(&package).expect("the broken app is installed");
        for (name, _) in app.apk_files() {
            let apks = phonehop_core::fake_phone::apk_dir(&package);
            d.put_link(&format!("{apks}/{name}"), "/nowhere");
        }
    }
    // {"/data/data/com.a.b/files/x": "text"}: files outside the shared storage.
    if let Some(f) = std::env::var_os("PHONEHOP_FAKE_FILES") {
        let files: std::collections::BTreeMap<String, String> =
            serde_json::from_slice(&std::fs::read(f).expect("fake files file"))
                .expect("fake files json");
        for (path, content) in files {
            d.put_file(&path, content.as_bytes(), 1);
        }
    }
    // From here on the file shows that a command got as far as the phone.
    if let Some(f) = std::env::var_os("PHONEHOP_FAKE_DUMP_COMMANDS") {
        std::fs::write(f, "").expect("fake commands file");
    }
    // Restarted, and nobody has entered the PIN.
    if std::env::var_os("PHONEHOP_FAKE_LOCKED").is_some() {
        d.lock();
    }
    // The cable is pulled at the first stream, for good.
    if std::env::var_os("PHONEHOP_FAKE_STAYS_GONE").is_some() {
        d.disconnect_next_stream(1);
        d.stay_gone();
    }
    Some(Phone::Fake(d))
}

#[cfg(not(feature = "fake"))]
pub fn fake_phone() -> Option<Phone> {
    None
}

#[cfg(not(feature = "fake"))]
pub fn second_fake_phone() -> Option<Phone> {
    None
}

/// `PHONEHOP_TEST_WAIT_MS`: how long a move waits for a phone that is not ready, for the tests
/// (feature `fake`); otherwise `RECONNECT_TIMEOUT`.
pub fn wait_for_a_phone() -> std::time::Duration {
    #[cfg(feature = "fake")]
    if let Some(ms) = std::env::var("PHONEHOP_TEST_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    phonehop_core::engine::RECONNECT_TIMEOUT
}

/// The next line of the file `PHONEHOP_FAKE_ANSWERS`: what somebody types in a terminal.
/// `None` without that file, `Some(None)` when its lines are used up (Ctrl-D).
#[cfg(feature = "fake")]
pub fn fake_answer() -> Option<Option<String>> {
    use std::sync::Mutex;
    static USED: Mutex<usize> = Mutex::new(0);
    let file = std::env::var_os("PHONEHOP_FAKE_ANSWERS")?;
    let lines = std::fs::read_to_string(file).expect("fake answers file");
    let mut used = USED.lock().unwrap();
    *used += 1;
    Some(lines.lines().nth(*used - 1).map(str::to_string))
}

#[cfg(not(feature = "fake"))]
pub fn fake_answer() -> Option<Option<String>> {
    None
}

/// Somebody answers from the file `PHONEHOP_FAKE_ANSWERS`.
pub fn has_fake_answers() -> bool {
    cfg!(feature = "fake") && std::env::var_os("PHONEHOP_FAKE_ANSWERS").is_some()
}

/// Ends a command's use of the phone. With the fake phone and
/// `PHONEHOP_FAKE_DUMP=<dir>`, writes the phone's storage there; the second fake phone uses
/// the same variables with `_2`.
pub fn save_fake_phone(phone: &Phone) -> Result<()> {
    #[cfg(feature = "fake")]
    if let Phone::Fake(d) = phone {
        use phonehop_core::device::Device;
        let n = if d.info().serial == "FAKE02" {
            "_2"
        } else {
            ""
        };
        let var = |name: &str| std::env::var_os(format!("PHONEHOP_FAKE_{name}{n}"));
        if let Some(dir) = var("DUMP") {
            d.dump_to_dir(dir.as_ref())?;
        }
        if let Some(f) = var("DUMP_APPS") {
            std::fs::write(f, serde_json::to_vec_pretty(&d.apps())?)?;
        }
        if let Some(f) = var("DUMP_PHONE_DATA") {
            std::fs::write(f, serde_json::to_vec_pretty(&d.phone_data())?)?;
        }
        if let Some(f) = var("DUMP_COMMANDS") {
            std::fs::write(f, d.log().join("\n"))?;
        }
    }
    let _ = phone;
    Ok(())
}
