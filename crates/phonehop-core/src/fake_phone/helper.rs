//! The fake phone's side of phonehop's helper: the wire format of `helper/`, in memory.

use std::collections::BTreeMap;
use std::io::{BufRead, Cursor, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::FakeDevice;
use crate::category::phone_data::count::{CALLS, CONTACTS, DEFAULT_ACCOUNT, EVENTS, MMS, SMS};
use crate::category::phone_data::helper::START;
use crate::device::helper_process::PROCESS;
use crate::device::{CmdOutput, SinkStream, SourceStream};
use crate::{Error, Result};

/// What the content providers hold. Each `Value` is a line of an export, or its content.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PhoneData {
    /// A contact, and its photo.
    pub contacts: Vec<(Value, Vec<u8>)>,
    /// The `row`s.
    pub calls: Vec<Value>,
    pub sms: Vec<Value>,
    /// A message, and the files of its parts. A part with `_data` and no file here is one that
    /// Android cannot read.
    pub mms: Vec<(Value, BTreeMap<usize, Vec<u8>>)>,
    /// A calendar and its events.
    pub calendars: Vec<(Value, Vec<Value>)>,
    /// `null`: the phone does not say which SIMs it has.
    pub sims: Vec<Value>,
    /// The app ops of adb's shell that somebody has set.
    pub ops: BTreeMap<String, String>,
    // How the phone behaves. Use the methods of `FakeDevice`. (`pub`, so that a test can write
    // `..PhoneData::default()`.)
    pub google_is_default: bool,
    /// What Android 11 and newer say the phone's own account is called.
    pub local_type: Option<String>,
    #[serde(skip)]
    pub syncs_no_contacts: bool,
    #[serde(skip)]
    pub refuses_ops: bool,
    #[serde(skip)]
    pub ignores_messages: bool,
    #[serde(skip)]
    pub shows_all_messages: bool,
    #[serde(skip)]
    pub lost_after: Option<u64>,
    #[serde(skip)]
    pub helper_goes_on: Option<u32>,
    #[serde(skip)]
    pub old_helper: Option<OldHelper>,
    #[serde(skip)]
    pub pipe_breaks_after: Option<usize>,
    #[serde(skip)]
    pub cut_export: bool,
    #[serde(skip)]
    pub dies: Option<String>,
}

/// The helper of a run that is gone.
#[derive(Debug, Clone, Default)]
pub struct OldHelper {
    kind: String,
    /// The lines that have arrived and are not written yet.
    rest: Vec<u8>,
    /// How many more looks find it running.
    looks: u32,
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

    /// Android shows adb's shell only messages that were received or sent. (A row of a test
    /// without a box counts as one of them.)
    fn shows(&self, row: &Value, of_box: &str) -> bool {
        let settled = row[of_box].as_u64().is_none_or(|b| b == 1 || b == 2);
        self.shows_all_messages || (settled && row["m_type"] != 130)
    }

    /// From Android 12 on, adb's shell holds the permission, and `default` goes by that.
    fn may_write_messages(&self, sdk: u32) -> bool {
        match self.op("WRITE_SMS") {
            _ if self.ignores_messages => false,
            "allow" => true,
            mode => mode == "default" && sdk >= 31,
        }
    }
}

impl FakeDevice {
    pub fn phone_data(&self) -> PhoneData {
        self.state.lock().unwrap().data.clone()
    }

    pub fn set_phone_data(&self, data: PhoneData) {
        self.state.lock().unwrap().data = data;
    }

    /// A Xiaomi phone with "USB debugging (Security settings)" off.
    pub fn refuses_app_ops(&self) {
        self.state.lock().unwrap().data.refuses_ops = true;
    }

    /// The app op can be set, and messages are not written all the same.
    pub fn ignores_messages(&self) {
        self.state.lock().unwrap().data.ignores_messages = true;
    }

    /// A phone that shows adb's shell drafts and unsent messages, too.
    pub fn shows_all_messages(&self) {
        self.state.lock().unwrap().data.shows_all_messages = true;
    }

