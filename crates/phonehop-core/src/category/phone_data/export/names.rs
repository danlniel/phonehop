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

    /// A name that stands beside its number, without a contact.
    #[allow(dead_code)] // the next commit uses it
    pub fn know(&mut self, number: &str, name: &str) {
        let same = self.0.entry(keys::number(number)).or_default();
        same.push((number.into(), name.into()));
    }

    /// The name of the number that fits best, the first of those that fit as well; without one
    /// the number itself.
    pub fn who(&self, number: &str) -> String {
        let same = self.0.get(&keys::number(number)).into_iter().flatten();
        let mut best: Option<(usize, &String)> = None;
        for (n, name) in same {
            let fit = keys::fit(n, number);
            if let Some(fit) = fit.filter(|fit| best.is_none_or(|(b, _)| *fit > b)) {
                best = Some((fit, name));
            }
        }
        match (best, number.trim()) {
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

    /// A number that fits two contacts has the name of the one that fits it best.
    #[test]
    fn the_longest_fitting_number_gives_the_name() {
        let mut names = Names::default();
        names.add(&contact("Short", "5551234"));
        names.add(&contact("Ada", "+49 170 5551234"));
        names.add(&contact("Bob", "+49 160 5551234"));
        assert_eq!(names.who("+491705551234"), "Ada");
        assert_eq!(names.who("0160 5551234"), "Bob");
        assert_eq!(names.who("5551234"), "Short");
    }

    /// The number itself comes before a longer one that ends with it, in whatever order.
    #[test]
    fn the_number_itself_gives_the_name() {
        for order in [[0, 1], [1, 0]] {
            let mut names = Names::default();
            for n in order {
                let (name, number) = [("Ada", "+49 170 5551234"), ("Shop", "555-1234")][n];
                names.add(&contact(name, number));
            }
            assert_eq!(names.who("5551234"), "Shop", "{order:?}");
            assert_eq!(names.who("+491705551234"), "Ada", "{order:?}");
        }
        let mut names = Names::default();
        names.add(&contact("Ivan at home", "912 345-67-89"));
        names.add(&contact("Ivan", "+7 912 345-67-89"));
        assert_eq!(names.who("8 912 345-67-89"), "Ivan");
    }

    /// Calls and messages show the name, not the number.
    #[test]
    fn other_spellings_of_a_number_have_its_name() {
        let mut names = Names::default();
        names.add(&contact("Lena", "+49 (0)170 5551234"));
        names.add(&contact("Juan", "+52 1 55 1234 5678"));
        names.add(&contact("Sofía", "+54 11 1234 5678"));
        names.add(&contact("Ivan", "8 912 345-67-89"));
        assert_eq!(names.who("+491705551234"), "Lena");
        assert_eq!(names.who("+525512345678"), "Juan");
        assert_eq!(names.who("+5491112345678"), "Sofía");
        assert_eq!(names.who("+79123456789"), "Ivan");
    }

    /// The files of other programs have a name beside each number, and no contacts.
    #[test]
    fn a_name_beside_a_number_is_known_by_every_spelling_of_it() {
        let mut names = Names::default();
        names.know("+49 170 5551234", "Ada");
        assert_eq!(names.who("0170/5551234"), "Ada");
        assert_eq!(names.who("+49 160 5551234"), "+49 160 5551234");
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
