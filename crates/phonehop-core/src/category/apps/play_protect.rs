//! Pauses Play Protect's check of apps installed over USB.

use crate::device::Device;
use crate::device::settings::{get_setting, put_setting};
use crate::journal::{Change, Journal, undo_now};
use crate::{Error, Result};

/// Play Protect's "Verify apps over USB" (spec §8.6).
pub const PLAY_PROTECT_KEY: &str = "verifier_verify_adb_installs";

/// Pauses it until `resume_play_protect`; the old value is journaled first, and `entry` is
/// its journal entry, also when this fails. It stays None when Play Protect was already off.
/// After a lost phone it can be called again with the same `entry`: the 0 on the phone may
/// be ours by then, not the old value. A change the phone refuses leaves no entry, when the
/// setting kept its old value: there is nothing to put back.
pub fn pause_play_protect(
    dev: &dyn Device,
    journal: &Journal,
    entry: &mut Option<u64>,
) -> Result<()> {
    let id = match *entry {
        Some(id) => id,
        None => {
            let old = get_setting(dev, "global", PLAY_PROTECT_KEY)?;
            if old.as_deref() == Some("0") {
                return Ok(());
            }
            let change = Change::Setting {
                namespace: "global".into(),
                key: PLAY_PROTECT_KEY.into(),
                old,
            };
            *entry.insert(journal.record(&dev.info().serial, change)?)
        }
    };
    let refused = match put_setting(dev, "global", PLAY_PROTECT_KEY, Some("0")) {
        Err(e @ Error::DeviceGone(_)) => return Err(e),
        Err(e) => e,
        Ok(()) => return Ok(()),
    };
    let old = journal.get(id)?.and_then(|e| match e.change {
        Change::Setting { old, .. } => Some(old),
        _ => None,
    });
    if let (Some(old), Ok(now)) = (old, get_setting(dev, "global", PLAY_PROTECT_KEY)) {
        if now == old {
            journal.clear(id)?;
            *entry = None;
        }
    }
    Err(refused)
}

pub fn resume_play_protect(dev: &dyn Device, journal: &Journal, id: u64) -> Result<()> {
    undo_now(dev, journal, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    #[test]
    fn play_protect_is_paused_and_always_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let d = FakeDevice::android(34);
        d.set_setting("global", PLAY_PROTECT_KEY, "1");
        let pause = |dev: &FakeDevice| {
            let mut entry = None;
            pause_play_protect(dev, &journal, &mut entry).unwrap();
            entry
        };
        let id = pause(&d).unwrap();
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("0"));
        assert_eq!(journal.pending(&d.info().serial).unwrap().len(), 1);
        resume_play_protect(&d, &journal, id).unwrap();
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("1"));
        assert!(journal.pending(&d.info().serial).unwrap().is_empty());

        assert!(pause(&d).is_some());
        crate::journal::recover(&d, &journal).unwrap(); // a crash: the next run puts it back
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("1"));

        let off = FakeDevice::android(34);
        off.set_setting("global", PLAY_PROTECT_KEY, "0");
        assert_eq!(pause(&off), None);
        let unset = FakeDevice::android(34).with_serial("U");
        let id = pause(&unset).unwrap();
        resume_play_protect(&unset, &journal, id).unwrap();
        assert_eq!(unset.setting("global", PLAY_PROTECT_KEY), None);
    }

    /// The phone did what it was told, and its answer was lost with the cable.
    #[test]
    fn a_repeated_pause_keeps_the_old_value() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let d = FakeDevice::android(34);
        d.set_setting("global", PLAY_PROTECT_KEY, "1");
        let mut entry = None;
        let put = format!("settings put global {PLAY_PROTECT_KEY} 0");
        d.lose_the_answer_to(&put);
        let lost = pause_play_protect(&d, &journal, &mut entry);
        assert!(matches!(lost, Err(crate::Error::DeviceGone(_))));
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("0"));

        pause_play_protect(&d, &journal, &mut entry).unwrap();
        assert_eq!(journal.pending(&d.info().serial).unwrap().len(), 1);
        resume_play_protect(&d, &journal, entry.unwrap()).unwrap();
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("1"));
    }
}
