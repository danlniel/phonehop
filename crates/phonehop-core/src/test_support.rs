//! Test data and builders for unit tests.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Result;
use crate::category::device_id::SSAID_PATH;
use crate::category::phone_data::Copied;
use crate::category::wifi::STORE_NEW;
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::{BackupJob, RestoreJob, run_backup};
use crate::fake_phone::{FakeApp, FakeDevice, PhoneData};
use crate::format::Password;
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter, PartSpec};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::phone::{DeviceInfo, RootMode};

/// What an Android 17 emulator answered, from `tests/fixtures/api37`.
pub fn fixture(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/api37")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// What an Android 17 emulator answered to phonehop's commands for contacts, messages, calls and
/// calendar.
pub fn helper_fixture(name: &str) -> String {
    fixture(&format!("../helper/api37/{name}"))
}

/// The storage of a phone that has lost its `Android` folder, or has not made it yet.
pub fn without_android(dev: FakeDevice) -> FakeDevice {
    let android = format!("{R}/Android");
    dev.run(&Cmd::new("rm").args(["-rf", &android])).unwrap();
    assert!(!dev.exists(&android));
    dev
}

/// A phone without root, for tests that only need its data.
pub fn device_info(model: &str) -> DeviceInfo {
    DeviceInfo {
        serial: "S".into(),
        model: model.into(),
        manufacturer: "Google".into(),
        android_release: "14".into(),
        sdk: 34,
        abi: "arm64-v8a".into(),
        root: RootMode::None,
    }
}

/// How a test writes a part series: not encrypted, in one part.
pub fn part_spec(root: &Path, series: &str, category: CategoryId) -> PartSpec {
    PartSpec {
        root: root.into(),
        series: series.into(),
        category,
        level: 3,
        split_bytes: DEFAULT_SPLIT_BYTES,
        password: None,
        work_factor: None,
    }
}

/// The files of a series, each with its name.
pub type Written = Vec<(String, Vec<u8>)>;

/// What `copy` puts into a series of `kind`, file by file.
pub fn written_by(
    kind: CategoryId,
    copy: impl FnOnce(&mut PartSeriesWriter) -> Result<Copied>,
) -> Result<(Copied, Written)> {
    let tmp = tempfile::tempdir()?;
    let mut w = PartSeriesWriter::new(part_spec(tmp.path(), kind.id(), kind));
    let copied = copy(&mut w)?;
    let parts = w.finish()?;
    let series = SeriesReader::new(tmp.path(), &parts, None);
    let mut files = Vec::new();
    for part in &parts {
        for entry in series.open(part)?.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_string_lossy().into_owned();
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            files.push((path, data));
        }
    }
    Ok((copied, files))
}

/// A phone with one photo and one download.
pub fn source_phone() -> FakeDevice {
    let d = FakeDevice::android(34);
    d.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
    d.put_file(
        &format!("{R}/Download/doc.pdf"),
        &[7u8; 3000],
        1_600_000_001,
    );
    d
}

pub fn job<'a>(dev: &'a FakeDevice, dest: &Path) -> BackupJob<'a> {
    let mut j = BackupJob::new(dev, dest.to_path_buf());
    j.free_space = |_| Ok(u64::MAX);
    j.space_reserve = 64 * 1024;
    j.reconnect_timeout = Duration::from_millis(10);
    j.now = 1_577_934_245;
    j.journal = crate::journal::Journal::new(dest.join(".state"));
    j
}

pub fn backup_of(dev: &FakeDevice, dest: &Path, pw: Option<&str>) -> PathBuf {
    let mut j = job(dev, dest);
    j.password = pw.map(Password::new);
    j.work_factor = Some(10);
    run_backup(j, &mut |_: &Event| {}).unwrap().0
}

pub fn restore_job<'a>(dev: &'a FakeDevice, backup: &Path, pw: Option<&str>) -> RestoreJob<'a> {
    let mut j = RestoreJob::new(dev, backup.to_path_buf());
    j.password = pw.map(Password::new);
    j.reconnect_timeout = Duration::from_millis(10);
    j.journal = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
    j
}

pub fn camera_phone(files: &[(&str, usize)]) -> FakeDevice {
    let d = FakeDevice::android(34);
    for (i, (name, len)) in files.iter().enumerate() {
        d.put_file(
            &format!("{R}/DCIM/Camera/{name}"),
            &vec![i as u8; *len],
            1_600_000_000 + i as u64,
        );
    }
    d
}

