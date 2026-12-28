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
/// longer one. By their last digits alone, two people could end up in one conversation.
pub fn same_number(a: &str, b: &str) -> bool {
    let digits = |raw: &str| -> String { raw.chars().filter(char::is_ascii_digit).collect() };
    let (long_a, long_b) = (digits(a), digits(b));
    let (bare_a, bare_b) = (
        long_a.trim_start_matches('0'),
        long_b.trim_start_matches('0'),
    );
    number(a) == number(b) && (bare_a.ends_with(bare_b) || bare_b.ends_with(bare_a))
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
}
