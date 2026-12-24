//! Fake phone: its files, found the way Android finds them: links are followed, and in
//! shared storage a name exists once, whatever its case.

use std::collections::{BTreeMap, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Dir { mtime: u64 },
    File { data: Vec<u8>, mtime: u64 },
    Link { target: String, mtime: u64 },
}

pub(super) const NOT_FOUND: &str = "No such file or directory";
pub(super) const NOT_A_FOLDER: &str = "Not a directory";

/// What to do with a link at the very end of a path.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Last {
    Follow,
    Keep,
}

/// Where a path leads.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub path: String,
    /// How many names at its end do not exist (yet).
    pub missing: usize,
}

#[derive(Debug)]
pub(super) struct Tree {
    nodes: BTreeMap<String, Node>,
    /// For shared storage: the path as the phone compares it → the path as it was written.
    folded: BTreeMap<String, String>,
    /// Android 11+ folds every script, the versions before only a–z.
    unicode: bool,
    /// Nobody has entered the PIN since the phone started.
    pub locked: bool,
}

/// Is this encrypted until the first unlock? Shared storage and most app data are
/// (Android's file-based encryption); `/data/user_de` is not.
pub(super) fn needs_unlock(path: &str) -> bool {
    [
        "/storage/emulated/0",
        "/data/media/0",
        "/data/data",
        "/data/user/0",
    ]
    .iter()
    .any(|top| {
        path.strip_prefix(top)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// The letters with one accent up to U+017F, by accent: composed letters, their base letters.
const ACCENTS: [(char, &str, &str); 13] = [
    ('\u{300}', "ÀÈÌÒÙàèìòùǸǹ", "AEIOUaeiouNn"),
    (
        '\u{301}',
        "ÁÉÍÓÚÝáéíóúýĆćĹĺŃńŔŕŚśŹź",
        "AEIOUYaeiouyCcLlNnRrSsZz",
    ),
    (
        '\u{302}',
        "ÂÊÎÔÛâêîôûĈĉĜĝĤĥĴĵŜŝŴŵŶŷ",
        "AEIOUaeiouCcGgHhJjSsWwYy",
    ),
    ('\u{303}', "ÃÑÕãñõĨĩŨũ", "ANOanoIiUu"),
    ('\u{304}', "ĀāĒēĪīŌōŪū", "AaEeIiOoUu"),
    ('\u{306}', "ĂăĔĕĞğĬĭŎŏŬŭ", "AaEeGgIiOoUu"),
    ('\u{307}', "ĊċĖėĠġİŻż", "CcEeGgIZz"),
    ('\u{308}', "ÄËÏÖÜäëïöüÿŸ", "AEIOUaeiouyY"),
    ('\u{30a}', "ÅåŮů", "AaUu"),
    ('\u{30b}', "ŐőŰű", "OoUu"),
    ('\u{30c}', "ČčĎďĚěŇňŘřŠšŤťŽž", "CcDdEeNnRrSsTtZz"),
    ('\u{327}', "ÇçĢģĶķĻļŅņŖŗŞşŢţ", "CcGgKkLlNnRrSsTt"),
    ('\u{328}', "ĄąĘęĮįŲų", "AaEeIiUu"),
];

/// A path the way Android 11+ compares it: decomposed, then case-folded. Written for this
/// fake alone, so it can catch a mistake in phonehop. It knows Latin accents, not every script.
fn fold_unicode(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        match c {
            'ß' | 'ẞ' => out.push_str("ss"),
            'ſ' => out.push('s'),
            'ς' => out.push('σ'),
            c => {
                let accent = ACCENTS.iter().find_map(|(accent, from, to)| {
                    let at = from.chars().position(|f| f == c)?;
                    Some((to.chars().nth(at)?, *accent))
                });
                let (base, accent) = accent.map_or((c, None), |(b, a)| (b, Some(a)));
                out.extend(base.to_lowercase());
                out.extend(accent);
            }
        }
    }
    out
}

impl Tree {
    pub fn new(sdk: u32) -> Tree {
        Tree {
            nodes: BTreeMap::new(),
            folded: BTreeMap::new(),
            unicode: sdk >= 30,
            locked: false,
        }
    }

    /// The path as the phone compares it. None outside shared storage, where every byte counts.
    fn fold(&self, path: &str) -> Option<String> {
        if !path.starts_with("/storage/") && !path.starts_with("/data/media/") {
            return None;
        }
        Some(if self.unicode {
            fold_unicode(path)
        } else {
            path.to_ascii_lowercase()
        })
    }

    /// Only what was written as exactly `path`.
    pub fn get(&self, path: &str) -> Option<&Node> {
        self.nodes.get(path)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Node)> {
        self.nodes.iter()
    }

    /// `path` and everything below it.
    pub fn under(&self, path: &str) -> impl Iterator<Item = (&String, &Node)> {
        let below = format!("{path}/");
        self.nodes
            .iter()
            .filter(move |(p, _)| *p == path || p.starts_with(&below))
    }

    fn set(&mut self, path: &str, node: Node) {
        if let Some(key) = self.fold(path) {
            self.folded.insert(key, path.to_string());
        }
        self.nodes.insert(path.to_string(), node);
    }

    /// Removes `path` and everything below it.
    pub fn remove(&mut self, path: &str) {
        let gone: Vec<String> = self.under(path).map(|(p, _)| p.clone()).collect();
        for p in gone {
            if let Some(key) = self.fold(&p) {
                self.folded.remove(&key);
            }
            self.nodes.remove(&p);
        }
    }

    pub fn walk(&self, path: &str, last: Last) -> Result<Place, &'static str> {
        let names = |p: &str| -> Vec<String> {
            p.split('/')
                .filter(|n| !n.is_empty() && *n != ".")
                .map(str::to_string)
                .collect()
        };
        let mut todo: VecDeque<String> = names(path).into();
        let (mut at, mut missing, mut links) = (String::new(), 0usize, 0);
        while let Some(name) = todo.pop_front() {
            if name == ".." {
                at.truncate(parent(&at).len());
                missing = missing.saturating_sub(1);
                continue;
            }
            let mut next = format!("{at}/{name}");
            if missing == 0 && !self.nodes.contains_key(&next) {
                if let Some(p) = self.fold(&next).and_then(|key| self.folded.get(&key)) {
                    next = p.clone();
                }
            }
            match self.nodes.get(&next).filter(|_| missing == 0) {
                None => missing += 1,
                Some(Node::Link { target, .. }) if !todo.is_empty() || last == Last::Follow => {
                    links += 1;
                    if links > 40 {
                        return Err("Too many symbolic links encountered");
                    }
                    if target.starts_with('/') {
                        at.clear();
                    }
                    for n in names(target).into_iter().rev() {
                        todo.push_front(n);
                    }
                    continue;
                }
                Some(Node::File { .. }) if !todo.is_empty() => return Err(NOT_A_FOLDER),
                Some(_) => {}
            }
            at = next;
        }
        Ok(Place { path: at, missing })
    }

    /// How many names of `path` come after a link that leads nowhere, if there is such a link.
    /// `mkdir -p` takes the link for a folder that exists, and fails below it.
    pub fn below_a_dead_link(&self, path: &str) -> Option<usize> {
        let slashes: Vec<usize> = path.match_indices('/').map(|(i, _)| i).skip(1).collect();
        slashes.iter().enumerate().find_map(|(n, end)| {
            let above = &path[..*end];
            let place = self.walk(above, Last::Keep).ok()?;
            let is_link = matches!(self.nodes.get(&place.path), Some(Node::Link { .. }));
            let leads_nowhere = self
                .walk(above, Last::Follow)
                .is_ok_and(|place| place.missing > 0);
            (place.missing == 0 && is_link && leads_nowhere).then(|| slashes.len() - n)
        })
    }

    /// What `path` leads to, links followed.
    pub fn look(&self, path: &str) -> Result<(String, &Node), &'static str> {
        if self.locked && needs_unlock(path) {
            return Err(NOT_FOUND);
        }
        let place = self.walk(path, Last::Follow)?;
        let node = self.nodes.get(&place.path).ok_or(NOT_FOUND)?;
        Ok((place.path, node))
    }

    /// Writes `node` at `path`, and the folders above it.
    pub fn put(&mut self, path: &str, node: Node) -> Result<(), &'static str> {
        let place = self.walk(path, Last::Keep)?;
        let mut above = parent(&place.path);
        let mut new = Vec::new();
        while !above.is_empty() && !self.nodes.contains_key(above) {
            new.push(above.to_string());
            above = parent(above);
        }
        for dir in new {
            self.set(&dir, Node::Dir { mtime: 0 });
        }
        self.set(&place.path, node);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::storage::storage_key;

    fn file(tree: &mut Tree, path: &str) {
        let node = Node::File {
            data: Vec::new(),
            mtime: 1,
        };
        tree.put(path, node).unwrap();
    }

    #[test]
    fn paths_follow_links_and_stop_at_files() {
        let mut t = Tree::new(34);
        file(&mut t, "/data/data/com.x/files/f");
        let link = |target: &str| Node::Link {
            target: target.into(),
            mtime: 0,
        };
        t.put("/data/data/com.x/l", link("files")).unwrap();
        t.put("/data/data/com.x/abs", link("/data/data/com.x/files/f"))
            .unwrap();
        t.put("/data/data/com.x/loop", link("loop")).unwrap();
        let at = |p: &str| t.look(p).map(|(path, _)| path);
        for p in ["l/f", "l/../files/./f", "abs"] {
            assert_eq!(
                at(&format!("/data/data/com.x/{p}")).as_deref(),
                Ok("/data/data/com.x/files/f"),
                "{p}"
            );
        }
        assert_eq!(at("/data/data/com.x/files/f/x"), Err(NOT_A_FOLDER));
        assert_eq!(at("/data/data/com.x/none"), Err(NOT_FOUND));
        assert!(at("/data/data/com.x/loop").is_err());
        let new = t.walk("/data/data/com.x/a/b/../c", Last::Follow).unwrap();
        assert_eq!(new.path, "/data/data/com.x/a/c");
        assert_eq!(new.missing, 2);
    }

    #[test]
    fn a_name_in_shared_storage_exists_once() {
        for (sdk, first, second, same) in [
            (29, "DCIM/A.jpg", "dcim/a.JPG", true),
            (29, "É.txt", "é.txt", false),
            (30, "É.txt", "e\u{301}.txt", true),
            (34, "Weiß.txt", "WEISS.txt", true),
            (34, "ΌΔΟΣ.txt", "Όδος.txt", true),
            (34, "a.txt", "ä.txt", false),
        ] {
            let mut t = Tree::new(sdk);
            file(&mut t, &format!("/storage/emulated/0/{first}"));
            let second = format!("/storage/emulated/0/{second}");
            assert_eq!(t.look(&second).is_ok(), same, "{sdk} {first} {second}");
            file(&mut t, &second);
            assert_eq!(t.get(&second).is_some(), !same, "the first name stays");
            t.remove(&format!("/storage/emulated/0/{first}"));
            assert_eq!(t.look(&second).is_ok(), !same);
        }
        let mut t = Tree::new(34);
        file(&mut t, "/data/data/com.x/A");
        assert_eq!(t.look("/data/data/com.x/a"), Err(NOT_FOUND));
    }

    /// This fake and phonehop fold names each in its own way, so a mistake in one shows. They
    /// must agree on every letter the fake knows with its accents, and what the fake takes for
    /// one name, whatever the script, must be one name for phonehop. The other way round
    /// phonehop may fold more: a file it takes for the phone's own is kept.
    #[test]
    fn phonehop_compares_names_as_this_phone_does() {
        let letters = ('!'..='\u{17f}').filter(|c| *c != '\u{ad}'); // the fake shows it
        let mut known: Vec<String> = letters.map(String::from).collect();
        for (accent, from, to) in ACCENTS {
            for (letter, base) in from.chars().zip(to.chars()) {
                assert_eq!(
                    storage_key(&letter.to_string(), 34),
                    storage_key(&format!("{base}{accent}"), 34),
                    "{letter}"
                );
                known.push(format!("{base}{accent}"));
            }
        }
        for sdk in [29, 34] {
            let tree = Tree::new(sdk);
            let fold = |name: &str| tree.fold(&format!("/storage/{name}")).unwrap();
            let (mut phones, mut ours) = (BTreeMap::new(), BTreeMap::new());
            for name in &known {
                let (phone, key) = (fold(name), storage_key(name, sdk));
                let before = phones.entry(phone.clone()).or_insert_with(|| key.clone());
                assert_eq!(*before, key, "{sdk} {name}: phonehop tells it apart");
                let before = ours.entry(key).or_insert_with(|| phone.clone());
                assert_eq!(*before, phone, "{sdk} {name}: only phonehop does not");
            }
            // The other letters the fake folds: those with a lower case.
            for c in '!'..=char::MAX {
                let lower: String = c.to_lowercase().collect();
                if lower.chars().eq([c]) {
                    continue;
                }
                let name = c.to_string();
                if fold(&name) == fold(&lower) {
                    assert_eq!(storage_key(&name, sdk), storage_key(&lower, sdk), "{name}");
                }
            }
        }
    }

    #[test]
    fn every_accent_has_its_base_letter() {
        for (accent, from, to) in ACCENTS {
            assert_eq!(from.chars().count(), to.chars().count(), "{accent:?}");
        }
    }
}
