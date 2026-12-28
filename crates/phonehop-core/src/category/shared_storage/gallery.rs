//! Makes restored photos show up in the gallery.

use std::time::Duration;

use crate::Result;
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};

/// How long phonehop waits for Android's media scan of the whole storage. In CI it takes 1 to
/// 35 s on every Android version, but an Android 11 emulator once did not answer at all, and a
/// short command's 600 s went by in silence (2026-12-26). A phone with a large library may
/// need longer than CI: the scan goes on on the phone after phonehop stops waiting, so the
/// limit only decides how long the person waits at the end of the job.
pub const SCAN_LIMIT: Duration = Duration::from_secs(120);

/// How the gallery refresh ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refreshed {
    /// Android says it knows the files now.
    Done,
    /// Android did not answer within the limit; it may still be scanning.
    OutOfTime,
}

/// `file://` URI for the media scanner, which decodes the path: escape what a URI parser
/// would read as an escape (`%`), a query (`?`) or a fragment (`#`).
fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for c in path.chars() {
        match c {
            '%' => uri.push_str("%25"),
            '#' => uri.push_str("%23"),
            '?' => uri.push_str("%3F"),
            c => uri.push(c),
        }
    }
    uri
}

/// Asks Android to scan the storage (API 29+), within `limit`; otherwise, or when Android
/// refuses, sends a broadcast per restored file. Out of time, the files are on the phone and
/// Android may still be scanning: nothing more is sent.
pub fn refresh(dev: &dyn Device, restored: &[String], limit: Duration) -> Result<Refreshed> {
    if dev.info().sdk >= 29 {
        let cmd = Cmd::new("content").args([
            "call",
            "--uri",
            "content://media",
            "--method",
            "scan_volume",
            "--arg",
            "external_primary",
        ]);
        let Some(out) = dev.run_within(&cmd, limit)? else {
            return Ok(Refreshed::OutOfTime);
        };
        // `content` prints a Java exception (to stderr) and still exits 0 when the call is
        // unsupported; check both streams.
        let threw = out.text().contains("Exception") || out.stderr.contains("Exception");
        if out.code == 0 && !threw {
            return Ok(Refreshed::Done);
        }
    }
    for chunk in restored.chunks(100) {
        let script = chunk
            .iter()
            .map(|rel| {
                Cmd::new("am")
                    .args([
                        "broadcast",
                        "-a",
                        "android.intent.action.MEDIA_SCANNER_SCAN_FILE",
                        "-d",
                    ])
                    .arg(file_uri(&format!("{STORAGE_ROOT}/{rel}")))
                    .render()
            })
            .collect::<Vec<_>>()
            .join(" >/dev/null; ");
        let cmd = Cmd::new("sh").arg("-c").arg(script);
        dev.run(&cmd)?;
    }
    Ok(Refreshed::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    #[test]
    fn rescan_command_depends_on_android_version() {
        let new = FakeDevice::android(34);
        refresh(&new, &["DCIM/a.jpg".into()], SCAN_LIMIT).unwrap();
        assert!(
            new.log().contains(
                &"content call --uri content://media --method scan_volume --arg external_primary"
                    .to_string()
            )
        );
        assert!(
            new.log().iter().all(|c| !c.starts_with("sh -c")),
            "no fallback when scan_volume works"
        );

        let mid = FakeDevice::android(30);
        refresh(&mid, &["DCIM/a.jpg".into()], SCAN_LIMIT).unwrap();
        assert!(
            mid.log().iter().any(|c| c.starts_with("content call")),
            "tries scan_volume first"
        );
        assert!(
            mid.log().iter().any(|c| c.starts_with("sh -c")),
            "falls back after an Exception"
        );

        let old = FakeDevice::android(28);
        let files: Vec<String> = (0..150).map(|i| format!("DCIM/{i}.jpg")).collect();
        refresh(&old, &files, SCAN_LIMIT).unwrap();
        assert!(
            old.log().iter().all(|c| !c.starts_with("content call")),
            "API 28 skips scan_volume"
        );
        let batches: Vec<String> = old
            .log()
            .into_iter()
            .filter(|c| c.starts_with("sh -c"))
            .collect();
        assert_eq!(batches.len(), 2);
        assert!(batches[0].contains("MEDIA_SCANNER_SCAN_FILE"));
        assert!(batches[0].contains("file:///storage/emulated/0/DCIM/0.jpg"));

        // In a URI, `#` starts a fragment, `?` a query and `%` an escape: encode them.
        let odd = FakeDevice::android(28);
        refresh(&odd, &["DCIM/a#1 100%?.jpg".into()], SCAN_LIMIT).unwrap();
        assert!(
            odd.log()
                .iter()
                .any(|c| c.contains("file:///storage/emulated/0/DCIM/a%231 100%25%3F.jpg")),
            "{:?}",
            odd.log()
        );
    }
}
