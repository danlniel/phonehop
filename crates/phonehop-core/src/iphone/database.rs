//! The databases of an iPhone backup. They are read from memory: a decrypted one never goes to
//! the disk, and SQLite makes no files beside the user's backup.
//!
//! A database may come from anyone. phonehop only reads whole tables, column by column, and puts
//! them together itself: so no statement can take longer than its tables are long.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::rc::Rc;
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
/// A row takes at least so many bytes of the file. A damaged or crafted one can lead to the same
/// rows over and over.
const LEAST_BYTES_OF_A_ROW: u64 = 4;
/// How many bytes of texts and pictures the rows of one table may have together. Each is in the
/// file once, but for the value of a column that was added later; and UTF-16 can grow by half.
/// As many again for the texts that rows of other tables name.
const FREE_BYTES: u64 = 64 * 1024 * 1024;
const BYTES_PER_BYTE: u64 = 2;
/// The names of the number of a row, unless a column of the table has the same.
const ROW_NUMBER: [&str; 3] = ["_rowid_", "oid", "rowid"];

pub struct Database {
    conn: Connection,
    name: String,
    /// Of its file, in bytes.
    size: u64,
    steps: Arc<AtomicU64>,
    stop: StopFlag,
    /// By the name of the table.
    columns: RefCell<HashMap<String, Rc<HashSet<String>>>>,
    /// How many bytes `spend` counted.
    shared: Cell<u64>,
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
        Database::of_image(name, image, stop).map_err(|e| failed(name, stop, &e))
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
        // What it would sort there is the user's data, in the clear.
        conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MOST_IN_A_COLUMN)?;
        conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
        let steps = Arc::new(AtomicU64::new(0));
        let (taken, stopped) = (Arc::clone(&steps), stop.clone());
        let size = image.len() as u64;
        let most = FREE_STEPS + STEPS_PER_BYTE * size;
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
            size,
            steps,
            stop: stop.clone(),
            columns: RefCell::default(),
            shared: Cell::default(),
        })
    }

    /// The columns of a table; none when it has no such table. A view or a virtual table with
    /// that name does not count: reading it could run anything.
    pub fn columns(&self, table: &str) -> Result<Rc<HashSet<String>>> {
        if let Some(known) = self.columns.borrow().get(table) {
            return Ok(Rc::clone(known));
        }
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
        let found = read().map_err(|e| failed(&self.name, &self.stop, &e))?;
        let found = Rc::new(found);
        let mut known = self.columns.borrow_mut();
        known.insert(table.into(), Rc::clone(&found));
        Ok(found)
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

    /// A copy of a text that rows of another table name, such as a label: for each of them. A
    /// long one that many name would fill the memory.
    pub fn shared(&self, text: &str) -> Result<String> {
        self.spend(text.len() as u64)?;
        Ok(text.into())
    }

    /// The same for texts of so many bytes that are not copied here, but written each time.
    pub fn spend(&self, bytes: u64) -> Result<()> {
        self.shared.set(self.shared.get().saturating_add(bytes));
        match self.shared.get() > self.most_bytes() {
            true => Err(damaged(&self.name)),
            false => Ok(()),
        }
    }

    fn most_bytes(&self) -> u64 {
        FREE_BYTES + BYTES_PER_BYTE * self.size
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

    /// The statement for the rows of a table; None when it has no such table.
    fn select(&self, table: &str, wanted: &[&str], only: Option<i64>) -> Result<Option<String>> {
        let there = self.columns(table)?;
        if there.is_empty() {
            return Ok(None);
        }
        let columns = wanted.iter().map(|c| match there.contains(*c) {
            true => format!(", \"{c}\""),
            false => ", NULL".into(),
        });
        let columns: String = columns.collect();
        let is_free = |name: &&&str| !there.iter().any(|c| c.eq_ignore_ascii_case(name));
        let id = ROW_NUMBER.iter().find(is_free);
        let id = id.ok_or_else(|| damaged(&self.name))?;
        let only = only.map_or(String::new(), |n| format!(" WHERE {id} = {n}"));
        // Rows lie in the order of their numbers, so nothing is sorted: that would need room for
        // the whole table.
        Ok(Some(format!(
            "SELECT {id}{columns} FROM \"{table}\"{only} ORDER BY {id}"
        )))
    }

    /// False: there is no such table.
    fn read_rows(
        &self,
        table: &str,
        wanted: &[&str],
        only: Option<i64>,
        mut each: impl FnMut(&Row) -> Result<()>,
    ) -> Result<bool> {
        let Some(sql) = self.select(table, wanted, only)? else {
            return Ok(false);
        };
        let failed = |e: rusqlite::Error| failed(&self.name, &self.stop, &e);
        let (mut count, mut bytes) = (0, 0);
        self.steps.store(0, Ordering::Relaxed);
        let mut statement = self.conn.prepare(&sql).map_err(failed)?;
        let mut rows = statement.query([]).map_err(failed)?;
        while let Some(row) = rows.next().map_err(failed)? {
            // SQLite looks at it now and then, but counts nothing of what is done with a row.
            if self.stop.is_set() {
                return Err(Error::Stopped);
            }
            count += 1;
            bytes += (1..=wanted.len()).map(|i| length(row, i)).sum::<u64>();
            if count > self.size / LEAST_BYTES_OF_A_ROW || bytes > self.most_bytes() {
                return Err(damaged(&self.name));
            }
            let id = row.get(0).map_err(failed)?;
            each(&Row { id, wanted, row })?;
        }
        Ok(true)
    }
}

/// How many bytes of a text or a picture a column of this row has.
fn length(row: &rusqlite::Row, column: usize) -> u64 {
    match row.get_ref(column) {
        Ok(ValueRef::Text(t) | ValueRef::Blob(t)) => t.len() as u64,
        _ => 0,
    }
}

fn damaged(name: &str) -> Error {
    Error::Format(format!(
        "{name} in this iPhone backup could not be read: the database is damaged"
    ))
}

/// Without what SQLite says: it can name what is in the database.
fn failed(name: &str, stop: &StopFlag, _why: &rusqlite::Error) -> Error {
    match stop.is_set() {
        true => Error::Stopped,
        false => damaged(name),
    }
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

    /// Makes a database with these statements and opens it.
    fn made_with(sql: &str) -> Database {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(sql).unwrap();
        let image = conn.serialize("main").unwrap().to_vec();
        Database::of_image("the tests", image, &StopFlag::default()).unwrap()
    }

    /// What is done with a row can take long, and SQLite does not count that.
    #[test]
    fn a_stop_is_seen_at_the_next_row() {
        let d = made_with("CREATE TABLE t(a); INSERT INTO t VALUES (1), (2), (3);");
        let mut seen = 0;
        let read = d.each("t", &["a"], |_| {
            seen += 1;
            d.stop.stop();
            Ok(())
        });
        assert!(matches!(read, Err(Error::Stopped)));
        assert_eq!(seen, 1);
    }

    /// A column that was added later has its value for all older rows once in the file.
    #[test]
    fn rows_that_are_longer_than_the_database_are_an_error() {
        let d = made_with(&format!(
            "CREATE TABLE t(a); WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT a + 1 FROM r LIMIT 2000) INSERT INTO t SELECT a FROM r; ALTER TABLE t ADD COLUMN b DEFAULT '{}';",
            "x".repeat(1_000_000)
        ));
        let mut bytes = 0;
        let read = d.each("t", &["a", "b"], |r| {
            bytes += r.bytes("b").len();
            Ok(())
        });
        assert!(read.is_err());
        assert!(bytes < 100_000_000, "{bytes} from a file of 1 MB");
    }

    /// A tree of three pages whose branches all lead to the same leaf.
    #[test]
    fn a_page_that_is_there_many_times_is_an_error() {
        const PAGE: usize = 512;
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA page_size = 512; CREATE TABLE t(a); INSERT INTO t VALUES (1), (2), (3);",
        )
        .unwrap();
        let mut image = conn.serialize("main").unwrap().to_vec();
        let leaf = image.split_off(PAGE);
        assert_eq!(leaf.len(), PAGE);
        // Each entry of a branch: the number of a page, and the largest row in it.
        const ENTRIES: usize = 60;
        for next in [3u8, 4] {
            let start = PAGE - ENTRIES * 5;
            let mut page = vec![5, 0, 0, 0, ENTRIES as u8, 0, 0, 0, 0, 0, 0, next];
            page[5..7].copy_from_slice(&(start as u16).to_be_bytes());
            for i in 0..ENTRIES {
                page.extend(((start + i * 5) as u16).to_be_bytes());
            }
            page.resize(start, 0);
            page.extend([0, 0, 0, next, 3].repeat(ENTRIES));
            image.extend(page);
        }
        image.extend(leaf);
        image[28..32].copy_from_slice(&4u32.to_be_bytes());
        let size = image.len();
        let d = Database::of_image("the tests", image, &StopFlag::default()).unwrap();
        let mut rows = 0;
        let read = d.each("t", &["a"], |_| {
            rows += 1;
            Ok(())
        });
        assert!(read.is_err());
        assert!((3..size).contains(&rows), "{rows} rows in {size} bytes");
    }

    /// Pictures are read one by one, and a database can have any number of tables.
    #[test]
    fn the_columns_of_a_table_are_looked_up_once() {
        let tables = (0..5000).map(|i| format!("CREATE TABLE t{i}(a);"));
        let d = made_with(&tables.collect::<String>());
        assert_eq!(d.columns("t4999").unwrap().len(), 1);
        assert!(d.steps.load(Ordering::Relaxed) > 0);
        d.steps.store(0, Ordering::Relaxed);
        assert_eq!(d.columns("t4999").unwrap().len(), 1);
        assert_eq!(d.steps.load(Ordering::Relaxed), 0);
    }

    /// phonehop's own statements end with their table; whatever makes one longer has a limit.
    #[test]
    fn a_statement_that_never_ends_is_ended() {
        let (send, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let d = made_with("CREATE TABLE t(a);");
            let endless = "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT count(*) FROM r";
            send.send(d.conn.query_row(endless, [], |_| Ok(())).is_err())
        });
        let soon = std::time::Duration::from_secs(30);
        assert_eq!(ended.recv_timeout(soon), Ok(true));
    }

    #[test]
    fn sqlite_does_not_trust_the_file() {
        let d = made_with("CREATE TABLE t(a);");
        let is_on = |what| d.conn.db_config(what).unwrap();
        assert!(is_on(DbConfig::SQLITE_DBCONFIG_DEFENSIVE));
        assert!(!is_on(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA));
        assert!(d.conn.execute_batch("ATTACH ':memory:' AS b").is_err());
        let large = format!("SELECT zeroblob({})", MOST_IN_A_COLUMN + 1);
        assert!(d.conn.query_row(&large, [], |_| Ok(())).is_err());
    }

    /// The file has no content: only its size is looked at.
    #[cfg(unix)]
    #[test]
    fn a_database_that_sqlite_cannot_take_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(tmp.path().join("db")).unwrap();
        file.set_len(MOST_BYTES + 1).unwrap();
        let e = open(tmp.path(), "db").err().unwrap().to_string();
        assert!(e.contains("more than 2 GB"), "{e}");
    }

    /// What is sorted there is somebody's data, in the clear.
    #[test]
    fn sqlite_makes_no_temporary_file() {
        let d = made_with("CREATE TABLE t(a);");
        const IN_MEMORY: i64 = 2;
        let how = d.conn.query_row("PRAGMA temp_store", [], |r| r.get(0));
        assert_eq!(how, Ok(IN_MEMORY));
    }

    /// Sorting would need room for the whole table. Rows lie in the order of their numbers, but
    /// a table can have a column of its own with the name of that number.
    #[test]
    fn rows_are_never_sorted() {
        let sql = "CREATE TABLE t(rowid TEXT, a, b); INSERT INTO t VALUES ('z', 1, 'x'), ('y', 2, 'y'); CREATE INDEX i ON t(a, b); CREATE TABLE u(rowid, oid, _rowid_, a, b);";
        let d = made_with(sql);
        let mut ids = Vec::new();
        d.each("t", &["a", "b"], |r| {
            ids.push((r.id, r.int("a")));
            Ok(())
        })
        .unwrap();
        assert_eq!(ids, [(1, Some(1)), (2, Some(2))]);
        assert!(d.each("u", &["a"], |_| Ok(())).is_err(), "no name is left");
        let sql = d.select("t", &["a", "b"], None).unwrap().unwrap();
        let mut plan = d
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = plan.query_map([], |r| r.get::<_, String>(3)).unwrap();
        let plan: Vec<String> = plan.map(|step| step.unwrap()).collect();
        assert_eq!(plan, ["SCAN t"]);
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
