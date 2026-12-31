//! What phonehop compares to see that the phone has an entry already.

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;

/// Android's own caller ID compares this many digits.
const DIGITS: usize = 7;

/// The end of a phone number, or the lower-case text of a sender with a name: two spellings of
/// one number have the same. Two numbers can have it, too, so it only says where to look:
/// `same_number` decides.
pub fn number(raw: &str) -> String {
    if raw.contains('@') || raw.chars().any(char::is_alphabetic) {
        return words(raw);
    }
    let digits: Vec<char> = raw.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return words(raw);
    }
    digits[digits.len().saturating_sub(DIGITS)..]
        .iter()
        .collect()
}

/// What the same number counts more than any number of digits that agree.
const SAME: usize = 1000;

/// Whether two numbers with the same `number` can be one, and how well they fit: by how many of
/// their digits agree, and best when they are the same number. The shorter spelling is the end of
/// the longer one; by their last digits alone, two people could end up in one conversation. Two
/// that both have a country code are whole, so they must be the same. Only spellings that are
/// certain count. The country of the phone is never needed: one without a SIM would guess it,
/// and a second restore would not find what the first one wrote.
pub fn fit(a: &str, b: &str) -> Option<usize> {
    if number(a) != number(b) {
        return None;
    }
    let (of_a, of_b) = (spellings(a), spellings(b));
    let whole = digits_of(a).1 && digits_of(b).1;
    let pairs = of_a.iter().flat_map(|x| of_b.iter().map(move |y| (x, y)));
    let fits = pairs.filter_map(|(x, y)| {
        if x == y {
            return Some(SAME + x.len());
        }
        let ends = x.ends_with(y.as_str()) || y.ends_with(x.as_str());
        (ends && !whole).then(|| x.len().min(y.len()))
    });
    fits.max()
        .or_else(|| trunk_eight(a, b).then_some(SAME + 10))
}

/// The one rule for what is the same number, in a restore and in an export: see `fit`.
pub fn same_number(a: &str, b: &str) -> bool {
    fit(a, b).is_some()
}

/// What the phone has, to ask whether something is there already: entries with their numbers,
/// which can have another spelling, and a text for all that must be equal.
pub struct Entries<T>(HashMap<String, Vec<(Vec<String>, T)>>);

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Entries(HashMap::new())
    }
}

/// Where to look: the text, and the ends of the numbers in any order.
fn place(rest: &str, numbers: &[String]) -> String {
    let mut ends: Vec<String> = numbers.iter().map(|n| number(n)).collect();
    ends.sort();
    format!("{}|{rest}", ends.join(","))
}

/// Whether each number of one side is there on the other side.
fn same_numbers(a: &[String], b: &[String]) -> bool {
    let all_in = |a: &[String], b: &[String]| a.iter().all(|n| b.iter().any(|m| same_number(n, m)));
    all_in(a, b) && all_in(b, a)
}

impl<T> Entries<T> {
    pub fn add(&mut self, rest: &str, numbers: Vec<String>, entry: T) {
        let there = self.0.entry(place(rest, &numbers)).or_default();
        there.push((numbers, entry));
    }

    /// The entries with this text and these numbers, all of them.
    pub fn with(&self, rest: &str, numbers: Vec<String>) -> impl Iterator<Item = &T> {
        let all = self.0.get(&place(rest, &numbers)).into_iter().flatten();
        all.filter_map(move |(others, entry)| same_numbers(others, &numbers).then_some(entry))
    }

    pub fn has(&self, rest: &str, numbers: Vec<String>) -> bool {
        self.with(rest, numbers).next().is_some()
    }
}

/// How many digits a number has as it is dialled today: the more, the more it says.
pub fn length(raw: &str) -> usize {
    spellings(raw).last().map_or(0, String::len)
}

/// The digits of a number, without a `+` or `00` in front, and whether it had one. A trunk zero
/// in brackets right after the country code is left out: `+49 (0)170 …` is `+49 170 …`.
fn digits_of(raw: &str) -> (String, bool) {
    let kept: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || "+()".contains(*c))
        .collect();
    let (mut rest, abroad) = match kept.strip_prefix('+').or(kept.strip_prefix("00")) {
        Some(rest) => (rest.to_string(), true),
        None => (kept, false),
    };
    let trunk = rest
        .find("(0)")
        .filter(|at| (1..=3).contains(at) && rest[..*at].bytes().all(|b| b.is_ascii_digit()));
    if let Some(at) = trunk.filter(|_| abroad) {
        rest.replace_range(at..at + 3, "");
    }
    (rest.chars().filter(char::is_ascii_digit).collect(), abroad)
}

