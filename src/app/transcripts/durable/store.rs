//! One SQLite writer per session. Receipts outlive reclaimed payloads.
use crate::transcript::features::Features;
use crate::wall_clock::now_unix_ms;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
type Result<T> = std::result::Result<T, Failure>;
#[derive(Debug, PartialEq)]
pub(super) struct Failure(pub &'static str);
impl From<rusqlite::Error> for Failure {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::*;
        match e.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => Self("writer_busy"),
            Some(DiskFull | SystemIoFailure | CannotOpen) => Self("retry_storage"),
            _ => Self("journal_invalid"),
        }
    }
}
fn parse(s: String) -> Result<Value> {
    serde_json::from_str(&s).map_err(|_| Failure("journal_invalid"))
}
// A fork inherits the open file description until exec. Closing our copy
// alone would keep the lock live. Drop after the SQLite connection.
// Darwin flock and SQLite byte-range locks conflict on the same vnode.
// Lease the private journal directory there, without creating a sidecar on
// failed preflight. Keep Linux on the database inode for existing writers.
struct WriterLock {
    database: File,
    #[cfg(target_os = "macos")]
    directory: File,
}
impl WriterLock {
    fn target(&self) -> &File {
        #[cfg(target_os = "linux")]
        {
            &self.database
        }
        #[cfg(target_os = "macos")]
        {
            &self.directory
        }
    }
    fn check(&self, path: &Path) -> Result<()> {
        #[cfg(target_os = "macos")]
        same_file(
            &self.directory,
            path.parent().ok_or(Failure("unsafe_journal"))?,
        )?;
        same_file(&self.database, path)
    }
}
impl Drop for WriterLock {
    fn drop(&mut self) {
        let _ = self.target().unlock();
    }
}
pub(super) struct Store {
    related_logs: std::collections::HashMap<String, Vec<String>>,
    // Field order closes SQLite before releasing the exclusive lock.
    conn: Connection,
    lock: WriterLock,
    directory: File,
    path: std::path::PathBuf,
}
pub(super) struct Fact {
    pub key: Value,
    pub event: Value,
}
impl Fact {
    pub fn new(key: Value, event: Value) -> Self {
        Self { key, event }
    }
}
// Rewinding can reparse an event committed before tool titles or turn errors
// were recorded. Compare the entire original body, preserving the first receipt.
fn matches_earlier_event(mut event: Value, digest: &[u8]) -> bool {
    let added = match event["type"].as_str() {
        Some("tool") if event["title"].is_string() => "title",
        Some("turn.ended") if event["error"].is_object() => {
            // Before API errors could link to a Claude Stop, the next prompt
            // settled the same inputs without confirming the preceding turn.
            if event["source"] == "claude" && event["evidence"] == "next_input" {
                event["reason"] = json!("unconfirmed");
            }
            "error"
        }
        _ => return false,
    };
    if let Some(fields) = event.as_object_mut() {
        fields.remove(added);
    }
    Sha256::digest(event.to_string().as_bytes()).as_slice() == digest
}

fn valid(path: &Path, dir: bool) -> Result<()> {
    let m = fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failure("journal_missing"),
        _ => Failure("retry_storage"),
    })?;
    // SAFETY: geteuid only reads the effective uid.
    valid_metadata(&m, dir, unsafe { libc::geteuid() })
}
fn valid_metadata(m: &fs::Metadata, dir: bool, uid: u32) -> Result<()> {
    if m.uid() != uid
        || m.mode() & 0o077 != 0
        || if dir {
            !m.is_dir()
        } else {
            !m.is_file() || m.nlink() != 1
        }
    {
        return Err(Failure("unsafe_journal"));
    }
    Ok(())
}
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| Failure("retry_storage"))
}
fn configure_journal(conn: &Connection) -> Result<()> {
    // In DELETE mode the commit point is the rollback journal unlink.
    // EXTRA requests a directory sync before COMMIT returns, including
    // on a replacement writer's newly opened connection.
    conn.execute_batch(
        "PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY; PRAGMA secure_delete=ON;",
    )?;
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if mode != "delete" {
        return Err(Failure("journal_invalid"));
    }
    Ok(())
}
// Even a read-only SQLite connection can create WAL sidecars. Check the
// pinned descriptor before either inspection or writable open.
fn preflight(file: &File, path: &Path) -> Result<()> {
    let mut header = [0; 100];
    file.read_exact_at(&mut header, 0)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => Failure("journal_invalid"),
            _ => Failure("retry_storage"),
        })?;
    let version = u32::from_be_bytes([header[60], header[61], header[62], header[63]]);
    if &header[..16] != b"SQLite format 3\0"
        || header[18] != 1
        || header[19] != 1
        || !matches!(version, 1..=3)
    {
        return Err(Failure("journal_invalid"));
    }
    for name in ["events.db-wal", "events.db-shm"] {
        if present(&path.with_file_name(name))? {
            return Err(Failure("journal_invalid"));
        }
    }
    same_file(file, path)
}

fn same_file(file: &File, path: &Path) -> Result<()> {
    let actual = fs::symlink_metadata(path).map_err(|_| Failure("journal_missing"))?;
    let pinned = file.metadata().map_err(|_| Failure("journal_missing"))?;
    if (actual.dev(), actual.ino()) != (pinned.dev(), pinned.ino()) {
        return Err(Failure("journal_changed"));
    }
    Ok(())
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Failure("retry_storage")),
    }
}

fn read_file(path: &Path) -> Result<File> {
    valid(path, false)?;
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Failure("retry_storage"))
}

fn validate_existing(conn: &Connection, expected: Option<&str>) -> Result<u32> {
    let id = Store::identity(conn)?;
    if expected.is_some_and(|expected| id != expected) {
        return Err(Failure("journal_changed"));
    }
    let version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !matches!(version, 1..=3) {
        return Err(Failure("journal_invalid"));
    }
    // user_version alone does not establish that this is a herdr journal.
    let tables: u32 = conn.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table'
        AND name IN ('identity','pending','ranges','streams','readers','events','receipts')",
        [],
        |r| r.get(0),
    )?;
    if tables != 7 {
        return Err(Failure("journal_invalid"));
    }
    Ok(version)
}

#[path = "preview.rs"]
mod preview;

