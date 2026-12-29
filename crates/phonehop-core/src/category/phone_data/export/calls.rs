//! The call history as one page.

use std::cmp::Reverse;

use crate::Result;
use crate::category::phone_data::export::Pages;
use crate::category::phone_data::export::page::page;
use crate::category::phone_data::text_files::{each_sound_file, is_ours, read_text};
use crate::category::phone_data::{Count, Row, number, text};
use crate::export_dir::{ExportDir, Exported};
use crate::format::part_reader::SeriesReader;
use crate::html::escape;

struct Call {
    /// Seconds since 1970.
    date: i64,
    number: String,
    presentation: i64,
    kind: i64,
    seconds: i64,
}

impl Call {
    fn of(row: &Row) -> Call {
        Call {
            date: number(row, "date").div_euclid(1000),
            number: text(row, "number"),
            presentation: number(row, "presentation"),
            kind: number(row, "type"),
            seconds: number(row, "duration").max(0),
        }
    }

    fn who(&self, pages: &Pages) -> String {
        match (self.number.trim(), self.presentation) {
            ("", 2) => "Hidden number".into(),
            ("", 4) => "Pay phone".into(),
            (number, _) => pages.names.who(number),
        }
    }

    /// Android's numbers for the kinds of a call.
    fn kind(&self) -> &'static str {
        match self.kind {
            1 => "Incoming",
            2 => "Outgoing",
            3 => "Missed",
            4 => "Voicemail",
            5 => "Rejected",
            6 => "Blocked",
            7 => "Answered on another device",
            _ => "Other",
        }
    }

    fn length(&self) -> String {
        let (h, m, s) = (
            self.seconds / 3600,
            self.seconds / 60 % 60,
            self.seconds % 60,
        );
        match (h, self.seconds) {
            (_, 0) => String::new(),
            (0, _) => format!("{m}:{s:02}"),
            _ => format!("{h}:{m:02}:{s:02}"),
        }
    }

    fn row(&self, pages: &Pages) -> String {
        let who = self.who(pages);
        let mut person = format!("<bdi>{}</bdi>", escape(&who));
        if who != self.number.trim() && !self.number.trim().is_empty() {
            person.push_str(&format!(
                " <bdi class=\"note\">{}</bdi>",
                escape(&self.number)
            ));
        }
        format!(
            "<tr><td>{} {}</td><td>{person}</td><td>{}</td><td>{}</td></tr>\n",
            pages.zone.day(self.date),
            pages.zone.clock(self.date),
            self.kind(),
            self.length()
        )
    }
}

pub fn export(
    series: &SeriesReader,
    out: &mut ExportDir,
    pages: &Pages,
    count: &mut Count,
) -> Result<Exported> {
    let mut calls = Vec::new();
    let damaged = each_sound_file(series, |name, file| {
        if !is_ours(name, "calls", "jsonl") {
            return Ok(()); // sims.json
        }
        for line in read_text(file)?.lines() {
            calls.push(Call::of(&serde_json::from_str(line)?));
            count(calls.len() as u64);
        }
        Ok(())
    })?;
    calls.sort_by_key(|c| Reverse(c.date));
    let mut body = format!(
        "<h1>Calls</h1>\n<p class=\"note\">Times: {}.</p>\n<table>\n<tr><th>When</th><th>Who</th><th>Kind</th><th>Length</th></tr>\n",
        escape(pages.zone.name())
    );
    for call in &calls {
        body.push_str(&call.row(pages));
    }
    body.push_str("</table>\n");
    out.put("Calls.html", None, &mut page("Calls", &body).as_bytes())?;
    Ok(Exported {
        count: calls.len() as u64,
        damaged,
        ..Exported::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::export::Names;
    use crate::local_time::Zone;
    use serde_json::json;

    fn call(row: serde_json::Value) -> Call {
        Call::of(row.as_object().unwrap())
    }

    #[test]
    fn a_call_in_words() {
        let zone = Zone::from_rule("WIB-7");
        let names = Names::default();
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let row = |c: Call| c.row(&pages);
        assert_eq!(
            row(call(
                json!({"number": "+4930<b>", "date": 1_773_453_900_000_i64, "duration": 3725, "type": 2})
            )),
            "<tr><td>2026-03-14 09:05</td><td><bdi>+4930&lt;b&gt;</bdi></td><td>Outgoing</td><td>1:02:05</td></tr>\n"
        );
        // Android keeps numbers as text now and then.
        let missed = row(call(
            json!({"number": "", "presentation": "2", "date": "0", "type": "3"}),
        ));
        assert!(
            missed.contains("Hidden number") && missed.contains("Missed"),
            "{missed}"
        );
        assert!(missed.ends_with("<td></td></tr>\n"), "{missed}");
    }
}