    /// Android 16 with a Google account as the default for new contacts.
    pub fn sends_contacts_to_google(&self) {
        self.state.lock().unwrap().data.google_is_default = true;
    }

    /// A maker's Android that tells the name of the phone's own account.
    pub fn calls_its_own_account(&self, name: &str) {
        self.state.lock().unwrap().data.local_type = Some(name.into());
    }

    /// It says that nothing on it syncs contacts, as an Android 17 did right after its first start.
    pub fn syncs_no_contacts(&self) {
        self.state.lock().unwrap().data.syncs_no_contacts = true;
    }

    /// The phone is lost in the next import, after so many entries.
    pub fn lose_import_after(&self, entries: u64) {
        self.state.lock().unwrap().data.lost_after = Some(entries);
    }

    /// After `lose_import_after`, the helper goes on with what has arrived. It is done after so
    /// many looks for it, or when the next import writes, whichever comes first. `u32::MAX`: the
    /// looks do not end it.
    pub fn helper_goes_on(&self, looks: u32) {
        self.state.lock().unwrap().data.helper_goes_on = Some(looks);
    }

    /// A helper of an earlier run that has nothing left to write, for so many looks.
    pub fn old_helper_runs_for(&self, looks: u32) {
        self.state.lock().unwrap().data.old_helper = Some(OldHelper {
            looks,
            ..OldHelper::default()
        });
    }

    /// The pipe to the next import breaks after so many lines; the helper answers as if they
    /// were all.
    pub fn break_next_import_after(&self, lines: usize) {
        self.state.lock().unwrap().data.pipe_breaks_after = Some(lines);
    }

    /// The next export ends before its last line, as when old adb loses the phone.
    pub fn cut_next_export(&self) {
        self.state.lock().unwrap().data.cut_export = true;
    }

