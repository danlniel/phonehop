//! Contacts, call history, calendar and messages, through phonehop's helper (spec §9).

use serde_json::Value;

use crate::category::phone_data::helper::Answer;

mod base64;
pub mod contacts;
pub mod helper;
mod keys;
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

/// A column as text; empty when it is not there.
fn text(row: &Row, column: &str) -> String {
    match row.get(column) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

/// Only these columns of a row. What phonehop does not know stays on the phone.
fn keep(row: &Value, columns: &[&str]) -> Row {
    let row = row.as_object().into_iter().flatten();
    row.filter(|(k, v)| columns.contains(&k.as_str()) && !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}
