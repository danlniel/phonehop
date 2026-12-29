//! Text for a page. It was written by anybody who ever sent a message or named a file.

/// Text as HTML. Control characters show nothing, so they are left out.
pub fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Tags whose content is not for the reader.
const HIDDEN: [&str; 4] = ["script", "style", "title", "template"];
/// Tags that begin a new line.
const LINES: [&str; 21] = [
    "br",
    "p",
    "div",
    "li",
    "tr",
    "table",
    "ul",
    "ol",
    "dt",
    "dd",
    "hr",
    "pre",
    "blockquote",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
];
/// Tags that begin a new cell of a table.
const CELLS: [&str; 2] = ["td", "th"];

/// The text of HTML, as a mail program would show it, without any of its markup: what it would
/// run or apply is left out with its tags. What follows a tag or a comment that never ends is
/// text, too: a mail program drops it, but then nobody would know. The answer is text: it still
/// needs `escape`.
pub fn text_of_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    // Until a quote in a tag never ends: from then on, a tag ends at the next `>`. Looking for
    // the end of quotes again and again would take too long.
    let mut quotes = true;
    while let Some(at) = rest.find('<') {
        push_text(&mut out, &rest[..at]);
        rest = &rest[at..];
        let starts_tag =
            rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c));
        if !starts_tag {
            out.push('<');
            rest = &rest[1..];
            continue;
        }
        if let Some(comment) = rest.strip_prefix("<!--") {
            let Some(end) = comment.find("-->") else {
                break;
            };
            rest = &comment[end + 3..];
            continue;
        }
        let end = if quotes { tag_end(rest) } else { None };
        quotes = end.is_some();
        let Some(end) = end.or_else(|| rest.find('>')) else {
            break;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let name = tag.trim_start_matches('/');
        let name = &name[..name
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(name.len())];
        let name = name.to_ascii_lowercase();
        if !closing && HIDDEN.contains(&name.as_str()) && !tag.ends_with('/') {
            rest = after_closing(rest, &name);
        } else if LINES.contains(&name.as_str()) {
            out.push('\n');
        } else if CELLS.contains(&name.as_str()) && !closing {
            out.push(' ');
        }
    }
    push_text(&mut out, rest);
    let lines = out
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "));
    lines
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where the tag that `rest` begins with ends: its `>`, which can also be inside a value in
/// quotes.
fn tag_end(rest: &str) -> Option<usize> {
    let (mut quote, mut after_equals) = (None, false);
    for (at, c) in rest.char_indices().skip(1) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '>' => return Some(at),
            None if after_equals && (c == '"' || c == '\'') => quote = Some(c),
            None => {}
        }
        if !c.is_whitespace() {
            after_equals = quote.is_none() && c == '=';
        }
    }
    None
}

/// What follows the end of the element `name`, such as `</script >`; nothing when it does not
/// end. One pass: a backup can hold many such elements.
fn after_closing<'a>(rest: &'a str, name: &str) -> &'a str {
    let mut from = 0;
    while let Some(at) = rest[from..].find("</") {
        let start = from + at + 2;
        let after = start + name.len();
        let named = rest.as_bytes().get(start..after);
        // Only ASCII is equal to `name`, so `after` is the start of a character.
        if named.is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes())) {
            let next = rest[after..].chars().next();
            if next.is_none_or(|c| c == '>' || c == '/' || c.is_ascii_whitespace()) {
                return rest[after..]
                    .find('>')
                    .map_or("", |end| &rest[after + end + 1..]);
            }
        }
        from = start;
    }
    ""
}

