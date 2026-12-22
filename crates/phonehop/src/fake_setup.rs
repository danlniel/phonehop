//! The fake phone, set up from environment variables (feature `fake`, for tests).

use phonehop_core::Result;

use crate::phones::Phone;

#[cfg(feature = "fake")]
pub fn fake_phone() -> Option<Phone> {
    use phonehop_core::fake_phone::{FakeApp, FakeDevice};
    use phonehop_core::model::phone::RootMode;
    let dir = std::env::var_os("PHONEHOP_FAKE_DEVICE")?;
    let sdk = std::env::var("PHONEHOP_FAKE_SDK")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(34);
    let mut d = FakeDevice::from_dir(dir.as_ref(), sdk).expect("fake device dir");
    if std::env::var("PHONEHOP_FAKE_ROOT").as_deref() == Ok("adbd") {
        d = d.with_root(RootMode::Adbd);
    }
    if let Some(f) = std::env::var_os("PHONEHOP_FAKE_APPS") {
        let apps: Vec<FakeApp> = serde_json::from_slice(&std::fs::read(f).expect("fake apps file"))
            .expect("fake apps json");
        for app in apps {
            d.install_app(app);
        }
    }
    Some(Phone::Fake(d))
}

#[cfg(not(feature = "fake"))]
pub fn fake_phone() -> Option<Phone> {
    None
}

/// Ends a command's use of the phone. With the fake phone and
/// `PHONEHOP_FAKE_DUMP=<dir>`, writes the phone's storage there.
pub fn save_fake_phone(phone: &Phone) -> Result<()> {
    #[cfg(feature = "fake")]
    if let (Phone::Fake(d), Some(dir)) = (phone, std::env::var_os("PHONEHOP_FAKE_DUMP")) {
        d.dump_to_dir(dir.as_ref())?;
    }
    #[cfg(feature = "fake")]
    if let (Phone::Fake(d), Some(f)) = (phone, std::env::var_os("PHONEHOP_FAKE_DUMP_APPS")) {
        std::fs::write(f, serde_json::to_vec_pretty(&d.apps())?)?;
    }
    let _ = phone;
    Ok(())
}
