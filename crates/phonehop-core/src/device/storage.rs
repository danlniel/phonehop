//! Free space in the phone's shared storage.

use crate::Result;
use crate::device::cmd::Cmd;
use crate::device::parse::parse_df_available_kb;
use crate::device::{Device, STORAGE_ROOT};

/// Space a restore leaves free on the phone: Android slows down and apps fail when storage
/// is nearly full, and folders and file system overhead are not counted per file.
pub const RESTORE_RESERVE_BYTES: u64 = 100 * 1024 * 1024;

/// A path in shared storage as the phone compares it: two paths with the same key are the
/// same file there.
pub use crate::model::storage_name::storage_key;

fn df() -> Cmd {
    Cmd::new("df").args(["-k", STORAGE_ROOT])
}

/// Free bytes on the phone. An answer without them is an error.
pub fn free_space(dev: &dyn Device) -> Result<u64> {
    let df = df();
    let kb = parse_df_available_kb(&dev.run(&df)?.check(&df)?.text())?;
    Ok(kb.saturating_mul(1024))
}

/// Free bytes on the phone, or None when its answer does not say.
pub fn free_space_if_told(dev: &dyn Device) -> Result<Option<u64>> {
    let kb = parse_df_available_kb(&dev.run(&df())?.text());
    Ok(kb.ok().map(|kb| kb.saturating_mul(1024)))
}

#[cfg(test)]
mod tests {
    use super::storage_key;

    #[test]
    fn names_compare_as_on_the_phone() {
        for sdk in [28, 29, 30, 37] {
            assert_eq!(storage_key("DCIM/A.JPG", sdk), "dcim/a.jpg");
        }
        assert_eq!(storage_key("DCIM/Ä.JPG", 29), "dcim/Ä.jpg");
        assert_eq!(storage_key("DCIM/Ä.JPG", 30), "dcim/a\u{308}.jpg");
    }

    /// From Android 11 the kernel folds case fully, and older kernels also leave out
    /// characters nobody sees. Android 10 and older fold only a to z.
    #[test]
    fn names_fold_fully_from_android_11() {
        for (a, b) in [
            ("Download/Straße.pdf", "Download/STRASSE.pdf"),
            ("Download/ẞ.pdf", "Download/ss.pdf"),
            ("Download/ΟΔΟΣ", "Download/οδος"),
            ("Download/ﬁle.txt", "Download/FILE.txt"),
            ("Download/a\u{ad}b.txt", "Download/ab.txt"),
            ("Download/a\u{200b}b\u{feff}.txt", "Download/ab.txt"),
            ("Download/\u{fb13}", "Download/\u{574}\u{576}"),
            ("Download/\u{1e9a}", "Download/a\u{2be}"),
            ("Download/10 \u{b5}m.txt", "Download/10 \u{3bc}m.txt"),
            (
                "Download/\u{1c80}\u{1c81}\u{1c82}",
                "Download/\u{432}\u{434}\u{43e}",
            ),
            (
                "Download/\u{1c83}\u{1c84}\u{1c85}",
                "Download/\u{441}\u{442}\u{442}",
            ),
            (
                "Download/\u{1c86}\u{1c87}\u{1c88}",
                "Download/\u{44a}\u{463}\u{a64b}",
            ),
        ] {
            assert_eq!(storage_key(a, 30), storage_key(b, 30), "{a} {b}");
            assert_ne!(storage_key(a, 29), storage_key(b, 29), "{a} {b}");
        }
    }

    /// An accent can be part of its letter or a character of its own, and several accents can
    /// come in any order. A Mac writes the separate form, most keyboards the other one.
    #[test]
    fn accents_compare_the_same_however_they_are_written_from_android_11() {
        for (a, b) in [
            ("Download/Caf\u{e9}.pdf", "Download/Cafe\u{301}.pdf"),
            ("Download/CAF\u{c9}.pdf", "Download/cafe\u{301}.pdf"),
            // Two accents: in one character, in two, in three, and the other way round.
            ("Download/\u{1ec7}", "Download/e\u{323}\u{302}"),
            ("Download/\u{1ec7}", "Download/\u{ea}\u{323}"),
            ("Download/\u{1ec7}", "Download/E\u{302}\u{323}"),
            // An invisible character between them. The kernel puts accents in order only up to
            // it, so these are two names there. One here, which is the safe side.
            ("Download/\u{1ec7}", "Download/e\u{302}\u{34f}\u{323}"),
            // Korean, Japanese, Cyrillic, Greek.
            ("Download/\u{d55c}", "Download/\u{1112}\u{1161}\u{11ab}"),
            ("Download/\u{304c}", "Download/\u{304b}\u{3099}"),
            ("Download/\u{419}", "Download/\u{438}\u{306}"),
            ("Download/\u{38c}", "Download/\u{3bf}\u{301}"),
            ("Download/\u{1fb3}", "Download/\u{391}\u{399}"),
            // Signs that are the same letter to Unicode.
            ("Download/\u{212b}", "Download/\u{e5}"),
            ("Download/\u{1e9b}", "Download/s\u{307}"),
            ("Download/\u{130}", "Download/i\u{307}"),
        ] {
            assert_eq!(storage_key(a, 30), storage_key(b, 30), "{a} {b}");
            assert_ne!(storage_key(a, 29), storage_key(b, 29), "{a} {b}");
        }
        for (a, b) in [
            ("Caf\u{e9}", "Cafe"),
            ("\u{e9}", "\u{e8}"),
            ("\u{131}", "i"),
        ] {
            assert_ne!(storage_key(a, 30), storage_key(b, 30), "{a} {b}");
        }
    }
}
