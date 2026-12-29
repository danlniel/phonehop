//! A small XML reader and writer for the machine-written Android files that phonehop reads
//! (`WifiConfigStore.xml`, `settings_ssaid.xml`). No crate for it: this is enough.

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Element(Element),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub declaration: Option<String>,
    pub root: Element,
    /// Top-level elements after the root, kept as they are: Android 17's
    /// `settings_ssaid.xml` has `<namespaceHashes />` after `</settings>`.
    pub after: Vec<Element>,
}

impl Element {
    pub fn new(name: &str) -> Element {
        Element {
            name: name.to_string(),
            ..Element::default()
        }
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, name: &str, value: &str) {
        match self.attrs.iter_mut().find(|(k, _)| k == name) {
            Some((_, v)) => *v = value.to_string(),
            None => self.attrs.push((name.to_string(), value.to_string())),
        }
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|c| match c {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.children.iter_mut().filter_map(|c| match c {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    pub fn child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|e| e.name == name)
    }

    /// The first child `<tag name="name">`: Android's typed values look like that.
    pub fn named(&self, tag: &str, name: &str) -> Option<&Element> {
        self.elements()
            .find(|e| e.name == tag && e.attr("name") == Some(name))
    }

    pub fn text(&self) -> String {
        self.children
            .iter()
            .filter_map(|c| match c {
                Node::Text(t) => Some(t.as_str()),
                Node::Element(_) => None,
            })
            .collect()
    }

    /// Every element called `name` below this one, depth first.
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        for e in self.elements() {
            if e.name == name {
                out.push(e);
            }
            e.find_all(name, out);
        }
    }
}

/// Elements in elements. A file may come from anyone, and each level takes room on the stack.
const MAX_DEPTH: usize = 128;

struct Parser<'a> {
    s: &'a str,
    i: usize,
    depth: usize,
    /// How many elements and attributes may still come.
    left: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn err(&self, what: &str) -> Error {
        Error::Parse(format!("XML: {what} at byte {}", self.i))
    }

    fn skip_ws(&mut self) {
        let r = self.rest();
        self.i += r.len() - r.trim_start().len();
    }

    fn eat(&mut self, lit: &str) -> bool {
        if self.rest().starts_with(lit) {
            self.i += lit.len();
            true
        } else {
            false
        }
    }

    fn until(&mut self, lit: &str) -> Result<&'a str> {
        let r = self.rest();
        match r.find(lit) {
            Some(n) => {
                self.i += n + lit.len();
                Ok(&r[..n])
            }
            None => Err(self.err(&format!("missing `{lit}`"))),
        }
    }

    fn name(&mut self) -> Result<&'a str> {
        let r = self.rest();
        let n = r
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '>' | '=' | '<'))
            .unwrap_or(r.len());
        if n == 0 {
            return Err(self.err("expected a name"));
        }
        self.i += n;
        Ok(&r[..n])
    }

    fn spend(&mut self) -> Result<()> {
        let left = self.left.checked_sub(1);
        self.left = left.ok_or_else(|| self.err("too many elements"))?;
        Ok(())
    }

    /// Between two elements there is one text, unless comments cut it: then each piece counts.
    fn add_text(&mut self, el: &mut Element, text: String) -> Result<()> {
        if let Some(Node::Text(_)) = el.children.last() {
            self.spend()?;
        }
        el.children.push(Node::Text(text));
        Ok(())
    }

    fn element(&mut self) -> Result<Element> {
        self.spend()?;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("too many elements in each other"));
        }
        let element = self.element_inside();
        self.depth -= 1;
        element
    }

    fn element_inside(&mut self) -> Result<Element> {
        if !self.eat("<") {
            return Err(self.err("expected `<`"));
        }
        let mut el = Element::new(self.name()?);
        loop {
            self.skip_ws();
            if self.eat("/>") {
                return Ok(el);
            }
            if self.eat(">") {
                break;
            }
            self.spend()?;
            let key = self.name()?.to_string();
            self.skip_ws();
            if !self.eat("=") {
                return Err(self.err("expected `=`"));
            }
            self.skip_ws();
            let close = if self.eat("\"") {
                "\""
            } else if self.eat("'") {
                "'"
            } else {
                return Err(self.err("expected a quoted value"));
            };
            let raw = self.until(close)?;
            el.attrs.push((key, unescape(raw)?));
        }
        loop {
            if self.eat("</") {
                let end = self.name()?;
                if end != el.name {
                    return Err(self.err(&format!("`</{end}>` closes `<{}>`", el.name)));
                }
                self.skip_ws();
                if !self.eat(">") {
                    return Err(self.err("expected `>`"));
                }
                return Ok(el);
            }
            if self.eat("<!--") {
                self.until("-->")?;
                continue;
            }
            if self.eat("<![CDATA[") {
                let t = self.until("]]>")?;
                self.add_text(&mut el, t.to_string())?;
                continue;
            }
            if self.rest().starts_with('<') {
                el.children.push(Node::Element(self.element()?));
                continue;
            }
            if self.rest().is_empty() {
                return Err(self.err(&format!("`<{}>` is not closed", el.name)));
            }
            let r = self.rest();
            let n = r.find('<').unwrap_or(r.len());
            self.i += n;
            self.add_text(&mut el, unescape(&r[..n])?)?;
        }
    }
}

