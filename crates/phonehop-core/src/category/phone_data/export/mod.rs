//! Contacts, calendar, calls and messages for other programs and for people.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::Write;

use crate::Result;
use crate::category::phone_data::text_files::{each_sound_file, is_ours, read_text};
use crate::category::phone_data::{Count, ical, not_ours, vcard};
use crate::export_dir::{ExportDir, Exported, OpenFile, safe_name};
use crate::format::part_reader::SeriesReader;
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::stop::StopFlag;

mod calls;
mod messages;
mod names;
mod page;

pub use names::Names;

/// What every page needs.
pub struct Pages<'a> {
    pub zone: &'a Zone,
    pub names: &'a Names,
}

pub fn export(
    kind: CategoryId,
    series: &SeriesReader,
    out: &mut ExportDir,
    pages: &Pages,
    count: &mut Count,
    stop: &StopFlag,
) -> Result<Exported> {
    match kind {
        CategoryId::Contacts => contacts(series, out, count),
        CategoryId::Calendar => calendars(series, out, count),
        CategoryId::Calls => calls::export(series, out, pages, count),
        CategoryId::Messages => messages::export(series, out, pages, count, stop),
        other => Err(not_ours(other)),
    }
}

/// The cards of a file, each with its lines as they are.
fn cards(file: &str) -> Vec<&str> {
    let (mut cards, mut start, mut end) = (Vec::new(), 0, 0);
    for line in file.split_inclusive('\n') {
        end += line.len();
        if line.trim_end() == "END:VCARD" {
            cards.push(&file[start..end]);
            start = end;
        }
    }
    cards
}

/// One file for each account. Signing in to it brings its contacts back, so nobody should import
/// them there a second time together with the phone's own.
fn contacts(series: &SeriesReader, out: &mut ExportDir, count: &mut Count) -> Result<Exported> {
    let mut files: BTreeMap<String, OpenFile> = BTreeMap::new();
    let mut n = 0;
    let damaged = each_sound_file(series, |name, file| {
        if !is_ours(name, "contacts", "vcf") {
            return Ok(());
        }
        let text = read_text(file)?;
        for card in cards(&text) {
            let contact = vcard::read(card)?.into_iter().next();
            let account = contact.and_then(|c| c.account);
            let file = match files.entry(account.unwrap_or_else(|| "Phone".into())) {
                Entry::Occupied(file) => file.into_mut(),
                Entry::Vacant(place) => {
                    let wanted = format!("Contacts/{}.vcf", safe_name(place.key()));
                    place.insert(out.begin(&wanted)?)
                }
            };
            file.write_all(card.as_bytes())?;
            n += 1;
            count(n);
        }
        Ok(())
    })?;
    for file in files.into_values() {
        out.finish(file, None)?;
    }
    Ok(Exported {
        count: n,
        damaged,
        ..Exported::default()
    })
}

fn calendars(series: &SeriesReader, out: &mut ExportDir, count: &mut Count) -> Result<Exported> {
    let mut n = 0;
    let damaged = each_sound_file(series, |name, file| {
        if !is_ours(name, "calendar", "ics") {
            return Ok(());
        }
        let text = read_text(file)?;
        let calendar = ical::read(&text)?;
        let title = match calendar.name.trim() {
            "" => "Calendar",
            title => title,
        };
        let wanted = format!("Calendar/{}.ics", safe_name(title));
        out.put(&wanted, None, &mut text.as_bytes())?;
        n += calendar.events.len() as u64;
        count(n);
        Ok(())
    })?;
    Ok(Exported {
        count: n,
        damaged,
        ..Exported::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A long note can put the words at the start of a folded line.
    #[test]
    fn a_card_ends_only_with_its_own_last_line() {
        let one = "BEGIN:VCARD\r\nNOTE:abc\r\n END:VCARD\r\nEND:VCARD\r\n";
        let two = "BEGIN:VCARD\r\nFN:Bob\r\nEND:VCARD\r\n";
        assert_eq!(cards(&format!("{one}{two}")), [one, two]);
    }
}
