//! How shared storage compares names: two names with the same key are one file there.
//!
//! Before Android 11 shared storage folds only the letters a to z. From Android 11 the
//! kernel takes the accents off their letters (`é` is `e` and an accent), folds the case
//! fully (`ß` is `ss`) and puts the accents of a letter in one order. The kernels most phones
//! run also leave out characters nobody sees, such as a soft hyphen. Folding too much is safe
//! here: a file seen as the phone's own is kept, with a warning. Folding too little is not:
//! the phone's file would be replaced without a word.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::decompose_canonical;

/// The key of `name` on a phone with this SDK level.
pub fn storage_key(name: &str, sdk: u32) -> String {
    if sdk < 30 {
        return name.to_ascii_lowercase();
    }
    let mut key = String::with_capacity(name.len());
    for c in name.chars() {
        decompose_canonical(c, |c| match full_fold(c) {
            _ if is_invisible(c) => {}
            Some(folded) => key.push_str(folded),
            None => key.extend(c.to_lowercase()),
        });
    }
    key.nfd().collect() // the accents in one order
}

/// Letters whose full case folding differs from their lower case (Unicode CaseFolding.txt,
/// status F and the special entries), and that have no accent to take off first.
fn full_fold(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' | 'ẞ' => "ss",
        'ſ' => "s",
        'ς' => "σ",
        'ϐ' => "β",
        'ϑ' => "θ",
        'ϕ' => "φ",
        'ϖ' => "π",
        'ϰ' => "κ",
        'ϱ' => "ρ",
        'ϵ' => "ε",
        '\u{345}' => "\u{3b9}",
        'ŉ' => "ʼn",
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        'և' => "եւ",
        'ﬓ' => "մն",
        'ﬔ' => "մե",
        'ﬕ' => "մի",
        'ﬖ' => "վն",
        'ﬗ' => "մխ",
        'ẚ' => "a\u{2be}",
        'µ' => "\u{3bc}",
        '\u{1c80}' => "\u{432}",
        '\u{1c81}' => "\u{434}",
        '\u{1c82}' => "\u{43e}",
        '\u{1c83}' => "\u{441}",
        '\u{1c84}' | '\u{1c85}' => "\u{442}",
        '\u{1c86}' => "\u{44a}",
        '\u{1c87}' => "\u{463}",
        '\u{1c88}' => "\u{a64b}",
        _ => return None,
    })
}

/// Unicode's default ignorable code points: shown as nothing.
pub fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fff8}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}
