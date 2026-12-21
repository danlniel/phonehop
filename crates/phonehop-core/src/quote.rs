/// Quote one argument for the phone's POSIX shell. The only way phone commands get built.
pub fn sh_quote(s: &str) -> String {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"-_./=:@%+,".contains(&b);
    if !s.is_empty() && s.bytes().all(safe) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::sh_quote;

    #[test]
    fn safe_strings_are_left_alone() {
        assert_eq!(sh_quote("tar"), "tar");
        assert_eq!(sh_quote("/storage/emulated/0"), "/storage/emulated/0");
        assert_eq!(sh_quote("-c"), "-c");
    }

    #[test]
    fn unsafe_strings_are_single_quoted() {
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("with space"), "'with space'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote("$HOME"), "'$HOME'");
        assert_eq!(sh_quote("a*b"), "'a*b'");
        assert_eq!(sh_quote("é"), "'é'");
    }

    #[cfg(unix)]
    #[test]
    fn real_shell_round_trip() {
        let cases = [
            "plain",
            "with space",
            "it's",
            "$(rm -rf /)",
            "`id`",
            "a\nb",
            "é ü 😀",
            "*",
            "\\",
            "'\"'",
        ];
        for case in cases {
            let script = format!("printf '%s' {}", sh_quote(case));
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                case,
                "case {case:?}"
            );
        }
    }
}
