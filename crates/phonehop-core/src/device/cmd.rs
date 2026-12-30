use crate::device::quote::sh_quote;
use crate::model::phone::RootMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    argv: Vec<String>,
    as_root: bool,
    quiet: bool,
    confirmed: bool,
    end_marked: bool,
}

/// What the phone answers after a confirmed command: see `Cmd::confirmed`.
pub const CONFIRMATION: &str = "@ok";

/// The last line of the answer to an end-marked command, before its exit code: see
/// `Cmd::end_marked`.
pub const END_MARK: &str = "@end";

impl Cmd {
    pub fn new(program: &str) -> Self {
        Cmd {
            argv: vec![program.to_string()],
            as_root: false,
            quiet: false,
            confirmed: false,
            end_marked: false,
        }
    }
    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.argv.push(a.into());
        self
    }
    pub fn args<I, S>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.argv.extend(it.into_iter().map(Into::into));
        self
    }
    pub fn root(mut self) -> Self {
        self.as_root = true;
        self
    }
    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }
    /// The phone says so when the command ended well. An exit code of 0 is not enough: adb
    /// before 35.0.1 also ends with 0 when it loses the phone.
    pub fn confirmed(mut self) -> Self {
        self.confirmed = true;
        self
    }
    /// The phone ends its answer with `@end <exit code>`, whatever the command ended with: an
    /// answer without it was cut off. For a command whose own failure can still leave a whole
    /// answer.
    pub fn end_marked(mut self) -> Self {
        self.end_marked = true;
        self
    }
    pub fn wants_end_mark(&self) -> bool {
        self.end_marked
    }
    pub fn argv(&self) -> &[String] {
        &self.argv
    }
    pub fn program(&self) -> &str {
        &self.argv[0]
    }
    pub fn is_root(&self) -> bool {
        self.as_root
    }
    pub fn wants_confirmation(&self) -> bool {
        self.confirmed
    }
    pub fn render(&self) -> String {
        let mut s = self
            .argv
            .iter()
            .map(|a| sh_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        if self.quiet {
            s.push_str(" 2>/dev/null");
        }
        if self.confirmed {
            s.push_str(" && echo ");
            s.push_str(CONFIRMATION);
        }
        if self.end_marked {
            s.push_str("; echo ");
            s.push_str(END_MARK);
            s.push_str(" $?");
        }
        s
    }
    pub fn render_for(&self, mode: RootMode) -> String {
        match (self.as_root, mode) {
            (true, RootMode::Su) => format!("su -c {}", sh_quote(&self.render())),
            _ => self.render(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Cmd;
    use crate::model::phone::RootMode;

    #[test]
    fn renders_quoted_argv() {
        let c = Cmd::new("tar").args(["-c", "-f", "-", "-C", "/storage/emulated/0", "My Photos"]);
        assert_eq!(c.render(), "tar -c -f - -C /storage/emulated/0 'My Photos'");
        assert_eq!(c.program(), "tar");
        assert_eq!(c.argv().len(), 7);
    }

    #[test]
    fn quiet_appends_stderr_redirect() {
        assert_eq!(Cmd::new("ls").arg("x").quiet().render(), "ls x 2>/dev/null");
    }

    #[test]
    fn a_confirmed_command_answers_only_when_it_ended_well() {
        let c = Cmd::new("tar").args(["-x", "-C", "a b"]).confirmed();
        assert_eq!(c.render(), "tar -x -C 'a b' && echo @ok");
        assert_eq!(
            c.clone().root().render_for(RootMode::Su),
            "su -c 'tar -x -C '\\''a b'\\'' && echo @ok'"
        );
        assert_eq!(c.argv().len(), 4, "not an argument");
    }

    #[test]
    fn an_end_mark_comes_whatever_the_command_ends_with() {
        let c = Cmd::new("find").args(["/a b", "-type", "f"]).end_marked();
        assert_eq!(c.render(), "find '/a b' -type f; echo @end $?");
        assert_eq!(
            c.clone().root().render_for(RootMode::Su),
            "su -c 'find '\\''/a b'\\'' -type f; echo @end $?'"
        );
        let out = |stdout: &str| crate::device::CmdOutput {
            code: 0,
            stdout: stdout.as_bytes().to_vec(),
            stderr: String::new(),
        };
        assert_eq!(out("x\ny\n@end 1\n").end_mark(), Some(("x\ny\n".into(), 1)));
        assert_eq!(out("@end 0\n").end_mark(), Some((String::new(), 0)));
        assert_eq!(out("x\ny\n").end_mark(), None);
        // A name can hold a `\r`. adb on Windows writes one before each line break.
        assert_eq!(out("x\r\n\r@end 0\n").end_mark(), None);
        assert_eq!(out("x\r\n@end 0\n").end_mark(), Some(("x\r\n".into(), 0)));
        assert_eq!(
            out("x\r\r\ny\r\n@end 0\r\n").end_mark(),
            Some(("x\r\ny\n".into(), 0))
        );
        // After names that each end in a NUL byte.
        assert_eq!(
            out("x\ny\0z\0@end 0\n").end_mark(),
            Some(("x\ny\0z\0".into(), 0))
        );
    }

    #[test]
    fn root_rendering_depends_on_mode() {
        let c = Cmd::new("id").root();
        assert_eq!(c.render_for(RootMode::Adbd), "id");
        assert_eq!(c.render_for(RootMode::Su), "su -c id");
        let c = Cmd::new("ls").arg("a b").root();
        assert_eq!(c.render_for(RootMode::Su), "su -c 'ls '\\''a b'\\'''");
        assert_eq!(Cmd::new("id").render_for(RootMode::Su), "id");
    }
}