/// The spellings of a number to compare, without leading zeros: its digits as they are, then as
/// they are dialled today. Mobiles of Mexico had a 1 after the country code, and those of
/// Argentina have a 9 there when they are called from abroad: no other number of those
/// countries has 13 digits.
fn spellings(raw: &str) -> Vec<String> {
    let as_written: String = raw.chars().filter(char::is_ascii_digit).collect();
    let (mut today, abroad) = digits_of(raw);
    if abroad && today.len() == 13 && (today.starts_with("521") || today.starts_with("549")) {
        today.remove(2);
    }
    let mut all = vec![as_written.trim_start_matches('0').to_string()];
    let today = today.trim_start_matches('0').to_string();
    if all[0] != today {
        all.push(today);
    }
    all
}

/// Russia and Kazakhstan: `8 912 …` at home is `+7 912 …` from abroad. Without `+` or `00`, a 7
/// in front is no country code for certain.
fn trunk_eight(a: &str, b: &str) -> bool {
    let ((of_a, abroad_a), (of_b, abroad_b)) = (digits_of(a), digits_of(b));
    let home = |d: &str, abroad: bool| !abroad && d.len() == 11 && d.starts_with('8');
    let away = |d: &str, abroad: bool| abroad && d.len() == 11 && d.starts_with('7');
    let one_each = (home(&of_a, abroad_a) && away(&of_b, abroad_b))
        || (home(&of_b, abroad_b) && away(&of_a, abroad_a));
    one_each && of_a[1..] == of_b[1..]
}