pub fn parse(text: &str) -> Result<Document> {
    parse_up_to(text, usize::MAX)
}

/// `most`: how many elements and attributes it may have. In memory each takes many times the
/// room of its letters.
pub fn parse_up_to(text: &str, most: usize) -> Result<Document> {
    let mut p = Parser {
        s: text.strip_prefix('\u{feff}').unwrap_or(text),
        i: 0,
        depth: 0,
        left: most,
    };
    let mut declaration = None;
    let mut root = None;
    let mut after = Vec::new();
    loop {
        p.skip_ws();
        if p.rest().is_empty() {
            break;
        }
        if p.eat("<?") {
            declaration = Some(format!("<?{}?>", p.until("?>")?));
        } else if p.eat("<!--") {
            p.until("-->")?;
        } else if p.rest().starts_with('<') && root.is_none() {
            root = Some(p.element()?);
        } else if p.rest().starts_with('<') {
            after.push(p.element()?);
        } else {
            return Err(p.err("content outside the root element"));
        }
    }
    let root = root.ok_or_else(|| Error::Parse("XML: no root element".into()))?;
    Ok(Document {
        declaration,
        root,
        after,
    })
}

fn unescape(s: &str) -> Result<String> {
    if !s.contains('&') {
        return Ok(s.to_string());
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after
            .find(';')
            // Never the value itself: these are Wi-Fi passwords and device IDs.
            .ok_or_else(|| Error::Parse("XML: an entity (`&`) without its `;`".into()))?;
        let ent = &after[..end];
        let c = match ent {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code =
                    if let Some(h) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(h, 16).ok()
                    } else if let Some(d) = ent.strip_prefix('#') {
                        d.parse().ok()
                    } else {
                        None
                    };
                code.and_then(char::from_u32)
                    .ok_or_else(|| Error::Parse("XML: an unknown entity (`&…;`)".into()))?
            }
        };
        out.push(c);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn escape(s: &str, attr: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#10;"),
            c => out.push(c),
        }
    }
    out
}

fn write_element(el: &Element, out: &mut String) {
    out.push('<');
    out.push_str(&el.name);
    for (k, v) in &el.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape(v, true));
        out.push('"');
    }
    if el.children.is_empty() {
        out.push_str(" />");
        return;
    }
    out.push('>');
    for c in &el.children {
        match c {
            Node::Element(e) => write_element(e, out),
            Node::Text(t) => out.push_str(&escape(t, false)),
        }
    }
    out.push_str("</");
    out.push_str(&el.name);
    out.push('>');
}

