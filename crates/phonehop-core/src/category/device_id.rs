//! Device IDs (SSAID, spec §8.6), root on both phones: each app's Settings.Secure.ANDROID_ID,
//! kept by the settings provider in settings_ssaid.xml under the app's uid.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::category::apps;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::format::crypto::Hidden;
use crate::format::part::{PartSeriesWriter, append_json_entry, read_json_entry};
use crate::format::{PartInfo, Password};
use crate::journal::{Change, Journal};
use crate::model::package_name::valid_package;
use crate::xml::{self, Element, Node};
use crate::{Error, Result};

pub const SSAID_PATH: &str = "/data/system/users/0/settings_ssaid.xml";
pub const ENTRY: &str = "ssaid.json";
/// Writes stdin to the file named by its argument (as root).
pub const WRITE_FILE_SCRIPT: &str = "cat > \"$1\"";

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
    let (text, _) = xml::read_phone_xml(dev, SSAID_PATH)?;
    let ids = parse_ssaids(&text, packages)?;
    append_json_entry(writer, ENTRY, &ids)?;
    Ok(ids)
}

pub fn read_backup(
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
) -> Result<Vec<Ssaid>> {
    read_json_entry(root, parts, password, ENTRY)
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

fn run_root(dev: &dyn Device, args: &[&str]) -> Result<()> {
    let cmd = Cmd::new(args[0]).args(args[1..].iter().copied()).root();
    dev.run(&cmd)?.check(&cmd)?;
    Ok(())
}

fn write_file(dev: &dyn Device, path: &str, data: &[u8]) -> Result<()> {
    let cmd = Cmd::new("sh")
        .args(["-c", WRITE_FILE_SCRIPT, "sh", path])
        .root();
    let mut sink = dev.write_stream(&cmd)?;
    let wrote = sink.write_all(data);
    let out = sink.finish()?;
    wrote?;
    out.check(&cmd).map(|_| ())
}

/// How long the Android framework may take to come back after `start` (real phones are
/// much slower than emulators).
pub const FRAMEWORK_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to let the phone settle before stopping its framework. The package manager
/// writes what just changed some seconds later (package restrictions 10 s after a change;
/// a grant was still lost ~3 s after `pm grant` on API 31), and `stop` loses what it
/// holds only in memory. There is no shell command that writes it now.
pub const SETTLE_BEFORE_STOP: Duration = Duration::from_secs(15);

/// Waits until `sys.boot_completed` is 1, the package manager answers and the settings
/// provider is installed (after `stop` the property stays 1, so the services are what
/// tell). The package manager answers a moment before settings do; until then
/// `dumpsys package` prints only an exception and settings cannot be put back.
pub fn wait_for_framework(dev: &dyn Device, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let settings = Cmd::new("settings").args(["get", "global", "device_provisioned"]);
    loop {
        let booted = dev
            .run(&Cmd::new("getprop").arg("sys.boot_completed"))?
            .text()
            .trim()
            == "1";
        if booted
            && dev.run(&Cmd::new("pm").args(["path", "android"]))?.code == 0
            && dev.run(&settings)?.code == 0
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Phone(format!(
                "the phone's Android framework did not come back within {} seconds; restart the phone",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(200).min(timeout));
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DeviceIdStats {
    pub restored: u64,
    pub not_installed: Vec<String>,
    /// Entries left out because the backup's package or value is not a valid one.
    pub invalid: u64,
}

/// Starts the framework, also when the cable was pulled meanwhile: a phone left without it
/// shows a black screen. Starting one that runs changes nothing. `waiting` is called before
/// the wait for a lost phone.
fn start_framework(dev: &dyn Device, reconnect: Duration, waiting: &mut dyn FnMut()) -> Result<()> {
    run_root(dev, &["start"]).or_else(|e| {
        if matches!(e, Error::DeviceGone(_)) {
            waiting();
        }
        dev.wait_until_back(reconnect)?;
        run_root(dev, &["start"])
    })
}

/// Spec §8.6: the settings provider rewrites this file from memory while it runs, so the
/// framework is stopped (journaled first), the file replaced, the framework started.
/// `settle` passes first, so the installs and grants just made are written to disk before
/// the stop (see `SETTLE_BEFORE_STOP`); `wait` bounds the framework's return, `reconnect`
/// the wait for a phone that was unplugged while its framework is stopped.
pub fn restore(
    dev: &dyn Device,
    journal: &Journal,
    ids: &[Ssaid],
    settle: Duration,
    wait: Duration,
    reconnect: Duration,
    waiting: &mut dyn FnMut(),
) -> Result<DeviceIdStats> {
    let uids = apps::uids(dev)?;
    let (text, abx) = xml::read_phone_xml(dev, SSAID_PATH)?;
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
    let new_path = format!("{SSAID_PATH}.phonehop-new");
    std::thread::sleep(settle);
    let id = journal.record(&dev.info().serial, Change::FrameworkStopped)?;
    let written = run_root(dev, &["stop"])
        .and_then(|()| write_file(dev, &new_path, xml::write(&doc).as_bytes()))
        .and_then(|()| {
            if abx {
                run_root(dev, &["xml2abx", "-i", &new_path])
            } else {
                Ok(())
            }
        })
        .and_then(|()| run_root(dev, &["chown", "system:system", &new_path]))
        .and_then(|()| run_root(dev, &["chmod", "600", &new_path]))
        .and_then(|()| run_root(dev, &["restorecon", &new_path]))
        .and_then(|()| run_root(dev, &["mv", &new_path, SSAID_PATH]));
    // Whatever failed above. A phone that stays away keeps the journal entry: the next run
    // starts its framework.
    start_framework(dev, reconnect, waiting)?;
    if written.is_err() {
        let _ = run_root(dev, &["rm", "-f", &new_path]);
    }
    journal.clear(id)?;
    written.map_err(|e| match e {
        // The phone is back by now, so this is no longer a lost phone.
        Error::DeviceGone(_) => Error::Phone(
            "the phone was disconnected while its device IDs were written, so they may be missing: run the restore again".into(),
        ),
        e => e,
    })?;
    wait_for_framework(dev, wait)?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSpec};
    use crate::model::category::CategoryId;
    use crate::model::phone::RootMode;

    const E2E: &str = "org.phonehop.e2e";
    const GMS: &str = "com.google.android.gms";

    fn api37(name: &str) -> String {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/api37")
            .join(name);
        std::fs::read_to_string(p).unwrap()
    }

    /// Written by the spike (LF), with an entry for the e2e app.
    fn fixture() -> String {
        api37("settings-ssaid.xml")
    }

    /// As the settings provider wrote it on API 37: CRLF, `<namespaceHashes />` after the root.
    fn provider() -> String {
        api37("settings-ssaid-provider.xml")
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

    #[test]
    fn reads_the_emulators_ids() {
        let ids = parse_ssaids(&fixture(), &[E2E.to_string()]).unwrap();
        assert_eq!(ids, vec![id(E2E, "0123456789abcdef")]);
        assert!(
            parse_ssaids(&fixture(), &["android".to_string()])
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
        dev.put_file(SSAID_PATH, &abx(&fixture()), 1);
        let mut w = PartSeriesWriter::new(PartSpec {
            root: tmp.path().into(),
            series: "deviceid".into(),
            category: CategoryId::DeviceId,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        });
        let ids = backup(&dev, &[E2E.to_string()], &mut w).unwrap();
        let parts = w.finish().unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(read_backup(tmp.path(), &parts, None).unwrap(), ids);
    }

    #[test]
    fn restore_writes_while_the_framework_is_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let uid = dev.install_app(FakeApp::new(E2E, 1)).uid;
        dev.put_file(SSAID_PATH, &abx(&provider()), 1);
        let journal = Journal::new(tmp.path());
        let ids = vec![id(E2E, "0123456789abcdef")];
        let st = restore(
            &dev,
            &journal,
            &ids,
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::ZERO,
            &mut || {},
        )
        .unwrap();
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
        let mv = format!("mv {SSAID_PATH}.phonehop-new {SSAID_PATH}");
        assert!(at("stop") < at(&format!("xml2abx -i {SSAID_PATH}.phonehop-new")));
        assert!(at("stop") < at(&mv));
        assert!(at(&mv) < at("start"));
        assert!(dev.framework_running());
        assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
        assert!(!dev.exists(&format!("{SSAID_PATH}.phonehop-new")));
    }

    #[test]
    fn a_failed_write_starts_the_framework_again_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.install_app(FakeApp::new(E2E, 1));
        let old = abx(&provider());
        dev.put_file(SSAID_PATH, &old, 1);
        dev.fail_next_xml2abx();
        let journal = Journal::new(tmp.path());
        let ids = vec![id(E2E, "0123456789abcdef")];
        assert!(
            restore(
                &dev,
                &journal,
                &ids,
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::ZERO,
                &mut || {}
            )
            .is_err()
        );
        assert!(dev.framework_running());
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

    /// The worst moment to pull the cable: the framework is stopped, the screen is black.
    #[test]
    fn a_cable_pulled_while_the_framework_is_stopped_is_waited_for() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.install_app(FakeApp::new(E2E, 1));
        dev.put_file(SSAID_PATH, &abx(&provider()), 1);
        dev.disconnect_on("start", 1);
        let journal = Journal::new(tmp.path());
        let ids = vec![id(E2E, "0123456789abcdef")];
        restore(
            &dev,
            &journal,
            &ids,
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::ZERO,
            &mut || {},
        )
        .unwrap();
        assert!(dev.framework_running());
        assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_phone_that_stays_away_is_started_by_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.install_app(FakeApp::new(E2E, 1));
        dev.put_file(SSAID_PATH, &abx(&provider()), 1);
        dev.disconnect_on("start", 1);
        dev.stay_gone();
        let journal = Journal::new(tmp.path());
        let ids = vec![id(E2E, "0123456789abcdef")];
        let err = restore(
            &dev,
            &journal,
            &ids,
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::ZERO,
            &mut || {},
        )
        .unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err}");
        assert_eq!(journal.pending(&dev.info().serial).unwrap().len(), 1);
        assert!(!dev.framework_running());
        dev.come_back();
        crate::journal::recover(&dev, &journal).unwrap();
        assert!(dev.framework_running());
    }

    #[test]
    fn nothing_to_set_means_no_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.put_file(SSAID_PATH, b"<settings version=\"-1\" />", 1);
        let ids = vec![id("com.not.here", "1")];
        let st = restore(
            &dev,
            &Journal::new(tmp.path()),
            &ids,
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::ZERO,
            &mut || {},
        )
        .unwrap();
        assert_eq!(
            (st.restored, st.not_installed),
            (0, vec!["com.not.here".to_string()])
        );
        assert!(!dev.log().iter().any(|c| c == "stop"));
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
        restore(
            &dev,
            &Journal::new(tmp.path()),
            &ids,
            Duration::from_millis(300),
            Duration::from_secs(1),
            Duration::ZERO,
            &mut || {},
        )
        .unwrap();
        assert_eq!(dev.app(E2E).unwrap().granted, vec![CAMERA.to_string()]);
    }

    /// After `start` the package manager answers a moment before the settings provider is
    /// installed; until then `dumpsys package` prints only an exception and settings
    /// cannot be read or put back (API 37 emulator, 2026-12-22; much longer on CI).
    #[test]
    fn the_framework_is_back_only_when_settings_answer_too() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.settings_late_after_start(3);
        dev.run(&Cmd::new("stop").root()).unwrap();
        dev.run(&Cmd::new("start").root()).unwrap();
        wait_for_framework(&dev, Duration::from_secs(5)).unwrap();
        let get = Cmd::new("settings").args(["get", "global", "device_provisioned"]);
        assert_eq!(dev.run(&get).unwrap().code, 0, "{:?}", dev.log());
    }

    #[test]
    fn a_framework_that_does_not_come_back_is_an_error() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.run(&Cmd::new("stop").root()).unwrap();
        let err = wait_for_framework(&dev, Duration::from_millis(50))
            .unwrap_err()
            .to_string();
        assert!(err.contains("restart the phone"), "{err}");
    }
}