/// Text between tags: its spaces and line ends are one space each, as in a browser, and its
/// entities are characters.
fn push_text(out: &mut String, raw: &str) {
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        push_spaced(out, &rest[..at]);
        rest = &rest[at..];
        // The longest name is short: no need to look further.
        let name = rest.bytes().skip(1).take(33).position(|b| b == b';');
        let name = name.map(|end| &rest[1..=end]);
        match name.and_then(entity) {
            Some(c) => {
                out.push(c);
                rest = &rest[name.unwrap_or_default().len() + 2..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    push_spaced(out, rest);
}

fn push_spaced(out: &mut String, text: &str) {
    out.extend(
        text.chars()
            .map(|c| if c.is_ascii_whitespace() { ' ' } else { c }),
    );
}

/// The names of the characters from U+00A0 to U+00FF, in their order.
const LATIN: [&str; 96] = [
    "nbsp", "iexcl", "cent", "pound", "curren", "yen", "brvbar", "sect", "uml", "copy", "ordf",
    "laquo", "not", "shy", "reg", "macr", "deg", "plusmn", "sup2", "sup3", "acute", "micro",
    "para", "middot", "cedil", "sup1", "ordm", "raquo", "frac14", "frac12", "frac34", "iquest",
    "Agrave", "Aacute", "Acirc", "Atilde", "Auml", "Aring", "AElig", "Ccedil", "Egrave", "Eacute",
    "Ecirc", "Euml", "Igrave", "Iacute", "Icirc", "Iuml", "ETH", "Ntilde", "Ograve", "Oacute",
    "Ocirc", "Otilde", "Ouml", "times", "Oslash", "Ugrave", "Uacute", "Ucirc", "Uuml", "Yacute",
    "THORN", "szlig", "agrave", "aacute", "acirc", "atilde", "auml", "aring", "aelig", "ccedil",
    "egrave", "eacute", "ecirc", "euml", "igrave", "iacute", "icirc", "iuml", "eth", "ntilde",
    "ograve", "oacute", "ocirc", "otilde", "ouml", "divide", "oslash", "ugrave", "uacute", "ucirc",
    "uuml", "yacute", "thorn", "yuml",
];

/// The characters that Windows has from 128 to 159, with their names. Browsers read those
/// numbers so. It has none at five of them.
const WINDOWS: [(char, &str); 32] = [
    ('€', "euro"),
    ('\u{81}', ""),
    ('‚', "sbquo"),
    ('ƒ', "fnof"),
    ('„', "bdquo"),
    ('…', "hellip"),
    ('†', "dagger"),
    ('‡', "Dagger"),
    ('ˆ', "circ"),
    ('‰', "permil"),
    ('Š', "Scaron"),
    ('‹', "lsaquo"),
    ('Œ', "OElig"),
    ('\u{8d}', ""),
    ('Ž', "Zcaron"),
    ('\u{8f}', ""),
    ('\u{90}', ""),
    ('‘', "lsquo"),
    ('’', "rsquo"),
    ('“', "ldquo"),
    ('”', "rdquo"),
    ('•', "bull"),
    ('–', "ndash"),
    ('—', "mdash"),
    ('˜', "tilde"),
    ('™', "trade"),
    ('š', "scaron"),
    ('›', "rsaquo"),
    ('œ', "oelig"),
    ('\u{9d}', ""),
    ('ž', "zcaron"),
    ('Ÿ', "Yuml"),
];

/// The character of `&name;`: the usual names, and numbers.
fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let n = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        let n = n.ok().filter(|n| *n != 0);
        return n
            .and_then(|n| match n {
                128..=159 => Some(WINDOWS[n as usize - 128].0),
                n => char::from_u32(n),
            })
            .or(Some('\u{fffd}'));
    }
    Some(match name {
        "" => return None,
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        name => {
            let latin = ('\u{a0}'..='\u{ff}').zip(LATIN);
            let mut all = latin.chain(WINDOWS);
            all.find(|(_, n)| *n == name)?.0
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_somebody_sent_stays_text() {
        assert_eq!(
            escape("<script>alert('x')</script> & \"y\"\n\u{0}\u{1b}👋"),
            "&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;y&quot;\n👋"
        );
    }

    #[test]
    fn markup_becomes_its_text() {
        for (html, text) in [
            ("<p>Hello <b>Ada</b></p>", "Hello Ada"),
            (
                "a &amp; b &lt;c&gt; &quot;d&quot; &#39;e&#39; &apos;f&apos;",
                "a & b <c> \"d\" 'e' 'f'",
            ),
            ("&#x1F44B;&#128075;&nbsp;&euro;&copy;", "👋👋 €©"),
            (
                "&#0;&#xD800;&#99999999;&unknown;&amp",
                "\u{fffd}\u{fffd}\u{fffd}&unknown;&amp",
            ),
            (
                "one<br>two<BR/>three<p>four</p><div>five</div><li>six",
                "one\ntwo\nthree\nfour\nfive\nsix",
            ),
            ("  many \n  spaces\t here ", "many spaces here"),
            (
                "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></table>",
                "a b\nc",
            ),
            ("1 < 2 and 3 > 2", "1 < 2 and 3 > 2"),
            ("<a href=\"x\" title='>'>link</a>", "link"),
        ] {
            assert_eq!(text_of_html(html), text, "{html}");
        }
    }

    /// What a mail program would run or apply is left out with its tags.
    #[test]
    fn scripts_styles_and_comments_are_left_out() {
        let html = "<!DOCTYPE html><html><head><title>Mail</title><style>p{color:red}</style>\
            <script>alert(1)</script></head><body><p onclick=\"alert(2)\">Hi</p>\
            <SCRIPT type=x>if (a</b) alert(3)</SCRIPT ><img src=x onerror=alert(4)>\
            <!-- <p>hidden</p> --><style>b{}</styles>i{}</style>there<script>never closed";
        assert_eq!(text_of_html(html), "Hi\nthere");
        let many = "<style></style>".repeat(100_000);
        let started = std::time::Instant::now();
        assert_eq!(text_of_html(&format!("{many}ok")), "ok");
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        assert_eq!(text_of_html("<div><br><style>b{}</style></div>"), "");
    }

    /// Whoever can send a message could make an export seem to hang.
    #[test]
    fn hostile_html_takes_no_longer_than_other_text() {
        for (part, times, text) in [
            ("&", 1_000_000, "&"),
            ("a&b ", 250_000, "a&b "),
            ("&#1", 300_000, "&#1"),
            // Never ends, with a `>` in quotes or without one.
            ("<a", 500_000, "<a"),
            ("<a=\">\"", 150_000, "\""),
            ("<!--", 250_000, "<!--"),
        ] {
            let started = std::time::Instant::now();
            let shown = text_of_html(&part.repeat(times));
            assert_eq!(shown, text.repeat(times).trim_end(), "{part}");
            let took = started.elapsed();
            assert!(took.as_secs() < 5, "{part}: {took:?}");
        }
    }

    /// A browser drops what follows. An export would lose it without a word.
    #[test]
    fn what_follows_a_tag_that_never_ends_is_text() {
        for (html, text) in [
            ("text <unfinished", "text <unfinished"),
            ("if a<b then c, says Bob", "if a<b then c, says Bob"),
            (
                "<p title=\"never closed>Hello Ada</p><p>Second line</p>",
                "Hello Ada\nSecond line",
            ),
            ("<p title='x>a</p> 1<2 &amp; more", "a\n1<2 & more"),
            ("<b>Hi</b> <!-- never closed", "Hi <!-- never closed"),
        ] {
            assert_eq!(text_of_html(html), text, "{html}");
        }
    }

    /// Old gateways write every letter that is not ASCII as one of these.
    #[test]
    fn letters_and_signs_have_names_and_numbers() {
        for (html, text) in [
            (
                "Gr&uuml;&szlig;e, M&uuml;ller &Auml;&Ouml;&Uuml;",
                "Grüße, Müller ÄÖÜ",
            ),
            (
                "&auml;&ouml;&eacute;&egrave;&agrave;&ccedil;&ntilde;",
                "äöéèàçñ",
            ),
            ("&iexcl;&Agrave;&times;&Oslash;&divide;&yuml;", "¡À×Ø÷ÿ"),
            ("&bdquo;Ja&ldquo; &Scaron;&zcaron;&oelig;", "„Ja“ Šžœ"),
            // Browsers read 128 to 159 as Windows writes them.
            (
                "I don&#146;t &#x93;know&#x94; &#128;5 &#150; &#133;",
                "I don’t “know” €5 – …",
            ),
            ("&#159;&#160;&#255;", "Ÿ ÿ"),
            // Windows has nothing at 129; and no name is empty.
            ("a&#129;b &;", "a\u{81}b &;"),
        ] {
            assert_eq!(text_of_html(html), text, "{html}");
        }
    }
}
