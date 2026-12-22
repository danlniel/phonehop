use crate::device::quote::sh_quote;

/// How root commands are run on a phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RootMode {
    None,
    /// adbd itself runs as root (emulators, `adb root` on userdebug builds).
    Adbd,
    /// A root manager's `su -c` (Magisk, KernelSU, APatch).
    Su,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    argv: Vec<String>,
    as_root: bool,
    quiet: bool,
}

impl Cmd {
    pub fn new(program: &str) -> Self {
        Cmd {
            argv: vec![program.to_string()],
            as_root: false,
            quiet: false,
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
    pub fn argv(&self) -> &[String] {
        &self.argv
    }
    pub fn program(&self) -> &str {
        &self.argv[0]
    }
    pub fn is_root(&self) -> bool {
        self.as_root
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
    use super::{Cmd, RootMode};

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
    fn root_rendering_depends_on_mode() {
        let c = Cmd::new("id").root();
        assert_eq!(c.render_for(RootMode::Adbd), "id");
        assert_eq!(c.render_for(RootMode::Su), "su -c id");
        let c = Cmd::new("ls").arg("a b").root();
        assert_eq!(c.render_for(RootMode::Su), "su -c 'ls '\\''a b'\\'''");
        assert_eq!(Cmd::new("id").render_for(RootMode::Su), "id");
    }
}