/// Text form of a document: the declaration line, then the root element and each element
/// after it, one per line.
pub fn write(doc: &Document) -> String {
    let mut out = String::new();
    if let Some(d) = &doc.declaration {
        out.push_str(d);
        out.push('\n');
    }
    for el in std::iter::once(&doc.root).chain(&doc.after) {
        write_element(el, &mut out);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::fixture;

    const WIFI: &str = "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>\n<WifiConfigStoreData>\n<int name=\"Version\" value=\"3\" />\n<NetworkList>\n<Network>\n<WifiConfiguration>\n<string name=\"ConfigKey\">&quot;Caf&#233; &amp; Co&quot;WPA_PSK</string>\n<string name=\"PreSharedKey\">&quot;p&lt;ss&quot;</string>\n<boolean name=\"HiddenSSID\" value=\"false\" />\n</WifiConfiguration>\n</Network>\n</NetworkList>\n</WifiConfigStoreData>\n";

    /// Values in these files are Wi-Fi passwords and device IDs: a parse error names the
    /// problem, never the value.
    #[test]
    fn errors_never_quote_a_value() {
        for (doc, secret) in [
            ("<a k=\"s3cret&pass\" />", "s3cret"),
            ("<a>s3cret&pass</a>", "s3cret"),
            ("<a>x&s3cret;y</a>", "s3cret"),
            ("<a k=\"x&s3cret;\" />", "s3cret"),
        ] {
            let err = parse(doc).unwrap_err().to_string();
            assert!(!err.contains(secret), "{doc}: {err}");
            assert!(err.contains("entity"), "{doc}: {err}");
        }
    }

    /// Also those that hold nothing, and texts that comments cut into pieces.
    #[test]
    fn more_elements_than_allowed_are_an_error() {
        for (doc, has) in [
            ("<a><b/> <b/> <b/></a>", 4),
            ("<a b='' c='' d=''/>", 4),
            ("<a>x<!-- -->x<!-- -->x<![CDATA[x]]></a>", 4),
            ("<a/><b/><c/>", 3),
        ] {
            assert!(parse_up_to(doc, has).is_ok(), "{doc}");
            assert!(parse_up_to(doc, has - 1).is_err(), "{doc}");
        }
    }

    #[test]
    fn reads_android_typed_values() {
        let doc = parse(WIFI).unwrap();
        assert_eq!(doc.root.name, "WifiConfigStoreData");
        let mut nets = Vec::new();
        doc.root.find_all("WifiConfiguration", &mut nets);
        assert_eq!(nets.len(), 1);
        let c = nets[0];
        assert_eq!(
            c.named("string", "ConfigKey").unwrap().text(),
            "\"Café & Co\"WPA_PSK"
        );
        assert_eq!(
            c.named("string", "PreSharedKey").unwrap().text(),
            "\"p<ss\""
        );
        assert_eq!(
            c.named("boolean", "HiddenSSID").unwrap().attr("value"),
            Some("false")
        );
        assert!(c.named("string", "Missing").is_none());
        assert_eq!(doc.root.child("int").unwrap().attr("value"), Some("3"));
    }

    #[test]
    fn writing_back_keeps_the_file_as_it_was() {
        let ssaid = "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>\n<settings version=\"-1\">\n  <setting id=\"0\" name=\"userkey\" value=\"AB&amp;CD\" package=\"android\" defaultValue=\"AB&amp;CD\" defaultSysSet=\"true\" tag=\"null\" />\n</settings>\n";
        assert_eq!(write(&parse(ssaid).unwrap()), ssaid);
    }

    #[test]
    fn edits_attributes() {
        let mut doc = parse("<settings><setting id=\"1\" name=\"10123\" /></settings>").unwrap();
        let s = doc.root.elements_mut().next().unwrap();
        s.set_attr("name", "10200");
        s.set_attr("value", "a\"b");
        assert_eq!(
            write(&doc),
            "<settings><setting id=\"1\" name=\"10200\" value=\"a&quot;b\" /></settings>\n"
        );
    }

    #[test]
    fn refuses_broken_xml() {
        for bad in [
            "<a>",
            "<a></b>",
            "<a x=1/>",
            "text",
            "<a/>text",
            "<a>&nope;</a>",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("<!-- c --><a><!-- d --><b/></a>").is_ok());
    }

    /// Each level takes room on the stack, and a file may come from anyone.
    #[test]
    fn refuses_elements_without_end() {
        let nested = |levels: usize| "<a>".repeat(levels) + &"</a>".repeat(levels);
        assert!(parse(&nested(128)).is_ok());
        let err = parse(&nested(100_000)).unwrap_err().to_string();
        assert!(err.contains("too many elements"), "{err}");
    }

    #[test]
    fn keeps_elements_after_the_root() {
        // Android 17's settings_ssaid.xml: `<namespaceHashes />` follows `</settings>`.
        let text =
            "<settings version=\"-1\">\n<setting id=\"0\" />\n</settings>\n<namespaceHashes />";
        let doc = parse(text).unwrap();
        assert_eq!(doc.root.name, "settings");
        let after: Vec<&str> = doc.after.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(after, ["namespaceHashes"]);
        assert_eq!(write(&doc), format!("{text}\n"));
        assert!(parse("<a/><!-- c --><b/>").unwrap().after.len() == 1);
    }

    #[test]
    fn round_trips_the_ssaid_files_from_the_emulator() {
        for name in ["settings-ssaid.xml", "settings-ssaid-provider.xml"] {
            let doc = parse(&fixture(name)).unwrap();
            assert_eq!(doc.root.name, "settings", "{name}");
            assert!(doc.root.elements().all(|e| e.name == "setting"), "{name}");
            assert_eq!(doc.after.len(), 1, "{name}");
            let again = write(&doc);
            assert!(
                again.contains("</settings>\n<namespaceHashes />\n"),
                "{name}"
            );
            assert_eq!(parse(&again).unwrap(), doc, "{name}");
        }
        // The provider writes CRLF: `\r` is whitespace between elements and stays in text.
        let doc = parse(&fixture("settings-ssaid-provider.xml")).unwrap();
        assert_eq!(doc.root.elements().count(), 3);
        assert_eq!(
            doc.root.elements().nth(1).unwrap().attr("name"),
            Some("10149")
        );
        assert!(doc.root.text().contains("\r\n"));
    }

    #[test]
    fn reads_the_wifi_store_from_the_emulator() {
        let text = fixture("wifi-config-store.xml");
        let doc = parse(&text).unwrap();
        let mut nets = Vec::new();
        doc.root.find_all("WifiConfiguration", &mut nets);
        assert_eq!(nets.len(), text.matches("<WifiConfiguration>").count());
        assert!(!nets.is_empty() && doc.after.is_empty());
        assert_eq!(parse(&write(&doc)).unwrap(), doc);
    }
}
