//! Find adb, or download Google's platform-tools at a pinned version with a pinned checksum.

use std::ffi::OsString;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::checksum::sha256;
use crate::state_dir::state_dir;
use crate::{Error, Result, private};

pub const PLATFORM_TOOLS_VERSION: &str = "37.0.4";

pub struct Pinned<'a> {
    pub url: &'a str,
    pub sha256: &'a str,
}

const FOR_MACOS: Pinned = Pinned {
    url: "https://dl.google.com/android/repository/platform-tools_r37.0.4-darwin.zip",
    sha256: "afc79bd65189cd57bbd55ee86cecbf5ceac7df986eb44c089fe20b2797112045",
};
const FOR_LINUX: Pinned = Pinned {
    url: "https://dl.google.com/android/repository/platform-tools_r37.0.4-linux.zip",
    sha256: "dc3b78d8707b2163a510bc6a4715315e7735df71282d5112544fceeb96ad9ec8",
};
const FOR_WINDOWS: Pinned = Pinned {
    url: "https://dl.google.com/android/repository/platform-tools_r37.0.4-win.zip",
    sha256: "03970b47fa3fa4115287c1ed1a47226bbee4d7af467abf42b31ddcdbac02722a",
};

pub fn pinned_for_host() -> Option<Pinned<'static>> {
    if cfg!(target_os = "macos") {
        Some(FOR_MACOS)
    } else if cfg!(target_os = "linux") {
        Some(FOR_LINUX)
    } else if cfg!(target_os = "windows") {
        Some(FOR_WINDOWS)
    } else {
        None
    }
}

pub fn adb_file_name() -> &'static str {
    if cfg!(windows) { "adb.exe" } else { "adb" }
}

pub fn locate(
    explicit: Option<&Path>,
    env_adb: Option<PathBuf>,
    path_var: Option<OsString>,
    state_dir: &Path,
) -> Result<Option<PathBuf>> {
    // An adb the user named must be used, or the run stops: never fall back silently.
    if let Some(p) = explicit {
        if !p.is_file() {
            return Err(Error::Usage(format!("--adb {}: no such file", p.display())));
        }
        return Ok(Some(p.to_path_buf()));
    }
    if let Some(p) = env_adb {
        if !p.is_file() {
            return Err(Error::Usage(format!(
                "PHONEHOP_ADB={}: no such file",
                p.display()
            )));
        }
        return Ok(Some(p));
    }
    if let Some(pv) = path_var {
        for dir in std::env::split_paths(&pv) {
            let c = dir.join(adb_file_name());
            if c.is_file() {
                return Ok(Some(c));
            }
        }
    }
    let c = state_dir.join("platform-tools").join(adb_file_name());
    if !c.is_file() {
        return Ok(None);
    }
    remove_old_staging(state_dir); // nothing is downloaded any more, so nobody else does it
    Ok(Some(c))
}

pub fn locate_from_env(explicit: Option<&Path>) -> Result<Option<PathBuf>> {
    locate(
        explicit,
        std::env::var_os("PHONEHOP_ADB")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        std::env::var_os("PATH"),
        &state_dir(),
    )
}

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

const STAGING_PREFIX: &str = "platform-tools.download-";

/// Its own staging folder per download, so two first runs at once never delete each
/// other's half-extracted files.
fn staging_dir(state_dir: &Path) -> PathBuf {
    let n = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    state_dir.join(format!("{STAGING_PREFIX}{}-{n}", std::process::id()))
}