pub const CHAT: &str = "com.example.chat";
pub const CAMERA: &str = "android.permission.CAMERA";
pub const WIFI_XML: &str = "<WifiConfigStoreData><NetworkList><Network><WifiConfiguration><string name=\"ConfigKey\">&quot;Home&quot;WPA_PSK</string><string name=\"SSID\">&quot;Home&quot;</string><string name=\"PreSharedKey\">&quot;homepass1&quot;</string></WifiConfiguration></Network></NetworkList></WifiConfigStoreData>";
pub const SSAID_XML: &str = "<settings version=\"-1\">\n<setting id=\"1\" name=\"10102\" value=\"abcdef0123456789\" package=\"com.example.chat\" defaultValue=\"abcdef0123456789\" defaultSysSet=\"false\" tag=\"null\" />\n</settings>\n";

/// Installed from the store, with one split and one granted permission.
pub fn chat() -> FakeApp {
    FakeApp::new(CHAT, 7)
        .with_split("config.de")
        .granted_now(&[CAMERA])
        .from_store("com.android.vending")
}

pub fn store() -> FakeApp {
    let mut s = FakeApp::new("com.android.vending", 1);
    s.system = true;
    s
}

/// A rooted phone with photos, one store app, its data, a Wi-Fi network and its ID.
pub fn app_phone() -> FakeDevice {
    let d = source_phone().with_root(RootMode::Adbd);
    d.install_app(store());
    d.install_app(chat());
    d.put_file(
        &format!("/data/data/{CHAT}/files/hello.txt"),
        b"hello",
        1_600_000_000,
    );
    d.put_file(STORE_NEW, WIFI_XML.as_bytes(), 1);
    d.put_file(SSAID_PATH, SSAID_XML.as_bytes(), 1);
    d
}

pub const EVERYTHING: [CategoryId; 7] = [
    CategoryId::Photos,
    CategoryId::Files,
    CategoryId::Apps,
    CategoryId::Permissions,
    CategoryId::AppData,
    CategoryId::Wifi,
    CategoryId::DeviceId,
];

pub fn full_backup(dir: &Path) -> PathBuf {
    let dev = app_phone();
    let mut j = job(&dev, dir);
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(EVERYTHING.to_vec());
    run_backup(j, &mut |_: &Event| {}).unwrap().0
}

pub fn rooted_target() -> FakeDevice {
    let t = FakeDevice::android(35)
        .with_serial("NEW01")
        .with_root(RootMode::Adbd);
    t.install_app(store());
    t.install_app(FakeApp::new("org.other.app", 1));
    t.put_file(SSAID_PATH, b"<settings version=\"-1\">\n</settings>\n", 1);
    t
}

pub fn confirmed<'a>(target: &'a FakeDevice, backup: &Path) -> RestoreJob<'a> {
    let mut j = restore_job(target, backup, Some("pw"));
    j.only = Some(EVERYTHING.to_vec());
    j.confirm_app_data = Some(true);
    j.confirm_device_id = Some(true);
    j.framework_timeout = Duration::from_secs(1);
    j.framework_settle = Duration::ZERO;
    j.wifi_save_timeout = Duration::from_secs(1);
    j
}

/// A backup of chat's APKs in `dir`, and the restore of it to `target`.
pub fn apps_restore<'a>(dir: &Path, target: &'a FakeDevice) -> RestoreJob<'a> {
    let dev = app_phone();
    let mut j = job(&dev, dir);
    j.only = Some(vec![CategoryId::Apps]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let mut j = restore_job(target, &backup, None);
    j.only = Some(vec![CategoryId::Apps]);
    j
}