    /// The next start of the helper fails, and says this.
    pub fn helper_dies(&self, stderr: &str) {
        self.state.lock().unwrap().data.dies = Some(stderr.into());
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

/// The answers to the looks for a helper of an earlier run, and to its end.
pub(super) fn old_helper(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    let data = &mut dev.state.lock().unwrap().data;
    let found = match a {
        ["pgrep", "-f", PROCESS] => match &mut data.old_helper {
            Some(old) if old.looks > 0 => {
                old.looks -= u32::from(old.looks != u32::MAX);
                return Some(FakeDevice::out(0, "12744\n", ""));
            }
            _ => {
                data.finish_old_helper(dev.info.sdk);
                false
            }
        },
        ["pkill", "-9", "-f", PROCESS] => data.old_helper.take().is_some(),
        _ => return None,
    };
    Some(FakeDevice::out(i32::from(!found), "", ""))
}

/// `content query` for one column of the rows that `where` picks, as `phone_data::count` asks.
pub(super) fn query(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    let [
        "content",
        "query",
        "--uri",
        uri,
        "--projection",
        column,
        "--where",
        only,
    ] = a
    else {
        return None;
    };
    let st = dev.state.lock().unwrap();
    let data = &st.data;
    let mut rows = Vec::new();
    match *uri {
        CONTACTS => rows.extend(data.contacts.iter().map(|(c, _)| c.clone())),
        CALLS => rows.extend(data.calls.iter().cloned()),
        SMS => rows.extend(data.sms.iter().filter(|m| data.shows(m, "type")).cloned()),
        MMS => {
            let shown = data.mms.iter().map(|(m, _)| &m["mms"]);
            rows.extend(shown.filter(|m| data.shows(m, "msg_box")).cloned());
        }
        EVENTS => {
            for (calendar, events) in &data.calendars {
                rows.extend(events.iter().cloned().map(|mut e| {
                    e["account_type"] = calendar["account_type"].clone();
                    e
                }));
            }
        }
        _ => return None,
    }
    if st.fs.locked {
        let why = format!("Error while accessing provider:{uri}\nCould not find provider\n");
        return Some(FakeDevice::out(0, "", &why));
    }
    rows.retain(|row| picks(only, row));
    let text: String = (0..)
        .zip(&rows)
        .map(|(i, row): (u64, _)| match &row[*column] {
            Value::Null if *column == "_id" => format!("Row: {i} _id={}\n", i + 1),
            Value::Null => format!("Row: {i} {column}=NULL\n"),
            Value::String(s) => format!("Row: {i} {column}={s}\n"),
            v => format!("Row: {i} {column}={v}\n"),
        })
        .collect();
    let none = "No result found.\n".to_string();
    Some(FakeDevice::out(
        0,
        if text.is_empty() { none } else { text },
        "",
    ))
}

/// The few conditions that phonehop sends. A column that a test's row does not have fits.
fn picks(only: &str, row: &Value) -> bool {
    let is = |column: &str, wanted: &[u64]| {
        let value = row[column].as_u64();
        value.is_none_or(|v| wanted.contains(&v))
    };
    let is_not = |column: &str, not: u64| row[column] != not;
    match only {
        "deleted=0" => true,
        "type!=4" => is_not("type", 4),
        "type IN (1,2)" => is("type", &[1, 2]),
        "msg_box IN (1,2) AND m_type!=130" => is("msg_box", &[1, 2]) && is_not("m_type", 130),
        "deleted=0 AND (original_id IS NULL OR eventStatus IS NULL OR eventStatus!=2)" => {
            row["original_id"].is_null() || is_not("eventStatus", 2)
        }
        other => panic!("the fake phone does not know this condition: {other}"),
    }
}

/// Where new contacts go. An Android 17 emulator without an account answers 1 (not set); 3 is an
/// account.
pub(super) fn default_account(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    a.contains(&DEFAULT_ACCOUNT).then(|| {
        let to_google = dev.state.lock().unwrap().data.google_is_default;
        let state = if to_google { 3 } else { 1 };
        let answer = format!("Result: Bundle[{{key_default_account_state={state}}}]\n");
        FakeDevice::out(0, answer, "")
    })
}

/// What the helper is asked to do; None for another command.
struct Job {
    kind: String,
    files: bool,
    /// It ends at once, and says this.
    dies: Option<String>,
}

fn job(dev: &FakeDevice, a: &[&str], what: &str) -> Option<Job> {
    let ["sh", "-c", script, "sh", dex, asked, kind, rest @ ..] = a else {
        return None;
    };
    if *script != START || *asked != what {
        return None;
    }
    let there = dev.exists(dex);
    if there && dev.info.sdk == 28 {
        // Android 9 keeps a compiled copy beside the file (seen in CI, 2026-12-26).
        let (folder, file) = dex.rsplit_once('/').unwrap();
        let name = file.trim_end_matches(".dex");
        for ending in ["odex", "vdex"] {
            dev.put_file(&format!("{folder}/oat/arm64/{name}.{ending}"), b"code", 1);
        }
    }
    let mut st = dev.state.lock().unwrap();
    let dies = if !there {
        Some("java.lang.ClassNotFoundException: org.phonehop.helper.Main\n".into())
    } else if st.fs.locked {
        Some(format!(
            "IllegalStateException: no access to provider {kind}\n"
        ))
    } else {
        st.data.dies.take()
    };
    Some(Job {
        kind: kind.to_string(),
        files: !rest.contains(&"no-files"),
        dies,
    })
}

struct Exported {
    data: Cursor<Vec<u8>>,
    end: CmdOutput,
}

impl Read for Exported {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.data.read(buf)
    }
}

impl SourceStream for Exported {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        Ok(self.end)
    }
    fn abandon(self: Box<Self>) -> Result<CmdOutput> {
        self.finish()
    }
}

/// The lines of an export.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn line(&mut self, v: &Value) {
        self.0.extend(serde_json::to_vec(v).unwrap());
        self.0.push(b'\n');
    }

    fn line_with(&mut self, v: &Value, bytes: &[u8]) {
        let mut v = v.clone();
        v["bytes"] = bytes.len().into();
        self.line(&v);
        self.0.extend_from_slice(bytes);
    }
}

