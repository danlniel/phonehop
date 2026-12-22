//! `--exclude` patterns for the phone's `tar -c`.

use crate::device::quote::sh_quote;

/// The tar pattern for exactly this path. None for names whose escaping no phone was
/// checked with; Android's shared storage allows none of them, apart from the line break.
pub fn tar_pattern(rel: &str) -> Option<String> {
    if rel.contains(['*', '?', '\\', '\n', char::REPLACEMENT_CHARACTER]) {
        return None;
    }
    Some(format!("./{}", rel.replace('[', "\\[").replace(']', "\\]")))
}

/// Room for `--exclude` patterns in one phone command. It is also an argument of adb on the
/// computer, and Windows takes 32,767 characters for a whole command line.
pub const MAX_PATTERN_BYTES: usize = 24_000;

/// What this pattern takes in a phone command.
pub fn pattern_bytes(pattern: &str) -> usize {
    " --exclude ".len() + sh_quote(pattern).len()
}
