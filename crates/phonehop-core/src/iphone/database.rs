//! The databases of an iPhone backup. They are read from memory: a decrypted one never goes to
//! the disk, and SQLite makes no files beside the user's backup.
//!
//! A database may come from anyone. phonehop only reads whole tables, column by column, and puts
//! them together itself: so no statement can take longer than its tables are long.

use std::collections::HashSet;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::Connection;
use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;

use crate::iphone::stored_file::StoredFile;
use crate::iphone::wal;
use crate::stop::StopFlag;
use crate::{Error, Result};

/// SQLite takes no larger one from memory (`SQLITE_MAX_ALLOCATION_SIZE`).
const MOST_BYTES: u64 = 2_147_483_391;
/// More pages than the database and its log have can only be a lie; a few are for free.
const SPARE_BYTES: u64 = 1024 * 1024;
/// The largest text or picture in one column.
const MOST_IN_A_COLUMN: i32 = 256 * 1024 * 1024;
/// How many steps SQLite may take for one table: some for a start, and some for each byte.
const FREE_STEPS: u64 = 20_000_000;
const STEPS_PER_BYTE: u64 = 8;
const LOOK_EVERY: i32 = 10_000;

pub struct Database {
    conn: Connection,
    name: String,
    steps: Arc<AtomicU64>,
    stop: StopFlag,
}

/// One row, with the columns that were asked for. One that this iOS does not have is empty.
pub struct Row<'a> {
    pub id: i64,
    wanted: &'a [&'a str],
    row: &'a rusqlite::Row<'a>,
}