/// An Android 14 phone with two contacts of its own and one of Google's, two calls, a calendar,
/// three SMS and a picture message.
pub fn people_phone() -> FakeDevice {
    let contact = |name: &str, number: &str, account: Value| {
        let kind = |k: &str| format!("vnd.android.cursor.item/{k}");
        let rows = json!([
            {"mimetype": kind("name"), "data1": name, "data2": name},
            {"mimetype": kind("phone_v2"), "data1": number, "data2": 2},
        ]);
        let line = json!({"account_type": account, "starred": 0, "groups": [], "data": rows});
        (line, b"jpeg".to_vec())
    };
    let call = |date: u64, kind: u64| json!({"number": "+491705551234", "date": date, "duration": 60, "type": kind});
    let sms = |date: u64, kind: u64, body: &str| json!({"address": "+491705551234", "date": date, "type": kind, "read": 1, "body": body});
    let picture = json!({
        "mms": {"date": 20, "msg_box": 1, "m_type": 132, "m_id": "id-1"},
        "thread": ["+491705551234"],
        "addrs": [{"address": "+491705551234", "type": 137, "charset": 106}],
        "parts": [
            {"seq": 0, "ct": "text/plain", "text": "look"},
            {"seq": 1, "ct": "image/jpeg", "_data": "/data/x/p"},
        ],
    });
    let calendar = json!({
        "account_type": "LOCAL", "calendar_displayName": "Home",
        "calendar_color": -16744448, "calendar_timezone": "Europe/Berlin",
    });
    let day = json!({
        "_id": 1, "title": "All day", "start": {"text": "20260501"},
        "end": {"text": "20260502"}, "reminders": [15], "guests": [],
    });
    let phone = FakeDevice::android(34).with_serial("OLD01");
    phone.set_phone_data(PhoneData {
        contacts: vec![
            contact("Ada", "+491705551234", Value::Null),
            contact("Bob", "+491715559999", Value::Null),
            contact("Cem", "112", json!("com.google")),
        ],
        calls: vec![call(1000, 1), call(2000, 3)],
        sms: vec![sms(10, 1, "hello"), sms(11, 2, "hi"), sms(12, 2, "see you")],
        mms: vec![(picture, BTreeMap::from([(1, b"jpeg-1".to_vec())]))],
        calendars: vec![(calendar, vec![day])],
        ..PhoneData::default()
    });
    phone
}

/// Two people of an RCS group, and the owner of the phone.
pub const ADA: &str = "+4930555001";
pub const BO: &str = "+4930555002";
pub const OWN: &str = "+4930555999";

/// How a backup can tell the owner of `rcs_group_phone`.
#[derive(Debug, Clone, Copy)]
pub enum OwnerFrom {
    /// The phone gives the number of its SIM.
    Sim,
    /// An ordinary group of picture messages lists the owner among its receivers.
    Group,
    /// Nothing tells it.
    Nothing,
}

/// A phone with an RCS group, which Google Messages lists under the group's own name: a received
/// message with the owner among its receivers, and a sent one with the people only. With
/// `OwnerFrom::Group`, a third message, of an ordinary group of the same people.
pub fn rcs_group_phone(owner: OwnerFrom) -> FakeDevice {
    let message = |id: &str, of_box: u64, thread: &[&str], addrs: &[(&str, u64)]| {
        let addrs: Vec<Value> = addrs
            .iter()
            .map(|(who, kind)| json!({"address": who, "type": kind, "charset": 106}))
            .collect();
        let line = json!({
            "mms": {"date": 20, "msg_box": of_box, "m_type": 132, "m_id": id},
            "thread": thread, "addrs": addrs,
            "parts": [{"seq": 0, "ct": "text/plain", "text": id}],
        });
        (line, BTreeMap::new())
    };
    let group = "abc123@rcs.google.com";
    let mut mms = vec![
        message("r", 1, &[group], &[(ADA, 137), (OWN, 151), (BO, 151)]),
        message(
            "s",
            2,
            &[group],
            &[("insert-address-token", 137), (ADA, 151), (BO, 151)],
        ),
    ];
    let mut sims = Vec::new();
    match owner {
        OwnerFrom::Sim => {
            sims.push(
                json!({"_id": 1, "icc_id": "8900000000000000001", "sim_id": 0, "number": OWN}),
            );
        }
        OwnerFrom::Group => {
            mms.push(message(
                "g",
                1,
                &[ADA, BO],
                &[(BO, 137), (OWN, 151), (ADA, 151)],
            ));
        }
        OwnerFrom::Nothing => {}
    }
    let phone = FakeDevice::android(34).with_serial("OLD01");
    phone.set_phone_data(PhoneData {
        mms,
        sims,
        ..PhoneData::default()
    });
    phone
}

/// `rcs_group_phone` with its SIM, and one that was in the phone before: Bo has its number now,
/// and also writes to the phone alone. `slot`: what Android says of such a SIM, or nothing.
pub fn phone_with_a_former_sim(slot: Option<i64>) -> FakeDevice {
    let phone = rcs_group_phone(OwnerFrom::Sim);
    let mut data = phone.phone_data();
    data.sims
        .push(json!({"_id": 2, "icc_id": "8900000000000000002", "sim_id": slot, "number": BO}));
    data.sms
        .push(json!({"address": BO, "date": 1000, "type": 1, "read": 1, "body": "hi"}));
    phone.set_phone_data(data);
    phone
}