pub(super) fn read_stream(dev: &FakeDevice, a: &[&str]) -> Option<Box<dyn SourceStream>> {
    let Job { kind, files, dies } = job(dev, a, "export")?;
    if let Some(why) = dies {
        return Some(Box::new(Exported {
            data: Cursor::default(),
            end: FakeDevice::out(1, "", &why),
        }));
    }
    let data = &mut dev.state.lock().unwrap().data;
    let mut out = Out::default();
    if matches!(kind.as_str(), "calls" | "messages") {
        for sim in &data.sims {
            out.line(&json!({"sim": sim}));
        }
    }
    match kind.as_str() {
        "contacts" => {
            // `getLocalAccountType` is there since Android 11.
            let own = data.local_type.as_ref().filter(|_| dev.info.sdk >= 30);
            let says = |names: &[&str]| match data.syncs_no_contacts {
                true => json!([]),
                false => json!(names),
            };
            out.line(&json!({"about": {
                "local_type": own,
                "synced": says(&["com.google", "com.whatsapp", "com.xiaomi"]),
                "copies": says(&["com.whatsapp"]),
            }}));
            for (contact, photo) in &data.contacts {
                match files && !photo.is_empty() {
                    true => out.line_with(contact, photo),
                    false => out.line(contact),
                }
            }
        }
        "calls" => {
            for row in &data.calls {
                out.line(&json!({"row": row}));
            }
        }
        "messages" => {
            for row in data.sms.iter().filter(|m| data.shows(m, "type")) {
                out.line(&json!({"sms": row}));
            }
            for (message, parts) in &data.mms {
                if !data.shows(&message["mms"], "msg_box") {
                    continue;
                }
                let mut message = message.clone();
                let rows = message["parts"].as_array().cloned().unwrap_or_default();
                let with_file = |i: &usize| files && rows[*i].get("_data").is_some();
                let with_file: Vec<usize> = (0..rows.len()).filter(with_file).collect();
                message["files"] = with_file.len().into();
                out.line(&message);
                for i in with_file {
                    match parts.get(&i) {
                        Some(file) => out.line_with(&json!({"part": i}), file),
                        None => out.line(&json!({"part": i, "error": "FileNotFoundException"})),
                    }
                }
            }
        }
        _ => {
            for (calendar, events) in &data.calendars {
                out.line(&json!({"calendar": calendar}));
                for event in events {
                    out.line(&json!({"event": event}));
                }
            }
        }
    }
    if !std::mem::take(&mut data.cut_export) {
        out.line(&json!({"end": {"count": 0}}));
    }
    Some(Box::new(Exported {
        data: Cursor::new(out.0),
        end: FakeDevice::out(0, "", ""),
    }))
}

struct Imported {
    dev: FakeDevice,
    job: Job,
    buf: Vec<u8>,
    /// How many lines `buf` has.
    lines: usize,
    /// See `FakeDevice::break_next_import_after`.
    breaks_after: Option<usize>,
}

