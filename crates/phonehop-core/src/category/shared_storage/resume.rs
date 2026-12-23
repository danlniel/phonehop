//! Which file a broken stream left cut short on the phone (spec §8.5).
//!
//! The phone's `tar` writes one file after the other, each to its final name, and gives it
//! the backup's date only after its last byte. So in a stream that broke, every file before
//! the one it was writing arrived whole. That one is the last file of the stream that is on
//! the phone and not larger than the backup's: files after it did not arrive, and a larger
//! file is somebody else's. It is cut short only if its date is not the backup's (then it is
//! whole) and not later than the stream (then somebody changed it since). A file that arrived
//! whole and was changed afterwards is the user's, like any other file of the phone.

use std::collections::{HashMap, HashSet};

use crate::device::storage::storage_key;
use crate::journal::LoggedStream;

/// How far the phone's clock may be from what the log says: a log notes the time every few
/// seconds while data flows, and adb takes a moment.
pub const CLOCK_SLACK_SECS: u64 = 30;

/// What streams that broke left on the phone, by `storage_key`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Resumed {
    /// The files `tar` was writing: phonehop's to finish.
    pub cut_short: HashSet<String>,
    /// Every file `tar` got to, whole or not.
    pub reached: HashSet<String>,
}

/// `streams` oldest first, `on_phone` the phone's files now (size and date by key).
pub fn resume(
    streams: &[LoggedStream],
    on_phone: &HashMap<String, (u64, u64)>,
    sdk: u32,
) -> Resumed {
    let mut r = Resumed::default();
    for s in streams.iter().rev() {
        let keys: Vec<String> = s.files.iter().map(|f| storage_key(&f.path, sdk)).collect();
        let last = s.files.iter().zip(&keys).rposition(|(f, key)| {
            let there = on_phone.get(key).map(|(size, _)| *size);
            there.is_some_and(|n| f.size.is_none_or(|of| n <= of))
        });
        let Some(last) = last else {
            continue;
        };
        let (f, key) = (&s.files[last], &keys[last]);
        let (size, mtime) = on_phone[key];
        let whole = f.size == Some(size) && f.mtime == Some(mtime);
        let changed_since = s
            .until
            .is_some_and(|until| mtime > until.saturating_add(CLOCK_SLACK_SECS));
        if !whole && !changed_since {
            r.cut_short.insert(key.clone());
        }
        r.reached.extend(keys[..=last].iter().cloned());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::LoggedFile;

    const T: u64 = 1_900_000_000;

    /// A stream of 3,000-byte files dated 1, until `T`.
    fn stream(names: &[&str]) -> LoggedStream {
        LoggedStream {
            folder: Some("DCIM".into()),
            files: names
                .iter()
                .map(|n| LoggedFile {
                    path: format!("DCIM/{n}"),
                    size: Some(3_000),
                    mtime: Some(1),
                })
                .collect(),
            until: Some(T),
        }
    }

    fn phone(files: &[(&str, u64, u64)]) -> HashMap<String, (u64, u64)> {
        let f = files
            .iter()
            .map(|(n, size, mtime)| (storage_key(&format!("DCIM/{n}"), 34), (*size, *mtime)));
        f.collect()
    }

    fn cut(streams: &[LoggedStream], on_phone: &[(&str, u64, u64)]) -> Vec<String> {
        let r = resume(streams, &phone(on_phone), 34);
        let mut cut: Vec<String> = r.cut_short.into_iter().collect();
        cut.sort();
        cut
    }

    #[test]
    fn the_file_tar_was_writing_is_cut_short() {
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 1_200, T)];
        assert_eq!(
            cut(&[stream(&["a.jpg", "b.jpg", "c.jpg"])], &on_phone),
            ["dcim/b.jpg"]
        );
        // Its last byte was written, its date not yet.
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 3_000, T)];
        assert_eq!(
            cut(&[stream(&["a.jpg", "b.jpg"])], &on_phone),
            ["dcim/b.jpg"]
        );
    }

    #[test]
    fn a_whole_file_changed_afterwards_is_the_users() {
        for size in [10, 3_000, 9_000] {
            let on_phone = [("a.jpg", size, T + 3_600), ("b.jpg", 1_200, T)];
            let streams = [stream(&["a.jpg", "b.jpg", "c.jpg"])];
            assert_eq!(cut(&streams, &on_phone), ["dcim/b.jpg"], "{size}");
        }
    }

    #[test]
    fn the_last_file_whole_and_then_changed_is_the_users() {
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 10, T + 3_600)];
        assert!(cut(&[stream(&["a.jpg", "b.jpg", "c.jpg"])], &on_phone).is_empty());
    }

    #[test]
    fn a_cut_between_two_files_leaves_nothing_to_replace() {
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 3_000, 1)];
        assert!(cut(&[stream(&["a.jpg", "b.jpg", "c.jpg"])], &on_phone).is_empty());
    }

    /// adb took more than arrived: the file being sent never got there, the one before it
    /// was cut. Somebody made a larger file with a name that did not arrive.
    #[test]
    fn files_that_did_not_arrive_do_not_count() {
        let on_phone = [("a.jpg", 900, T), ("b.jpg", 9_000, T + 5)];
        assert_eq!(
            cut(&[stream(&["a.jpg", "b.jpg", "c.jpg"])], &on_phone),
            ["dcim/a.jpg"]
        );
    }

    /// phonehop 0.2 logged paths only, in one list: the last one the phone has may be cut.
    #[test]
    fn an_older_log_finishes_only_its_last_file() {
        let mut old = stream(&["a.jpg", "b.jpg", "c.jpg"]);
        old.folder = None;
        old.until = None;
        for f in &mut old.files {
            (f.size, f.mtime) = (None, None);
        }
        let on_phone = [("a.jpg", 10, T + 3_600), ("b.jpg", 1_200, T)];
        assert_eq!(cut(&[old], &on_phone), ["dcim/b.jpg"]);
    }

    /// The second stream sent b.jpg again, whole, and broke in c.jpg.
    #[test]
    fn a_later_stream_has_the_last_word() {
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 3_000, 1), ("c.jpg", 10, T)];
        let streams = [stream(&["a.jpg", "b.jpg"]), stream(&["b.jpg", "c.jpg"])];
        assert_eq!(cut(&streams, &on_phone), ["dcim/c.jpg"]);
        // The second one broke before b.jpg arrived: the first one's word stands.
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 1_200, T)];
        assert_eq!(cut(&streams, &on_phone), ["dcim/b.jpg"]);
    }

    /// Without the phone's time, only the order tells.
    #[test]
    fn without_a_time_the_order_decides() {
        let mut s = stream(&["a.jpg", "b.jpg"]);
        s.until = None;
        let on_phone = [("a.jpg", 10, T + 3_600), ("b.jpg", 10, T + 3_600)];
        assert_eq!(cut(&[s], &on_phone), ["dcim/b.jpg"]);
    }
}
