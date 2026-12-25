//! Everything the program writes goes through here (a lint in `main.rs` sees to it).
//!
//! - Names come from phones and backups, and a terminal acts on some characters in them. So a
//!   line of text shows its control characters instead of sending them.
//! - Whoever reads the output can leave at any time (`phonehop … | head`). That is no reason to
//!   fail, and least of all to end a job in the middle.

use std::io::{ErrorKind, Write};

use phonehop_core::Result;

/// One line for a terminal: control characters, line breaks too, appear as `\u{1b}` or `\n`.
/// The terminal UI draws its text through it too.
pub fn clean(line: &str) -> String {
    let mut s = String::with_capacity(line.len());
    for c in line.chars() {
        if c.is_control() {
            s.extend(c.escape_default());
        } else {
            s.push(c);
        }
    }
    s
}

/// Text for people, line by line.
#[derive(Debug, Default)]
pub struct Text(String);

impl Text {
    pub fn line(&mut self, line: impl AsRef<str>) {
        self.0.push_str(&clean(line.as_ref()));
        self.0.push('\n');
    }

    /// Text that phonehop itself breaks into lines.
    pub fn lines(&mut self, lines: &str) {
        for l in lines.lines() {
            self.line(l);
        }
    }

    pub fn add(&mut self, other: Text) {
        self.0.push_str(&other.0);
    }

    /// The answer of a command, on stdout.
    pub fn print(&self) -> Result<()> {
        write_out(&self.0)
    }

    /// What happens meanwhile, on stderr.
    pub fn say(&self) {
        write_err(&self.0);
    }
}

impl std::fmt::Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One line on stderr: a note, a warning, an error.
pub fn say(line: impl AsRef<str>) {
    let mut t = Text::default();
    t.line(line);
    t.say();
}

/// A question on stderr; the answer is typed behind it.
pub fn say_question(question: &str) {
    write_err(&format!("{} ", clean(question)));
}

/// `text` over the current line of a terminal, for progress that changes in place.
pub fn say_in_place(text: &str) {
    write_err(&format!("\r{}", clean(text)));
}

/// One JSON value on stdout, as one line.
pub fn print_json(json: &str) -> Result<()> {
    write_out(&json_line(json))
}

/// JSON allows some control characters as they are. A terminal would act on them, so they
/// are escaped like the others; they only occur inside strings.
fn json_line(json: &str) -> String {
    let mut s = String::with_capacity(json.len() + 1);
    for c in json.chars() {
        if c.is_control() {
            s.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            s.push(c);
        }
    }
    s.push('\n');
    s
}

/// Ok when the reader has left: it has what it wanted.
fn write_out(text: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

/// Where else could a problem with stderr be told?
fn write_err(text: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(text.as_bytes());
    let _ = err.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_end_its_line_or_move_the_cursor() {
        let mut t = Text::default();
        t.line("  damaged: a\nBackup is OK.\r\u{1b}[2J\u{9b}K\t\u{8}");
        assert_eq!(
            t.to_string(),
            "  damaged: a\\nBackup is OK.\\r\\u{1b}[2J\\u{9b}K\\t\\u{8}\n"
        );
        let mut t = Text::default();
        t.lines("Fotos é 写真 🎉\n\n  two");
        assert_eq!(t.to_string(), "Fotos é 写真 🎉\n\n  two\n");
    }

    #[test]
    fn json_keeps_the_value_and_has_no_control_characters() {
        let odd = "a\n\u{1b}[2J\u{7f}\u{9b}é";
        let line = json_line(&serde_json::json!({ "name": odd }).to_string());
        assert_eq!(line.matches(char::is_control).count(), 1, "{line:?}");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["name"], odd);
    }
}
