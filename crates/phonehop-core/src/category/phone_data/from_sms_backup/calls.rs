//! Calls: `<call number="…" date="…" …/>`.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::converted::left_out;
use crate::category::phone_data::from_sms_backup::{Judged, Known, address, key, millis};
use crate::category::phone_data::text_files::TextFiles;
use crate::category::phone_data::{Copied, Count, keys};
use crate::format::part_writer::PartSeriesWriter;
use crate::sms_backup::records::Attributes;

/// Android's words for whether a call has a number to show.
const SHOWN: i64 = 1;
const UNKNOWN: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Why {
    WithoutDate,
    NoNumber,
}

/// The number, and whether it is shown. An old Android wrote a word for a hidden caller into the
/// number itself.
fn number(call: &Attributes) -> (&str, i64) {
    let shown = call.number("presentation");
    match call.text("number").and_then(address) {
        Some("-1") => ("", UNKNOWN),
        Some("-2") => ("", 2),
        Some("-3") => ("", 4),
        Some(number) => (number, shown.unwrap_or(SHOWN)),
        None => ("", shown.filter(|s| *s != SHOWN).unwrap_or(UNKNOWN)),
    }
}

pub(super) fn who(call: &Attributes) -> &str {
    number(call).0
}

/// Whether something stands there that is too long for a number.
fn has_no_number(call: &Attributes) -> bool {
    let raw = call.text("number").unwrap_or_default();
    call.is_too_long("number") || (!raw.trim().is_empty() && address(raw).is_none())
}

pub(super) fn judge(call: &Attributes, known: &mut Known) -> Judged<Why> {
    let field = |name| call.text(name).unwrap_or_default().as_bytes();
    let end = keys::number(who(call));
    known.name(Some(number(call).0), call.text("contact_name"));
    let why = if millis(call.number("date")).is_none() || call.number("type").is_none() {
        Some(Why::WithoutDate)
    } else {
        has_no_number(call).then_some(Why::NoNumber)
    };
    Judged {
        key: key(
            "call",
            &[
                field("date"),
                field("type"),
                end.as_bytes(),
                field("duration"),
            ],
        ),
        why,
        bytes: 0,
        picture: false,
        files_left: [0; 3],
    }
}

pub(super) fn notes(left: &BTreeMap<Why, u64>) -> Vec<String> {
    let note = |(why, n): (&Why, &u64)| {
        let why = match why {
            Why::WithoutDate => "without a date or a type",
            Why::NoNumber => "with a number that is too long to be one",
        };
        left_out(*n, ["call", "calls"], why)
    };
    left.iter().filter_map(note).collect()
}

fn row(call: &Attributes) -> Value {
    let (number, shown) = number(call);
    let mut row = json!({
        "number": number,
        "date": call.number("date"),
        "duration": call.number("duration").unwrap_or(0).max(0),
        "type": call.number("type"),
        "presentation": shown,
        "is_read": 1,
    });
    for column in [
        "post_dial_digits",
        "subscription_id",
        "subscription_component_name",
    ] {
        if let Some(text) = call.text(column) {
            row[column] = text.into();
        }
    }
    row
}

pub(super) struct Writer<'a, 'b> {
    w: &'a mut PartSeriesWriter,
    count: &'a mut Count<'b>,
    files: TextFiles,
    copied: Copied,
}

impl<'a, 'b> Writer<'a, 'b> {
    pub(super) fn new(w: &'a mut PartSeriesWriter, count: &'a mut Count<'b>) -> Self {
        Writer {
            w,
            count,
            files: TextFiles::new("calls", "jsonl"),
            copied: Copied::default(),
        }
    }

    pub(super) fn add(&mut self, call: &Attributes) -> Result<()> {
        self.files.push(self.w, &format!("{}\n", row(call)))?;
        self.copied.count += 1;
        (self.count)(self.copied.count);
        Ok(())
    }

    pub(super) fn end(mut self, left: Vec<String>) -> Result<Copied> {
        self.files.finish(self.w)?;
        self.copied.warnings = left;
        Ok(self.copied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::from_sms_backup::tests::{come, lines};
    use crate::sms_backup::Kind;

    /// It would look like the call of somebody who hides the number.
    #[test]
    fn a_number_that_can_be_none_costs_the_call() {
        let of = |n: usize| {
            let number = "1".repeat(n);
            let xml = format!(
                "<calls><call number='{number}' date='1' type='1' post_dial_digits='{}'/></calls>",
                "1".repeat(1001)
            );
            come(Kind::Calls, &[("calls.xml", &xml)]).1
        };
        assert_eq!((of(320).count, of(320).warnings.len()), (1, 0));
        for n in [321, 1001] {
            assert_eq!(of(n).count, 0);
            assert_eq!(
                of(n).warnings,
                ["left out: 1 call with a number that is too long to be one"]
            );
        }
    }

    #[test]
    fn calls_as_android_keeps_them() {
        let xml = r#"<calls count="8">
            <call number="+491701234567" duration="61" date="1767229200123" type="1" presentation="1" subscription_id="89490" subscription_component_name="com.android.phone/x" post_dial_digits=",12" readable_date="x" contact_name="Ada" />
            <call number="-2" duration="0" date="1767229200124" type="3" presentation="1" contact_name="(Unknown)" />
            <call number="" duration="0" date="1767229200125" type="3" presentation="2" />
            <call number="null" duration="null" date="1767229200126" type="5" />
            <call number="110" duration="-5" date="1767229200127" type="2" presentation="null" />
            <call number="110" duration="5" date="null" type="2" />
            <call number="110" duration="5" date="1767229200128" />
            <call number="110" duration="-5" date="1767229200127" type="2" presentation="1" />
        </calls>"#;
        let (survey, copied, written) = come(Kind::Calls, &[("calls.xml", xml)]);
        let calls = lines(&written);
        let short = |c: &Value| {
            format!(
                "{} {} {} {}",
                c["type"], c["duration"], c["presentation"], c["number"]
            )
        };
        let all: Vec<String> = calls.iter().map(short).collect();
        assert_eq!(
            all,
            [
                "1 61 1 \"+491701234567\"",
                "3 0 2 \"\"",
                "3 0 2 \"\"",
                "5 0 3 \"\"",
                "2 0 1 \"110\""
            ]
        );
        assert_eq!(calls[0]["date"], 1_767_229_200_123_i64);
        assert_eq!(calls[0]["post_dial_digits"], ",12");
        assert_eq!(calls[0]["subscription_id"], "89490");
        assert_eq!(
            copied.warnings,
            ["left out: 2 calls without a date or a type"]
        );
        assert_eq!(
            survey.again(Kind::Calls),
            Some("1 call that the files have more than once came once")
        );
        assert_eq!(survey.names().who("0170 1234567"), "Ada");
    }
}
