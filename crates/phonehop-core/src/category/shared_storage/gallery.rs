//! Makes restored photos show up in the gallery.

use crate::Result;
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};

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

pub fn refresh(dev: &dyn Device, restored: &[String]) -> Result<()> {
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
        let out = dev.run(&cmd)?;
        // `content` prints a Java exception (to stderr) and still exits 0 when the call is
        // unsupported; check both streams.
        let threw = out.text().contains("Exception") || out.stderr.contains("Exception");
        if out.code == 0 && !threw {
            return Ok(());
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    #[test]
    fn rescan_command_depends_on_android_version() {
        let new = FakeDevice::android(34);
        refresh(&new, &["DCIM/a.jpg".into()]).unwrap();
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
        refresh(&mid, &["DCIM/a.jpg".into()]).unwrap();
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
        refresh(&old, &files).unwrap();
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
        refresh(&odd, &["DCIM/a#1 100%?.jpg".into()]).unwrap();
        assert!(
            odd.log()
                .iter()
                .any(|c| c.contains("file:///storage/emulated/0/DCIM/a%231 100%25%3F.jpg")),
            "{:?}",
            odd.log()
        );
    }
}