/// Text without its case, and with single spaces.
pub fn words(raw: &str) -> String {
    let lower = raw.nfkc().collect::<String>().to_lowercase();
    lower.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_spellings_of_a_number_have_the_same_end() {
        assert_eq!(number("+49 170 555-1234"), number("0170/5551234"));
        assert_ne!(number("+49 170 5551234"), number("+49 170 5551235"));
        assert_eq!(
            number("030 5551234"),
            number("031 5551234"),
            "not the eighth"
        );
        assert_eq!(number("110"), "110");
        assert_eq!(number(" Bank "), "bank");
        assert_eq!(number("Ada@Example.com"), "ada@example.com");
        assert_eq!(words("  Ada\u{a0} GRÖẞE "), words("ada größe"));
    }

    /// The last seven digits alone would take the third pair for one person.
    #[test]
    fn two_spellings_of_a_number_and_two_numbers() {
        for (a, b, same) in [
            ("+49 170 5551234", "0170/5551234", true),
            ("0049 170 5551234", "+491705551234", true),
            ("+491705551234", "+491605551234", false),
            ("5551234", "+491705551234", true),
            ("112", "112", true),
            ("DHL", "dhl", true),
            ("ada@example.com", "bob@example.com", false),
        ] {
            assert_eq!(same_number(a, b), same, "{a} {b}");
            assert_eq!(same_number(b, a), same, "{b} {a}");
        }
    }

    /// Spellings of one number that are certain: the trunk zero in brackets after the country
    /// code, the 8 of Russia and Kazakhstan for +7, and the old digit of mobiles after the
    /// country code of Mexico (1) and Argentina (9).
    #[test]
    fn certain_spellings_of_one_number() {
        for (a, b) in [
            ("+49 (0)170 5551234", "+491705551234"),
            ("0049 (0) 170-5551234", "+49 170 5551234"),
            ("+44 (0)20 7946 0000", "+44 20 7946 0000"),
            ("8 912 345-67-89", "+7 912 345 67 89"),
            ("89123456789", "0079123456789"),
            ("+52 1 55 1234 5678", "+52 55 1234 5678"),
            ("+5215512345678", "0052 55 1234 5678"),
            ("+54 9 11 1234 5678", "+54 11 1234 5678"),
            ("0054 9 351 123 4567", "+54 351 123 4567"),
        ] {
            assert!(same_number(a, b), "{a} {b}");
            assert!(same_number(b, a), "{b} {a}");
        }
    }

    /// Those spellings never make two numbers one. A spelling that is not certain stays apart.
    #[test]
    fn different_numbers_stay_different() {
        for (a, b) in [
            ("+49 (0)170 5551234", "+49 (0)160 5551234"),
            ("+49 (0)170 5551234", "+491605551234"),
            // Not after the country code: no trunk zero.
            ("+49 170 (0) 5551234", "+491705551234"),
            ("8 912 345-67-89", "+7 913 345 67 89"),
            ("8 912 345-67-89", "+79123456780"),
            ("8 912 345-67-89", "+49 912 345 67 89"),
            // Without `+`, a 7 is no country code.
            ("89123456789", "79123456789"),
            ("+52 1 55 1234 5678", "+52 55 1234 5679"),
            ("+52 1 55 1234 5678", "+52 1 56 1234 5678"),
            ("+52 1 55 1234 5678", "+54 55 1234 5678"),
            ("+54 9 11 1234 5678", "+54 11 1234 5679"),
            ("+54 9 11 1234 5678", "+52 11 1234 5678"),
            // With a country code each, one being the end of the other says nothing.
            ("+49 1555 1234567", "+1 555 1234567"),
            ("0049 1555 1234567", "+1 555 1234567"),
            // The old digit of Mexico and Argentina: only after a country code, and only in a
            // number of that length.
            ("5215512345678", "+52 55 1234 5678"),
            ("5491112345678", "+54 11 1234 5678"),
            ("+52 155 123 4567", "+52 55 123 4567"),
            ("+54 911 123 4567", "+54 11 123 4567"),
            // An 8 is Russia's only without a country code.
            ("+86 912 345 678", "+76 912 345 678"),
            // Argentina's mobiles at home: 15 after the area code. Kept apart.
            ("011 15 1234 5678", "+54 9 11 1234 5678"),
        ] {
            assert!(!same_number(a, b), "{a} {b}");
            assert!(!same_number(b, a), "{b} {a}");
        }
    }

    /// The numbers of one entry come in any order, and each needs its own on the other side.
    #[test]
    fn an_entry_is_found_by_all_its_numbers() {
        let of = |numbers: &[&str]| numbers.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mut there = Entries::default();
        there.add("hi", of(&["+49 30 5551234", "+49 170 9998877"]), 1);
        there.add("hi", of(&["+49 89 5551234", "+49 170 9998877"]), 2);
        there.add("hi", of(&["+49 89 5551234", "+49 30 5551234"]), 3);
        let found = |rest: &str, numbers: &[&str]| -> Vec<i32> {
            there.with(rest, of(numbers)).copied().collect()
        };
        assert_eq!(found("hi", &["0170 9998877", "030 5551234"]), [1]);
        assert_eq!(found("hi", &["089 5551234", "0170 9998877"]), [2]);
        assert_eq!(found("hi", &["0170 9998877", "040 5551234"]), [0; 0]);
        assert_eq!(found("hi", &["+49 89 5551234", "030 5551234"]), [3]);
        assert_eq!(found("hi", &["089 5551234", "+49 30 5551234"]), [3]);
        assert_eq!(found("hi", &["089 5551234", "089 5551234"]), [0; 0]);
        assert_eq!(found("hi", &["0170 9998877"]), [0; 0]);
        assert_eq!(found("ho", &["0170 9998877", "030 5551234"]), [0; 0]);
    }

    /// Two numbers with the same end, and one of them twice: each side needs all of the other's.
    #[test]
    fn a_number_that_comes_twice_does_not_stand_for_two() {
        let of = |numbers: [&str; 2]| numbers.map(String::from).to_vec();
        let (two, twice) = (["+49 89 5551234", "+49 30 5551234"], ["+49 89 5551234"; 2]);
        for (there, asked) in [(two, twice), (twice, two)] {
            let mut entries = Entries::default();
            entries.add("hi", of(there), ());
            assert!(entries.has("hi", of(there)), "{there:?}");
            assert!(!entries.has("hi", of(asked)), "{there:?} {asked:?}");
        }
    }

    /// `Entries` and the names of an export look only among numbers with the same end.
    #[test]
    fn certain_spellings_have_the_same_end() {
        for (a, b) in [
            ("+49 (0)170 5551234", "+491705551234"),
            ("8 912 345-67-89", "+7 912 345 67 89"),
            ("+52 1 55 1234 5678", "+52 55 1234 5678"),
            ("+54 9 11 1234 5678", "+54 11 1234 5678"),
        ] {
            assert_eq!(number(a), number(b), "{a} {b}");
        }
    }
}
