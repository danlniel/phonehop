//! How a name is shown, in a terminal, on the page and in the README.txt of an export: nothing in
//! it can hide a part of it, or turn it around. `--json` has the names as they are.

use crate::model::storage_name::is_invisible;

/// Characters that a terminal acts on, that turn the reading direction of the text around them,
/// or that show nothing: they can hide a part of a name, or change what it seems to be.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || is_invisible(c)
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{fff9}'..='\u{fffb}')
        // A blank of braille, and a note of music without its head.
        || matches!(c, '\u{2800}' | '\u{1d159}')
}

/// The emoji that are a sign of the text unless U+FE0F behind them asks for the picture. From
/// Unicode's `emoji-variation-sequences.txt` and `emoji-data.txt`, version 18. A new emoji is a
/// picture from the start, so this list stays as it is.
const SIGN_FIRST: &str = "\
    ©®‼⁉™ℹ↔↕↖↗↘↙↩↪⌨⏏⏭⏮⏯⏱⏲⏸⏹⏺Ⓜ▪▫▶◀◻◼☀☁☂☃☄☎☑☘☝☠☢☣☦\
    ☪☮☯☸☹☺♀♂♟♠♣♥♦♨♻♾⚒⚔⚕⚖⚗⚙⚛⚜⚠⚧⚰⚱⛈⛏⛑⛓⛩⛰⛱⛴⛷⛸⛹✂✈✉✌✍\
    ✏✒✔✖✝✡✳✴❄❇❣❤➡⤴⤵⬅⬆⬇〰〽㊗㊙🅰🅱🅾🅿🈂🈷🌡🌤🌥🌦🌧🌨🌩🌪🌫🌬🌶🍽🎖🎗🎙🎚\
    🎛🎞🎟🏋🏌🏍🏎🏔🏕🏖🏗🏘🏙🏚🏛🏜🏝🏞🏟🏳🏵🏷🐿👁📽🕉🕊🕯🕰🕳🕴🕵🕶🕷🕸🕹🖇🖊🖋🖌🖍🖐🖥🖨\
    🖱🖲🖼🗂🗃🗄🗑🗒🗓🗜🗝🗞🗡🗣🗨🗯🗳🗺🛋🛍🛎🛏🛠🛡🛢🛣🛤🛥🛩🛰🛳";

/// The emoji of that list that are a picture unless U+FE0E asks for the sign. All other pictures
/// have one form only.
const PICTURE_FIRST: &str = "\
    ⌚⌛⏩⏪⏫⏬⏰⏳◽◾☔☕♈♉♊♋♌♍♎♏♐♑♒♓♿⚓⚡⚪⚫⚽⚾⛄⛅⛎⛔⛪⛲⛳⛵⛺⛽✅✊✋\
    ✨❌❎❓❔❕❗➕➖➗➰➿⬛⬜⭐⭕🀄🈚🈯🌍🌎🌏🌕🌜🍸🎓🎧🎬🎭🎮🏂🏄🏆🏊🏠🏭🐈🐕🐟🐦👂👆👇👈\
    👉👍👎👓👪👽💣💰💳💻💿📋📚📟📤📥📦📪📫📬📭📷📹📺📻🔈🔍🔒🔓🕐🕑🕒🕓🕔🕕🕖🕗🕘🕙🕚🕛🕜🕝🕞\
    🕟🕠🕡🕢🕣🕤🕥🕦🕧😐🚇🚍🚑🚔🚘🚭🚲🚹🚺🚼";

/// New emoji come into these blocks. Those before them are in the lists.
fn is_emoji(c: char) -> bool {
    matches!(c, '\u{1f000}'..='\u{1faff}') || SIGN_FIRST.contains(c) || PICTURE_FIRST.contains(c)
}

fn is_kanji(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{3ffff}'
    )
}

/// The sign of the Indic scripts that takes the vowel from a letter (virama).
fn is_virama(c: char) -> bool {
    matches!(
        u32::from(c),
        0x94d
            | 0x9cd
            | 0xa4d
            | 0xacd
            | 0xb4d
            | 0xbcd
            | 0xc4d
            | 0xccd
            | 0xd4d
            | 0xdca
            | 0x1039
            | 0x103a
            | 0x17d2
    )
}

/// A letter of the scripts whose letters join: Arabic, Syriac, N'Ko and Mandaic, those of India,
/// Burmese and Khmer. Some letters of Arabic never join the next one, but people split a word
/// behind them in the same way.
fn joins(c: char) -> bool {
    let script = matches!(
        c,
        '\u{600}'..='\u{77f}'
            | '\u{7c0}'..='\u{7ff}'
            | '\u{840}'..='\u{dff}'
            | '\u{1000}'..='\u{109f}'
            | '\u{1780}'..='\u{17ff}'
    );
    c.is_alphabetic() && script
}