#[cfg(test)]
thread_local! { pub(super) static PREVIEWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

// Cache only a refusal, never permission to recover. The worker checks the
// lock and both descriptors again on each probe, including after a repair.
#[derive(Clone, Copy, PartialEq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    length: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}
impl FileStamp {
    fn read(file: &File) -> Result<Self> {
        let m = file.metadata().map_err(|_| Failure("retry_storage"))?;
        Ok(Self {
            dev: m.dev(),
            ino: m.ino(),
            length: m.len(),
            changed: (m.ctime(), m.ctime_nsec()),
            modified: (m.mtime(), m.mtime_nsec()),
        })
    }
}
thread_local! {
    static REVIEW: std::cell::Cell<Option<[FileStamp;2]>> = const { std::cell::Cell::new(None) };
}

// The identity page can itself be uncommitted. Preview rollback
// first so that rejecting a foreign identity never consumes its journal.
fn check_rollback(file: &File, path: &Path, expected: Option<&str>) -> Result<()> {
    let journal = path.with_file_name("events.db-journal");
    if !present(&journal)? {
        return Ok(());
    }
    let rollback = read_file(&journal)?;
    let stamps = [FileStamp::read(file)?, FileStamp::read(&rollback)?];
    if REVIEW.get() == Some(stamps) {
        return Err(Failure("super_journal_requires_review"));
    }
    REVIEW.set(None);
    #[cfg(test)]
    PREVIEWS.set(PREVIEWS.get() + 1);
    let result = preview::validate(file, &rollback, expected);
    if result == Err(Failure("super_journal_requires_review")) {
        REVIEW.set(Some(stamps));
    }
    result?;
    same_file(&rollback, &journal)?;
    same_file(file, path)
}

fn publish(source: &Path, root: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| Failure("unsafe_journal"))
    };
    let (from, to) = (name(source)?, name(root)?);
    // SAFETY: the two terminated path strings live through this synchronous syscall.
    if unsafe {
        #[cfg(target_os = "macos")]
        {
            libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL)
        }
        #[cfg(target_os = "linux")]
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(Failure("retry_storage"));
    }
    Ok(())
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_expected(root, None)
    }
    pub fn open_expected(root: &Path, expected: Option<&str>) -> Result<Self> {
        Self::open_synced(root, expected, sync_dir)
    }
    fn open_synced(
        root: &Path,
        expected: Option<&str>,
        mut sync: impl FnMut(&Path) -> Result<()>,
    ) -> Result<Self> {
        let db = if expected.is_none() && !present(root)? {
            // Never expose an empty directory or a partially migrated database.
            // SQLite must close before the rename (its journal path is absolute).
            let parent = root.parent().ok_or(Failure("unsafe_journal"))?;
            let stage = tempfile::Builder::new()
                .prefix(".journal-init-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(parent)
                .map_err(|_| Failure("retry_storage"))?;
            let db = Self::connect(stage.path(), None, true)?;
            let id = db.id()?;
            drop(db);
            sync(stage.path())?;
            publish(stage.path(), root)?;
            Self::connect(root, Some(&id), false)?
        } else {
            Self::connect(root, expected, false)?
        };
        // An earlier attempt can have published the directory and failed
        // its parent sync. Retry the barrier even on an existing journal.
        sync(root.parent().ok_or(Failure("unsafe_journal"))?)?;
        Ok(db)
    }
    fn connect(root: &Path, expected: Option<&str>, create: bool) -> Result<Self> {
        valid(root, true)?;
        let path = fs::canonicalize(root)
            .map_err(|_| Failure("retry_storage"))?
            .join("events.db");
        let database = File::options()
            .read(true)
            .write(create)
            .create_new(create)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Failure("journal_missing")
                } else {
                    Failure("retry_storage")
                }
            })?;
        valid(&path, false)?;
        #[cfg(target_os = "macos")]
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)
            .map_err(|_| Failure("retry_storage"))?;
        #[cfg(target_os = "macos")]
        let target = &directory;
        #[cfg(target_os = "linux")]
        let target = &database;
        target.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Failure("writer_busy"),
            std::fs::TryLockError::Error(_) => Failure("retry_storage"),
        })?;
        let lock = WriterLock {
            database,
            #[cfg(target_os = "macos")]
            directory,
        };
        #[cfg(target_os = "macos")]
        lock.check(&path)?;
        if !create {
            preflight(&lock.database, &path)?;
            check_rollback(&lock.database, &path, expected)?;
        }
        let conn = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(std::time::Duration::ZERO)?;
        // SQLite may now recover a verified rollback journal. Recheck
        // the actual connection before configuration and migration.
        let version = if create {
            1
        } else {
            validate_existing(&conn, expected)?
        };
        // A reserved SQLite writer can allow the identity read but prevent writes.
        conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
        configure_journal(&conn)?;
        if create {
            conn.execute_batch("BEGIN IMMEDIATE;
        CREATE TABLE identity(id TEXT NOT NULL);
        INSERT INTO identity VALUES(lower(hex(randomblob(16))));
        CREATE TABLE pending(log TEXT, id TEXT, body TEXT, PRIMARY KEY(log,id));
        CREATE TABLE ranges(log TEXT,rev INTEGER,decisions TEXT,PRIMARY KEY(log,rev));
        CREATE TABLE streams(log TEXT PRIMARY KEY,instance TEXT UNIQUE NOT NULL,binding TEXT NOT NULL,rev INTEGER NOT NULL DEFAULT 0,checkpoint TEXT NOT NULL DEFAULT 'null',high INTEGER NOT NULL DEFAULT 0,floor INTEGER NOT NULL DEFAULT 0,paused TEXT,fault TEXT);
        CREATE TABLE readers(log TEXT REFERENCES streams,reader TEXT,ack INTEGER,offered INTEGER,PRIMARY KEY(log,reader));
        CREATE TABLE events(log TEXT REFERENCES streams,seq INTEGER,source TEXT,body TEXT,PRIMARY KEY(log,seq));
        CREATE TABLE receipts(log TEXT REFERENCES streams,source TEXT,digest BLOB,seq INTEGER NOT NULL,PRIMARY KEY(log,source));
        PRAGMA user_version=1; COMMIT;")?;
        }
        if version == 1 {
            conn.execute_batch("BEGIN IMMEDIATE;
                    ALTER TABLE readers ADD COLUMN blocked_since INTEGER;
                    CREATE INDEX blocked ON readers(blocked_since) WHERE blocked_since IS NOT NULL;
                    CREATE INDEX open_logs ON streams(log) WHERE json_extract(checkpoint,'$.closed') IS NOT 1;
                    CREATE TABLE transfer(singleton INTEGER PRIMARY KEY, state TEXT NOT NULL);")?;
            conn.execute("UPDATE readers SET blocked_since=? WHERE EXISTS(SELECT 1 FROM streams s WHERE s.log=readers.log AND s.high/256>readers.ack/256 AND readers.ack/256=s.floor/256)",[now_unix_ms()])?;
            conn.execute_batch("PRAGMA user_version=2; COMMIT;")?;
        }
        if version < 3 {
            conn.execute_batch("BEGIN IMMEDIATE;
                CREATE TABLE claude_ids(log TEXT REFERENCES streams, rev INTEGER, ids TEXT NOT NULL, PRIMARY KEY(log,rev)) WITHOUT ROWID;
                PRAGMA user_version=3; COMMIT;")?;
        }
        conn.execute_batch("CREATE TABLE IF NOT EXISTS event_times(log TEXT, seq INTEGER, source INTEGER, observed INTEGER, committed INTEGER, PRIMARY KEY(log,seq)) WITHOUT ROWID")?;
        // Opt-in events requested by the latest open of each log. A log
        // without a row publishes only the default events. Older writers
        // ignore the table.
        conn.execute_batch("CREATE TABLE IF NOT EXISTS stream_features(log TEXT PRIMARY KEY REFERENCES streams, names TEXT NOT NULL, since INTEGER NOT NULL) WITHOUT ROWID")?;
        // Where a takeover began, for its log and the logs that replace it.
        // Older writers ignore this table too.
        conn.execute_batch("CREATE TABLE IF NOT EXISTS stream_takeovers(log TEXT PRIMARY KEY REFERENCES streams, boundary TEXT NOT NULL) WITHOUT ROWID")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let directory = File::open(root).map_err(|_| Failure("retry_storage"))?;
        let db = Self {
            related_logs: Default::default(),
            conn,
            lock,
            path,
            directory,
        };
        db.check_file()?;
        Ok(db)
    }
    pub fn check_file(&self) -> Result<()> {
        self.lock.check(&self.path)?;
        valid(&self.path, false)
    }
    fn identity(conn: &Connection) -> Result<String> {
        Ok(conn.query_row("SELECT id FROM identity", [], |r| r.get(0))?)
    }
    pub fn id(&self) -> Result<String> {
        Self::identity(&self.conn)
    }
    pub fn inspect(root: &Path) -> Result<String> {
        valid(root, true)?;
        let path = fs::canonicalize(root)
            .map_err(|_| Failure("retry_storage"))?
            .join("events.db");
        let header_file = read_file(&path)?;
        preflight(&header_file, &path)?;
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        // A stalled commit can hold SQLite's exclusive lock before we
        // even reach try_lock. Let the worker schedule a bounded retry.
        conn.busy_timeout(std::time::Duration::ZERO)?;
        conn.query_row("SELECT id FROM identity", [], |r| r.get(0))
            .map_err(|e| match e {
                rusqlite::Error::SqliteFailure(code, _)
                    if code.code == rusqlite::ErrorCode::DatabaseBusy =>
                {
                    Failure("writer_busy")
                }
                rusqlite::Error::SqliteFailure(code, _)
                    if code.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
                {
                    Failure("rollback_required")
                }
                other => other.into(),
            })
    }
    pub fn pending(&self) -> Result<Vec<(String, Value)>> {
        let mut q = self.conn.prepare("SELECT log,body FROM pending WHERE EXISTS (
 SELECT 1 FROM streams INDEXED BY open_logs WHERE log=pending.log AND json_extract(checkpoint,'$.closed') IS NOT 1)" )?;
        let mut out = Vec::new();
        for row in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (log, body) = row?;
            out.push((log, parse(body)?))
        }
        Ok(out)
    }
    pub fn receipt(&self, log: &str, fact: &Fact) -> Result<Option<u64>> {
        self.check_file()?;
        let seq = self
            .conn
            .query_row(
                "SELECT seq FROM receipts WHERE log=? AND source=? AND digest=?",
                params![
                    log,
                    fact.key.to_string(),
                    Sha256::digest(fact.event.to_string().as_bytes()).to_vec()
                ],
                |r| r.get(0),
            )
            .optional()?;
        if seq.is_some() {
            // A previous commit may have failed its final directory sync.
            self.directory
                .sync_all()
                .map_err(|_| Failure("retry_storage"))?;
        }
        Ok(seq)
    }

    pub fn withdrawn(&self, log: &str, key: Value) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM receipts WHERE log=? AND source=?)",
            params![log, key.to_string()],
            |r| r.get(0),
        )?)
    }
    pub fn mark_gap(&self, log: &str, reason: &str) -> Result<()> {
        self.check_file()?;
        self.conn.execute(
            "UPDATE streams SET fault=? WHERE log=?",
            params![reason, log],
        )?;
        crate::api::journal_wait::notify(log);
        Ok(())
    }
    pub fn fault(&self, log: &str) -> Result<Option<&'static str>> {
        let reason: Option<String> = self.conn.query_row(
            "SELECT coalesce(paused,fault) FROM streams WHERE log=?",
            [log],
            |r| r.get(0),
        )?;
        Ok(match reason.as_deref() {
            None => None,
            Some("source_conflict") => Some("source_conflict"),
            Some("source_changed") => Some("source_changed"),
            Some("file_truncated") => Some("file_truncated"),
            Some("history_conflict") => Some("history_conflict"),
            Some("binding_changed") => Some("binding_changed"),
            _ => return Err(Failure("journal_invalid")),
        })
    }
    pub fn mark_transfer(&self) -> Result<()> {
        self.check_file()?;
        self.conn
            .execute("INSERT OR REPLACE INTO transfer VALUES(1,'released')", [])?;
        Ok(())
    }
    pub fn finish_recovery(&self) -> Result<()> {
        self.check_file()?;
        self.conn
            .execute("DELETE FROM transfer WHERE state='interrupted'", [])?;
        Ok(())
    }
    pub fn claim_transfer(&self, expected: bool) -> Result<Option<&'static str>> {
        self.check_file()?;
        let marker: Option<String> = self
            .conn
            .query_row("SELECT state FROM transfer WHERE singleton=1", [], |r| {
                r.get(0)
            })
            .optional()?;
        match marker.as_deref() {
            Some("released") if expected => {
                self.conn
                    .execute("DELETE FROM transfer WHERE singleton=1", [])?;
                Ok(Some("verified"))
            }
            Some("released" | "interrupted") => {
                self.conn.execute(
                    "UPDATE transfer SET state='interrupted' WHERE singleton=1",
                    [],
                )?;
                tracing::warn!("journal ownership transfer was interrupted");
                Ok(Some("handoff_interrupted"))
            }
            None if expected => Ok(Some("release_unconfirmed")),
            None => Ok(None),
            _ => Err(Failure("journal_invalid")),
        }
    }
    pub fn import_epoch(&self, i: &super::worker::Identity) -> Result<Option<u64>> {
        let mut q = self.conn.prepare(
            "SELECT DISTINCT json_extract(binding,'$.epoch')
            FROM streams INDEXED BY open_logs WHERE json_extract(checkpoint,'$.closed') IS NOT 1
            AND fault IS NULL AND paused IS NULL
            AND json_extract(binding,'$.child')=? AND json_extract(binding,'$.born')=?
            AND json_extract(binding,'$.boot')=? AND json_extract(binding,'$.pid')=?
            AND json_extract(binding,'$.start_ticks')=? AND json_extract(binding,'$.cli')=?
            AND json_extract(binding,'$.session')=? LIMIT 2",
        )?;
        let mut rows = q.query(params![
            i.child,
            i.born,
            i.boot,
            i.pid,
            i.start_ticks,
            i.cli,
            i.session
        ])?;
        let epoch = rows.next()?.map(|row| row.get(0)).transpose()?;
        if rows.next()?.is_some() {
            return Err(Failure("binding_changed"));
        }
        Ok(epoch)
    }
    pub fn suspend(&self, log: &str, rev: u64) -> Result<()> {
        self.check_file()?;
        let changed=self.conn.execute("UPDATE streams SET checkpoint=json_set(CASE WHEN rev=0 THEN '{}' ELSE checkpoint END,'$.suspended',json('true')) WHERE log=? AND rev=? AND json_extract(checkpoint,'$.closed') IS NOT 1",params![log,rev])?;
        if changed != 1 {
            return Err(Failure("checkpoint_changed"));
        }
        Ok(())
    }
    pub fn resume_epoch(&self, log: &str, original: &Value, epoch: u64) -> Result<()> {
        self.check_file()?;
        let mut next = original.clone();
        next["epoch"] = json!(epoch);
        let changed=self.conn.execute("UPDATE streams SET binding=?,checkpoint=CASE WHEN rev=0 THEN 'null' ELSE json_set(json_remove(checkpoint,'$.suspended'),'$.resumed',json('true')) END WHERE log=? AND binding=? AND fault IS NULL AND json_extract(checkpoint,'$.closed') IS NOT 1",params![next.to_string(),log,original.to_string()])?;
        if changed != 1 {
            return Err(Failure("binding_changed"));
        }
        Ok(())
    }

    pub fn bindings(&self, after: &str) -> Result<Vec<(String, Value)>> {
        let mut q = self.conn.prepare("SELECT log,binding FROM streams INDEXED BY open_logs WHERE log>? AND json_extract(checkpoint,'$.closed') IS NOT 1 ORDER BY log LIMIT 32")?;
        let mut out = Vec::new();
        for row in q.query_map([after], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (log, binding) = row?;
            out.push((log, parse(binding)?));
        }
        Ok(out)
    }
    pub fn existing(&self, instance: &str) -> Result<Option<Value>> {
        self.check_file()?;
        self.conn
            .query_row(
                "SELECT binding FROM streams WHERE instance=?",
                [instance],
                |r| r.get(0),
            )
            .optional()?
            .map(parse)
            .transpose()
    }
    pub fn bind_session(&self, log: &str, before: &Value, after: &Value) -> Result<()> {
        self.check_file()?;
        let changed=self.conn.execute("UPDATE streams SET binding=? WHERE log=? AND binding=? AND rev=0 AND high=0 AND paused IS NULL AND fault IS NULL",params![after.to_string(),log,before.to_string()])?;
        if changed != 1 {
            return Err(Failure("binding_changed"));
        }
        Ok(())
    }
    pub fn features(&self, log: &str) -> Result<Features> {
        self.check_file()?;
        let row: Option<(String, u64)> = self
            .conn
            .query_row(
                "SELECT names,since FROM stream_features WHERE log=?",
                [log],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((names, since)) = row else {
            return Ok(Features::default());
        };
        let names: Vec<String> =
            serde_json::from_str(&names).map_err(|_| Failure("journal_invalid"))?;
        Ok(Features::from_names(&names, since))
    }
    pub fn set_features(&self, log: &str, features: &Features) -> Result<()> {
        self.check_file()?;
        if features.is_empty() {
            self.conn
                .execute("DELETE FROM stream_features WHERE log=?", [log])?;
        } else {
            self.conn.execute(
                "INSERT OR REPLACE INTO stream_features VALUES(?,?,?)",
                params![log, json!(features.names()).to_string(), features.since],
            )?;
        }
        Ok(())
    }
    pub fn takeover(&self, log: &str) -> Result<Option<super::Takeover>> {
        self.check_file()?;
        let row: Option<String> = self
            .conn
            .query_row(
                "SELECT boundary FROM stream_takeovers WHERE log=?",
                [log],
                |r| r.get(0),
            )
            .optional()?;
        row.map(|row| serde_json::from_str(&row).map_err(|_| Failure("journal_invalid")))
            .transpose()
    }
    pub fn set_takeover(&self, log: &str, takeover: &super::Takeover) -> Result<()> {
        self.check_file()?;
        self.conn.execute(
            "INSERT OR REPLACE INTO stream_takeovers VALUES(?,?)",
            params![log, json!(takeover).to_string()],
        )?;
        Ok(())
    }
    /// The latest takeover of this process by a reader of `log`, for a stream
    /// that replaces the one opened then. Each replacement has a copy, and the
    /// last one knows best whether that takeover still guards the prompt. The
    /// conversation can be another one.
    pub fn last_takeover(
        &self,
        log: &str,
        i: &super::worker::Identity,
    ) -> Result<Option<super::Takeover>> {
        let row: Option<String> = self
            .conn
            .query_row(
                "SELECT t.boundary FROM stream_takeovers t JOIN streams s ON s.log=t.log
            WHERE EXISTS(SELECT 1 FROM readers a JOIN readers b ON a.reader=b.reader
             WHERE a.log=t.log AND b.log=?)
            AND json_extract(s.binding,'$.child')=? AND json_extract(s.binding,'$.born')=?
            AND json_extract(s.binding,'$.boot')=? AND json_extract(s.binding,'$.pid')=?
            AND json_extract(s.binding,'$.start_ticks')=? AND json_extract(s.binding,'$.cli')=?
            ORDER BY json_extract(t.boundary,'$.at_ms') DESC, s.rowid DESC LIMIT 1",
                params![log, i.child, i.born, i.boot, i.pid, i.start_ticks, i.cli],
                |r| r.get(0),
            )
            .optional()?;
        row.map(|row| serde_json::from_str(&row).map_err(|_| Failure("journal_invalid")))
            .transpose()
    }
    pub fn binding(&self, log: &str) -> Result<Value> {
        self.check_file()?;
        parse(
            self.conn
                .query_row("SELECT binding FROM streams WHERE log=?", [log], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or(Failure("unknown_log"))?,
        )
    }
    pub fn blocked(&self) -> Result<Vec<Value>> {
        let mut q=self.conn.prepare("SELECT log,reader,ack,blocked_since FROM readers WHERE blocked_since IS NOT NULL ORDER BY blocked_since LIMIT 65")?;
        let now = now_unix_ms();
        let rows=q.query_map([],|r|{
            let since:i64=r.get(3)?;
            Ok(json!({"log_id":r.get::<_,String>(0)?,"reader":r.get::<_,String>(1)?,"ack":r.get::<_,u64>(2)?,"elapsed_ms":now.saturating_sub(since).max(0)}))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn verify_instance(&self, log: &str, instance: &str) -> Result<()> {
        let matches: bool = self
            .conn
            .query_row(
                "SELECT instance=? FROM streams WHERE log=?",
                params![instance, log],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Failure("unknown_log"))?;
        if !matches {
            return Err(Failure("instance_mismatch"));
        }
        Ok(())
    }
    // The worker admits only one healthy publisher per process and session.
    // A failed stream may flush buffered records after its successor has begun.
    // Check the other logs in either order, even after event reclamation.
    fn related_logs(&self, log: &str) -> Result<Vec<String>> {
        let mut q = self.conn.prepare(
            "SELECT a.log FROM streams a JOIN streams b ON b.log=?
 WHERE a.log<>b.log AND (json_extract(a.checkpoint,'$.closed')=1 OR a.paused IS NOT NULL
 OR a.fault IS NOT NULL OR b.fault IS NOT NULL OR b.paused IS NOT NULL)
 AND json_extract(a.binding,'$.pid','$.start_ticks','$.boot','$.child','$.born','$.cli','$.session')
 = json_extract(b.binding,'$.pid','$.start_ticks','$.boot','$.child','$.born','$.cli','$.session')
 AND json_extract(b.binding,'$.pid') IS NOT NULL",
        )?;
        let logs = q
            .query_map([log], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(logs)
    }
    // Include unbound registrations so an explicit open cannot outrun first binding.
    pub fn check_instance(&self, instance: &str, i: &super::worker::Identity) -> Result<()> {
        self.check_file()?;
        let duplicate: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM streams INDEXED BY open_logs
            WHERE json_extract(checkpoint,'$.closed') IS NOT 1 AND paused IS NULL AND fault IS NULL AND instance<>?
            AND json_extract(binding,'$.child')=? AND json_extract(binding,'$.born')=?
            AND json_extract(binding,'$.boot')=? AND json_extract(binding,'$.pid')=?
            AND json_extract(binding,'$.start_ticks')=? AND json_extract(binding,'$.cli')=?
            AND (?='' OR coalesce(json_extract(binding,'$.session'),'') IN ('',?)))",
            params![
                instance,
                i.child,
                i.born,
                i.boot,
                i.pid,
                i.start_ticks,
                i.cli,
                i.session,
                i.session
            ],
            |r| r.get(0),
        )?;
        if duplicate {
            return Err(Failure("instance_conflict"));
        }
        Ok(())
    }
    pub fn register(&mut self, instance: &str, reader: &str, binding: &Value) -> Result<Value> {
        if [instance, reader]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 128)
        {
            return Err(Failure("invalid_identity"));
        }
        self.check_file()?;
        let tx = self.conn.transaction()?;
        tx.execute("INSERT INTO streams(log,instance,binding) VALUES(?1,?2,?3) ON CONFLICT(instance) DO NOTHING",params![super::generation(),instance,binding.to_string()])?;
        let (log, stored, high, floor): (String, String, u64, u64) = tx.query_row(
            "SELECT log,binding,high,floor FROM streams WHERE instance=?",
            [instance],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        if parse(stored)? != *binding {
            return Err(Failure("instance_conflict"));
        }
        tx.execute(
            "INSERT OR IGNORE INTO readers(log,reader,ack,offered) VALUES(?1,?2,?3,?3)",
            params![log, reader, floor],
        )?;
        Self::refresh_blockers(&tx, &log)?;
        let (ack, _) = Self::cursor(&tx, &log, reader)?;
        tx.commit()?;
        Ok(
            json!({"log_id":log,"instance":instance,"ack":ack,"last_seq":high,"floor":floor,"binding":binding}),
        )
    }
    pub fn checkpoint(&self, log: &str) -> Result<(u64, Value)> {
        let (rev, body) = self.conn.query_row(
            "SELECT rev,checkpoint FROM streams WHERE log=?",
            [log],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((rev, parse(body)?))
    }
    pub fn restore_reader(&self, log: &str, mut value: Value) -> Result<Option<super::Reader>> {
        let invalid = || Failure("journal_invalid");
        if value["cli"] == "claude" && value["seen"].is_number() {
            let inputs = value["seen"].as_u64().ok_or_else(invalid)?;
            let blocks = value["evidence"]["blocks"].as_u64().ok_or_else(invalid)?;
            let mut seen = std::collections::HashSet::new();
            let mut pairs = std::collections::HashSet::new();
            let mut q = self
                .conn
                .prepare("SELECT ids FROM claude_ids WHERE log=?")?;
            let mut rows = q.query([log])?;
            while let Some(row) = rows.next()? {
                let ids: Vec<(String, Option<u64>)> =
                    serde_json::from_str(&row.get::<_, String>(0)?).map_err(|_| invalid())?;
                for (id, index) in ids {
                    let fresh = match index {
                        Some(i) => pairs.insert((id, i)),
                        None => seen.insert(id),
                    };
                    if !fresh {
                        return Err(invalid());
                    }
                }
            }
            if seen.len() as u64 != inputs || pairs.len() as u64 != blocks {
                return Err(invalid());
            }
            value["seen"] = json!(seen);
            value["evidence"]["blocks"] = json!(pairs);
        }
        serde_json::from_value(value).map_err(|_| invalid())
    }
    // Resolve all open requests in the same transaction as the terminal
    // checkpoint. Use the stored hook identity, even after event reclamation.
    fn withdrawals(tx: &Transaction<'_>, log: &str) -> Result<Vec<Fact>> {
        let mut q = tx.prepare("SELECT body FROM pending WHERE log=? ORDER BY id")?;
        let mut out = Vec::new();
        for row in q.query_map([log], |r| r.get::<_, String>(0))? {
            let mut event = parse(row?)?;
            if event["type"] != "integration"
                || event["action"] != "request_open"
                || !event["request_id"].is_u64()
            {
                return Err(Failure("journal_invalid"));
            }
            event["action"] = json!("request_withdraw");
            event["observed_at_ms"] = json!(crate::wall_clock::now_unix_ms());
            let key = json!([
                "hook",
                event["session_id"],
                event["turn_id"],
                event["id"],
                event["action"]
            ]);
            out.push(Fact::new(key, event));
        }
        Ok(out)
    }

    fn commit(
        &mut self,
        log: &str,
        checkpoint: Option<(u64, &Value)>,
        facts: &[Fact],
        ids: &[(String, Option<u64>)],
    ) -> Result<Vec<u64>> {
        self.check_file()?;
        // Refresh on close since a replacement can have opened since the last poll.
        if checkpoint.is_some_and(|(_, state)| state["closed"] == true) {
            self.related_logs.remove(log);
        }
        if checkpoint.is_some() && !facts.is_empty() && !self.related_logs.contains_key(log) {
            self.related_logs
                .insert(log.to_owned(), self.related_logs(log)?);
        }
        let tx = self.conn.transaction()?;
        let (mut high, paused): (u64, Option<String>) = tx
            .query_row("SELECT high,paused FROM streams WHERE log=?", [log], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .ok_or(Failure("unknown_log"))?;
        if paused.is_some() && !checkpoint.is_some_and(|(_, state)| state["closed"] == true) {
            // Even a faulted log must retract its own pending permission.
            // Only the original recorded request can authorize the withdrawal.
            let [fact] = facts else {
                return Err(Failure("source_conflict"));
            };
            let event = &fact.event;
            if checkpoint.is_some() || event["action"] != "request_withdraw"
                || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending WHERE log=? AND id=?
                     AND json_extract(body,'$.session_id')=? AND json_extract(body,'$.request_id')=?)",
                    params![log,json!([event["turn_id"],event["id"]]).to_string(),event["session_id"].as_str(),event["request_id"].as_u64()],
                    |r|r.get::<_,bool>(0),
                )? {
                return Err(Failure("source_conflict"));
            }
        }
        let closing = checkpoint.is_some_and(|(_, state)| state["closed"] == true);
        let withdrawals = if closing {
            Self::withdrawals(&tx, log)?
        } else {
            Vec::new()
        };
        let previous_high = high;
        let mut positions = Vec::new();
        for f in withdrawals.iter().chain(facts) {
            let key = f.key.to_string();
            if f.key[0] == "file" && f.event["type"] != "exited" {
                let mut duplicate = false;
                for old in self.related_logs.get(log).into_iter().flatten() {
                    if tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM receipts WHERE log=? AND source=?)",
                        params![old, key],
                        |r| r.get::<_, bool>(0),
                    )? {
                        duplicate = true;
                        break;
                    }
                }
                if duplicate {
                    positions.push(0);
                    continue;
                }
            }
            let mut event = f.event.clone();
            // Keep informational clocks out of receipts, including after reclamation.
            // A boundary restored unpublished from a checkpoint of a server that
            // marked prompts still carries `prompt_ids`, which is not published.
            if let Some(map) = event.as_object_mut() {
                for key in [
                    "observed_at_ms",
                    "source_at_ms",
                    "committed_at_ms",
                    "prompt_ids",
                ] {
                    map.remove(key);
                }
            }
            // Reply receipts survive acknowledgement and reclamation.
            // A reply deduplicated against a predecessor belongs only there.
            if event["type"] == "turn.ended"
                && !event["final"].is_null()
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM receipts WHERE log=? AND source=?)",
                    params![log, event["final"].to_string()],
                    |r| r.get::<_, bool>(0),
                )?
            {
                event["final"] = Value::Null;
            }
            // So does the start of a continuation. Without it this log shows
            // a turn like any other, and its end has nothing to refer to.
            if event["type"] == "turn.ended" && event["continues_turn_id"].is_string() {
                let mut start = f.key.clone();
                start[3] = json!("turn.started");
                if !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM receipts WHERE log=? AND source=?)",
                    params![log, start.to_string()],
                    |r| r.get::<_, bool>(0),
                )? {
                    event
                        .as_object_mut()
                        .map(|end| end.remove("continues_turn_id"));
                }
            }
            let mut settled = Vec::new();
            if matches!(event["type"].as_str(), Some("turn.ended" | "exited")) {
                if let Some(inputs) = f.event["inputs"].as_array() {
                    let mut keep = Vec::new();
                    for (n, input) in inputs.iter().enumerate() {
                        let source = json!(["settled", input]).to_string();
                        let mut prior = false;
                        for old in self.related_logs.get(log).into_iter().flatten() {
                            if tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM receipts WHERE log=? AND source=?)",
                                params![old, source],
                                |r| r.get::<_, bool>(0),
                            )? {
                                prior = true;
                                break;
                            }
                        }
                        if !prior {
                            keep.push(n);
                            settled.push(source);
                        }
                    }
                    if keep.len() != inputs.len() {
                        event["inputs"] =
                            Value::Array(keep.iter().map(|n| inputs[*n].clone()).collect());
                    }
                }
            }
            // Servers that marked prompts hashed `prompt_ids` into the receipt
            // of a turn boundary. That list cannot be rebuilt, so their receipts
            // match a reparsed boundary by source alone. `plain_boundaries` lists
            // the receipts written without it, which still compare digests.
            let boundary = matches!(
                event["type"].as_str(),
                Some("turn.started" | "turn.ended" | "exited")
            );
            if boundary {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS plain_boundaries(log TEXT,source TEXT,PRIMARY KEY(log,source))",
                )?;
            }
            let body = event.to_string();
            let digest = Sha256::digest(body.as_bytes()).to_vec();
            let prior: Option<(Vec<u8>, u64)> = tx
                .query_row(
                    "SELECT digest,seq FROM receipts WHERE log=? AND source=?",
                    params![log, key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((old, seq)) = prior {
                let comparable = !boundary
                    || tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM plain_boundaries WHERE log=? AND source=?)",
                        params![log, key],
                        |r| r.get::<_, bool>(0),
                    )?;
                if comparable && old != digest && !matches_earlier_event(event, &old) {
                    tx.rollback()?;
                    self.conn.execute(
                        "UPDATE streams SET paused='source_conflict' WHERE log=?",
                        [log],
                    )?;
                    crate::api::journal_wait::notify(log);
                    return Err(Failure("source_conflict"));
                }
                positions.push(seq);
                continue;
            }
            // Allow exact receipt replay above. A new fact must never
            // follow exited, including a queued hook delivered after close.
            if checkpoint.is_none() && !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM streams INDEXED BY open_logs WHERE log=? AND json_extract(checkpoint,'$.closed') IS NOT 1)",
                [log],|r|r.get::<_,bool>(0))? {
                return Err(Failure("stream_closed"));
            }
            high = high.checked_add(1).ok_or(Failure("sequence_exhausted"))?;
            tx.execute(
                "INSERT INTO event_times VALUES(?,?,?,?,?)",
                params![
                    log,
                    high,
                    f.event["source_at_ms"].as_i64(),
                    f.event["observed_at_ms"].as_i64(),
                    now_unix_ms()
                ],
            )?;
            tx.execute(
                "INSERT INTO events VALUES(?,?,?,?)",
                params![log, high, key, body],
            )?;
            tx.execute(
                "INSERT INTO receipts VALUES(?,?,?,?)",
                params![log, key, digest, high],
            )?;
            if boundary {
                tx.execute(
                    "INSERT INTO plain_boundaries VALUES(?,?)",
                    params![log, key],
                )?;
            }
            // These internal receipt keys outlive reclaimed events. A later
            // process scan may see the same native input in a different turn.
            for source in settled {
                tx.execute(
                    "INSERT OR IGNORE INTO receipts VALUES(?,?,?,?)",
                    params![log, source, digest, high],
                )?;
            }
            if f.event["type"] == "integration" {
                let id = json!([f.event["turn_id"], f.event["id"]]).to_string();
                match f.event["action"].as_str() {
                    Some("request_open") => {
                        tx.execute("INSERT INTO pending VALUES(?,?,?)", params![log, id, body])?;
                    }
                    Some("request_withdraw") => {
                        tx.execute("DELETE FROM pending WHERE log=? AND id=?", params![log, id])?;
                    }
                    _ => {}
                }
            }
            positions.push(high);
        }
        if let Some((rev, state)) = checkpoint {
            if state["binding_changed"] == true {
                tx.execute(
                    "UPDATE streams SET fault='binding_changed' WHERE log=?",
                    [log],
                )?;
            }
            if state["closed"] == true {
                tx.execute("DELETE FROM claude_ids WHERE log=?", [log])?;
            } else if !ids.is_empty() {
                tx.execute(
                    "INSERT INTO claude_ids VALUES(?,?,?)",
                    params![log, rev, json!(ids).to_string()],
                )?;
            }
            if let Some(decisions) = state.get("records") {
                tx.execute(
                    "INSERT INTO ranges VALUES(?,?,?)",
                    params![log, rev, decisions.to_string()],
                )?;
            }
            if tx.execute(
                "UPDATE streams SET rev=rev+1,checkpoint=? WHERE log=? AND rev=?",
                params![state.to_string(), log, rev],
            )? != 1
            {
                return Err(Failure("checkpoint_changed"));
            }
        }
        tx.execute("UPDATE streams SET high=? WHERE log=?", params![high, log])?;
        if high / 256 != previous_high / 256 {
            Self::refresh_blockers(&tx, log)?;
        }
        tx.commit()?;
        // SQLite may silently skip EXTRA's directory sync if it cannot
        // open the directory after unlink. A duplicate retry may not write
        // a journal at all. Use our pinned descriptor before either receipt.
        self.directory
            .sync_all()
            .map_err(|_| Failure("retry_storage"))?;
        if high > previous_high {
            crate::api::journal_wait::notify(log);
        }
        if checkpoint.is_some_and(|(_, state)| state["closed"] == true) {
            self.related_logs.remove(log);
        }
        // Callers only receive positions corresponding to supplied facts.
        positions.drain(..withdrawals.len());
        Ok(positions)
    }
    pub fn save(&mut self, log: &str, rev: u64, state: &Value, facts: &[Fact]) -> Result<Vec<u64>> {
        self.commit(log, Some((rev, state)), facts, &[])
    }
    pub fn save_with_ids(
        &mut self,
        log: &str,
        rev: u64,
        state: &Value,
        facts: &[Fact],
        ids: &[(String, Option<u64>)],
    ) -> Result<Vec<u64>> {
        self.commit(log, Some((rev, state)), facts, ids)
    }
    pub fn append(&mut self, log: &str, f: &Fact) -> Result<u64> {
        self.commit(log, None, std::slice::from_ref(f), &[])?
            .pop()
            .ok_or(Failure("journal_invalid"))
    }
    fn cursor(tx: &Transaction<'_>, log: &str, reader: &str) -> Result<(u64, u64)> {
        tx.query_row(
            "SELECT ack,offered FROM readers WHERE log=? AND reader=?",
            params![log, reader],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Failure("unknown_reader"))
    }
    pub fn read(&mut self, log: &str, reader: &str, after: Option<u64>) -> Result<Value> {
        self.check_file()?;
        let tx = self.conn.transaction()?;
        let (ack, offered) = Self::cursor(&tx, log, reader)?;
        let (floor, high, paused, gap): (u64, u64, Option<String>, Option<u64>) = tx.query_row(
            "SELECT floor,high,coalesce(paused,fault),
            coalesce(json_extract(checkpoint,'$.gap_from_byte'),
              CASE WHEN fault IN ('history_conflict','binding_changed','source_changed','file_truncated')
              THEN coalesce(json_extract(checkpoint,'$.position'),0) END) FROM streams WHERE log=?",
            [log],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let after = after.unwrap_or(ack);
        if after < floor {
            return Err(Failure("cursor_expired"));
        }
        if after > offered {
            return Err(Failure("cursor_not_delivered"));
        }
        let mut page = Vec::new();
        let mut through = after;
        let mut bytes = 0;
        {
            let mut q = tx.prepare(
                "SELECT e.seq,e.source,e.body,r.digest,t.source,t.observed,t.committed FROM events e
                  LEFT JOIN event_times t ON t.log=e.log AND t.seq=e.seq
                  JOIN receipts r ON r.log=e.log AND r.source=e.source AND r.seq=e.seq
                  WHERE e.log=? AND e.seq>? ORDER BY e.seq LIMIT 64",
            )?;
            let mut rows = q.query(params![log, after])?;
            while let Some(row) = rows.next()? {
                let seq: u64 = row.get(0)?;
                if seq != through + 1 {
                    return Err(Failure("journal_gap"));
                }
                let body: String = row.get(2)?;
                if row.get::<_, Vec<u8>>(3)? != Sha256::digest(body.as_bytes()).to_vec() {
                    return Err(Failure("journal_gap"));
                }
                bytes += body.len();
                if bytes > 512 * 1024 && !page.is_empty() {
                    break;
                }
                let mut event = parse(body)?;
                if event.is_object() {
                    for (index, key) in ["source_at_ms", "observed_at_ms", "committed_at_ms"]
                        .iter()
                        .enumerate()
                    {
                        if let Some(time) = row.get::<_, Option<i64>>(4 + index)? {
                            event[*key] = json!(time);
                        } else if event.get(*key).is_none() {
                            event[*key] = Value::Null;
                        }
                    }
                }
                page.push(json!({"seq":seq,"source_id":parse(row.get(1)?)?,"event":event}));
                through = seq;
            }
        }
        if through < high && page.len() < 64 && bytes <= 512 * 1024 {
            return Err(Failure("journal_gap"));
        }
        if through > offered {
            tx.execute(
                "UPDATE readers SET offered=? WHERE log=? AND reader=?",
                params![through, log, reader],
            )?;
        }
        tx.commit()?;
        Ok(
            json!({"log_id":log,"ack":ack,"after_seq":after,"through":through,"last_seq":high,"floor":floor,"events":page,"paused":paused,"gap_from_byte":gap}),
        )
    }
    pub fn ack(&mut self, log: &str, reader: &str, seq: u64) -> Result<Value> {
        self.check_file()?;
        let tx = self.conn.transaction()?;
        let (ack, offered) = Self::cursor(&tx, log, reader)?;
        if seq > offered {
            return Err(Failure("cursor_not_delivered"));
        }
        let ack = ack.max(seq);
        tx.execute(
            "UPDATE readers SET ack=? WHERE log=? AND reader=?",
            params![ack, log, reader],
        )?;
        let floor = Self::reclaim(&tx, log)?;
        tx.commit()?;
        Ok(json!({"log_id":log,"ack":ack,"floor":floor}))
    }
    pub fn retirements(&self) -> Result<std::collections::VecDeque<Value>> {
        if !self.conn.table_exists(None, "retirements")? {
            return Ok(Default::default());
        }
        let mut stmt = self
            .conn
            .prepare("SELECT body FROM retirements ORDER BY rowid DESC LIMIT 32")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|row| parse(row?)).collect()
    }
    pub fn retire_reader(
        &mut self,
        log: &str,
        reader: &str,
        through: u64,
        (uid, pid): (u32, i32),
    ) -> Result<Value> {
        self.check_file()?;
        let tx = self.conn.transaction()?;
        let (ack, _) = Self::cursor(&tx, log, reader)?;
        if ack != through {
            return Err(Failure("cursor_changed"));
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM readers WHERE log=? AND reader<>?)",
            params![log, reader],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Failure("last_reader"));
        }
        tx.execute(
            "DELETE FROM readers WHERE log=? AND reader=?",
            params![log, reader],
        )?;
        let previous: u64 =
            tx.query_row("SELECT floor FROM streams WHERE log=?", [log], |r| r.get(0))?;
        let floor = Self::reclaim(&tx, log)?;
        let reclaimed = floor
            .checked_sub(previous)
            .ok_or(Failure("journal_invalid"))?;
        let at_ms = now_unix_ms();
        let audit = json!({"uid":uid,"pid":pid,"at_ms":at_ms,"log_id":log,"reader":reader,
            "through":through,"floor":floor,"reclaimed":reclaimed});
        tx.execute_batch("CREATE TABLE IF NOT EXISTS retirements(body TEXT NOT NULL)")?;
        tx.execute(
            "INSERT INTO retirements(body) VALUES(?)",
            [audit.to_string()],
        )?;
        tx.execute_batch("DELETE FROM retirements WHERE rowid NOT IN (SELECT rowid FROM retirements ORDER BY rowid DESC LIMIT 32)")?;
        tx.commit()?;
        tracing::warn!(uid,pid,at_ms,log_id=?log,reader=?reader,through,floor,reclaimed,"journal reader retired");
        Ok(audit)
    }
    fn refresh_blockers(tx: &Transaction<'_>, log: &str) -> Result<()> {
        tx.execute("UPDATE readers SET blocked_since=CASE WHEN ack/256=(SELECT floor/256 FROM streams WHERE log=?1) AND ack/256<(SELECT high/256 FROM streams WHERE log=?1) THEN coalesce(blocked_since,?2) END WHERE log=?1",params![log,now_unix_ms()])?;
        Ok(())
    }
    fn reclaim(tx: &Transaction<'_>, log: &str) -> Result<u64> {
        let low: u64 = tx.query_row("SELECT MIN(ack) FROM readers WHERE log=?", [log], |r| {
            r.get(0)
        })?;
        let floor = low / 256 * 256;
        tx.execute(
            "DELETE FROM event_times WHERE log=? AND seq<=?",
            params![log, floor],
        )?;
        tx.execute(
            "DELETE FROM events WHERE log=? AND seq<=?",
            params![log, floor],
        )?;
        tx.execute(
            "UPDATE streams SET floor=? WHERE log=?",
            params![floor, log],
        )?;
        // Preserve every decision until the slowest reader catches up and
        // the parser has no unresolved suffix. Keep the latest summary.
        tx.execute(
            "DELETE FROM ranges WHERE log=?1 AND rev < (
                SELECT rev-1 FROM streams WHERE log=?1 AND high=?2
                AND json_extract(checkpoint,'$.pending') IS NULL)",
            params![log, low],
        )?;
        Self::refresh_blockers(tx, log)?;
        Ok(floor)
    }
}
#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