impl Write for Imported {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.job.dies.is_some() || self.breaks_after == Some(self.lines) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.buf.extend_from_slice(b);
        self.lines += b.iter().filter(|b| **b == b'\n').count();
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn write_stream(dev: &FakeDevice, a: &[&str]) -> Option<Box<dyn SinkStream>> {
    Some(Box::new(Imported {
        dev: dev.clone(),
        job: job(dev, a, "import")?,
        buf: Vec::new(),
        lines: 0,
        breaks_after: dev.state.lock().unwrap().data.pipe_breaks_after.take(),
    }))
}

impl SinkStream for Imported {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        let Imported { dev, job, buf, .. } = *self;
        if let Some(why) = job.dies {
            return Ok(FakeDevice::out(1, "", &why));
        }
        let data = &mut dev.state.lock().unwrap().data;
        // Both write at the same time, and this one has looked at the phone already.
        data.finish_old_helper(dev.info.sdk);
        let mut from = Cursor::new(buf);
        let Some(mut done) = data.write(&job.kind, &mut from, dev.info.sdk) else {
            if let Some(looks) = data.helper_goes_on.take() {
                let mut rest = Vec::new();
                from.read_to_end(&mut rest).unwrap();
                let kind = job.kind;
                data.old_helper = Some(OldHelper { kind, rest, looks });
            }
            return Err(Error::DeviceGone(dev.info.serial.clone()));
        };
        done.why.truncate(5);
        let end = json!({"end": {
            "written": done.written,
            "failed": done.failed,
            "why": done.why,
            "without_photo": done.without_photo,
        }});
        Ok(FakeDevice::out(0, format!("{end}\n"), ""))
    }
}

/// What an import did, as its last line says it.
#[derive(Default)]
struct Done {
    written: u64,
    failed: u64,
    why: Vec<&'static str>,
    without_photo: u64,
}

impl PhoneData {
    fn finish_old_helper(&mut self, sdk: u32) {
        if let Some(old) = self.old_helper.take() {
            self.write(&old.kind, &mut Cursor::new(old.rest), sdk);
        }
    }

    /// Writes the lines of an import. None: the phone is lost, and `from` is at the first entry
    /// that is not written.
    fn write(&mut self, kind: &str, from: &mut Cursor<Vec<u8>>, sdk: u32) -> Option<Done> {
        let mut done = Done::default();
        let mut account = Value::Null;
        let mut calendar = 0;
        loop {
            let at = from.position();
            let Some(line) = next_line(from) else {
                return Some(done);
            };
            if let Some(name) = line.get("account") {
                account = match name == "phone" {
                    true => Value::Null,
                    false => json!("com.google"),
                };
                continue;
            }
            if let Some(c) = line.get("calendar") {
                calendar = local_calendar(self, c);
                continue;
            }
            if self.lost_after.take_if(|n| *n == done.written).is_some() {
                from.set_position(at);
                return None;
            }
            let result = match kind {
                "contacts" => add_contact(self, from, &line, &account).map(|whole| {
                    done.without_photo += u64::from(!whole);
                }),
                "calls" => {
                    self.calls.push(line["row"].clone());
                    Ok(())
                }
                "messages" if line.get("sms").is_some() => {
                    if !self.may_write_messages(sdk) {
                        continue; // Android says "done" and writes nothing
                    }
                    let row = line["sms"].clone();
                    let body = row["body"].as_str().unwrap_or_default();
                    if 2 * body.encode_utf16().count() > ONE_CALL {
                        continue; // it does not get through, and Android says nothing
                    }
                    let seen = self.shows(&row, "type");
                    self.sms.push(row);
                    if !seen {
                        continue; // written, and the helper counts what it can see
                    }
                    Ok(())
                }
                "messages" => add_mms(self, from, line, sdk),
                _ => add_event(&mut self.calendars[calendar].1, &line["event"]),
            };
            match result {
                Ok(()) => done.written += 1,
                Err(reason) => {
                    done.failed += 1;
                    done.why.push(reason);
                }
            }
        }
    }
}

type Added = std::result::Result<(), &'static str>;

/// The most that Android takes in one call.
const ONE_CALL: usize = 1_000_000;

/// Returns whether its photo is there, too. The helper makes a large one smaller, if it is a
/// picture.
fn add_contact(
    data: &mut PhoneData,
    from: &mut Cursor<Vec<u8>>,
    line: &Value,
    account: &Value,
) -> std::result::Result<bool, &'static str> {
    let mut photo = bytes_of(from, line);
    // Android 16 refuses local contacts when Google is the default.
    if data.google_is_default && account.is_null() {
        return Err("refused");
    }
    let contact = json!({
        "account_type": account,
        "starred": line["starred"],
        "groups": line["groups"],
        "data": line["data"],
    });
    if photo.len() > ONE_CALL {
        photo.truncate(if photo.starts_with(b"\xff\xd8") {
            1000
        } else {
            0
        });
    }
    let whole = line["bytes"].is_null() || !photo.is_empty();
    data.contacts.push((contact, photo));
    Ok(whole)
}

