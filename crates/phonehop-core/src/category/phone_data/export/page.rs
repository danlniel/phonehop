//! The pages of an export: plain HTML without scripts and without anything from the network.
//! What they show was written by anybody who ever sent a message.

const HEAD: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="script-src 'none'; object-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'">
<meta name="viewport" content="width=device-width">
"#;

const STYLE: &str = r#"<style>
:root { color-scheme: light dark; font: 16px/1.4 system-ui, sans-serif; }
body { max-width: 46rem; margin: 2rem auto; padding: 0 1rem; }
h2 { font-size: 1rem; margin: 2rem 0 .5rem; }
ol { list-style: none; margin: 0; padding: 0; }
li { width: fit-content; max-width: 80%; margin: .5rem 0; padding: .4rem .8rem; border: 1px solid #8888; border-radius: .8rem; }
li.out { margin-left: auto; background: #4a90e222; }
li p { margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; }
ul li { border: 0; padding: 0; }
.when, .note { font-size: .85rem; }
img { display: block; max-width: 100%; max-height: 24rem; }
table { border-collapse: collapse; width: 100%; }
th, td { text-align: left; vertical-align: top; padding: .3rem .8rem .3rem 0; border-bottom: 1px solid #8884; }
</style>
"#;

/// Text of the backup for a page. Control characters show nothing, so they are left out.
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

/// A path in the export for `href` and `src`.
pub fn link(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                out.push(char::from(b));
            }
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A whole page. `title` is text; `body` is HTML.
pub fn page(title: &str, body: &str) -> String {
    let title = escape(title);
    format!("{HEAD}<title>{title}</title>\n{STYLE}</head>\n<body>\n{body}</body>\n</html>\n")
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

    /// Nothing in a link can end it, or make it one to another place.
    #[test]
    fn links_are_relative_and_encoded() {
        assert_eq!(
            link("Ada & Bob #1 (2).html"),
            "Ada%20%26%20Bob%20%231%20%282%29.html"
        );
        assert_eq!(link("javascript:x"), "javascript%3Ax");
        assert_eq!(link("files/ä.jpg"), "files/%C3%A4.jpg");
    }

    #[test]
    fn a_page_has_no_scripts_and_nothing_from_the_network() {
        let html = page("<Ada>", "<p>x</p>\n");
        assert!(html.starts_with("<!DOCTYPE html>\n"), "{html}");
        assert!(html.contains("<title>&lt;Ada&gt;</title>"), "{html}");
        assert!(html.contains("script-src 'none'"), "{html}");
        for bad in ["<script", "http:", "https:", "src="] {
            assert!(!html.contains(bad), "{bad}: {html}");
        }
    }
}
