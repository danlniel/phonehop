use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Normalize a tar entry path and refuse anything that could escape the restore folder.
pub fn safe_rel_path(p: &str) -> Result<String> {
    let bad = || Error::UnsafePath(p.to_string());
    if p.contains('\0') || p.starts_with('/') {
        return Err(bad());
    }
    let mut parts = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => return Err(bad()),
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(bad());
    }
    Ok(parts.join("/"))
}

/// Refuses a link that could lead out of its folder. An absolute target must be in one of
/// `own_folders`. `..` may only come first: after a name, which can be a link itself, nobody
/// but the phone knows what is above.
pub fn check_link_target(entry: &str, target: &str, own_folders: &[String]) -> Result<()> {
    let bad = || Error::UnsafePath(format!("{entry} -> {target}"));
    if target.is_empty() || target.contains('\0') {
        return Err(bad());
    }
    let (mut may_go_up, rest) = if target.starts_with('/') {
        let below = own_folders
            .iter()
            .find_map(|own| target.strip_prefix(own.as_str()));
        match below {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => (0, rest),
            _ => return Err(bad()),
        }
    } else {
        let folders = entry.split('/').filter(|c| !c.is_empty()).count();
        (folders.saturating_sub(1), target)
    };
    for name in rest.split('/') {
        match name {
            "" | "." => {}
            ".." if may_go_up > 0 => may_go_up -= 1,
            ".." => return Err(bad()),
            _ => may_go_up = 0,
        }
    }
    Ok(())
}

/// The file of a part a backup lists: only a plain relative path inside the backup folder
/// (no `..`, no root, no drive), since the backup may come from anyone.
pub fn part_file(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = Path::new(rel);
    let plain = !rel.is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if plain {
        Ok(root.join(p))
    } else {
        Err(Error::UnsafePath(rel.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_accepts_relative_paths() {
        assert_eq!(safe_rel_path("DCIM/a.jpg").unwrap(), "DCIM/a.jpg");
        assert_eq!(safe_rel_path("./DCIM//x/./a.jpg").unwrap(), "DCIM/x/a.jpg");
        assert_eq!(safe_rel_path("DCIM/").unwrap(), "DCIM");
        assert_eq!(
            safe_rel_path("My Files/it's é.txt").unwrap(),
            "My Files/it's é.txt"
        );
    }

    #[test]
    fn rejects_unsafe_paths() {
        for p in ["", "/etc/passwd", "../x", "DCIM/../../x", "a\0b", "."] {
            assert!(
                matches!(safe_rel_path(p), Err(Error::UnsafePath(_))),
                "{p:?}"
            );
        }
    }

    #[test]
    fn link_targets_must_stay_inside() {
        let own = ["/data/data/com.x".to_string()];
        for (entry, target) in [
            ("DCIM/a/link", "../b.jpg"),
            ("DCIM/a/link", "../../b.jpg"),
            ("DCIM/link", "b/./c.jpg"),
            ("link", "a..b/..c"),
            ("link", "/data/data/com.x"),
            ("a/link", "/data/data/com.x/files//usr/./bin"),
        ] {
            assert!(check_link_target(entry, target, &own).is_ok(), "{target}");
        }
        for (entry, target) in [
            ("DCIM/link", "../../etc"),
            ("link", ".."),
            ("link", ""),
            ("DCIM/link", "a\0b"),
            ("link", "/system"),
            ("link", "/data/data/com.xy/files"),
            ("link", "/data/data/com.x/../com.y"),
            // On the phone `a` can be a link, too: then `..` is not the folder it is in here.
            ("link", "a/.."),
            ("link", "d/e/l1/../../x"),
            ("a/b/link", "../c/../../x"),
        ] {
            assert!(check_link_target(entry, target, &own).is_err(), "{target}");
        }
        assert!(check_link_target("link", "/data/data/com.x/a", &[]).is_err());
    }
}