fn add_mms(data: &mut PhoneData, from: &mut Cursor<Vec<u8>>, mut line: Value, sdk: u32) -> Added {
    let (mut files, mut only_text, mut long_name) = (BTreeMap::new(), false, false);
    for _ in 0..line["files"].as_u64().unwrap_or(0) {
        let part = next_line(from).expect("a part");
        let index = part["part"].as_u64().unwrap() as usize;
        files.insert(index, bytes_of(from, &part));
        if let Some(row) = line["parts"].get_mut(index) {
            only_text |= row["ct"] == "text/plain" || row["ct"] == "application/smil";
            // Android calls the file `PART_<milliseconds>_<name>`.
            long_name |= row["cl"].as_str().is_some_and(|name| 19 + name.len() > 255);
            row["_data"] = json!("/data/app_parts/x");
        }
    }
    if !data.may_write_messages(sdk) {
        return Err("FileNotFoundException: App op not allowed");
    }
    // Android's `MmsProvider` keeps these two in the row and makes no file for them (its source
    // for Android 10 and 14, and the main branch).
    if only_text {
        return Err("FileNotFoundException: Column _data not found.");
    }
    if long_name {
        return Err("IllegalStateException: Unable to create new partFile");
    }
    if line["thread"] == json!([]) {
        return Err("IllegalArgumentException: Unable to find or allocate a thread ID.");
    }
    data.mms.push((line, files));
    Ok(())
}

/// Writes an event as an export gives it. An exception is tied to its event by the event's UID.
fn add_event(events: &mut Vec<Value>, event: &Value) -> Added {
    let mut row = event["columns"].clone();
    // The helper fills these in itself, as the calendar's sync adapter.
    for own in ["_sync_id", "original_sync_id", "original_id", "dirty"] {
        assert!(row.get(own).is_none(), "{own} is not phonehop's to send");
    }
    let of = |e: &&Value| e.get("instance").is_none() && e["uid2445"] == event["uid"];
    if event.get("instance").is_some() {
        let Some(parent) = events.iter().rfind(of) else {
            return Err("IllegalStateException: the repeated event of an exception is missing");
        };
        row["original_id"] = parent["_id"].clone();
    }
    row["_id"] = json!(events.len() + 1);
    row["uid2445"] = event["uid"].clone();
    row["guests"] = json!([]);
    for key in ["start", "end", "instance", "reminders"] {
        if let Some(value) = event.get(key) {
            row[key] = value.clone();
        }
    }
    events.push(row);
    Ok(())
}

/// None at the end of the input, also when the last line was cut.
fn next_line(from: &mut Cursor<Vec<u8>>) -> Option<Value> {
    let mut line = Vec::new();
    from.read_until(b'\n', &mut line).unwrap();
    line.ends_with(b"\n")
        .then(|| serde_json::from_slice(&line).unwrap())
}

fn bytes_of(from: &mut Cursor<Vec<u8>>, line: &Value) -> Vec<u8> {
    let mut bytes = vec![0; line["bytes"].as_u64().unwrap_or(0) as usize];
    from.read_exact(&mut bytes).unwrap();
    bytes
}

/// The phone's own calendar with this name, or a new one.
fn local_calendar(data: &mut PhoneData, c: &Value) -> usize {
    let same = |(k, _): &(Value, Vec<Value>)| {
        k["account_type"] == "LOCAL" && k["calendar_displayName"] == c["calendar_displayName"]
    };
    data.calendars.iter().position(same).unwrap_or_else(|| {
        let mut c = c.clone();
        c["account_type"] = json!("LOCAL");
        data.calendars.push((c, Vec::new()));
        data.calendars.len() - 1
    })
}