/// No download takes this long, so an older staging folder is from a phonehop that was killed.
const STAGING_IS_OLD_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes what killed downloads left behind. It only frees space: a folder that cannot be
/// looked at or removed is in nobody's way.
fn remove_old_staging(state_dir: &Path) {
    for entry in std::fs::read_dir(state_dir).into_iter().flatten().flatten() {
        let ours = entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX);
        let changed = entry.metadata().and_then(|m| m.modified());
        let age = changed.ok().and_then(|t| t.elapsed().ok());
        if ours && age.is_some_and(|age| age > STAGING_IS_OLD_AFTER) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub fn download(
    state_dir: &Path,
    pinned: &Pinned,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    let bytes = fetch(pinned.url)?;
    let got = sha256(&bytes);
    if got != pinned.sha256 {
        return Err(Error::Download(format!(
            "checksum mismatch for {} (expected {}, got {got})",
            pinned.url, pinned.sha256
        )));
    }
    // Extract next to the final folder and move it into place only when every file is
    // written: a half-extracted adb would otherwise be found and used on every later run.
    let staging = staging_dir(state_dir);
    let _ = std::fs::remove_dir_all(&staging);
    private::create_dir_all(state_dir)?;
    remove_old_staging(state_dir);
    let result = extract(&bytes, &staging).and_then(|()| {
        let fresh = staging.join("platform-tools");
        if !fresh.join(adb_file_name()).is_file() {
            return Err(Error::Download(
                "adb missing from the downloaded archive".into(),
            ));
        }
        let dest = state_dir.join("platform-tools");
        // Another phonehop may be moving its own copy in at the same time: a failed
        // removal or move is fine when a complete copy is in place afterwards.
        let _ = std::fs::remove_dir_all(&dest);
        if let Err(e) = std::fs::rename(&fresh, &dest) {
            if !dest.join(adb_file_name()).is_file() {
                return Err(e.into());
            }
        }
        Ok(dest.join(adb_file_name()))
    });
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn extract(bytes: &[u8], into: &Path) -> Result<()> {
    let mut zip =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| Error::Download(e.to_string()))?;
    for i in 0..zip.len() {
        let mut f = zip
            .by_index(i)
            .map_err(|e| Error::Download(e.to_string()))?;
        let Some(rel) = f.enclosed_name() else {
            continue;
        };
        let out = into.join(rel);
        if f.is_dir() {
            std::fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut w = std::fs::File::create(&out)?;
        std::io::copy(&mut f, &mut w)?;
        #[cfg(unix)]
        if let Some(mode) = f.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            // Never the bits that make a program run as its owner.
            let mode = mode & 0o777;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// When a download is given up.
#[derive(Clone, Copy)]
struct DownloadLimits {
    connect: Duration,
    /// Nothing arrives for this long.
    silence: Duration,
    all: Duration,
}

/// The file has about 10 MB. A slow line may take its time; a broken one must not hold up
/// phonehop for ever.
const DOWNLOAD_LIMITS: DownloadLimits = DownloadLimits {
    connect: Duration::from_secs(30),
    silence: Duration::from_secs(60),
    all: Duration::from_secs(60 * 60),
};

pub fn http_fetch(url: &str) -> Result<Vec<u8>> {
    fetch_within(url, &DOWNLOAD_LIMITS)
}

fn fetch_within(url: &str, limits: &DownloadLimits) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(limits.connect))
        .timeout_per_read(Some(limits.silence))
        .timeout_global(Some(limits.all))
        .build()
        .into();
    let mut resp = agent
        .get(url)
        .call()
        .map_err(|e| Error::Download(e.to_string()))?;
    resp.body_mut()
        .with_config()
        .limit(200 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| Error::Download(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o755);
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn sha(b: &[u8]) -> String {
        sha256(b)
    }

    #[test]
    fn installs_verified_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let name = format!("platform-tools/{}", adb_file_name());
        let z = zip_with(&[(&name, b"#!/bin/sh\necho fake\n")]);
        let digest = sha(&z);
        let pinned = Pinned {
            url: "https://example.invalid/pt.zip",
            sha256: &digest,
        };
        let path = download(tmp.path(), &pinned, &|_| Ok(z.clone())).unwrap();
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o111,
                0o111
            );
        }
    }

    /// The download may be the first thing that needs phonehop's folder.
    #[cfg(unix)]
    #[test]
    fn a_state_folder_made_for_the_download_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let z = zip_with(&[(&format!("platform-tools/{}", adb_file_name()), b"x")]);
        let digest = sha(&z);
        let pinned = Pinned {
            url: "u",
            sha256: &digest,
        };
        download(&state, &pinned, &|_| Ok(z.clone())).unwrap();
        let mode = std::fs::metadata(&state).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn every_download_stages_in_its_own_folder() {
        let a = staging_dir(Path::new("/s"));
        let b = staging_dir(Path::new("/s"));
        assert_ne!(a, b);
        let name = a.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.starts_with("platform-tools.download-")
                && name.contains(&std::process::id().to_string()),
            "{name}"
        );
    }

    /// Another phonehop downloading at the same time keeps its half-extracted files.
    #[test]
    fn another_downloads_staging_folder_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let rival = tmp.path().join("platform-tools.download");
        std::fs::create_dir_all(&rival).unwrap();
        std::fs::write(rival.join("half"), b"x").unwrap();
        let name = format!("platform-tools/{}", adb_file_name());
        let z = zip_with(&[(&name, b"x")]);
        let digest = sha(&z);
        let pinned = Pinned {
            url: "u",
            sha256: &digest,
        };
        download(tmp.path(), &pinned, &|_| Ok(z.clone())).unwrap();
        assert!(rival.join("half").is_file());
        let left: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left.len(), 2, "only ours is cleaned up: {left:?}");
    }

    /// When the finished folder cannot be replaced (here: read-only, as if another
    /// phonehop had just moved its copy in), a complete copy already there is used.
    #[cfg(unix)]
    #[test]
    fn a_finished_copy_from_another_download_is_used() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("platform-tools");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join(adb_file_name()), b"rival").unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o555)).unwrap();
        let name = format!("platform-tools/{}", adb_file_name());
        let z = zip_with(&[(&name, b"ours")]);
        let digest = sha(&z);
        let pinned = Pinned {
            url: "u",
            sha256: &digest,
        };
        let got = download(tmp.path(), &pinned, &|_| Ok(z.clone()));
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(got.unwrap(), dest.join(adb_file_name()));
        assert!(dest.join(adb_file_name()).is_file());
    }

    #[test]
    fn rejects_checksum_mismatch_and_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let z = zip_with(&[("platform-tools/adb", b"x")]);
        let pinned = Pinned {
            url: "u",
            sha256: "00",
        };
        assert!(matches!(
            download(tmp.path(), &pinned, &|_| Ok(z.clone())),
            Err(Error::Download(_))
        ));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn skips_entries_escaping_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let name = format!("platform-tools/{}", adb_file_name());
        let z = zip_with(&[("../evil", b"x"), (&name, b"x")]);
        let digest = sha(&z);
        download(
            tmp.path(),
            &Pinned {
                url: "u",
                sha256: &digest,
            },
            &|_| Ok(z.clone()),
        )
        .unwrap();
        // The archive is unpacked in a folder inside the state folder: one level up is here.
        assert!(!tmp.path().join("evil").exists());
        assert!(tmp.path().join(&name).exists());
    }

    /// The zip says how a file may be used, and could say more than that.
    #[cfg(unix)]
    #[test]
    fn a_downloaded_program_never_runs_as_somebody_else() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let name = format!("platform-tools/{}", adb_file_name());
        let mut z = zip_with(&[(&name, b"x")]);
        // The writer keeps the special bits out, so set them in its list of files: the mode is
        // the upper half of the "external attributes", 38 bytes into an entry.
        let entry = z.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let mode: u32 = 0o106_755;
        z[entry + 40..entry + 42].copy_from_slice(&(mode as u16).to_le_bytes());
        let digest = sha(&z);
        let pinned = Pinned {
            url: "u",
            sha256: &digest,
        };
        let path = download(tmp.path(), &pinned, &|_| Ok(z.clone())).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o755, "{mode:o}");
    }

    /// A phonehop that was killed while it unpacked leaves its folder behind. One that is not
    /// old may belong to a phonehop that runs now.
    #[test]
    fn folders_of_killed_downloads_are_removed_after_a_day() {
        let tmp = tempfile::tempdir().unwrap();
        let hours_ago = |h: u64| std::time::SystemTime::now() - Duration::from_secs(h * 3600);
        for (name, age) in [
            ("platform-tools.download-1-0", 30),
            ("platform-tools.download-2-0", 1),
            ("phones", 30),
        ] {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(dir.join("platform-tools")).unwrap();
            let marker = std::fs::File::create(dir.join("platform-tools/adb")).unwrap();
            marker.set_modified(hours_ago(age)).unwrap();
            set_folder_time(&dir, hours_ago(age));
        }
        let name = format!("platform-tools/{}", adb_file_name());
        let z = zip_with(&[(&name, b"x")]);
        let digest = sha(&z);
        let pinned = Pinned {
            url: "u",
            sha256: &digest,
        };
        download(tmp.path(), &pinned, &|_| Ok(z.clone())).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["phones", "platform-tools", "platform-tools.download-2-0"]
        );
    }

    /// Usually the user tries again at once, and after that nothing is downloaded any more.
    #[test]
    fn leftovers_are_also_removed_when_our_adb_is_there() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["platform-tools", "platform-tools.download-1-0"] {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join(adb_file_name()), b"x").unwrap();
            set_folder_time(
                &dir,
                std::time::SystemTime::now() - Duration::from_secs(30 * 3600),
            );
        }
        let found = locate(None, None, None, tmp.path()).unwrap().unwrap();
        assert!(found.is_file());
        assert!(!tmp.path().join("platform-tools.download-1-0").exists());
    }

    fn set_folder_time(dir: &Path, time: std::time::SystemTime) {
        let mut open = std::fs::File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS: needed for a folder.
            open.access_mode(0x100).custom_flags(0x0200_0000);
        }
        #[cfg(not(windows))]
        open.read(true);
        open.open(dir).unwrap().set_modified(time).unwrap();
    }

    /// A server for one download. It gets the connection and does what `serve` says.
    fn server(serve: impl FnOnce(std::net::TcpStream) + Send + 'static) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/pt.zip", listener.local_addr().unwrap());
        std::thread::spawn(move || serve(listener.accept().unwrap().0));
        url
    }

    fn read_request(s: &mut std::net::TcpStream) {
        let mut got = Vec::new();
        let mut buf = [0u8; 512];
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = std::io::Read::read(s, &mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
        }
    }

    #[test]
    fn a_download_that_stands_still_is_given_up() {
        let limits = DownloadLimits {
            connect: Duration::from_secs(5),
            silence: Duration::from_millis(300),
            all: Duration::from_secs(10),
        };
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (done2, wait2) = std::sync::mpsc::channel::<()>();
        let silent = server(move |mut s| {
            read_request(&mut s);
            let _ = wait.recv();
        });
        let stops = server(move |mut s| {
            read_request(&mut s);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nhalf")
                .unwrap();
            let _ = wait2.recv();
        });
        std::thread::scope(|both| {
            for url in [silent, stops] {
                both.spawn(move || {
                    let start = std::time::Instant::now();
                    let err = fetch_within(&url, &limits).unwrap_err();
                    assert!(matches!(err, Error::Download(_)), "{err}");
                    assert!(err.to_string().contains("timeout"), "{err}");
                    assert!(start.elapsed() < Duration::from_secs(5), "not `all`");
                });
            }
        });
        drop((done, done2));
    }

    #[test]
    fn a_download_arrives_whole() {
        let url = server(|mut s| {
            read_request(&mut s);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nwhole")
                .unwrap();
        });
        assert_eq!(http_fetch(&url).unwrap(), b"whole");
    }

    /// Google could take a pinned version away. CI looks once a week.
    #[test]
    #[ignore = "downloads 40 MB from Google"]
    fn the_pinned_downloads_are_still_there() {
        for pinned in [FOR_MACOS, FOR_LINUX, FOR_WINDOWS] {
            let bytes = http_fetch(pinned.url).unwrap();
            assert_eq!(sha(&bytes), pinned.sha256, "{}", pinned.url);
        }
    }

    #[test]
    fn a_failed_extraction_leaves_no_adb_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let name = format!("platform-tools/{}", adb_file_name());
        let mut z = zip_with(&[
            (&name, b"#!/bin/sh\necho fake\n"),
            ("platform-tools/lib.so", b"LIBDATA-LIBDATA-LIBDATA"),
        ]);
        // Damage the second file's data: its CRC check fails while extracting.
        let at = z.windows(7).position(|w| w == b"LIBDATA").unwrap();
        z[at] ^= 1;
        let digest = sha(&z);
        let pinned = Pinned {
            url: "https://example.invalid/pt.zip",
            sha256: &digest,
        };
        assert!(download(tmp.path(), &pinned, &|_| Ok(z.clone())).is_err());
        assert_eq!(locate(None, None, None, tmp.path()).unwrap(), None);
    }

    #[test]
    fn an_adb_the_user_named_must_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let in_path = tmp.path().join("p").join(adb_file_name());
        std::fs::create_dir_all(in_path.parent().unwrap()).unwrap();
        std::fs::write(&in_path, b"x").unwrap();
        let path_var = Some(std::env::join_paths([tmp.path().join("p")]).unwrap());
        let missing = tmp.path().join("typo").join(adb_file_name());
        // Never silently run a different adb than the one asked for.
        assert!(matches!(
            locate(Some(&missing), None, path_var.clone(), tmp.path()),
            Err(Error::Usage(_))
        ));
        assert!(matches!(
            locate(None, Some(missing.clone()), path_var, tmp.path()),
            Err(Error::Usage(_))
        ));
    }

    #[test]
    fn locate_prefers_explicit_then_env_then_path_then_state() {
        let tmp = tempfile::tempdir().unwrap();
        let mk = |p: &Path| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
            p.to_path_buf()
        };
        let explicit = mk(&tmp.path().join("e").join(adb_file_name()));
        let env_adb = mk(&tmp.path().join("v").join(adb_file_name()));
        let in_path = mk(&tmp.path().join("p").join(adb_file_name()));
        let state = tmp.path().join("s");
        let in_state = mk(&state.join("platform-tools").join(adb_file_name()));
        let path_var = Some(std::env::join_paths([tmp.path().join("p")]).unwrap());

        assert_eq!(
            locate(
                Some(&explicit),
                Some(env_adb.clone()),
                path_var.clone(),
                &state
            )
            .unwrap(),
            Some(explicit)
        );
        assert_eq!(
            locate(None, Some(env_adb.clone()), path_var.clone(), &state).unwrap(),
            Some(env_adb)
        );
        assert_eq!(locate(None, None, path_var, &state).unwrap(), Some(in_path));
        assert_eq!(locate(None, None, None, &state).unwrap(), Some(in_state));
        assert_eq!(
            locate(None, None, None, &tmp.path().join("none")).unwrap(),
            None
        );
    }
}
