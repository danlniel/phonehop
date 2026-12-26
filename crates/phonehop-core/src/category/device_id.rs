//! Device IDs (SSAID, spec §8.6), root on both phones: each app's Settings.Secure.ANDROID_ID,
//! kept by the settings provider in settings_ssaid.xml under the app's uid.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub use crate::device::framework::SSAID_PATH;
use crate::device::framework::{
    Connection, SSAID_NEW, Swap, start_framework, swap_while_stopped, wait_for_framework,
};
use crate::device::root_shell::{run_root, write_file};
use crate::device::{Device, packages, root_shell};
use crate::format::crypto::Hidden;
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{PartSeriesWriter, append_json_entry};
use crate::journal::{Change, Journal};
use crate::model::package_name::valid_package;
use crate::model::source::Source;
use crate::xml::{self, Element, Node};
use crate::{Error, Result};

pub const ENTRY: &str = "ssaid.json";

/// One app's device ID. Its Debug output hides the value (spec §10).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ssaid {
    pub package: String,
    pub value: String,
}

impl std::fmt::Debug for Ssaid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ssaid")
            .field("package", &self.package)
            .field("value", &Hidden)
            .finish()
    }
}

/// The entries of `packages` (never the provider's own `userkey`).
pub fn parse_ssaids(text: &str, packages: &[String]) -> Result<Vec<Ssaid>> {
    let doc = xml::parse(text)?;
    Ok(doc
        .root
        .elements()
        .filter(|e| e.name == "setting" && e.attr("name") != Some("userkey"))
        .filter_map(|e| {
            let package = e.attr("package")?;
            let value = e.attr("value")?;
            packages.iter().any(|p| p == package).then(|| Ssaid {
                package: package.to_string(),
                value: value.to_string(),
            })
        })
        .collect())
}

pub fn backup(
    dev: &dyn Device,
    packages: &[String],
    writer: &mut PartSeriesWriter,
) -> Result<Vec<Ssaid>> {
    let (text, _) = root_shell::read_phone_xml(dev, SSAID_PATH)?;
    let ids = parse_ssaids(&text, packages)?;
    append_json_entry(writer, ENTRY, &ids)?;
    Ok(ids)
}

pub fn read_backup(series: SeriesReader) -> Result<Vec<Ssaid>> {
    series.read_json_entry(ENTRY)
}

