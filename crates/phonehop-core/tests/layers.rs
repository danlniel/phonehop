//! The layer rules of docs/architecture.md: which module may use which.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const HELPERS: [&str; 14] = [
    "atomic_file",
    "base64",
    "checksum",
    "counting_reader",
    "error",
    "html",
    "local_time",
    "plist",
    "private",
    "secret",
    "state_dir",
    "stop",
    "time",
    "xml",
];

/// What each layer may use besides itself and the small helpers.
const RULES: [(&str, &[&str]); 12] = [
    ("model", &[]),
    ("device", &["model"]),
    ("format", &["model"]),
    ("export_dir", &["model"]),
    ("iphone", &["format", "model"]),
    ("sms_backup", &[]),
    ("journal", &["device", "model"]),
    (
        "category",
        &[
            "iphone",
            "sms_backup",
            "journal",
            "export_dir",
            "format",
            "device",
            "model",
        ],
    ),
    (
        "engine",
        &[
            "iphone",
            "sms_backup",
            "category",
            "journal",
            "export_dir",
            "format",
            "device",
            "model",
        ],
    ),
    (
        "survey",
        &["category", "journal", "format", "device", "model"],
    ),
    // Only for tests. It compares the scripts that categories send.
    ("fake_phone", &["category", "device", "model"]),
    (
        "test_support",
        &[
            "engine",
            "sms_backup",
            "category",
            "journal",
            "export_dir",
            "format",
            "device",
            "model",
            "fake_phone",
        ],
    ),
];

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The code of a file without comments and without its tests module.
fn shipped_code(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let code = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
    code.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The names right after `path`, like `crate::`, also inside `use crate::{…}`.
fn names_after(path: &str, code: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (at, _) in code.match_indices(path) {
        let rest = &code[at + path.len()..];
        if let Some(list) = rest.strip_prefix('{') {
            let (mut depth, mut item) = (0, String::new());
            for c in list.chars() {
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    ',' if depth == 0 => found.extend(first_name(&std::mem::take(&mut item))),
                    _ if depth == 0 => item.push(c),
                    _ => {}
                }
            }
            found.extend(first_name(&item));
        } else {
            found.extend(first_name(rest));
        }
    }
    found
}

fn first_name(path: &str) -> Option<String> {
    let name: String = path
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Every shipped file: its module path below `src` and its code, in which each `super::…`
/// is written as `crate::…`.
fn shipped_files() -> Vec<(Vec<String>, String)> {
    let mut files = Vec::new();
    rust_files(&src(), &mut files);
    let mut out = Vec::new();
    for file in files {
        let rel = file.strip_prefix(src()).unwrap().with_extension("");
        let mut path: Vec<String> = rel.iter().map(|p| p.to_str().unwrap().into()).collect();
        if path[0] == "lib" || path.iter().any(|p| p == "tests") {
            continue;
        }
        if path.last().is_some_and(|p| p == "mod") {
            path.pop();
        }
        let mut code = shipped_code(&std::fs::read_to_string(&file).unwrap());
        for up in (1..=path.len()).rev() {
            let parent: String = path[..path.len() - up]
                .iter()
                .map(|p| format!("{p}::"))
                .collect();
            code = code.replace(&"super::".repeat(up), &format!("crate::{parent}"));
        }
        out.push((path, code));
    }
    out
}

/// Module → modules it uses, without the crate's own `Error`, `Result` and `VERSION`.
fn uses() -> BTreeMap<String, BTreeSet<String>> {
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, code) in shipped_files() {
        let mut used = names_after("crate::", &code);
        used.retain(|m| *m != path[0] && m.starts_with(|c: char| c.is_lowercase()));
        graph.entry(path[0].clone()).or_default().extend(used);
    }
    graph
}

#[test]
fn modules_use_only_the_layers_below_them() {
    let graph = uses();
    assert!(graph.len() > 10, "read too little: {graph:?}");
    let mut wrong = Vec::new();
    for (module, used) in &graph {
        let allowed: &[&str] = match RULES.iter().find(|(m, _)| m == module) {
            Some((_, list)) => list,
            None if HELPERS.contains(&module.as_str()) => &[],
            None => panic!("{module} has no place in the layers: add it here and to the docs"),
        };
        for u in used {
            if !allowed.contains(&u.as_str()) && !HELPERS.contains(&u.as_str()) {
                wrong.push(format!("{module} uses {u}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_category_uses_no_other_category() {
    let mut read = 0;
    for (path, code) in shipped_files() {
        let ["category", own, ..] = path.iter().map(String::as_str).collect::<Vec<_>>()[..] else {
            continue;
        };
        read += 1;
        for other in names_after("crate::category::", &code) {
            assert!(
                other == own || other == "phone_tar",
                "{} uses {other}",
                path.join("::")
            );
        }
    }
    assert!(read > 10, "read too little: {read}");
}

#[test]
fn the_engine_builds_no_phone_command() {
    for (path, code) in shipped_files() {
        if path[0] == "engine" {
            let used = names_after("crate::device::", &code);
            assert!(!used.contains("cmd"), "{} uses Cmd", path.join("::"));
        }
    }
}

/// The rule test is worth something only if it sees every way of naming a module.
#[test]
fn every_form_of_a_path_is_seen() {
    let file = "use crate::device::cmd::Cmd;\nuse crate::{Error, format::{BackupDir, x::Y}, journal};\n\
         // crate::comment::x\nlet a = crate::engine::run();\n#[cfg(test)]\nmod tests { use crate::fake_phone::X; }";
    // Git may check the files out with Windows line endings.
    for text in [file.to_string(), file.replace('\n', "\r\n")] {
        let seen: Vec<String> = names_after("crate::", &shipped_code(&text))
            .into_iter()
            .collect();
        assert_eq!(seen, ["Error", "device", "engine", "format", "journal"]);
    }
}
