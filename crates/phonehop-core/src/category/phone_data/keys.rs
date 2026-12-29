//! What phonehop compares to see that the phone has an entry already (spec §9).

use unicode_normalization::UnicodeNormalization;

/// Android's own caller ID compares this many digits.
const DIGITS: usize = 7;

/// A phone number without its spelling, or the lower-case text of a sender with a name. A
/// country is never needed: a phone without a SIM would guess it, and a second restore would
/// not find what the first one wrote.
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

/// Whether two numbers with the same `number` can be one: the shorter spelling is the end of the
/// longer one. By their last digits alone, two people could end up in one conversation. For the
/// names and conversations of an export; a restore compares `number`.
pub fn same_number(a: &str, b: &str) -> bool {
    fit(a, b).is_some()
}

/// How many digits of two spellings of one number agree, from the end; None when they are not
/// one number. A number that fits two others fits the one with more digits better. Only
/// spellings that are certain count, so the rules only ever add a match.
pub fn fit(a: &str, b: &str) -> Option<usize> {
    if number(a) != number(b) {
        return None;
    }
    let (of_a, of_b) = (spellings(a), spellings(b));
    let pairs = of_a.iter().flat_map(|x| of_b.iter().map(move |y| (x, y)));
    let ends = pairs.filter(|(x, y)| x.ends_with(y.as_str()) || y.ends_with(x.as_str()));
    let fit = ends.map(|(x, y)| x.len().min(y.len())).max();
    fit.or_else(|| trunk_eight(a, b).then_some(10))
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
    fn numbers_are_the_same_when_their_last_seven_digits_are() {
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
            // Argentina's mobiles at home: 15 after the area code. Kept apart.
            ("011 15 1234 5678", "+54 9 11 1234 5678"),
        ] {
            assert!(!same_number(a, b), "{a} {b}");
            assert!(!same_number(b, a), "{b} {a}");
        }
    }

    /// What a restore compares, `number`, already takes those spellings for one number.
    #[test]
    fn a_restore_sees_those_spellings_as_one_number() {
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
