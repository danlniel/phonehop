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

pub fn check_link_target(entry: &str, target: &str) -> Result<()> {
    let bad = || Error::UnsafePath(format!("{entry} -> {target}"));
    if target.starts_with('/') || target.contains('\0') {
        return Err(bad());
    }
    let mut depth = entry.split('/').filter(|c| !c.is_empty()).count() as i64 - 1;
    for c in target.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return Err(bad());
                }
            }
            _ => depth += 1,
        }
    }
    Ok(())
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
        assert!(check_link_target("DCIM/a/link", "../b.jpg").is_ok());
        assert!(check_link_target("DCIM/link", "../../etc").is_err());
        assert!(check_link_target("DCIM/link", "/system").is_err());
    }
}
