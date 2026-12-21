use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_phonehop"))
}

#[test]
fn version_flag_prints_name_and_version() {
    let out = bin().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "phonehop 0.1.0"
    );
}
