//! Whose number it is, by the contacts of the same backup.

use std::collections::HashMap;

use crate::Result;
use crate::category::phone_data::text_files::{each_sound_file, is_ours, read_text};
use crate::category::phone_data::vcard::{self, Contact, ITEM};
use crate::category::phone_data::{keys, text};
use crate::format::part_reader::SeriesReader;

/// By `keys::number`: the number as it is written, and the name.
#[derive(Debug, Default)]
pub struct Names(HashMap<String, Vec<(String, String)>>);

impl Names {
    /// The answer also says whether every part could be read.
    pub fn read(contacts: &SeriesReader) -> Result<(Names, bool)> {
        let mut names = Names::default();
        let damaged = each_sound_file(contacts, |name, file| {
            if is_ours(name, "contacts", "vcf") {
                for contact in vcard::read(&read_text(file)?)? {
                    names.add(&contact);
                }
            }
            Ok(())
        })?;
        Ok((names, damaged.is_empty()))
    }

    pub fn add(&mut self, contact: &Contact) {
        let of = |kind: &str| -> Vec<String> {
            let kind = format!("{ITEM}{kind}");
            let rows = contact.rows.iter();
            rows.filter(|r| text(r, "mimetype") == kind)
                .map(|r| text(r, "data1"))
                .collect()
        };
        let Some(name) = of("name").into_iter().find(|n| !n.trim().is_empty()) else {
            return;
        };
        let numbers = of("phone_v2").into_iter().chain(of("email_v2"));
        // An empty one would give this name to every call without a number.
        for number in numbers.filter(|n| !n.trim().is_empty()) {
            let same = self.0.entry(keys::number(&number)).or_default();
            same.push((number, name.clone()));
        }
    }

    /// The name; without one the number itself.
    pub fn who(&self, number: &str) -> String {
        let same = self.0.get(&keys::number(number)).into_iter().flatten();
        let mut names = same.filter(|(n, _)| keys::same_number(n, number));
        match (names.next(), number.trim()) {
            (Some((_, name)), _) => name.clone(),
            (None, "") => "Unknown".into(),
            (None, number) => number.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::Row;
    use serde_json::json;

    fn contact(name: &str, number: &str) -> Contact {
        let row = |kind: &str, value: &str| -> Row {
            let row = json!({"mimetype": format!("{ITEM}{kind}"), "data1": value});
            row.as_object().unwrap().clone()
        };
        Contact {
            rows: vec![row("name", name), row("phone_v2", number)],
            ..Contact::default()
        }
    }

    /// The last seven digits of the last one are Ada's.
    #[test]
    fn a_number_has_the_name_of_its_contact() {
        let mut names = Names::default();
        names.add(&contact("Ada", "+49 170 5551234"));
        assert_eq!(names.who("01705551234"), "Ada");
        assert_eq!(names.who("+49 171 1"), "+49 171 1");
        assert_eq!(names.who("+491605551234"), "+491605551234");
    }

    /// A contact can be saved with an empty number.
    #[test]
    fn a_caller_without_a_number_is_nobody() {
        let mut names = Names::default();
        names.add(&contact("Ada", ""));
        names.add(&contact("", "112"));
        assert_eq!(names.who(""), "Unknown");
        assert_eq!(names.who("112"), "112");
    }
}