fn is_braille(c: char) -> bool {
    matches!(c, '\u{2801}'..='\u{28ff}')
}

/// Whether the hidden character `c` does its work between `before` and `after`: it chooses the
/// form of an emoji or a kanji, makes one picture of several, joins or splits the letters of a
/// word, or stands between two words of braille. Which emoji make one picture together, and
/// which kanji have a second form, depends on the fonts and on lists that grow every year: there
/// it stays, even if two names then look the same.
fn belongs(before: &str, c: char, after: Option<char>) -> bool {
    let mut back = before.chars().rev();
    let Some(last) = back.next() else {
        return false;
    };
    let after = after.unwrap_or(' ');
    match c {
        '\u{fe0e}' | '\u{fe0f}' => {
            let key = last.is_ascii_digit() || last == '#' || last == '*';
            SIGN_FIRST.contains(last)
                || (c == '\u{fe0e}' && PICTURE_FIRST.contains(last))
                || (key && after == '\u{20e3}')
        }
        '\u{e0100}'..='\u{e01ef}' => is_kanji(last),
        '\u{200d}' if is_emoji(after) => match last {
            '\u{fe0f}' => back.next().is_some_and(is_emoji),
            last => is_emoji(last),
        },
        '\u{200d}' => (is_virama(last) && joins(after)) || (joins(last) && is_virama(after)),
        '\u{200c}' => (joins(last) || is_virama(last)) && joins(after),
        '\u{2800}' => is_braille(last) && is_braille(after),
        _ => false,
    }
}

/// One line as people see it. A hidden character, a line break too, appears as its code point,
/// such as `<U+202E>`, unless an emoji, a kanji or a word needs it there. Letters that are read
/// from right to left stay as they are.
pub fn clean(line: &str) -> String {
    let mut s = String::with_capacity(line.len());
    let mut chars = line.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let after = chars.peek().map(|(_, c)| *c);
        let marked = match c {
            // A name can spell such a mark out: then its `<` is shown as one.
            '<' => line[at..].starts_with("<U+"),
            c => is_hidden(c) && !belongs(&line[..at], c, after),
        };
        if marked {
            s.push_str(&format!("<U+{:04X}>", u32::from(c)));
        } else {
            s.push(c);
        }
    }
    s
}

