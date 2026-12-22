//! Apps (spec §8.6): listing, APK backup, install sessions, Play Protect pause.

mod backup;
mod install;
mod play_protect;

pub use backup::{backup, record_for};
pub use install::{INSTALL_NOTICE_AFTER, InstallDecision, decide, install};
#[cfg(test)]
pub use play_protect::PLAY_PROTECT_KEY;
pub use play_protect::{pause_play_protect, resume_play_protect};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::packages::{list_apps, package_details};
    use crate::fake_phone::FakeDevice;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::format::{AppRecord, PartInfo};
    use crate::model::category::CategoryId;
    use crate::test_support::{chat, part_spec, store};

    /// Backs up chat's APKs from a source phone into `root`; returns its record and parts.
    pub(super) fn backed_up(root: &std::path::Path) -> (AppRecord, Vec<PartInfo>) {
        let src = FakeDevice::android(34);
        src.install_app(store());
        src.install_app(chat());
        let app = list_apps(&src).unwrap().remove(0);
        let details = package_details(&src, app.package()).unwrap();
        let rec = record_for(&app, &details, "com.example.chat".into());
        let mut w = PartSeriesWriter::new(part_spec(root, &rec.apk_series(), CategoryId::Apps));
        let mut seen = 0;
        let stats = backup(&src, &app, &mut w, &mut |n| seen += n).unwrap();
        assert_eq!(stats.names, vec!["base.apk", "split_config.de.apk"]);
        assert_eq!(seen, stats.bytes);
        (rec, w.finish().unwrap())
    }
}
