//! Contacts, call history, calendar and messages, through phonehop's helper.

use serde_json::Value;

use crate::category::phone_data::helper::{Answer, Helper};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{PartSeriesWriter, append_json_entry};
use crate::model::category::CategoryId;
use crate::{Error, Result};

pub mod calendar;
pub mod calls;
pub mod contacts;
mod converted;
pub mod count;
pub mod export;
pub mod from_iphone;
pub mod from_sms_backup;
pub mod helper;
mod ical;
mod keys;
pub mod messages;
mod people;
mod text_files;
mod vcard;

/// The columns of one row of a content provider.
pub type Row = serde_json::Map<String, Value>;

/// Told how many entries are done.
pub type Count<'a> = dyn FnMut(u64) + 'a;

/// What a backup of one kind copied.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Copied {
    pub count: u64,
    /// Contacts or events of an account, such as Google's.
    pub in_accounts: u64,
    /// How many of the messages are MMS.
    pub picture_messages: Option<u64>,
    pub warnings: Vec<String>,
}

/// What a restore of one kind did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Restored {
    pub added: u64,
    pub already: u64,
    /// Left for the account that they belong to.
    pub in_accounts: u64,
    pub failed: u64,
    /// The phone's first reasons for the failed ones.
    pub why: Vec<String>,
    pub notes: Vec<String>,
}

impl Restored {
    /// `sent` entries went to the helper, and this is its answer. What it does not count as
    /// written failed, also when Android said nothing.
    fn answered(mut self, sent: u64, answer: Answer) -> Self {
        self.added = answer.written.min(sent);
        self.failed = sent - self.added;
        self.why = answer.why;
        self
    }
}

/// Puts everything of one kind into its series.
pub fn backup(
    kind: CategoryId,
    helper: &Helper,
    w: &mut PartSeriesWriter,
    count: &mut Count,
) -> Result<Copied> {
    match kind {
        CategoryId::Contacts => contacts::backup(helper, w, count),
        CategoryId::Calls => calls::backup(helper, w, count),
        CategoryId::Calendar => calendar::backup(helper, w, count),
        CategoryId::Messages => messages::backup(helper, w, count),
        other => Err(not_ours(other)),
    }
}

/// Adds what the phone does not have yet. `to_google`: see `contacts::restore`.
pub fn restore(
    kind: CategoryId,
    helper: &Helper,
    series: &SeriesReader,
    to_google: bool,
    count: &mut Count,
) -> Result<Restored> {
    match kind {
        CategoryId::Contacts => contacts::restore(helper, series, to_google, count),
        CategoryId::Calls => calls::restore(helper, series, count),
        CategoryId::Calendar => calendar::restore(helper, series, count),
        CategoryId::Messages => messages::restore(helper, series, count),
        other => Err(not_ours(other)),
    }
}

fn not_ours(kind: CategoryId) -> Error {
    Error::Usage(format!("{} does not go through the helper", kind.id()))
}

/// A column as text; empty when it is not there.
fn text(row: &Row, column: &str) -> String {
    match row.get(column) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

/// A column as a number, also when Android keeps it as text; 0 when it is not there.
fn number(row: &Row, column: &str) -> i64 {
    text(row, column).parse().unwrap_or(0)
}

/// Only these columns of a row. What phonehop does not know stays on the phone.
fn keep(row: &Value, columns: &[&str]) -> Row {
    let row = row.as_object().into_iter().flatten();
    row.filter(|(k, v)| columns.contains(&k.as_str()) && !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The columns of a SIM that a later phonehop needs to give calls and messages their SIM back.
const SIM: &[&str] = &[
    "_id",
    "icc_id",
    "sim_id",
    "display_name",
    "carrier_name",
    "number",
    "mcc",
    "mnc",
];

/// The phone's SIMs, recorded beside its calls and messages. A restore gives none of these a SIM
/// yet. It and an export take the owner's numbers from them (`people::Reading`).
#[derive(Default)]
struct Sims {
    known: Vec<Row>,
    /// The phone did not say which SIMs it has.
    unknown: bool,
}

impl Sims {
    /// Whether this line of the helper was about a SIM.
    fn take(&mut self, line: &Value) -> bool {
        match line.get("sim") {
            None => return false,
            Some(Value::Null) => self.unknown = true,
            Some(sim) => self.known.push(keep(sim, SIM)),
        }
        true
    }

    /// `sims.json`: a list, or `null` when they are unknown. A phone without a SIM has no file.
    fn write(self, w: &mut PartSeriesWriter) -> Result<()> {
        match (self.unknown, self.known.is_empty()) {
            (true, _) => append_json_entry(w, "sims.json", &Value::Null),
            (false, true) => Ok(()),
            (false, false) => append_json_entry(w, "sims.json", &self.known),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::device::Device;
    use crate::fake_phone::FakeDevice;
    use crate::format::PartInfo;
    use crate::journal::Journal;
    use crate::test_support::part_spec;

    /// A later phonehop may put a file of its own beside them. This one passes over it.
    #[test]
    fn a_file_that_a_later_version_added_is_passed_over() {
        for kind in CategoryId::PHONE_DATA {
            let tmp = tempfile::tempdir().unwrap();
            let mut w = PartSeriesWriter::new(part_spec(tmp.path(), kind.id(), kind));
            for path in [
                "later.json",
                "contacts/later.json",
                "calls/later.json",
                "calendar/later.json",
                "sms/later.json",
            ] {
                text_files::append(&mut w, path.into(), b"\xff not for us").unwrap();
            }
            let parts = w.finish().unwrap();
            let dev = FakeDevice::android(34);
            let r = put_back(&dev, tmp.path(), &parts, |h, s| {
                restore(kind, h, s, false, &mut |_| {})
            });
            assert_eq!(r.unwrap(), Restored::default(), "{kind:?}");
        }
    }

    /// Runs `job` as the engine does: phonehop leaves nothing on the phone.
    fn with_helper<T>(dev: &FakeDevice, dir: &Path, job: impl FnOnce(&Helper) -> T) -> T {
        let journal = Journal::new(dir.join("state"));
        let helper = Helper::new(dev, &journal);
        let result = job(&helper);
        helper.clean_up().unwrap();
        assert!(journal.pending(&dev.info().serial).unwrap().is_empty());
        result
    }

    /// Writes the series of `kind` into `dir`.
    pub fn back_up(
        dev: &FakeDevice,
        dir: &Path,
        kind: CategoryId,
        job: impl FnOnce(&Helper, &mut PartSeriesWriter) -> Result<Copied>,
    ) -> (Copied, Vec<PartInfo>) {
        let mut w = PartSeriesWriter::new(part_spec(dir, kind.id(), kind));
        let copied = with_helper(dev, dir, |h| job(h, &mut w)).unwrap();
        (copied, w.finish().unwrap())
    }

    pub fn put_back(
        dev: &FakeDevice,
        dir: &Path,
        parts: &[PartInfo],
        job: impl FnOnce(&Helper, &SeriesReader) -> Result<Restored>,
    ) -> Result<Restored> {
        with_helper(dev, dir, |h| job(h, &SeriesReader::new(dir, parts, None)))
    }
}