/// A name without what nobody sees in it: two names that look the same have the same.
pub fn seen(name: &str) -> String {
    name.chars().filter(|c| !is_hidden(*c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Such a character can turn a name around, or hide in it.
    #[test]
    fn what_nobody_would_see_is_shown_as_its_code_point() {
        let hidden = "\u{0}\u{1b}\u{85}\u{ad}\u{34f}\u{61c}\u{180e}\u{200b}\u{200c}\u{200d}\u{200e}\u{200f}\
            \u{2028}\u{2029}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2060}\u{2064}\u{2066}\u{2067}\
            \u{2068}\u{2069}\u{3164}\u{fe0e}\u{fe0f}\u{feff}\u{fffb}\u{e0041}";
        for c in hidden.chars() {
            let mark = format!("<U+{:04X}>", u32::from(c));
            assert_eq!(clean(&format!("a{c}b")), format!("a{mark}b"));
            assert_eq!(clean(&c.to_string()), mark, "alone");
        }
        assert_eq!(clean("photo\u{202e}gpj.exe"), "photo<U+202E>gpj.exe");
        assert_eq!(clean("pay\u{ad}pal"), "pay<U+00AD>pal");
    }

    #[test]
    fn ordinary_names_stay_as_they_are() {
        for name in [
            "Fotos é 写真 🎉",
            "صور العائلة 2024",
            "תמונות (גיבוי)",
            r"C:\new\users",
            "a < b, <b>, U+202E",
            // Blanks that are seen as such: a screenshot of macOS, French, Japanese.
            "Screenshot 2026-12-29 at 3.04.05\u{202f}PM.png",
            "Photos\u{a0}: été",
            "写真\u{3000}旅行",
        ] {
            assert_eq!(clean(name), name);
        }
    }

    /// Hidden characters that make one picture of several, or choose its look.
    #[test]
    fn an_emoji_stays_whole() {
        for name in [
            "Mom ❤\u{fe0f}",
            "☎\u{fe0e} calls",
            "1\u{fe0f}\u{20e3} first",
            "👍🏽",
            "👨\u{200d}👩\u{200d}👧 family",
            "👩🏽\u{200d}💻",
            "👩\u{200d}❤\u{fe0f}\u{200d}👨",
            "🏳\u{fe0f}\u{200d}🌈",
        ] {
            assert_eq!(clean(name), name);
        }
        for (name, shown) in [
            ("👨\u{200d}", "👨<U+200D>"),
            ("\u{200d}👨", "<U+200D>👨"),
            ("👨\u{200d}a", "👨<U+200D>a"),
            ("a\u{200d}👨", "a<U+200D>👨"),
            ("👨\u{200d}\u{200d}👩", "👨<U+200D><U+200D>👩"),
            ("❤\u{fe0f}\u{fe0f}", "❤\u{fe0f}<U+FE0F>"),
            ("Mom\u{fe0f}", "Mom<U+FE0F>"),
            ("1\u{fe0f}", "1<U+FE0F>"),
        ] {
            assert_eq!(clean(name), shown);
        }
    }

    /// Persian and the scripts of India cannot be written without them.
    #[test]
    fn a_word_keeps_what_splits_or_joins_its_letters() {
        for name in [
            "عکس\u{200c}های خانواده",
            "क\u{94d}\u{200c}ष",
            "ශ\u{dca}\u{200d}රී ලංකා",
            "র\u{200d}\u{9cd}যাম",
        ] {
            assert_eq!(clean(name), name);
        }
        for (name, shown) in [
            ("pay\u{200c}pal", "pay<U+200C>pal"),
            ("عکس\u{200c}", "عکس<U+200C>"),
            ("\u{200c}عکس", "<U+200C>عکس"),
            ("عکس\u{200c} 1", "عکس<U+200C> 1"),
            ("عکس\u{200c}\u{200c}ها", "عکس<U+200C><U+200C>ها"),
            ("عکس\u{200d}ها", "عکس<U+200D>ها"),
        ] {
            assert_eq!(clean(name), shown);
        }
    }

    /// Japanese names have kanji in an official form, which a selector behind them chooses.
    #[test]
    fn a_kanji_keeps_its_form() {
        let name = "葛\u{e0100}城 辻\u{e01ef}";
        assert_eq!(clean(name), name);
        for (name, shown) in [
            ("a\u{e0100}", "a<U+E0100>"),
            ("\u{e0100}葛", "<U+E0100>葛"),
            ("葛\u{e0100}\u{e0101}", "葛\u{e0100}<U+E0101>"),
            ("か\u{e0100}", "か<U+E0100>"),
            ("葛\u{e0041}", "葛<U+E0041>"),
        ] {
            assert_eq!(clean(name), shown);
        }
    }

    /// A hidden character that changes nothing where it is: two names would look the same.
    #[test]
    fn a_hidden_character_without_work_is_shown() {
        for (name, shown) in [
            // A picture already, a picture with one form only, and symbols that are no emoji.
            ("✨\u{fe0f}", "✨<U+FE0F>"),
            ("🎉\u{fe0f}", "🎉<U+FE0F>"),
            ("🎉\u{fe0e}", "🎉<U+FE0E>"),
            ("★\u{fe0f}", "★<U+FE0F>"),
            ("★\u{200d}★", "★<U+200D>★"),
            ("→\u{200d}→", "→<U+200D>→"),
            // Thai, Lao and Tibetan letters stand side by side.
            ("ก\u{200c}ข", "ก<U+200C>ข"),
            ("ກ\u{200c}ຂ", "ກ<U+200C>ຂ"),
            ("ཀ\u{200c}ཁ", "ཀ<U+200C>ཁ"),
        ] {
            assert_eq!(clean(name), shown);
        }
        for name in [
            "✨\u{fe0e}",
            "✈\u{fe0f} 2026",
            // Persian is typed like this, also after a letter that joins nothing.
            "کار\u{200c}ها",
            // Unicode adds pictures of several emoji every year.
            "🎉\u{200d}🎉",
        ] {
            assert_eq!(clean(name), name);
        }
    }

    /// Signs that are only a blank. In braille it stands between the words.
    #[test]
    fn a_blank_that_is_no_space_is_shown() {
        assert_eq!(clean("\u{2800}"), "<U+2800>");
        assert_eq!(clean("Ada\u{2800}"), "Ada<U+2800>");
        assert_eq!(clean("a\u{1d159}b"), "a<U+1D159>b");
        let braille = "⠓⠑⠇⠇⠕\u{2800}⠽⠕⠥";
        assert_eq!(clean(braille), braille);
    }

    /// Also when a name spells such a mark out.
    #[test]
    fn a_mark_is_never_part_of_a_name() {
        let names = [
            "ab",
            "a\u{202e}b",
            "a<U+202E>b",
            "a<U+003C>U+202E>b",
            "a<<U+202E>b",
            "a<\u{202e}b",
            "a\u{202d}b",
            "a\nb",
            r"a\nb",
            "a b",
        ];
        let shown: std::collections::BTreeSet<String> = names.iter().map(|n| clean(n)).collect();
        assert_eq!(shown.len(), names.len(), "{shown:?}");
        assert_eq!(clean("a<U+202E>b"), "a<U+003C>U+202E>b");
    }
}
