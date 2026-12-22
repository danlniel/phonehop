//! The layer rules of docs/architecture.md: which module may use which.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const HELPERS: [&str; 7] = [
    "atomic_file",
    "checksum",
    "counting_reader",
    "error",
    "state_dir",
    "time",
    "xml",
];

/// What each layer may use besides itself and the small helpers.
const RULES: [(&str, &[&str]); 9] = [
    ("model", &[]),
    ("device", &["model"]),
    ("format", &["model"]),
    ("journal", &["device", "model"]),
    ("category", &["journal", "format", "device", "model"]),
    (
        "engine",
        &["category", "journal", "format", "device", "model"],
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
            "category",
            "journal",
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
    let code = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
    code.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The modules named right after `crate::`, also inside `use crate::{…}`.
fn used_modules(code: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (at, _) in code.match_indices("crate::") {
        let rest = &code[at + "crate::".len()..];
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

/// Module → modules it uses, without the crate's own `Error`, `Result` and `VERSION`.
fn uses() -> BTreeMap<String, BTreeSet<String>> {
    let mut files = Vec::new();
    rust_files(&src(), &mut files);
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in files {
        let rel = file.strip_prefix(src()).unwrap();
        let module = rel.iter().next().unwrap().to_str().unwrap();
        let module = module.trim_end_matches(".rs").to_string();
        if module == "lib" || rel.iter().any(|p| p == "tests") {
            continue;
        }
        // In foo.rs and foo/mod.rs `super::` is the crate root, in foo/bar.rs `super::super::`.
        let depth = rel.iter().count() - usize::from(rel.ends_with("mod.rs"));
        let code = shipped_code(&std::fs::read_to_string(&file).unwrap())
            .replace(&"super::".repeat(depth), "crate::");
        let mut used = used_modules(&code);
        used.retain(|m| *m != module && m.starts_with(|c: char| c.is_lowercase()));
        graph.entry(module).or_default().extend(used);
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

/// The rule test is worth something only if it sees every way of naming a module.
#[test]
fn every_form_of_a_path_is_seen() {
    let code = shipped_code(
        "use crate::device::cmd::Cmd;\nuse crate::{Error, format::{BackupDir, x::Y}, journal};\n\
         // crate::comment::x\nlet a = crate::engine::run();\n#[cfg(test)]\nmod tests { use crate::fake_phone::X; }",
    );
    let seen: Vec<String> = used_modules(&code).into_iter().collect();
    assert_eq!(seen, ["Error", "device", "engine", "format", "journal"]);
}