impl Row<'_> {
    fn value(&self, column: &str) -> ValueRef<'_> {
        let at = self.wanted.iter().position(|c| *c == column);
        debug_assert!(at.is_some(), "{column} was not asked for");
        let value = at.and_then(|i| self.row.get_ref(i + 1).ok());
        value.unwrap_or(ValueRef::Null)
    }

    pub fn int(&self, column: &str) -> Option<i64> {
        match self.value(column) {
            ValueRef::Integer(n) => Some(n),
            ValueRef::Real(r) => Some(r as i64),
            ValueRef::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn real(&self, column: &str) -> Option<f64> {
        match self.value(column) {
            ValueRef::Integer(n) => Some(n as f64),
            ValueRef::Real(r) => Some(r),
            ValueRef::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
            _ => None,
        }
        .filter(|r| r.is_finite())
    }

    /// Empty when there is none. Some iOS keep a text as bytes.
    pub fn text(&self, column: &str) -> String {
        match self.value(column) {
            ValueRef::Null => String::new(),
            ValueRef::Integer(n) => n.to_string(),
            ValueRef::Real(r) => r.to_string(),
            ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
        }
    }

    pub fn bytes(&self, column: &str) -> &[u8] {
        match self.value(column) {
            ValueRef::Text(t) | ValueRef::Blob(t) => t,
            _ => &[],
        }
    }
}

impl Database {
    /// `name`: what it is, for messages: "the messages". `log`: its write-ahead log, if the
    /// backup has one.
    pub fn read(
        name: &str,
        mut file: StoredFile,
        log: Option<StoredFile>,
        stop: &StopFlag,
    ) -> Result<Database> {
        let log_bytes = log.as_ref().map_or(0, StoredFile::len);
        if file.len().max(log_bytes) > MOST_BYTES {
            return Err(Error::Format(format!(
                "{name} in this iPhone backup are in a database of more than 2 GB, which phonehop cannot read"
            )));
        }
        let mut image = Vec::with_capacity(file.len() as usize);
        file.read_to_end(&mut image)?;
        let most = file.len() + log_bytes + SPARE_BYTES;
        if let Some(mut log) = log {
            let mut bytes = Vec::with_capacity(log_bytes as usize);
            log.read_to_end(&mut bytes)?;
            wal::merge(&mut image, &bytes, most.min(MOST_BYTES) as usize)?;
        }
        Database::of_image(name, image, stop).map_err(|e| damaged(name, stop, &e))
    }

    fn of_image(name: &str, mut image: Vec<u8>, stop: &StopFlag) -> rusqlite::Result<Database> {
        // "Look for a log beside it": there is none beside the memory.
        if let Some(modes) = image.get_mut(18..20) {
            modes.fill(1);
        }
        let mut conn = Connection::open_in_memory()?;
        conn.deserialize_read_exact("main", image.as_slice(), image.len(), true)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MOST_IN_A_COLUMN)?;
        conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
        let steps = Arc::new(AtomicU64::new(0));
        let (taken, stopped) = (Arc::clone(&steps), stop.clone());
        let most = FREE_STEPS + STEPS_PER_BYTE * image.len() as u64;
        let too_many = move || {
            let taken = taken.fetch_add(LOOK_EVERY as u64, Ordering::Relaxed);
            taken > most || stopped.is_set()
        };
        conn.progress_handler(LOOK_EVERY, Some(too_many))?;
        // Says at once whether it is a database.
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        Ok(Database {
            conn,
            name: name.into(),
            steps,
            stop: stop.clone(),
        })
    }

    /// The columns of a table; none when it has no such table. A view or a virtual table with
    /// that name does not count: reading it could run anything.
    pub fn columns(&self, table: &str) -> Result<HashSet<String>> {
        let read = || -> rusqlite::Result<HashSet<String>> {
            // SQLite itself writes these words in front of every real table, spelled like this.
            let sql = "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1 AND sql LIKE 'CREATE TABLE%'";
            let there: i64 = self.conn.query_row(sql, [table], |r| r.get(0))?;
            if there == 0 {
                return Ok(HashSet::new());
            }
            let mut names = self
                .conn
                .prepare("SELECT name FROM pragma_table_info(?1)")?;
            let names = names.query_map([table], |r| r.get(0))?;
            names.collect()
        };
        self.steps.store(0, Ordering::Relaxed);
        read().map_err(|e| damaged(&self.name, &self.stop, &e))
    }

    /// Every row of a table, in the order of its numbers. Without that table there is none.
    /// `table` and `wanted` are phonehop's own words, never the backup's.
    pub fn each(
        &self,
        table: &str,
        wanted: &[&str],
        each: impl FnMut(&Row) -> Result<()>,
    ) -> Result<()> {
        self.read_rows(table, wanted, None, each).map(|_| ())
    }

    /// As `each`, for the table that the database is there for. Without it nobody knows what the
    /// database holds, and "nothing" would be a wrong answer.
    pub fn each_of_main(
        &self,
        table: &str,
        wanted: &[&str],
        each: impl FnMut(&Row) -> Result<()>,
    ) -> Result<()> {
        if self.read_rows(table, wanted, None, each)? {
            return Ok(());
        }
        Err(Error::Format(format!(
            "{} in this iPhone backup could not be read: phonehop does not know the layout of the database, or it is damaged",
            self.name
        )))
    }

    /// The row with this number, if there is one: for what is too large to keep of every row.
    pub fn at(
        &self,
        table: &str,
        id: i64,
        wanted: &[&str],
        each: impl FnMut(&Row) -> Result<()>,
    ) -> Result<()> {
        self.read_rows(table, wanted, Some(id), each).map(|_| ())
    }

    /// False: there is no such table.
    fn read_rows(
        &self,
        table: &str,
        wanted: &[&str],
        only: Option<i64>,
        mut each: impl FnMut(&Row) -> Result<()>,
    ) -> Result<bool> {
        let there = self.columns(table)?;
        if there.is_empty() {
            return Ok(false);
        }
        let columns = wanted.iter().map(|c| match there.contains(*c) {
            true => format!(", \"{c}\""),
            false => ", NULL".into(),
        });
        let columns: String = columns.collect();
        let only = only.map_or(String::new(), |id| format!(" WHERE rowid = {id}"));
        let sql = format!("SELECT rowid{columns} FROM \"{table}\"{only} ORDER BY rowid");
        let failed = |e: rusqlite::Error| damaged(&self.name, &self.stop, &e);
        self.steps.store(0, Ordering::Relaxed);
        let mut statement = self.conn.prepare(&sql).map_err(failed)?;
        let mut rows = statement.query([]).map_err(failed)?;
        while let Some(row) = rows.next().map_err(failed)? {
            let id = row.get(0).map_err(failed)?;
            each(&Row { id, wanted, row })?;
        }
        Ok(true)
    }
}

