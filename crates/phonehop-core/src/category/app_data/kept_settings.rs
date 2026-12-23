//! Settings that Android changes when an app is stopped (`am force-stop`, before its data is
//! copied): a stopped keyboard app is no longer the default keyboard, and a stopped
//! accessibility service is switched off. They are noted in the journal before the first app
//! is stopped, and put back after the last one, or by the next run after a crash (spec §10).

use crate::Result;
use crate::device::Device;
use crate::device::settings::get_setting;
use crate::journal::{Change, Journal, undo_now};

const KEPT: [&str; 3] = [
    "default_input_method",
    "enabled_accessibility_services",
    "accessibility_enabled",
];

/// The journal entries of the settings noted so far.
#[derive(Debug, Default)]
pub struct KeptSettings(Vec<u64>);

/// Notes the settings in the journal. After a lost phone it can be called again with the
/// same `kept`: what is noted already stays as it is.
pub fn keep_settings(dev: &dyn Device, journal: &Journal, kept: &mut KeptSettings) -> Result<()> {
    for key in &KEPT[kept.0.len()..] {
        let change = Change::Setting {
            namespace: "secure".into(),
            key: key.to_string(),
            old: get_setting(dev, "secure", key)?,
        };
        kept.0.push(journal.record(&dev.info().serial, change)?);
    }
    Ok(())
}

/// Puts the settings back as they were, and forgets them. Can be called again after a lost
/// phone: what is put back already is forgotten.
pub fn put_back(dev: &dyn Device, journal: &Journal, kept: &KeptSettings) -> Result<()> {
    for id in &kept.0 {
        undo_now(dev, journal, *id)?;
    }
    Ok(())
}
