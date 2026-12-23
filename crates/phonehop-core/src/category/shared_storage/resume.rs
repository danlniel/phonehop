//! Which file a broken stream left cut short on the phone (spec §8.5).
//!
//! The phone's `tar` writes one file after the other, each to its final name, and gives it
//! the backup's date only after its last byte. So in a stream that broke, every file before
//! the one it was writing arrived whole. Walking back from the last file sent, that one is
//! the first file tar got to: the backup's file itself, size and date (then the stream broke
//! after it, and nothing is cut short), or one that is not larger than the backup's (a
//! larger one is somebody else's), not what the phone had there before (tar never reached
//! it) and dated while the stream ran (an older or later date: somebody put it there). A
//! stream that ended with every file whole has nothing cut short, and a file that a later
//! stream reached is that stream's to judge. Any other file that differs is the user's.

use std::collections::{HashMap, HashSet};

use crate::device::storage::storage_key;
use crate::journal::{LoggedFile, LoggedStream};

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
    // The latest end of a newer stream: a stream that has no time of its own (phonehop 0.2)
    // ended before it.
    let mut newer_until: Option<u64> = None;
    for s in streams.iter().rev() {
        let until = s.until.or(newer_until);
        newer_until = newer_until.max(s.until);
        let keys: Vec<String> = s.files.iter().map(|f| storage_key(&f.path, sdk)).collect();
        if s.whole {
            r.reached.extend(keys);
            continue;
        }
        let while_it_ran = |mtime: u64| {
            let after = until.is_some_and(|t| mtime > t.saturating_add(CLOCK_SLACK_SECS));
            let before = s
                .from
                .is_some_and(|t| mtime.saturating_add(CLOCK_SLACK_SECS) < t);
            !after && !before
        };
        let whole =
            |f: &LoggedFile, there: (u64, u64)| (f.size, f.mtime) == (Some(there.0), Some(there.1));
        // A log of phonehop 0.2 knows neither sizes nor dates: its last file on the phone is
        // the one it was writing, cut short unless somebody changed it later.
        let old = |f: &LoggedFile| f.size.is_none();
        let last = s.files.iter().zip(&keys).rposition(|(f, key)| {
            on_phone.get(key).is_some_and(|&there| {
                old(f)
                    || whole(f, there)
                    || (f.size.is_none_or(|of| there.0 <= of)
                        && f.was != Some(there)
                        && while_it_ran(there.1))
            })
        });
        // tar dates a file after its last byte: one with the backup's date but fewer bytes is
        // tar's work, wherever it is in the stream, and not whole.
        for (f, key) in s.files.iter().zip(&keys) {
            let there = on_phone.get(key).copied();
            let short = there
                .is_some_and(|t| f.mtime == Some(t.1) && f.size.is_some_and(|size| t.0 < size));
            if short && f.was != there && !r.reached.contains(key) {
                r.cut_short.insert(key.clone());
            }
        }
        let Some(last) = last else {
            continue;
        };
        let (f, key) = (&s.files[last], &keys[last]);
        let there = on_phone[key];
        let cut = !whole(f, there) && (!old(f) || while_it_ran(there.1));
        if cut && !r.reached.contains(key) {
            r.cut_short.insert(key.clone());
        }
        r.reached.extend(keys[..=last].iter().cloned());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    was: None,
                })
                .collect(),
            from: Some(T - 600),
            until: Some(T),
            whole: false,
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

    /// The phone had c.jpg already, and this stream was to replace it, but never got there: it
    /// is not the file tar was writing.
    #[test]
    fn a_file_the_phone_had_and_tar_never_reached_does_not_count() {
        let mut s = stream(&["a.jpg", "b.jpg", "c.jpg"]);
        s.files[2].was = Some((100, 7));
        let on_phone = [("a.jpg", 1_200, T), ("c.jpg", 100, 7)];
        assert_eq!(cut(&[s], &on_phone), ["dcim/a.jpg"]);
    }

    /// Somebody made a small c.jpg after the stream broke, where c.jpg never arrived.
    #[test]
    fn a_file_made_after_the_stream_does_not_hide_the_one_cut_short() {
        let on_phone = [("a.jpg", 1_200, T), ("c.jpg", 10, T + 3_600)];
        assert_eq!(
            cut(&[stream(&["a.jpg", "b.jpg", "c.jpg"])], &on_phone),
            ["dcim/a.jpg"]
        );
    }

    /// A file dated before the stream began was not written by it: somebody put an older
    /// version there.
    #[test]
    fn a_file_dated_before_the_stream_is_not_its_cut() {
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 1_200, T - 7_200)];
        assert!(cut(&[stream(&["a.jpg", "b.jpg"])], &on_phone).is_empty());
    }

    /// A stream in which every file arrived whole has nothing cut short, whatever the phone
    /// holds now.
    #[test]
    fn a_whole_stream_has_no_cut() {
        let mut s = stream(&["a.jpg", "b.jpg"]);
        s.whole = true;
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 1_200, T)];
        assert!(cut(&[s], &on_phone).is_empty());
    }

    /// A newer stream wrote b.jpg whole; the older log's word about it no longer counts.
    #[test]
    fn a_file_a_later_stream_reached_is_not_cut_by_an_earlier_one() {
        let mut old = stream(&["a.jpg", "b.jpg"]);
        (old.folder, old.from, old.until) = (None, None, None);
        for f in &mut old.files {
            (f.size, f.mtime) = (None, None);
        }
        for whole in [false, true] {
            let mut newer = stream(&["b.jpg", "c.jpg"]);
            newer.whole = whole;
            // c.jpg arrived whole; then the user changed b.jpg.
            let on_phone = [
                ("a.jpg", 3_000, 1),
                ("b.jpg", 10, T + 3_600),
                ("c.jpg", 3_000, 1),
            ];
            assert!(cut(&[old.clone(), newer], &on_phone).is_empty(), "{whole}");
        }
    }

    /// An older log without times claims b.jpg. A newer stream wrote b.jpg whole and broke in
    /// c.jpg, which the user then deleted, as phonehop told them to; then they changed b.jpg.
    /// A date after the newer stream is the user's in the older one, too.
    #[test]
    fn an_older_log_takes_its_time_from_a_newer_stream() {
        let mut old = stream(&["a.jpg", "b.jpg"]);
        (old.folder, old.from, old.until) = (None, None, None);
        for f in &mut old.files {
            (f.size, f.mtime) = (None, None);
        }
        let newer = stream(&["b.jpg", "c.jpg"]);
        let on_phone = [("a.jpg", 3_000, 1), ("b.jpg", 10, T + 3_600)];
        assert!(cut(&[old, newer], &on_phone).is_empty());
    }

    /// tar dates a file after its last byte: a file with the backup's date but fewer bytes is
    /// tar's work and not whole, wherever it is in the stream.
    #[test]
    fn the_backups_date_with_fewer_bytes_is_cut_short() {
        let on_phone = [("a.jpg", 0, 1), ("b.jpg", 1_200, T)];
        for streams in [
            vec![stream(&["a.jpg"])],
            vec![stream(&["a.jpg", "b.jpg", "c.jpg"])],
        ] {
            let cut = cut(&streams, &on_phone);
            assert!(cut.contains(&"dcim/a.jpg".to_string()), "{cut:?}");
        }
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