/// A package and a value the settings provider could have written itself (hex digits). A
/// backup is untrusted input, and the phone may not start with a file it cannot read.
fn valid(s: &Ssaid) -> bool {
    valid_package(&s.package)
        && (1..=64).contains(&s.value.len())
        && s.value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Gives each installed app its old ID, keyed by its uid on this phone. Returns how many
/// were set and the packages that are not installed. Entries that are not `valid` and the
/// provider's own `userkey` are never touched. Everything else in the document
/// (other entries, elements after the root) stays as it is.
pub fn apply(
    doc: &mut xml::Document,
    ids: &[Ssaid],
    uids: &BTreeMap<String, u32>,
) -> (u64, Vec<String>) {
    let mut next_id = doc
        .root
        .elements()
        .filter_map(|e| e.attr("id")?.parse::<u64>().ok())
        .max()
        .map_or(0, |m| m + 1);
    let (mut set, mut missing) = (0u64, Vec::new());
    for s in ids.iter().filter(|s| valid(s)) {
        let Some(uid) = uids.get(&s.package) else {
            missing.push(s.package.clone());
            continue;
        };
        let uid = uid.to_string();
        let existing = doc.root.elements_mut().find(|e| {
            e.name == "setting"
                && e.attr("name") != Some("userkey")
                && e.attr("package") == Some(s.package.as_str())
        });
        match existing {
            Some(e) => {
                e.set_attr("name", &uid);
                e.set_attr("value", &s.value);
                e.set_attr("defaultValue", &s.value);
            }
            None => {
                let mut e = Element::new("setting");
                for (k, v) in [
                    ("id", next_id.to_string()),
                    ("name", uid),
                    ("value", s.value.clone()),
                    ("package", s.package.clone()),
                    ("defaultValue", s.value.clone()),
                    ("defaultSysSet", "false".to_string()),
                    ("tag", "null".to_string()),
                ] {
                    e.set_attr(k, &v);
                }
                next_id += 1;
                doc.root.children.push(Node::Element(e));
                doc.root.children.push(Node::Text("\n".into()));
            }
        }
        set += 1;
    }
    (set, missing)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DeviceIdStats {
    pub restored: u64,
    pub not_installed: Vec<String>,
    /// Entries left out because the backup's package or value is not a valid one.
    pub invalid: u64,
}

/// What a restore of device IDs has begun on the phone.
#[derive(Debug, Default)]
pub struct Underway {
    /// Its journal entry. While there is one, the new file may be on the phone.
    entry: Option<u64>,
    /// What the new file gives to installed apps.
    ids: Vec<Ssaid>,
    /// Nobody has heard that Android started again.
    pub android_may_be_stopped: bool,
}

/// First step (spec §8.6), while Android runs: writes the new file next to the old one. It
/// can be run again after a lost phone. When there is nothing to set (`restored` is 0), it
/// changes nothing. `settle` passes before the old file is read: Android writes the installs
/// and grants just made, and the IDs of new apps, some time later (see `SETTLE_BEFORE_STOP`).
pub fn write_new_file(
    dev: &dyn Device,
    journal: &Journal,
    ids: &[Ssaid],
    settle: Duration,
    underway: &mut Underway,
) -> Result<DeviceIdStats> {
    let uids = packages::uids(dev)?;
    let to_set = |s: &&Ssaid| valid(s) && uids.contains_key(&s.package);
    underway.ids = ids.iter().filter(to_set).cloned().collect();
    if !underway.ids.is_empty() {
        std::thread::sleep(settle);
    }
    let (text, abx) = root_shell::read_phone_xml(dev, SSAID_PATH)?;
    let mut doc = xml::parse(&text)?;
    let (restored, not_installed) = apply(&mut doc, ids, &uids);
    let stats = DeviceIdStats {
        restored,
        not_installed,
        invalid: ids.iter().filter(|s| !valid(s)).count() as u64,
    };
    if restored == 0 {
        return Ok(stats);
    }
    if underway.entry.is_none() {
        underway.entry = Some(journal.record(&dev.info().serial, Change::FrameworkStopped)?);
    }
    write_file(dev, SSAID_NEW, xml::write(&doc).as_bytes())?;
    if abx {
        run_root(dev, &["xml2abx", "-i", SSAID_NEW])?;
    }
    run_root(dev, &["chown", "system:system", SSAID_NEW])?;
    run_root(dev, &["chmod", "600", SSAID_NEW])?;
    run_root(dev, &["restorecon", SSAID_NEW])?;
    Ok(stats)
}

/// Second step: puts the new file in place while Android is stopped, because the settings
/// provider would write over it. `wait` bounds Android's return, `reconnect` the wait for a
/// phone that was lost meanwhile; `tell` is called before and after that wait. Returns a
/// warning when the IDs are in place and only the phone was lost afterwards. `source` is
/// where the IDs came from, for the errors.
pub fn put_in_place(
    dev: &dyn Device,
    journal: &Journal,
    underway: &mut Underway,
    wait: Duration,
    reconnect: Duration,
    tell: &mut dyn FnMut(Connection),
    source: Source,
) -> Result<Option<String>> {
    underway.android_may_be_stopped = true;
    let moved = match swap_while_stopped(dev, SSAID_NEW, SSAID_PATH) {
        Swap::Finished(moved) => {
            underway.android_may_be_stopped = false;
            moved
        }
        Swap::Unknown => {
            start_after_a_lost_swap(dev, wait, reconnect, tell)?;
            underway.android_may_be_stopped = false;
            has_ids(dev, &underway.ids, source).and_then(|in_place| {
                in_place.then_some(()).ok_or_else(|| Error::Phone(format!(
                    "the phone was disconnected while its device IDs were written, and they are not there: run the {} again",
                    source.job()
                )))
            })
        }
    };
    clean_up(dev, journal, underway);
    moved?;
    match wait_for_framework(dev, wait) {
        Ok(()) => Ok(None),
        Err(Error::DeviceGone(_)) => Ok(Some(
            "the phone was disconnected while its screen restarted; the device IDs are in place"
                .into(),
        )),
        Err(e) => Err(Error::Phone(format!(
            "the device IDs are in place, but {e}"
        ))),
    }
}

/// Nobody knows how far the phone came. It goes on without the cable, so it gets some time
/// to finish; then Android is started in any case.
fn start_after_a_lost_swap(
    dev: &dyn Device,
    wait: Duration,
    reconnect: Duration,
    tell: &mut dyn FnMut(Connection),
) -> Result<()> {
    tell(Connection::Lost);
    dev.wait_until_back(reconnect)?;
    tell(Connection::Back);
    let deadline = Instant::now() + wait / 8;
    while run_root(dev, &["ls", "-d", SSAID_NEW]).is_ok() && Instant::now() < deadline {
        std::thread::sleep((wait / 80).min(Duration::from_secs(1)));
    }
    let started = start_framework(dev, reconnect, tell);
    if let Err(Error::DeviceGone(_)) = started {
        return started;
    }
    // A phone that restarted has no root any more, but Android runs: that is what counts.
    wait_for_framework(dev, wait).map_err(|e| started.err().unwrap_or(e))
}

/// An error when nobody can look: `adb root` ends when the phone restarts.
fn has_ids(dev: &dyn Device, ids: &[Ssaid], source: Source) -> Result<bool> {
    let packages: Vec<String> = ids.iter().map(|i| i.package.clone()).collect();
    let on_phone = root_shell::read_phone_xml(dev, SSAID_PATH)
        .and_then(|(text, _)| parse_ssaids(&text, &packages))
        .map_err(|e| match e {
            Error::DeviceGone(_) => e,
            e => Error::Phone(format!(
                "the phone was disconnected while its device IDs were written, and phonehop could not check whether they are in place ({e}): make sure that the phone gives root access, then run the {} again",
                source.job()
            )),
        })?;
    Ok(ids.iter().all(|i| on_phone.contains(i)))
}

/// Removes a new file that is not needed any more. When the phone does not let us, the
/// journal entry stays, and the next run does it.
pub fn clean_up(dev: &dyn Device, journal: &Journal, underway: &mut Underway) {
    let Some(id) = underway.entry else { return };
    if run_root(dev, &["rm", "-f", SSAID_NEW]).is_ok() && journal.clear(id).is_ok() {
        underway.entry = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::cmd::Cmd;
    use crate::device::framework::swap_cmd;
    use crate::fake_phone::{FakeApp, FakeDevice, LostSwap};
    use crate::model::category::CategoryId;
    use crate::model::phone::RootMode;
    use crate::test_support::{fixture, part_spec};

    const E2E: &str = "org.phonehop.e2e";
    const GMS: &str = "com.google.android.gms";

    /// Written by the spike (LF), with an entry for the e2e app.
    fn e2e_file() -> String {
        fixture("settings-ssaid.xml")
    }

    /// As the settings provider wrote it on API 37: CRLF, `<namespaceHashes />` after the root.
    fn provider() -> String {
        fixture("settings-ssaid-provider.xml")
    }

    fn abx(text: &str) -> Vec<u8> {
        let mut v = b"ABX\0".to_vec();
        v.extend_from_slice(text.as_bytes());
        v
    }

    fn id(package: &str, value: &str) -> Ssaid {
        Ssaid {
            package: package.into(),
            value: value.into(),
        }
    }

    /// Both steps, as a job runs them, without its retries.
    fn restore(dev: &FakeDevice, journal: &Journal, ids: &[Ssaid]) -> Result<DeviceIdStats> {
        restore_after(dev, journal, ids, Duration::ZERO)
    }

    fn restore_after(
        dev: &FakeDevice,
        journal: &Journal,
        ids: &[Ssaid],
        settle: Duration,
    ) -> Result<DeviceIdStats> {
        let mut underway = Underway::default();
        let written = write_new_file(dev, journal, ids, settle, &mut underway);
        match written {
            Ok(s) if s.restored > 0 => {
                let wait = Duration::from_secs(1);
                put_in_place(
                    dev,
                    journal,
                    &mut underway,
                    wait,
                    Duration::ZERO,
                    &mut |_| {},
                    Source::Backup,
                )
                .map(|_| s)
            }
            other => {
                clean_up(dev, journal, &mut underway);
                other
            }
        }
    }

    #[test]
    fn reads_the_emulators_ids() {
        let ids = parse_ssaids(&e2e_file(), &[E2E.to_string()]).unwrap();
        assert_eq!(ids, vec![id(E2E, "0123456789abcdef")]);
        assert!(
            parse_ssaids(&e2e_file(), &["android".to_string()])
                .unwrap()
                .is_empty(),
            "never the user key"
        );
        let ids = parse_ssaids(&provider(), &[GMS.to_string(), E2E.to_string()]).unwrap();
        assert_eq!(ids, vec![id(GMS, "7aa48a26d221c1ea")]);
    }

    /// Spec §10: device IDs never reach a report, event or log, so not Debug either.
    #[test]
    fn debug_output_never_shows_an_id() {
        let ids = vec![id(E2E, "0123456789abcdef")];
        for text in [format!("{:?}", ids[0]), format!("{ids:#?}")] {
            assert!(!text.contains("0123456789abcdef"), "{text}");
            assert!(text.contains(E2E), "{text}");
        }
        assert_eq!(
            format!("{:?}", ids[0]),
            "Ssaid { package: \"org.phonehop.e2e\", value: *** }"
        );
    }

    #[test]
    fn updates_or_adds_entries_with_the_new_uid() {
        let mut doc = xml::parse("<settings version=\"-1\">\n<setting id=\"0\" name=\"userkey\" value=\"K\" package=\"android\" defaultValue=\"K\" defaultSysSet=\"true\" tag=\"null\" />\n<setting id=\"4\" name=\"10123\" value=\"aaaa\" package=\"com.a.b\" defaultValue=\"aaaa\" defaultSysSet=\"false\" tag=\"null\" />\n</settings>\n").unwrap();
        let ids = vec![
            id("com.a.b", "1111"),
            id("com.c.d", "2222"),
            id("com.gone.x", "3333"),
        ];
        let uids: BTreeMap<String, u32> = [
            ("com.a.b".to_string(), 10200),
            ("com.c.d".to_string(), 10201),
        ]
        .into();
        let (set, missing) = apply(&mut doc, &ids, &uids);
        assert_eq!((set, missing), (2, vec!["com.gone.x".to_string()]));
        let text = xml::write(&doc);
        assert!(
            text.contains("<setting id=\"4\" name=\"10200\" value=\"1111\" package=\"com.a.b\" defaultValue=\"1111\""),
            "{text}"
        );
        assert!(
            text.contains("<setting id=\"5\" name=\"10201\" value=\"2222\" package=\"com.c.d\" defaultValue=\"2222\" defaultSysSet=\"false\" tag=\"null\" />"),
            "{text}"
        );
        assert!(text.contains("name=\"userkey\" value=\"K\""));
    }

    /// Spike 2026-12-21 (change 7): the provider's own file keeps every line but the
    /// edited and the added entry, including `<namespaceHashes />` after the root.
    #[test]
    fn the_providers_file_changes_only_in_the_edited_entries() {
        let before = provider();
        let mut doc = xml::parse(&before).unwrap();
        let uids: BTreeMap<String, u32> =
            [(GMS.to_string(), 10300), (E2E.to_string(), 10301)].into();
        let ids = [id(GMS, "1111222233334444"), id(E2E, "0123456789abcdef")];
        assert_eq!(apply(&mut doc, &ids, &uids), (2, vec![]));
        let lines = |s: &str| -> Vec<String> {
            s.lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect()
        };
        let mut want = lines(&before);
        assert_eq!(
            want[4],
            "  <setting id=\"2\" name=\"10221\" value=\"7aa48a26d221c1ea\" package=\"com.google.android.gms\" defaultValue=\"7aa48a26d221c1ea\" defaultSysSet=\"false\" tag=\"null\" />"
        );
        want[4] = "  <setting id=\"2\" name=\"10300\" value=\"1111222233334444\" package=\"com.google.android.gms\" defaultValue=\"1111222233334444\" defaultSysSet=\"false\" tag=\"null\" />".into();
        want.insert(5, "<setting id=\"3\" name=\"10301\" value=\"0123456789abcdef\" package=\"org.phonehop.e2e\" defaultValue=\"0123456789abcdef\" defaultSysSet=\"false\" tag=\"null\" />".into());
        assert_eq!(lines(&xml::write(&doc)), want);
        assert_eq!(want.last().map(String::as_str), Some("<namespaceHashes />"));
    }

    #[test]
    fn backup_and_read_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.put_file(SSAID_PATH, &abx(&e2e_file()), 1);
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "deviceid", CategoryId::DeviceId));
        let ids = backup(&dev, &[E2E.to_string()], &mut w).unwrap();
        let parts = w.finish().unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(
            read_backup(SeriesReader::new(tmp.path(), &parts, None)).unwrap(),
            ids
        );
    }

    #[test]
    fn restore_writes_while_the_framework_is_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let uid = dev.install_app(FakeApp::new(E2E, 1)).uid;
        dev.put_file(SSAID_PATH, &abx(&provider()), 1);
        let journal = Journal::new(tmp.path());
        let ids = vec![id(E2E, "0123456789abcdef")];
        let st = restore(&dev, &journal, &ids).unwrap();
        assert_eq!((st.restored, st.not_installed.len()), (1, 0));
        let (data, _) = dev.file(SSAID_PATH).unwrap();
        assert!(data.starts_with(b"ABX\0"), "binary again");
        let text = String::from_utf8_lossy(&data[4..]).to_string();
        assert!(
            text.contains(&format!(
                "name=\"{uid}\" value=\"0123456789abcdef\" package=\"{E2E}\""
            )),
            "{text}"
        );
        assert!(text.contains("name=\"userkey\""), "{text}");
        assert!(
            text.ends_with("</settings>\n<namespaceHashes />\n"),
            "{text}"
        );
        assert_eq!(dev.owner(SSAID_PATH), Some((1000, 1000)));
        let log = dev.log();
        let at = |needle: &str| {
            log.iter()
                .position(|c| c == needle)
                .unwrap_or_else(|| panic!("{needle} in {log:?}"))
        };
        // All that can fail comes first; Android is down for the move only.
        let swap = swap_cmd(SSAID_NEW, SSAID_PATH).render();
        assert!(at(&format!("xml2abx -i {SSAID_NEW}")) < at(&swap));
        assert!(at(&format!("restorecon {SSAID_NEW}")) < at(&swap));
        assert_eq!(dev.framework_stops(), 1);
        assert!(dev.framework_running());
        assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
        assert!(!dev.exists(&format!("{SSAID_PATH}.phonehop-new")));
    }

    #[test]
    fn a_failed_write_never_stops_android_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.install_app(FakeApp::new(E2E, 1));
        let old = abx(&provider());
        dev.put_file(SSAID_PATH, &old, 1);
        dev.fail_next_xml2abx();
        let journal = Journal::new(tmp.path());
        let ids = vec![id(E2E, "0123456789abcdef")];
        assert!(restore(&dev, &journal, &ids).is_err());
        assert_eq!(dev.framework_stops(), 0);
        assert_eq!(dev.file(SSAID_PATH).map(|f| f.0), Some(old));
        assert!(!dev.exists(&format!("{SSAID_PATH}.phonehop-new")));
        assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
    }

    /// The provider makes every new app's ID from its own `userkey` entry (package
    /// `android`), and a value it cannot read back could keep the phone from starting.
    #[test]
    fn a_hand_made_backup_cannot_touch_the_user_key_or_write_odd_values() {
        let mut doc = xml::parse(&provider()).unwrap();
        let before = xml::write(&doc);
        let uids: BTreeMap<String, u32> =
            [("android".to_string(), 1000), (E2E.to_string(), 10301)].into();
        let ids = [
            id("android", "0123456789abcdef"),
            id(E2E, "\u{1}"),
            id(E2E, ""),
            id(E2E, "\"/><x"),
        ];
        let (set, _) = apply(&mut doc, &ids, &uids);
        assert_eq!(set, 0);
        assert_eq!(xml::write(&doc), before);
    }

    /// A phone with one app and no ID for it yet, and the ID it gets.
    fn phone_without_the_id() -> (FakeDevice, Vec<Ssaid>) {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.install_app(FakeApp::new(E2E, 1));
        dev.put_file(SSAID_PATH, &abx(&provider()), 1);
        (dev, vec![id(E2E, "0123456789abcdef")])
    }

    /// The worst moment to pull the cable: Android is stopped, the screen is black.
    #[test]
    fn a_cable_pulled_at_the_switch_leaves_android_running() {
        let swap = swap_cmd(SSAID_NEW, SSAID_PATH).render();
        for switched in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let journal = Journal::new(tmp.path());
            let (dev, ids) = phone_without_the_id();
            if switched {
                dev.lose_the_answer_to(&swap);
            } else {
                dev.disconnect_on(&swap, 1);
            }
            let result = restore(&dev, &journal, &ids);
            // What it says is what is on the phone.
            assert_eq!(result.is_ok(), switched, "{result:?}");
            assert_eq!(has_ids(&dev, &ids, Source::Backup).unwrap(), switched);
            assert!(dev.framework_running());
            assert!(!dev.exists(SSAID_NEW));
            assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
        }
    }

    /// The phone may also stop halfway, or go on after it is plugged in again.
    #[test]
    fn a_phone_lost_in_the_middle_of_the_switch_is_started() {
        for (how, switched) in [(LostSwap::Halfway, false), (LostSwap::DoneAfter(3), true)] {
            let tmp = tempfile::tempdir().unwrap();
            let journal = Journal::new(tmp.path());
            let (dev, ids) = phone_without_the_id();
            dev.lose_the_phone_in_the_swap(how);
            let result = restore(&dev, &journal, &ids);
            assert!(dev.framework_running(), "{how:?}");
            assert_eq!(result.is_ok(), switched, "{how:?}: {result:?}");
            assert_eq!(
                has_ids(&dev, &ids, Source::Backup).unwrap(),
                switched,
                "{how:?}"
            );
            assert!(!dev.exists(SSAID_NEW), "{how:?}");
            assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
        }
    }

    /// An adb before 35.0.1 ends with 0 and half an answer when it loses the phone.
    #[test]
    fn half_an_answer_is_not_taken_for_a_success() {
        let tmp = tempfile::tempdir().unwrap();
        let (dev, ids) = phone_without_the_id();
        dev.cut_next_answer_to("sh -c", "@stopping\n".len(), 0);
        assert!(matches!(
            swap_while_stopped(&dev, SSAID_NEW, SSAID_PATH),
            Swap::Unknown
        ));
        dev.cut_next_answer_to("sh -c", 0, 0);
        let journal = Journal::new(tmp.path());
        restore(&dev, &journal, &ids).unwrap();
        assert!(has_ids(&dev, &ids, Source::Backup).unwrap() && dev.framework_running());
        // A newer one ends with 255, without a word, also when the phone is back at once. A
        // phone that refuses root says so.
        let (dev, ids) = phone_without_the_id();
        dev.cut_next_answer_to("sh -c", 0, 255);
        restore(&dev, &journal, &ids).unwrap();
        assert!(has_ids(&dev, &ids, Source::Backup).unwrap() && dev.framework_running());
    }

    #[test]
    fn a_phone_that_stays_away_is_put_right_by_the_next_run() {
        let swap = swap_cmd(SSAID_NEW, SSAID_PATH).render();
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let (dev, ids) = phone_without_the_id();
        dev.disconnect_on(&swap, 1);
        dev.stay_gone();
        let err = restore(&dev, &journal, &ids).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err}");
        assert_eq!(journal.pending(&dev.info().serial).unwrap().len(), 1);
        assert!(dev.exists(SSAID_NEW));
        dev.come_back();
        dev.run(&Cmd::new("stop").root()).unwrap();
        crate::journal::recover(&dev, &journal).unwrap();
        assert!(dev.framework_running());
        assert!(!dev.exists(SSAID_NEW), "it holds device IDs");
        assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
    }

    /// The user takes root away, or a root app asks and gets no answer.
    #[test]
    fn root_refused_at_any_moment_leaves_android_running() {
        for (root, commands) in [(RootMode::Adbd, 0..12), (RootMode::Su, 0..12)] {
            let mut worked = 0;
            for n in commands {
                let tmp = tempfile::tempdir().unwrap();
                let journal = Journal::new(tmp.path());
                let (dev, ids) = phone_without_the_id();
                let dev = dev.with_root(root);
                dev.root_ends_after(n);
                let result = restore(&dev, &journal, &ids);
                assert!(dev.framework_running(), "{root:?} {n}");
                let on_phone = dev.file(SSAID_PATH).unwrap().0;
                let switched = String::from_utf8_lossy(&on_phone).contains(&ids[0].value);
                assert_eq!(result.is_ok(), switched, "{root:?} {n}: {result:?}");
                if let Err(e) = result {
                    let e = e.to_string();
                    assert!(e.contains("Permission denied"), "{root:?} {n}: {e}");
                    assert!(!e.contains("system_server"), "{root:?} {n}: {e}");
                }
                worked += u32::from(switched);
                // Without root the new file cannot be removed: the next run does it.
                let noted = journal.pending(&dev.info().serial).unwrap().len() == 1;
                assert!(noted || !dev.exists(SSAID_NEW), "{root:?} {n}");
            }
            assert!((1..12).contains(&worked), "{root:?} {worked}");
        }
    }

    #[test]
    fn a_phone_lost_after_the_switch_has_its_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let (dev, ids) = phone_without_the_id();
        let mut underway = Underway::default();
        write_new_file(&dev, &journal, &ids, Duration::ZERO, &mut underway).unwrap();
        dev.disconnect_on("pm path android", 1);
        dev.stay_gone();
        let wait = Duration::from_secs(1);
        let warning = put_in_place(
            &dev,
            &journal,
            &mut underway,
            wait,
            Duration::ZERO,
            &mut |_| {},
            Source::Backup,
        )
        .unwrap();
        assert!(warning.unwrap().contains("are in place"));
    }

    #[test]
    fn nothing_to_set_means_no_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.put_file(SSAID_PATH, b"<settings version=\"-1\" />", 1);
        let ids = vec![id("com.not.here", "1")];
        let st = restore(&dev, &Journal::new(tmp.path()), &ids).unwrap();
        assert_eq!(
            (st.restored, st.not_installed),
            (0, vec!["com.not.here".to_string()])
        );
        assert_eq!(dev.framework_stops(), 0);
    }

    /// The package manager writes a fresh grant to disk only some seconds later, and `stop`
    /// loses what is not written yet (API 31 on CI: a restart ~3 s after the grants left
    /// the app with none). The restore runs right after installs and grants, so it lets
    /// the phone settle before it stops the framework.
    #[test]
    fn fresh_grants_survive_the_framework_restart() {
        const CAMERA: &str = "android.permission.CAMERA";
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.grants_written_after(Duration::from_millis(150));
        dev.install_app(FakeApp::new(E2E, 1).requesting(&[CAMERA]));
        dev.put_file(SSAID_PATH, &abx(&provider()), 1);
        let grant = || {
            crate::category::permissions::grant_all(
                &dev,
                E2E,
                &[CAMERA.to_string()],
                &[CAMERA.to_string()],
            )
            .unwrap()
        };
        // The phone's behaviour, as the fake models it: a stop right after a grant loses it.
        grant();
        dev.run(&Cmd::new("stop").root()).unwrap();
        dev.run(&Cmd::new("start").root()).unwrap();
        assert!(dev.app(E2E).unwrap().granted.is_empty());

        grant();
        let ids = vec![id(E2E, "0123456789abcdef")];
        restore_after(
            &dev,
            &Journal::new(tmp.path()),
            &ids,
            Duration::from_millis(300),
        )
        .unwrap();
        assert_eq!(dev.app(E2E).unwrap().granted, vec![CAMERA.to_string()]);
    }
}