/// Without what SQLite says: it can name what is in the database.
fn damaged(name: &str, stop: &StopFlag, _why: &rusqlite::Error) -> Error {
    if stop.is_set() {
        return Error::Stopped;
    }
    Error::Format(format!(
        "{name} in this iPhone backup could not be read: the database is damaged"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn open(dir: &Path, name: &str) -> Result<Database> {
        let file = |name: &str| StoredFile::open(&dir.join(name), None).ok();
        let log = file(&format!("{name}-wal"));
        Database::read("the tests", file(name).unwrap(), log, &StopFlag::default())
    }

    fn numbers(d: &Database) -> Result<Vec<(i64, String)>> {
        let mut all = Vec::new();
        d.each("t", &["a", "b", "of_a_newer_ios"], |r| {
            assert_eq!(
                (r.int("of_a_newer_ios"), r.real("a").is_some()),
                (None, true)
            );
            all.push((r.int("a").unwrap(), r.text("b")));
            Ok(())
        })?;
        Ok(all)
    }

    /// A database with a log that SQLite did not merge: as an iPhone copies it. Each row is a
    /// change of its own in the log, but SQLite need not wait for the disk after each.
    fn with_log(dir: &Path, rows: i64) {
        let conn = Connection::open(dir.join("live")).unwrap();
        conn.execute_batch("PRAGMA synchronous = OFF;").unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t(a, b); INSERT INTO t VALUES (0, 'first'); PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint = 0;").unwrap();
        for i in 1..rows {
            let b = "x".repeat(200);
            conn.execute("INSERT INTO t VALUES (?1, ?2)", (i, b))
                .unwrap();
        }
        for end in ["", "-wal"] {
            let (from, to) = (format!("live{end}"), format!("db{end}"));
            std::fs::copy(dir.join(from), dir.join(to)).unwrap();
        }
    }

    #[test]
    fn what_is_only_in_the_log_counts() {
        let tmp = tempfile::tempdir().unwrap();
        with_log(tmp.path(), 500);
        assert_eq!(
            numbers(&open(tmp.path(), "db").unwrap()).unwrap().len(),
            500
        );
        // Cut in the middle of a change: everything before it.
        let log = std::fs::read(tmp.path().join("db-wal")).unwrap();
        std::fs::write(tmp.path().join("db-wal"), &log[..log.len() / 2]).unwrap();
        let half = numbers(&open(tmp.path(), "db").unwrap()).unwrap().len();
        assert!((100..400).contains(&half), "{half}");
        std::fs::remove_file(tmp.path().join("db-wal")).unwrap();
        assert_eq!(numbers(&open(tmp.path(), "db").unwrap()).unwrap().len(), 1);
        let files = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(files, 2, "live and db: SQLite made none beside them");
    }

    #[test]
    fn a_view_that_never_ends_is_no_table() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = Connection::open(tmp.path().join("db")).unwrap();
        conn.execute_batch("CREATE VIEW t AS WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT a + 1 FROM r) SELECT a, a AS b FROM r;").unwrap();
        drop(conn);
        let d = open(tmp.path(), "db").unwrap();
        assert!(d.columns("t").unwrap().is_empty());
        assert_eq!(numbers(&d).unwrap(), []);
    }

    /// Reading one runs code of its module on what the backup says, however it is spelled.
    #[test]
    fn a_virtual_table_is_no_table() {
        for spelled in ["CREATE VIRTUAL", "CREATE /**/ VIRTUAL", "create\tvirtual"] {
            let tmp = tempfile::tempdir().unwrap();
            let conn = Connection::open(tmp.path().join("db")).unwrap();
            conn.execute_batch("CREATE VIRTUAL TABLE t USING fts5(a, b); INSERT INTO t VALUES (1, 'x'); PRAGMA writable_schema = ON;").unwrap();
            let sql = "UPDATE sqlite_schema SET sql = replace(sql, 'CREATE VIRTUAL', ?1) WHERE name = 't'";
            assert_eq!(conn.execute(sql, [spelled]).unwrap(), 1);
            drop(conn);
            let d = open(tmp.path(), "db").unwrap();
            assert!(d.columns("t").unwrap().is_empty(), "{spelled}");
            assert_eq!(numbers(&d).unwrap(), [], "{spelled}");
        }
    }

    /// Every damaged page is an error or fewer rows; nothing hangs.
    #[test]
    fn a_damaged_database_is_an_error_or_has_fewer_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = Connection::open(tmp.path().join("db")).unwrap();
        conn.execute_batch("PRAGMA page_size = 512; CREATE TABLE t(a, b); WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT a + 1 FROM r LIMIT 200) INSERT INTO t SELECT a, 'text' FROM r;").unwrap();
        drop(conn);
        let whole = std::fs::read(tmp.path().join("db")).unwrap();
        for i in (0..whole.len()).step_by(37) {
            let mut other = whole.clone();
            other[i] ^= 0xff;
            std::fs::write(tmp.path().join("db"), &other).unwrap();
            if let Ok(d) = open(tmp.path(), "db") {
                let _ = d.each("t", &["a"], |_| Ok(()));
            }
        }
        std::fs::write(tmp.path().join("db"), b"not a database at all").unwrap();
        assert!(open(tmp.path(), "db").is_err());
    }

    #[test]
    fn a_stop_ends_a_long_read() {
        let tmp = tempfile::tempdir().unwrap();
        with_log(tmp.path(), 3000);
        let stop = StopFlag::default();
        let file = |n: &str| StoredFile::open(&tmp.path().join(n), None).unwrap();
        let d = Database::read("the tests", file("db"), Some(file("db-wal")), &stop).unwrap();
        stop.stop();
        let read = d.each("t", &["a"], |_| Ok(()));
        assert!(matches!(read, Err(Error::Stopped)));
    }
}
