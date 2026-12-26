//! Which files a backup leaves out, and which of them the phone can skip itself.

use std::collections::{HashMap, HashSet};

use crate::Result;
use crate::category::phone_tar::{MAX_PATTERN_BYTES, pattern_bytes, tar_pattern};
use crate::category::shared_storage::TopFolder;
use crate::device::cmd::Cmd;
use crate::device::parse::parse_stat_listing;
use crate::device::{Device, STORAGE_ROOT};

/// One piece of a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece {
    /// `*`: any run of characters.
    Any,
    /// `?`: one character.
    One,
    Plain(char),
}

/// The pieces of a rule. `\*`, `\?` and `\\` stand for the plain character; a backslash
/// before anything else is a backslash, as it always was.
fn pieces(rule: &str) -> Vec<Piece> {
    let mut v = Vec::new();
    let mut chars = rule.chars().peekable();
    while let Some(c) = chars.next() {
        v.push(match c {
            '\\' => match chars.next_if(|n| matches!(n, '*' | '?' | '\\')) {
                Some(plain) => Piece::Plain(plain),
                None => Piece::Plain('\\'),
            },
            '*' => Piece::Any,
            '?' => Piece::One,
            c => Piece::Plain(c),
        });
    }
    v
}

/// The rule as a path, with its wildcards as they are written.
fn as_path(rule: &str) -> String {
    let piece = |p: &Piece| match p {
        Piece::Any => '*',
        Piece::One => '?',
        Piece::Plain(c) => *c,
    };
    pieces(rule).iter().map(piece).collect()
}

/// The rule ends in a `*` that is a wildcard.
fn ends_in_any(rule: &str) -> bool {
    pieces(rule).last() == Some(&Piece::Any)
}

/// The rule that leaves out exactly `path` and what is below it, whatever its name holds.
pub fn exact_rule(path: &str) -> String {
    let mut rule = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '*' | '?' | '\\') {
            rule.push('\\');
        }
        rule.push(c);
    }
    rule
}

/// `*` matches any run of characters (including `/`), `?` matches one character; see
/// `pieces` for the backslash.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p = pieces(pattern);
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        let fits = |piece: &Piece| match piece {
            Piece::One => true,
            Piece::Plain(c) => *c == t[ti],
            Piece::Any => false,
        };
        if pi < p.len() && fits(&p[pi]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == Piece::Any {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == Piece::Any {
        pi += 1;
    }
    pi == p.len()
}

pub fn default_excluded(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    rel.split('/').any(|c| c == ".thumbnails")
        || name.starts_with(".trashed-")
        || name.starts_with(".pending-")
}

/// This rule of the user leaves out `rel`.
fn rule_matches(rule: &str, rel: &str) -> bool {
    let g = rule.trim_end_matches('/');
    glob_match(g, rel) || rel.starts_with(&format!("{}/", as_path(g)))
}

pub fn is_excluded(rel: &str, user: &[String]) -> bool {
    default_excluded(rel) || user.iter().any(|g| rule_matches(g, rel))
}

/// Excluded paths of one top folder that the phone's own tar leaves out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PhoneSkips {
    /// tar `--exclude` patterns, each matching exactly one path (and everything below it).
    pub(super) patterns: Vec<String>,
    /// How many files that leaves out.
    pub(super) files: u64,
    /// The user's rules that match something in this folder; all of them when the phone
    /// could not list it.
    pub used: Vec<String>,
}

/// True when the rules leave out `rel` and everything that is or could be below it.
/// `is_excluded` alone does not say that: `DCIM/?amera` matches a folder, not its files.
pub fn excludes_all_below(rel: &str, user: &[String]) -> bool {
    rel.split('/').any(|c| c == ".thumbnails")
        || user.iter().any(|rule| rule_covers_all_below(rule, rel))
}

/// The same for one rule of the user alone.
pub fn rule_covers_all_below(rule: &str, rel: &str) -> bool {
    let g = rule.trim_end_matches('/');
    let path = as_path(g);
    path == rel || rel.starts_with(&format!("{path}/")) || (ends_in_any(g) && glob_match(g, rel))
}

/// True when a rule like `DCIM/Camera/*` leaves out everything below `dir`, whatever its
/// name, but not `dir` itself.
fn excludes_all_inside(dir: &str, user: &[String]) -> bool {
    let inside = format!("{dir}/");
    user.iter()
        .any(|g| ends_in_any(g) && glob_match(g, &inside))
}

