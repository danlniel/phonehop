//! Makes iPhone backups for tests: the same files as Finder's, with made-up content.

use std::path::Path;

use crate::iphone::keys::lock;
use crate::iphone::record::{self, Record};
use crate::iphone::stored_file::encrypt;
use crate::plist::{self, Value};

struct File {
    domain: String,
    path: String,
    content: Vec<u8>,
    modified: u64,
}

pub struct TestBackup {
    files: Vec<File>,
    password: Option<String>,
    state: String,
}

fn dict(entries: Vec<(&str, Value)>) -> Value {
    let entries = entries.into_iter().map(|(k, v)| (k.to_string(), v));
    Value::Dict(entries.collect())
}

impl Default for TestBackup {
    fn default() -> Self {
        Self::new()
    }
}

impl TestBackup {
    pub fn new() -> TestBackup {
        TestBackup {
            files: Vec::new(),
            password: None,
            state: "finished".into(),
        }
    }

    pub fn file(mut self, domain: &str, path: &str, content: &[u8], modified: u64) -> TestBackup {
        self.files.push(File {
            domain: domain.into(),
            path: path.into(),
            content: content.into(),
            modified,
        });
        self
    }

    /// A database made with these statements.
    pub fn database(self, domain: &str, path: &str, sql: &str) -> TestBackup {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(sql).unwrap();
        let image = conn.serialize("main").unwrap().to_vec();
        self.file(domain, path, &image, 1_700_000_000)
    }

    pub fn password(mut self, password: Option<&str>) -> TestBackup {
        self.password = password.map(str::to_string);
        self
    }

    /// As when the cable was pulled.
    pub fn interrupted(mut self) -> TestBackup {
        self.state = "new".into();
        self
    }

    pub fn write(&self, folder: &Path) {
        let locked = self.password.is_some();
        let mut index = rusqlite::Connection::open_in_memory().unwrap();
        index.execute_batch("CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);").unwrap();
        for (i, f) in self.files.iter().enumerate() {
            let name = format!("{:02x}{i:038x}", i * 7 % 256);
            let (key, wrapped) = lock::file(i as u8);
            let record = record::write(&Record {
                modified: f.modified,
                key: locked.then_some(wrapped),
            });
            let row = (&name, &f.domain, &f.path, 1, record);
            index
                .execute("INSERT INTO Files VALUES (?1, ?2, ?3, ?4, ?5)", row)
                .unwrap();
            let content = match locked {
                true => encrypt(&f.content, &key),
                false => f.content.clone(),
            };
            std::fs::create_dir_all(folder.join(&name[..2])).unwrap();
            std::fs::write(folder.join(&name[..2]).join(&name), content).unwrap();
        }
        let mut index = index.serialize("main").unwrap().to_vec();
        let phone = dict(vec![
            ("ProductVersion", Value::Text("18.5".into())),
            ("UniqueDeviceID", Value::Text("00000000-TEST".into())),
        ]);
        let mut manifest = vec![("IsEncrypted", Value::Bool(locked)), ("Lockdown", phone)];
        if let Some(password) = &self.password {
            let (key, wrapped) = lock::file(200);
            index = encrypt(&index, &key);
            let list = lock::list(password, lock::ROUNDS);
            manifest.push(("BackupKeyBag", Value::Data(list)));
            manifest.push(("ManifestKey", Value::Data(wrapped)));
        }
        let put = |name: &str, list: Value| {
            std::fs::write(folder.join(name), plist::write(&list)).unwrap();
        };
        std::fs::write(folder.join("Manifest.db"), index).unwrap();
        put("Manifest.plist", dict(manifest));
        put(
            "Status.plist",
            dict(vec![("SnapshotState", Value::Text(self.state.clone()))]),
        );
        put(
            "Info.plist",
            dict(vec![
                ("Product Name", Value::Text("iPhone 8".into())),
                ("Last Backup Date", Value::Date(1_798_531_200)),
            ]),
        );
    }
}
