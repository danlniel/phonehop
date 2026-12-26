//! What the tests of the program share: how to start it, and a fake phone to start it with.
#![allow(dead_code)] // no test file uses all of it

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

thread_local! {
    /// Each test runs in its own thread and has its own state folder, removed at its end:
    /// they all use the same fake phone, and phonehop runs one job per phone at a time.
    static STATE: tempfile::TempDir = tempfile::tempdir().unwrap();
}

pub fn state_dir() -> PathBuf {
    STATE.with(|d| d.path().to_path_buf())
}

pub fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_phonehop"));
    c.env_remove("PHONEHOP_PASSWORD")
        .env("PHONEHOP_STATE_DIR", state_dir());
    c
}

pub fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

pub fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(o)))
}

/// Every line of `--json` output.
pub fn events(o: &Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

pub fn phone_dir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("DCIM/Camera")).unwrap();
    std::fs::write(d.path().join("DCIM/Camera/a.jpg"), vec![1u8; 5000]).unwrap();
    std::fs::create_dir_all(d.path().join("Download")).unwrap();
    std::fs::write(d.path().join("Download/doc.pdf"), b"pdf").unwrap();
    d
}

pub fn fake<'a>(cmd: &'a mut Command, dir: &Path) -> &'a mut Command {
    cmd.env("PHONEHOP_FAKE_DEVICE", dir)
}

/// The program in a terminal where somebody types these lines, then ends the input (Ctrl-D).
pub fn answering(lines: &[&str]) -> Command {
    let file = state_dir().join("answers");
    let typed: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&file, typed).unwrap();
    let mut c = bin();
    c.env("PHONEHOP_FAKE_ANSWERS", file);
    c
}

/// A backup of the fake phone made in-process, so a test can unplug the phone part-way: in its
/// photos, the first of what that backup is asked for.
pub fn make_backup(dest: &Path, password: Option<&str>, unplug: bool) -> PathBuf {
    use phonehop_core::engine::{BackupJob, Event, run_backup};
    let p = phone_dir();
    let dev = phonehop_core::fake_phone::FakeDevice::from_dir(p.path(), 34).unwrap();
    if unplug {
        dev.disconnect_next_stream(9);
        dev.stay_gone();
    }
    let mut job = BackupJob::new(&dev, dest.to_path_buf());
    job.free_space = |_| Ok(u64::MAX);
    job.reconnect_timeout = std::time::Duration::from_millis(10);
    job.password = password.map(phonehop_core::format::Password::new);
    job.work_factor = Some(1);
    job.journal = phonehop_core::journal::Journal::new(dest.join(".state"));
    if unplug {
        use phonehop_core::model::category::CategoryId;
        job.only = Some(vec![CategoryId::Photos, CategoryId::Files]);
    }
    let (backup, report) = run_backup(job, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.stopped.is_some(), unplug, "{report:?}");
    backup
}

pub const CHAT: &str = "com.example.chat";

fn app(package: &str) -> serde_json::Value {
    serde_json::json!({
        "package": package, "version_code": 7, "version_name": "1.7", "min_sdk": 28,
        "target_sdk": 34, "signer": "dev", "splits": ["config.de"],
        "requested": ["android.permission.CAMERA"], "granted": ["android.permission.CAMERA"],
    })
}

fn json_file(dir: &Path, name: &str, v: &serde_json::Value) -> PathBuf {
    let f = dir.join(name);
    std::fs::write(&f, v.to_string()).unwrap();
    f
}

/// One app for `PHONEHOP_FAKE_APPS`.
pub fn apps_file(dir: &Path) -> PathBuf {
    json_file(dir, "apps.json", &serde_json::json!([app(CHAT)]))
}

/// The chat app and a second one, `com.example.mail`.
pub fn two_apps_file(dir: &Path) -> PathBuf {
    let apps = serde_json::json!([app(CHAT), app("com.example.mail")]);
    json_file(dir, "apps.json", &apps)
}

/// A rooted phone with two apps, a file of the data of each, and the device ID of the chat app.
pub fn rooted<'a>(cmd: &'a mut Command, phone: &Path, extra: &Path) -> &'a mut Command {
    let ssaid = r#"<settings version="-1">
<setting id="1" name="10102" value="abcdef0123456789" package="com.example.chat" defaultValue="abcdef0123456789" defaultSysSet="false" tag="null" />
</settings>
"#;
    let files = serde_json::json!({
        "/data/data/com.example.chat/files/hello.txt": "hello",
        "/data/data/com.example.mail/files/hello.txt": "hello",
        "/data/system/users/0/settings_ssaid.xml": ssaid,
    });
    fake(cmd, phone)
        .env("PHONEHOP_FAKE_ROOT", "adbd")
        .env("PHONEHOP_FAKE_APPS", two_apps_file(extra))
        .env(
            "PHONEHOP_FAKE_FILES",
            json_file(extra, "files.json", &files),
        )
}

/// How each item of a job with `--json` ended: `appdata:com.example.chat` -> `done`.
pub fn outcomes(o: &Output) -> std::collections::BTreeMap<String, String> {
    let events = events(o);
    let last = events.last().unwrap_or_else(|| panic!("{}", text(o)));
    assert_eq!(last["event"], "finished", "{}", text(o));
    let word = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let items = last["report"]["items"].as_array().unwrap();
    items
        .iter()
        .map(|i| (word(&i["item"]), word(&i["outcome"])))
        .collect()
}

/// The only backup in `dir`.
pub fn only_entry(dir: &Path) -> PathBuf {
    let mut it = std::fs::read_dir(dir).unwrap();
    let p = it.next().unwrap().unwrap().path();
    assert!(it.next().is_none());
    p
}

/// Runs a command that could wait for an answer forever: it fails after 30 seconds.
pub fn within_time(cmd: &mut Command) -> Output {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Only the first part is kept: a question that is asked without end fills any memory.
    fn drain(r: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut r = r;
            let mut kept = Vec::new();
            let _ = r.by_ref().take(1_000_000).read_to_end(&mut kept);
            let _ = std::io::copy(&mut r, &mut std::io::sink());
            kept
        })
    }
    let out = drain(child.stdout.take().unwrap());
    let err = drain(child.stderr.take().unwrap());
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if started.elapsed() > std::time::Duration::from_secs(30) {
            child.kill().unwrap();
            child.wait().unwrap();
            let e = String::from_utf8_lossy(&err.join().unwrap()).into_owned();
            let shown: String = e.chars().take(2000).collect();
            panic!("still running after 30 seconds: {shown}");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}