/// Works out what the exclude rules leave of `top`: its size without the excluded files,
/// and the excluded paths the phone can skip itself. Our own rules decide, on the phone's
/// file list; the phone only gets exact paths. What does not fit or cannot be written as an
/// exact path is filtered on the computer, as everything is once more by `copy_entries`.
pub fn plan_excludes(
    dev: &dyn Device,
    top: &TopFolder,
    excludes: &[String],
) -> Result<(u64, PhoneSkips)> {
    if excludes.is_empty() {
        // The built-in rules alone save little: not worth listing every file.
        return Ok((top.bytes, PhoneSkips::default()));
    }
    let find = Cmd::new("find")
        .arg(format!("{STORAGE_ROOT}/{}", top.name))
        .args(["-type", "f", "-exec", "stat", "-c", "%s %Y %n", "{}", "+"]);
    let out = dev.run(&find)?;
    if out.code != 0 && out.stdout.is_empty() {
        let skips = PhoneSkips {
            used: excludes.to_vec(),
            ..PhoneSkips::default()
        };
        return Ok((top.bytes, skips));
    }
    let prefix = format!("{STORAGE_ROOT}/");
    let mut kept = 0u64;
    // Excluded path, and whether only what is inside it goes -> (bytes, files) that saves.
    let mut left_out: HashMap<(String, bool), (u64, u64)> = HashMap::new();
    let mut folders: HashSet<String> = HashSet::new();
    let mut idle: Vec<&String> = excludes.iter().collect();
    for f in parse_stat_listing(&out.text()) {
        let Some(rel) = f.path.strip_prefix(&prefix) else {
            continue;
        };
        folders.extend(rel.match_indices('/').map(|(i, _)| rel[..i].to_string()));
        idle.retain(|rule| !rule_matches(rule, rel));
        if !is_excluded(rel, excludes) {
            kept += f.size;
            continue;
        }
        let key = rel
            .match_indices('/')
            .map(|(i, _)| &rel[..i])
            .find_map(|dir| {
                if excludes_all_below(dir, excludes) {
                    Some((dir.to_string(), false))
                } else if excludes_all_inside(dir, excludes) {
                    Some((dir.to_string(), true))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| (rel.to_string(), false));
        let saved = left_out.entry(key).or_default();
        saved.0 += f.size;
        saved.1 += 1;
    }
    // A line break in a name can make a folder look like a file, and a pattern takes along
    // everything below its path.
    left_out.retain(|(path, inside), _| {
        *inside || !folders.contains(path) || excludes_all_below(path, excludes)
    });
    let mut left_out: Vec<_> = left_out.into_iter().collect();
    left_out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let used = excludes.iter().filter(|r| !idle.contains(r)).cloned();
    let mut skips = PhoneSkips {
        used: used.collect(),
        ..PhoneSkips::default()
    };
    let mut room = MAX_PATTERN_BYTES;
    for ((path, inside), (_, files)) in left_out {
        let Some(mut pattern) = tar_pattern(&path) else {
            continue;
        };
        if inside {
            pattern.push_str("/*");
        }
        let len = pattern_bytes(&pattern);
        if len > room {
            continue; // a shorter one may still fit
        }
        room -= len;
        skips.patterns.push(pattern);
        skips.files += files;
    }
    Ok((kept, skips))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::shared_storage::tests::{R, back_up, with_files};

    /// `\*`, `\?` and `\\` stand for the plain character.
    #[test]
    fn a_backslash_makes_a_wildcard_plain() {
        let out = |rel: &str, rule: &str| is_excluded(rel, &[rule.to_string()]);
        assert!(out("Music/a*b", r"Music/a\*b"));
        assert!(!out("Music/axb", r"Music/a\*b"));
        assert!(out("Music/a?b", r"Music/a\?b"));
        assert!(!out("Music/axb", r"Music/a\?b"));
        assert!(out(r"Music/a\b", r"Music/a\\b"));
        assert!(!out("Music/ab", r"Music/a\\b"));
        // Below the folder, too; and a plain star with a wildcard after it.
        assert!(out("Mus*/x.mp3", r"Mus\*"));
        assert!(!out("Music/x.mp3", r"Mus\*"));
        assert!(out("Download/*old*.iso", r"Download/\**"));
        assert!(!out("Download/old.iso", r"Download/\**"));
        // A plain star at the end leaves out the folder, and not more.
        let rule = [r"Mus\*".to_string()];
        assert!(excludes_all_below("Mus*", &rule));
        assert!(!excludes_all_below("Music", &rule));
        assert!(!excludes_all_inside("Mus", &rule));
    }

    /// A rule that ends in a plain `*` leaves out what ends in one, and nothing below it: the
    /// phone must not skip such a folder whole.
    #[test]
    fn a_plain_star_at_the_end_covers_nothing_below() {
        let rule = [r"*\*".to_string()];
        assert!(is_excluded("Mus*", &rule));
        assert!(!is_excluded("Mus*/x.mp3", &rule));
        assert!(!excludes_all_below("Mus*", &rule));
        assert!(!rule_covers_all_below(&rule[0], "Mus*"));
    }

    /// A backslash before anything else is a backslash: Windows' `Download\big` matches
    /// nothing, as before.
    #[test]
    fn a_windows_path_still_matches_nothing() {
        let rule = [r"Download\big".to_string()];
        for rel in [
            "Download/big",
            "Download/big/a.iso",
            "Downloadbig",
            "Download",
        ] {
            assert!(!is_excluded(rel, &rule), "{rel}");
            assert!(!excludes_all_below(rel, &rule), "{rel}");
        }
    }

    /// `[` is no wildcard in a rule; the phone's tar gets it escaped.
    #[test]
    fn a_bracket_is_plain() {
        let rule = ["DCIM/a[1]".to_string()];
        assert!(is_excluded("DCIM/a[1]/x.jpg", &rule));
        assert!(!is_excluded("DCIM/a1/x.jpg", &rule));
        assert!(excludes_all_below("DCIM/a[1]", &rule));
        assert_eq!(tar_pattern("DCIM/a[1]").as_deref(), Some(r"./DCIM/a\[1\]"));
        assert_eq!(exact_rule("DCIM/a[1]"), "DCIM/a[1]");
    }

    /// The rule for a folder that is switched off leaves out that folder alone.
    #[test]
    fn an_exact_rule_names_one_folder() {
        let names = ["Music", "Mus*", "Musi?", r"Mu\sic", "Mu*?"];
        for name in names {
            let rule = [exact_rule(name)];
            for other in names {
                let rel = format!("{other}/x.mp3");
                assert_eq!(is_excluded(&rel, &rule), other == name, "{name}: {other}");
                assert_eq!(
                    excludes_all_below(other, &rule),
                    other == name,
                    "{name}: {other}"
                );
            }
        }
    }

    #[test]
    fn globs_and_excludes() {
        assert!(glob_match("*.tmp", "Download/a.tmp"));
        assert!(glob_match("DCIM/?amera", "DCIM/Camera"));
        assert!(!glob_match("*.tmp", "Download/a.tmpx"));
        assert!(default_excluded("DCIM/.thumbnails"));
        assert!(default_excluded("DCIM/.thumbnails/t.jpg"));
        assert!(default_excluded("DCIM/x/.trashed-1-b.jpg"));
        assert!(default_excluded("Pictures/.pending-1-c.jpg"));
        assert!(!default_excluded("DCIM/Camera/a.jpg"));
        assert!(is_excluded("Download/big/x.iso", &["Download/big".into()]));
        assert!(!is_excluded("Download/bigger/x", &["Download/big".into()]));
    }

    #[test]
    fn the_phone_never_skips_more_than_the_rules_say() {
        // `?amera` matches the folder but none of its files: they stay in the backup.
        let d = with_files(&["DCIM/Camera/a.jpg", "DCIM/Camera/b.txt"]);
        let (_, files, bytes, _) = back_up(&d, "DCIM", &["DCIM/?amera"]);
        assert_eq!((files.len(), bytes), (2, 10));

        // The same for a folder that is only named like a trashed file.
        let d = with_files(&["DCIM/.trashed-1-x/a.jpg", "DCIM/b/c.jpg"]);
        let (_, files, _, _) = back_up(&d, "DCIM", &["DCIM/b"]);
        assert_eq!(files, ["DCIM/.trashed-1-x/a.jpg"]);

        // Brackets are a wildcard for the phone's tar unless escaped.
        let d = with_files(&["Music/B [xy]/1", "Music/B x/1", "Music/B [xy] 2/1"]);
        let (_, files, _, tars) = back_up(&d, "Music", &["Music/B [xy]"]);
        assert_eq!(files, ["Music/B [xy] 2/1", "Music/B x/1"]);
        assert!(tars[0].contains(r"./Music/B \[xy\]"), "{tars:?}");
    }

    #[test]
    fn names_tar_could_misread_are_filtered_on_the_computer_only() {
        let odd = ["a*b", "a?b", r"a\b", "a\nb"];
        for name in odd {
            if cfg!(windows) && name.contains('\\') {
                continue; // there the fake phone's tar writer turns `\` into `/`
            }
            let d = with_files(&[&format!("Music/{name}/1"), "Music/other/1"]);
            let (stats, files, bytes, tars) = back_up(&d, "Music", &[&format!("Music/{name}/1")]);
            assert_eq!(files, ["Music/other/1"], "{name}");
            assert!((stats.files, stats.excluded, bytes) == (1, 1, 5), "{name}");
            assert!(!tars[0].contains("--exclude"), "{tars:?}");
        }
        let d = with_files(&["Music/it's \"q\"/1", "Music/it/1"]);
        let (_, files, _, tars) = back_up(&d, "Music", &["Music/it's \"q\""]);
        assert_eq!(files, ["Music/it/1"]);
        assert!(tars[0].contains("--exclude"), "{tars:?}");
    }

    #[test]
    fn wildcard_rules_become_exact_paths() {
        let d = with_files(&[
            "Download/a.iso",
            "Download/b/c.iso",
            "Download/big/x",
            "Download/k",
        ]);
        let (stats, files, bytes, tars) = back_up(&d, "Download", &["*.iso", "Download/bi*"]);
        assert_eq!(files, ["Download/k"]);
        assert_eq!((stats.excluded, bytes), (3, 5));
        for p in ["./Download/a.iso", "./Download/b/c.iso", "./Download/big "] {
            assert!(tars[0].contains(&format!("--exclude {p}")), "{p}: {tars:?}");
        }
    }

    #[test]
    fn many_excluded_files_stay_within_one_command_line() {
        let names: Vec<String> = (0..4000)
            .map(|i| format!("Download/a rather long file name number {i:05}.iso"))
            .collect();
        let d = with_files(&names.iter().map(String::as_str).collect::<Vec<_>>());
        d.put_file(&format!("{R}/Download/huge.iso"), &[1; 5000], 1);
        d.put_file(&format!("{R}/Download/keep"), b"k", 1);
        let (stats, files, bytes, tars) = back_up(&d, "Download", &["*.iso"]);
        assert_eq!(files, ["Download/keep"]);
        assert_eq!((stats.excluded, bytes), (4001, 1));
        assert!(tars[0].len() < 30_000, "{}", tars[0].len());
        assert!(
            tars[0].contains("./Download/huge.iso"),
            "the biggest go first"
        );
    }

    #[test]
    fn a_rule_for_all_inside_a_folder_needs_one_pattern() {
        let d = with_files(&["DCIM/Camera/a.jpg", "DCIM/Camera/s/b.jpg", "DCIM/k.jpg"]);
        let (stats, files, bytes, tars) = back_up(&d, "DCIM", &["DCIM/Camera/*"]);
        assert_eq!(files, ["DCIM/k.jpg"]);
        assert_eq!((stats.excluded, bytes), (2, 5));
        assert_eq!(tars[0].matches("--exclude").count(), 1, "{tars:?}");
    }

    /// Then nobody knows what a rule would have matched.
    #[test]
    fn every_rule_counts_as_used_when_the_phone_cannot_list_a_folder() {
        let d = with_files(&["DCIM/a.jpg"]);
        let top = TopFolder {
            name: "DCIM".into(),
            category: crate::model::category::CategoryId::Photos,
            bytes: 5,
        };
        let rules = ["DCIM/a.*".to_string(), "typo".to_string()];
        let used =
            |d: &crate::fake_phone::FakeDevice| plan_excludes(d, &top, &rules).unwrap().1.used;
        assert_eq!(used(&d), ["DCIM/a.*"]);
        d.fail_next_run(1, "find: broken");
        assert_eq!(used(&d), rules);
    }
}
