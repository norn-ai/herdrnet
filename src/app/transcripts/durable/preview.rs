//! Private, single-connection SQLite rollback preview. The only backing
//! files are the two pinned descriptors inside agent-events. SQLite does
//! journal parsing and checksum verification. Represent its writes by
//! offsets into the journal, never by a second store of plaintext pages.
use super::{validate_existing, Connection, Failure, File, FileExt, Result};
use rusqlite::{ffi::*, OpenFlags};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{c_char, c_void, CStr},
    ptr, slice,
    sync::OnceLock,
};

struct View {
    main: File,
    journal: File,
    length: u64,
    original: u64,
    journal_len: u64,
    replaying: bool,
    super_journal: bool,
    last_read: Option<(u64, usize)>,
    page_size: u64,
    // Each journal page can retain only a prefix after a partial truncate.
    pages: HashMap<u64, (u64, u64)>,
}

impl View {
    fn new(main: &File, journal: &File) -> std::io::Result<Self> {
        let length = main.metadata()?.len();
        Ok(Self {
            main: main.try_clone()?,
            journal: journal.try_clone()?,
            length,
            original: length,
            journal_len: journal.metadata()?.len(),
            replaying: false,
            super_journal: false,
            last_read: None,
            page_size: 512,
            pages: HashMap::new(),
        })
    }
    fn read(&mut self, journal: bool, offset: u64, out: &mut [u8]) -> i32 {
        out.fill(0);
        let len = if journal {
            self.journal_len
        } else {
            self.length
        };
        let n = out.len().min(len.saturating_sub(offset) as usize);
        let mut buf = &mut out[..n];
        if journal {
            if self.journal.read_exact_at(buf, offset).is_err() {
                return SQLITE_IOERR_READ;
            }
            // Playback reads a page, then a four-byte checksum.
            if n >= 512 {
                self.last_read = Some((offset, n));
            }
        } else {
            let mut pos = offset;
            while !buf.is_empty() {
                let within = pos % self.page_size;
                let count = buf.len().min((self.page_size - within) as usize);
                let (piece, tail) = buf.split_at_mut(count);
                let result = if let Some(&(source, visible)) = self.pages.get(&(pos - within)) {
                    let existing = count.min(visible.saturating_sub(within) as usize);
                    self.journal
                        .read_exact_at(&mut piece[..existing], source + within)
                } else {
                    let existing = count.min(self.original.saturating_sub(pos) as usize);
                    self.main.read_exact_at(&mut piece[..existing], pos)
                };
                if result.is_err() {
                    return SQLITE_IOERR_READ;
                }
                pos += count as u64;
                buf = tail;
            }
        }
        if n == out.len() {
            SQLITE_OK
        } else {
            SQLITE_IOERR_SHORT_READ
        }
    }
    fn playback(&mut self, dest: u64, data: &[u8]) -> i32 {
        let size = data.len() as u64;
        if !(512..=65536).contains(&size)
            || !size.is_power_of_two()
            || !dest.is_multiple_of(size)
            || (!self.pages.is_empty() && self.page_size != size)
        {
            return SQLITE_IOERR_WRITE;
        }
        // pager_truncate can extend the database with a final zero page.
        if dest >= self.length && data.iter().all(|b| *b == 0) {
            self.length = dest + size;
            return SQLITE_OK;
        }
        let Some((from, n)) = self.last_read.take() else {
            return SQLITE_IOERR_WRITE;
        };
        if n != data.len() {
            return SQLITE_IOERR_WRITE;
        }
        let mut buf = [0; 4096];
        for (i, part) in data.chunks(4096).enumerate() {
            let check = &mut buf[..part.len()];
            if self
                .journal
                .read_exact_at(check, from + i as u64 * 4096)
                .is_err()
                || check != part
            {
                return SQLITE_IOERR_WRITE;
            }
        }
        if self.pages.try_reserve(1).is_err() {
            return SQLITE_NOMEM;
        }
        self.page_size = size;
        self.pages.insert(dest, (from, size));
        self.length = self.length.max(dest + size);
        SQLITE_OK
    }
}

// SQLite calls this private connection synchronously on the opening thread.
// No connection or statement escapes validate(). Fail closed on reentry.
thread_local! { static VIEW: RefCell<Option<View>>=const {RefCell::new(None)}; }
fn with_view(f: impl FnOnce(&mut View) -> i32) -> i32 {
    VIEW.try_with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return SQLITE_IOERR;
        };
        slot.as_mut().map_or(SQLITE_IOERR, f)
    })
    .unwrap_or(SQLITE_IOERR)
}
struct Active;
impl Drop for Active {
    fn drop(&mut self) {
        VIEW.with(|v| v.take());
    }
}
static REGISTERED: OnceLock<bool> = OnceLock::new();
pub(super) fn validate(main: &File, journal: &File, expected: Option<&str>) -> Result<()> {
    if !REGISTERED.get_or_init(register) {
        return Err(Failure("retry_storage"));
    }
    let view = View::new(main, journal).map_err(|_| Failure("retry_storage"))?;
    VIEW.with(|slot| {
        let mut slot = slot
            .try_borrow_mut()
            .map_err(|_| Failure("retry_storage"))?;
        if slot.is_some() {
            return Err(Failure("retry_storage"));
        }
        *slot = Some(view);
        Ok(())
    })?;
    let _active = Active;
    PANICKED.set(false);
    let conn = Connection::open_with_flags_and_vfs(
        "/herdr-preview.db",
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        "herdr-preview",
    )?;
    conn.busy_timeout(std::time::Duration::ZERO)?;
    conn.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA secure_delete=ON; PRAGMA query_only=ON;")?;
    let result = validate_existing(&conn, expected).map(|_| ());
    drop(conn);
    // Some VFS callbacks have no error channel, or an error SQLite may ignore.
    if PANICKED.get() {
        Err(Failure("retry_storage"))
    } else if VIEW.with(|v| v.borrow().as_ref().is_some_and(|v| v.super_journal)) {
        Err(Failure("super_journal_requires_review"))
    } else {
        result
    }
}

const DB: &CStr = c"/herdr-preview.db";
const JOURNAL: &CStr = c"/herdr-preview.db-journal";
type Vfs = *mut sqlite3_vfs;
type Handle = *mut sqlite3_file;
#[repr(C)]
struct Slot {
    base: sqlite3_file,
    journal: bool,
}

fn register() -> bool {
    // SAFETY: SQLite owns the built-in unix VFS for process lifetime.
    // Only borrow its stateless time, random and sleep callbacks. Zeroed
    // optional C callbacks are null. Registration never changes the default.
    unsafe {
        let unix = sqlite3_vfs_find(c"unix".as_ptr());
        if unix.is_null() {
            return false;
        }
        let mut v: Box<sqlite3_vfs> = Box::new(std::mem::zeroed());
        v.iVersion = 1;
        v.szOsFile = std::mem::size_of::<Slot>() as i32;
        v.mxPathname = 512;
        v.zName = c"herdr-preview".as_ptr();
        v.xOpen = Some(open);
        v.xAccess = Some(access);
        v.xDelete = Some(delete);
        v.xFullPathname = Some(full);
        v.xRandomness = (*unix).xRandomness;
        v.xSleep = (*unix).xSleep;
        v.xCurrentTime = (*unix).xCurrentTime;
        if sqlite3_vfs_register(&mut *v, 0) != SQLITE_OK {
            return false;
        }
        Box::leak(v);
        true
    }
}
thread_local! { static PANICKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(test)]
thread_local! { static INJECT_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(test)]
thread_local! { static TARGET: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") }; }

#[cfg(test)]
fn inject_fault() {
    assert!(!INJECT_PANIC.replace(false), "injected VFS failure");
}

fn callback(fallback: i32, f: impl FnOnce() -> i32) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        #[cfg(test)]
        inject_fault();
        f()
    })) {
        Ok(code) => code,
        Err(payload) => {
            // A panic payload can itself panic on drop. Never unwind into SQLite.
            std::mem::forget(payload);
            let _ = PANICKED.try_with(|flag| flag.set(true));
            fallback
        }
    }
}

// SAFETY contract for callbacks below: SQLite passes terminated filenames
// (except null xOpen for temp files), sized output buffers and a Slot from
// this VFS. Never forward filenames or writes to a filesystem VFS.
unsafe extern "C" fn full(_: Vfs, name: *const c_char, n: i32, out: *mut c_char) -> i32 {
    callback(SQLITE_IOERR, || {
        let len = DB.to_bytes_with_nul().len();
        if n < len as i32 || unsafe { CStr::from_ptr(name) } != DB {
            return SQLITE_CANTOPEN;
        }
        unsafe { ptr::copy_nonoverlapping(DB.as_ptr(), out, len) };
        SQLITE_OK
    })
}
unsafe extern "C" fn open(
    _: Vfs,
    name: *const c_char,
    h: Handle,
    flags: i32,
    out: *mut i32,
) -> i32 {
    callback(SQLITE_CANTOPEN, || {
        unsafe { (*h).pMethods = ptr::null() };
        if name.is_null() {
            return SQLITE_CANTOPEN;
        }
        let name = unsafe { CStr::from_ptr(name) };
        let journal = name == JOURNAL && flags & SQLITE_OPEN_MAIN_JOURNAL != 0;
        if !(journal || name == DB && flags & SQLITE_OPEN_MAIN_DB != 0) {
            return SQLITE_CANTOPEN;
        }
        with_view(|v| {
            v.replaying = journal && flags & SQLITE_OPEN_READWRITE != 0;
            unsafe {
                if !out.is_null() {
                    *out = flags;
                }
                h.cast::<Slot>().write(Slot {
                    base: sqlite3_file { pMethods: &METHODS },
                    journal,
                });
            }
            SQLITE_OK
        })
    })
}
unsafe extern "C" fn access(_: Vfs, name: *const c_char, _: i32, out: *mut i32) -> i32 {
    callback(SQLITE_IOERR_ACCESS, || {
        let name = unsafe { CStr::from_ptr(name) };
        with_view(|v| {
            // During hot playback SQLite checks a super-journal by name.
            // Its presence changes the commit decision. Never follow a path
            // from the journal, even if it aliases one of our virtual names.
            if v.replaying {
                v.super_journal = true;
                return SQLITE_IOERR_ACCESS;
            }
            let exists = if name == JOURNAL {
                v.journal_len > 0
            } else if name == DB {
                true
            } else if name == c"/herdr-preview.db-wal" {
                false
            } else {
                return SQLITE_IOERR_ACCESS;
            };
            unsafe { *out = exists.into() };
            SQLITE_OK
        })
    })
}
unsafe extern "C" fn delete(_: Vfs, name: *const c_char, _: i32) -> i32 {
    callback(SQLITE_IOERR_DELETE, || {
        if unsafe { CStr::from_ptr(name) } != JOURNAL {
            return SQLITE_IOERR_DELETE;
        }
        with_view(|v| {
            v.replaying = false;
            v.journal_len = 0;
            SQLITE_OK
        })
    })
}
unsafe extern "C" fn read(h: Handle, p: *mut c_void, n: i32, offset: i64) -> i32 {
    callback(SQLITE_IOERR_READ, || {
        if n <= 0 || offset < 0 {
            return SQLITE_IOERR_READ;
        }
        // Initialize SQLite-owned storage before creating a Rust byte slice.
        let out = unsafe {
            ptr::write_bytes(p.cast::<u8>(), 0, n as usize);
            slice::from_raw_parts_mut(p.cast::<u8>(), n as usize)
        };
        with_view(|v| v.read(unsafe { (*h.cast::<Slot>()).journal }, offset as u64, out))
    })
}
unsafe extern "C" fn write(h: Handle, p: *const c_void, n: i32, offset: i64) -> i32 {
    callback(SQLITE_IOERR_WRITE, || {
        if n <= 0 || offset < 0 || unsafe { (*h.cast::<Slot>()).journal } {
            return SQLITE_IOERR_WRITE;
        }
        with_view(|v| {
            v.playback(offset as u64, unsafe {
                slice::from_raw_parts(p.cast::<u8>(), n as usize)
            })
        })
    })
}
unsafe extern "C" fn truncate(h: Handle, n: i64) -> i32 {
    callback(SQLITE_IOERR_TRUNCATE, || {
        if n < 0 || unsafe { (*h.cast::<Slot>()).journal } {
            return SQLITE_IOERR_TRUNCATE;
        }
        with_view(|v| {
            v.length = n as u64;
            v.original = v.original.min(v.length);
            v.pages.retain(|pos, (_, visible)| {
                *visible = (*visible).min(v.length.saturating_sub(*pos));
                *pos < v.length
            });
            SQLITE_OK
        })
    })
}
unsafe extern "C" fn size(h: Handle, out: *mut i64) -> i32 {
    callback(SQLITE_IOERR, || {
        with_view(|v| {
            unsafe {
                *out = if (*h.cast::<Slot>()).journal {
                    v.journal_len
                } else {
                    v.length
                } as i64
            };
            SQLITE_OK
        })
    })
}
// Only one private pager can see this view. No physical sync or additional
// lock is needed. The live connection uses the regular unix VFS and flock.
unsafe extern "C" fn close(_: Handle) -> i32 {
    #[cfg(test)]
    if TARGET.get() == "close" {
        TARGET.set("");
        INJECT_PANIC.set(true);
    }

    callback(SQLITE_IOERR, || SQLITE_OK)
}
unsafe extern "C" fn noop(_: Handle, _: i32) -> i32 {
    callback(SQLITE_IOERR, || SQLITE_OK)
}
unsafe extern "C" fn reserved(_: Handle, out: *mut i32) -> i32 {
    callback(SQLITE_IOERR, || {
        unsafe { *out = 0 };
        SQLITE_OK
    })
}
unsafe extern "C" fn control(_: Handle, _: i32, _: *mut c_void) -> i32 {
    #[cfg(test)]
    if TARGET.get() == "control" {
        TARGET.set("");
        INJECT_PANIC.set(true);
    }

    callback(SQLITE_IOERR, || SQLITE_NOTFOUND)
}
unsafe extern "C" fn sector(_: Handle) -> i32 {
    callback(4096, || 4096)
}
unsafe extern "C" fn device(_: Handle) -> i32 {
    #[cfg(test)]
    if TARGET.get() == "device" {
        TARGET.set("");
        INJECT_PANIC.set(true);
    }

    // Match the live unix VFS. POWERSAFE_OVERWRITE makes SQLite use a
    // 512-byte initial sector. Otherwise readJournalHdr skips hot journals
    // shorter than xSectorSize (4096) and can authorize a dirty identity.
    callback(0, || SQLITE_IOCAP_POWERSAFE_OVERWRITE)
}
static METHODS: sqlite3_io_methods = sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(close),
    xRead: Some(read),
    xWrite: Some(write),
    xTruncate: Some(truncate),
    xSync: Some(noop),
    xFileSize: Some(size),
    xLock: Some(noop),
    xUnlock: Some(noop),
    xCheckReservedLock: Some(reserved),
    xFileControl: Some(control),
    xSectorSize: Some(sector),
    xDeviceCharacteristics: Some(device),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

#[cfg(test)]
mod tests {
    use super::*;

    const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];

    // One synced DELETE-mode header, a zero checksum seed and full page records.
    fn hot(size: usize, pages: u32, records: &[(u32, &[u8])]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        for word in [records.len() as u32, 0, pages, 512, size as u32] {
            bytes.extend(word.to_be_bytes());
        }
        bytes.resize(512, 0);
        for &(page, data) in records {
            assert_eq!(data.len(), size);
            bytes.extend(page.to_be_bytes());
            bytes.extend(data);
            let sum: u32 = (1..=size / 200).map(|i| data[size - i * 200] as u32).sum();
            bytes.extend(sum.to_be_bytes());
        }
        bytes
    }

    #[test]
    fn rollback_matches_unix_sqlite_byte_for_byte() {
        use std::fs;
        // Use the real Unix VFS on tmpfs when available. Thousands of syncs
        // on a shared disk would dominate this pager comparison.
        let dir = tempfile::tempdir_in("/dev/shm")
            .or_else(|_| tempfile::tempdir())
            .unwrap();
        let db = dir.path().join("case.db");
        let log = dir.path().join("case.db-journal");
        let mut mismatches = 0;
        let mut samples = 0;
        assert!(*REGISTERED.get_or_init(register));
        for size in [512, 1024, 2048, 4096, 8192, 16384, 32768, 65536] {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(&format!("PRAGMA page_size={size}; CREATE TABLE t(x);"))
                .unwrap();
            drop(conn);
            let mut image = fs::read(&db).unwrap();
            assert_eq!(image.len(), 2 * size);
            let old = image[size..].to_vec();
            let mut torn = old.clone();
            torn[size / 2..].fill(0x31);
            image[size..].fill(0x42);
            image.resize(3 * size, 0x57);
            for length in [size, size + 17, 2 * size, 3 * size] {
                for records in [
                    vec![(2, &old[..])],
                    vec![(2, &torn[..]), (2, &old[..])],
                    vec![(2, &old[..]), (2, &torn[..]), (2, &old[..])],
                ] {
                    let journal = hot(size, 2, &records);
                    for cut in 0..=100 {
                        let end = journal.len() - (size + 8) * (100 - cut) / 100;
                        fs::write(&db, &image[..length]).unwrap();
                        fs::write(&log, &journal[..end]).unwrap();
                        let view = View::new(&File::open(&db).unwrap(), &File::open(&log).unwrap())
                            .unwrap();
                        VIEW.with(|s| *s.borrow_mut() = Some(view));
                        let _active = Active;
                        let preview = Connection::open_with_flags_and_vfs(
                            "/herdr-preview.db",
                            OpenFlags::SQLITE_OPEN_READ_WRITE
                                | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
                                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                            "herdr-preview",
                        )
                        .unwrap();
                        // Trigger playback without asking the b-tree to parse a torn leaf.
                        let probe = |c: Connection| {
                            c.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                                .map_err(|e| e.sqlite_error_code())
                        };
                        let version = probe(preview);
                        let (bytes, pending) = VIEW.with(|slot| {
                            let mut slot = slot.borrow_mut();
                            let view = slot.as_mut().unwrap();
                            let mut bytes = vec![0xaa; view.length as usize];
                            assert_eq!(view.read(false, 0, &mut bytes), SQLITE_OK);
                            (bytes, view.journal_len > 0)
                        });
                        let actual = probe(Connection::open(&db).unwrap());
                        assert!(matches!(
                            actual,
                            Ok(_) | Err(Some(rusqlite::ErrorCode::DatabaseCorrupt))
                        ));
                        let expected = fs::read(&db).unwrap();
                        if bytes != expected || version != actual || pending != log.exists() {
                            if mismatches == 0 {
                                eprintln!("first mismatch size={size} length={length} records={} end={end}", records.len());
                            }
                            mismatches += 1;
                        }

                        samples += 1;
                    }
                }
            }
            fs::remove_file(&db).unwrap();
        }
        assert_eq!(samples, 9696);
        assert_eq!(mismatches, 0, "{samples} samples");
    }

    #[test]
    fn short_hot_identity_rejection_preserves_every_file() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("agent-events");
        let db = root.join("events.db");
        let log = root.join("events.db-journal");
        let store = super::super::Store::open(&root).unwrap();
        let owner = store.id().unwrap();
        store
            .conn
            .execute_batch("PRAGMA page_size=1024; VACUUM;")
            .unwrap();
        let page: u32 = store
            .conn
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name='identity'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let before = fs::read(&db).unwrap();
        store
            .conn
            .execute_batch("UPDATE identity SET id='dirty'")
            .unwrap();
        drop(store);
        let end = page as usize * 1024;
        let journal = hot(
            1024,
            (before.len() / 1024) as u32,
            &[(page, &before[end - 1024..end])],
        );
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&log)
            .unwrap()
            .write_all_at(&journal, 0)
            .unwrap();
        let snapshot = || {
            (
                [&root, &db, &log].map(|p| fs::metadata(p).unwrap().modified().unwrap()),
                fs::read(&db).unwrap(),
                fs::read(&log).unwrap(),
                fs::read_dir(&root).unwrap().count(),
            )
        };
        let dirty = snapshot();
        assert!(matches!(
            super::super::Store::open_expected(&root, Some("dirty")),
            Err(Failure("journal_changed"))
        ));
        assert!(dirty == snapshot());
        assert_eq!(
            super::super::Store::open_expected(&root, Some(&owner))
                .unwrap()
                .id()
                .unwrap(),
            owner
        );
    }

    #[test]
    fn super_journal_needs_review_before_real_recovery() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("case.db");
        let log = dir.path().join("case.db-journal");
        let c = Connection::open(&db).unwrap();
        c.execute_batch("PRAGMA page_size=1024; PRAGMA user_version=1;")
            .unwrap();
        let old = fs::read(&db).unwrap();
        c.execute_batch("PRAGMA user_version=2;").unwrap();
        drop(c);
        let dirty = fs::read(&db).unwrap();
        let parent = dir.path().join("super");
        for exists in [false, true] {
            if exists {
                let mut child = log.as_os_str().as_encoded_bytes().to_vec();
                child.push(0);
                fs::write(&parent, child).unwrap();
            }
            let name = parent.as_os_str().as_encoded_bytes();
            let mut journal = hot(1024, 1, &[(1, &old)]);
            journal.extend((0x40000000u32 / 1024 + 1).to_be_bytes());
            journal.extend(name);
            journal.extend((name.len() as u32).to_be_bytes());
            journal.extend(
                name.iter()
                    .map(|&b| b as i8 as i32)
                    .sum::<i32>()
                    .to_be_bytes(),
            );
            journal.extend(MAGIC);
            fs::write(&log, &journal).unwrap();
            assert_eq!(
                validate(&File::open(&db).unwrap(), &File::open(&log).unwrap(), None),
                Err(Failure("super_journal_requires_review"))
            );
            assert!(fs::read(&log).unwrap() == journal && fs::read(&db).unwrap() == dirty);
            Connection::open(&db)
                .unwrap()
                .execute_batch("SELECT * FROM sqlite_schema;")
                .unwrap();
            assert!(!log.exists());
            assert_eq!(
                fs::read(&db).unwrap(),
                if exists { old.clone() } else { dirty.clone() }
            );
        }
    }

    #[test]
    fn playback_requires_exact_journal_bytes_and_complete_pages() {
        let main = tempfile::tempfile().unwrap();
        let journal = tempfile::tempfile().unwrap();
        main.write_all_at(&[1; 2048], 0).unwrap();
        journal.write_all_at(&[2; 1024], 17).unwrap();
        let mut v = View::new(&main, &journal).unwrap();
        let mut page = [0; 1024];
        assert_eq!(v.read(true, 17, &mut page), SQLITE_OK);
        assert_eq!(v.playback(1, &page), SQLITE_IOERR_WRITE);
        // A matching read prevents the byte-count check from masking an invalid page size.
        assert_eq!(v.read(true, 17, &mut page[..513]), SQLITE_OK);
        assert_eq!(v.playback(0, &page[..513]), SQLITE_IOERR_WRITE);
        assert_eq!(v.playback(2048, &[0; 256]), SQLITE_IOERR_WRITE);
        assert_eq!(v.playback(131072, &vec![0; 131072]), SQLITE_IOERR_WRITE);
        assert_eq!(v.read(true, 17, &mut page), SQLITE_OK);
        assert_eq!(v.playback(0, &page[..512]), SQLITE_IOERR_WRITE);
        assert_eq!(v.read(true, 17, &mut page), SQLITE_OK);
        journal.write_all_at(&[3], 999).unwrap();
        assert_eq!(v.playback(0, &page), SQLITE_IOERR_WRITE);
        assert!(v.pages.is_empty());
        assert_eq!(v.read(true, 17, &mut page), SQLITE_OK);
        assert_eq!(v.playback(0, &page), SQLITE_OK);
        assert_eq!(v.playback(1024, &page), SQLITE_IOERR_WRITE);
        let mut across = [0; 4];
        assert_eq!(v.read(false, 1022, &mut across), SQLITE_OK);
        assert_eq!(across, [2, 2, 1, 1]);
        let mut small = [0; 512];
        assert_eq!(v.read(true, 17, &mut small), SQLITE_OK);
        assert_eq!(v.playback(1024, &small), SQLITE_IOERR_WRITE);
        assert_eq!(v.playback(3072, &[0; 1024]), SQLITE_OK);
        assert_eq!(v.length, 4096);
        assert_eq!(v.read(false, 4095, &mut across), SQLITE_IOERR_SHORT_READ);
    }

    #[test]
    fn preview_is_thread_private_and_rejects_other_files() {
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for i in 1..=4 {
                let barrier = &barrier;
                scope.spawn(move || {
                    let main = tempfile::tempfile().unwrap();
                    let journal = tempfile::tempfile().unwrap();
                    main.write_all_at(&[i; 512], 0).unwrap();
                    journal.write_all_at(&[5; 512], 0).unwrap();
                    VIEW.with(|slot| {
                        *slot.borrow_mut() = Some(View::new(&main, &journal).unwrap())
                    });
                    let _active = Active;
                    barrier.wait();
                    assert_eq!(
                        validate(&journal, &main, None),
                        Err(Failure("retry_storage"))
                    );
                    let mut slot = Slot {
                        base: sqlite3_file {
                            pMethods: ptr::null(),
                        },
                        journal: false,
                    };
                    let h = (&raw mut slot).cast::<sqlite3_file>();
                    let mut output = 0;
                    let mut bytes = [0xffu8; 8];
                    let other = c"unexpected".as_ptr();
                    // SAFETY: live Slot, C strings and buffers sized for the callback contracts.
                    unsafe {
                        let null: Vfs = ptr::null_mut();
                        assert_eq!(
                            open(null, other, h, SQLITE_OPEN_MAIN_DB, ptr::null_mut()),
                            SQLITE_CANTOPEN
                        );
                        assert_eq!(
                            open(null, ptr::null(), h, SQLITE_OPEN_TEMP_DB, ptr::null_mut()),
                            SQLITE_CANTOPEN
                        );
                        assert_eq!(access(null, other, 0, &mut output), SQLITE_IOERR_ACCESS);
                        assert_eq!(delete(null, other, 0), SQLITE_IOERR_DELETE);
                        assert_eq!(
                            open(
                                null,
                                JOURNAL.as_ptr(),
                                h,
                                SQLITE_OPEN_MAIN_JOURNAL | SQLITE_OPEN_READWRITE,
                                ptr::null_mut()
                            ),
                            SQLITE_OK
                        );
                        let mut page = [0u8; 512];
                        assert_eq!(read(h, page.as_mut_ptr().cast(), 512, 0), SQLITE_OK);
                        assert_eq!(write(h, page.as_ptr().cast(), 512, 0), SQLITE_IOERR_WRITE);
                        assert_eq!(truncate(h, 0), SQLITE_IOERR_TRUNCATE);
                        assert_eq!(delete(null, JOURNAL.as_ptr(), 0), SQLITE_OK);
                        assert_eq!(access(null, JOURNAL.as_ptr(), 0, &mut output), SQLITE_OK);
                        assert_eq!(output, 0);
                        assert_eq!(
                            open(null, DB.as_ptr(), h, SQLITE_OPEN_MAIN_DB, ptr::null_mut()),
                            SQLITE_OK
                        );
                        assert_eq!(truncate(h, 3), SQLITE_OK);
                        assert_eq!(
                            read(h, bytes.as_mut_ptr().cast(), 8, 0),
                            SQLITE_IOERR_SHORT_READ
                        );
                        assert_eq!(bytes, [i, i, i, 0, 0, 0, 0, 0]);
                    }
                    assert_eq!(main.metadata().unwrap().len(), 512);
                    assert_eq!(journal.metadata().unwrap().len(), 512);
                });
            }
        });
    }

    #[test]
    fn holes_and_truncated_replay_pages_match_a_real_file() {
        let main = tempfile::tempfile().unwrap();
        let journal = tempfile::tempfile().unwrap();
        let real = tempfile::tempfile().unwrap();
        main.write_all_at(&[1; 1536], 0).unwrap();
        real.write_all_at(&[1; 1536], 0).unwrap();
        journal.write_all_at(&[2; 512], 0).unwrap();
        let check = |v: &mut View| {
            let mut data = vec![0xaa; v.length as usize];
            let mut expected = vec![0; data.len()];
            real.read_exact_at(&mut expected, 0).unwrap();
            assert_eq!(v.read(false, 0, &mut data), SQLITE_OK);
            assert_eq!(data.iter().zip(expected).position(|(a, b)| *a != b), None);
        };
        let mut v = View::new(&main, &journal).unwrap();
        assert_eq!(v.playback(2048, &[0; 512]), SQLITE_OK);
        real.set_len(2560).unwrap();
        check(&mut v);
        let mut page = [0; 512];
        for pos in [0, 512, 1024] {
            assert_eq!(v.read(true, 0, &mut page), SQLITE_OK);
            assert_eq!(v.playback(pos, &page), SQLITE_OK);
            real.write_all_at(&page, pos).unwrap();
        }
        let mut slot = Slot {
            base: sqlite3_file { pMethods: &METHODS },
            journal: false,
        };
        VIEW.with(|s| *s.borrow_mut() = Some(v));
        let _active = Active;
        for length in [543, 2048, 800, 2560] {
            real.set_len(length).unwrap();
            // SAFETY: the slot and view remain live throughout each callback.
            assert_eq!(
                unsafe { truncate((&raw mut slot).cast(), length as i64) },
                SQLITE_OK
            );
            VIEW.with(|s| check(s.borrow_mut().as_mut().unwrap()));
        }
    }

    #[test]
    fn sqlite_callback_catches_panic_and_marks_preview_unusable() {
        let main = tempfile::tempfile().unwrap();
        main.set_len(512).unwrap();
        let mut view = View::new(&main, &main).unwrap();
        // Inject a fault inside xRead, behind the actual C function pointer.
        view.page_size = 0;
        VIEW.with(|slot| *slot.borrow_mut() = Some(view));
        let _active = Active;
        PANICKED.set(false);
        let mut slot = Slot {
            base: sqlite3_file { pMethods: &METHODS },
            journal: false,
        };
        let mut bytes = [0u8; 32];
        // SAFETY: live main handle and exactly 32 writable bytes.
        let rc = unsafe {
            METHODS.xRead.unwrap()((&raw mut slot).cast(), bytes.as_mut_ptr().cast(), 32, 0)
        };
        assert_eq!(rc, SQLITE_IOERR_READ);
        assert!(PANICKED.get());
    }

    #[test]
    fn validation_rejects_panics_in_sqlite_advisory_callbacks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let store = super::super::Store::open(&root).unwrap();
        let expected = store.id().unwrap();
        drop(store);
        let main = File::open(root.join("events.db")).unwrap();
        File::create_new(dir.path().join("rollback")).unwrap();
        let journal = File::open(dir.path().join("rollback")).unwrap();
        assert_eq!(validate(&main, &journal, Some(&expected)), Ok(()));
        // xSectorSize is a constant 4096, identical to its panic fallback.
        // This read-only validation path does not exercise journal creation.
        for name in ["close", "control", "device"] {
            TARGET.set(name);
            let result = validate(&main, &journal, Some(&expected));
            assert_eq!(TARGET.get(), "", "{name}");
            assert!(PANICKED.get(), "{name}");
            assert_eq!(result, Err(Failure("retry_storage")), "{name}");
        }
    }
    #[test]
    fn all_fourteen_preview_callbacks_contain_panics() {
        let mut slot = Slot {
            base: sqlite3_file { pMethods: &METHODS },
            journal: false,
        };
        let h = (&raw mut slot).cast();
        let data = [0u8; 512];
        let check = |call: &dyn Fn() -> i32, code| {
            PANICKED.set(false);
            INJECT_PANIC.set(true);
            assert_eq!(call(), code);
            assert!(PANICKED.get());
        };
        assert!(*REGISTERED.get_or_init(register));
        let out = std::cell::UnsafeCell::new(0);
        let size_out = std::cell::UnsafeCell::new(0i64);
        let buf = std::cell::UnsafeCell::new([0u8; 512]);
        // SAFETY: live main handle and valid callback arguments throughout.
        unsafe {
            let v = sqlite3_vfs_find(c"herdr-preview".as_ptr());
            assert!(!v.is_null());
            check(
                &|| (*v).xFullPathname.unwrap()(v, DB.as_ptr(), 512, buf.get().cast()),
                SQLITE_IOERR,
            );
            check(
                &|| (*v).xOpen.unwrap()(v, DB.as_ptr(), h, SQLITE_OPEN_MAIN_DB, out.get()),
                SQLITE_CANTOPEN,
            );
            check(
                &|| (*v).xAccess.unwrap()(v, DB.as_ptr(), SQLITE_ACCESS_EXISTS, out.get()),
                SQLITE_IOERR_ACCESS,
            );
            check(
                &|| (*v).xDelete.unwrap()(v, JOURNAL.as_ptr(), 0),
                SQLITE_IOERR_DELETE,
            );
            check(
                &|| METHODS.xRead.unwrap()(h, buf.get().cast(), 512, 0),
                SQLITE_IOERR_READ,
            );
            check(
                &|| METHODS.xFileSize.unwrap()(h, size_out.get()),
                SQLITE_IOERR,
            );
            check(&|| METHODS.xClose.unwrap()(h), SQLITE_IOERR);
            check(
                &|| METHODS.xCheckReservedLock.unwrap()(h, out.get()),
                SQLITE_IOERR,
            );
            check(
                &|| METHODS.xFileControl.unwrap()(h, 0, ptr::null_mut()),
                SQLITE_IOERR,
            );
            check(&|| METHODS.xSectorSize.unwrap()(h), 4096);
            check(&|| METHODS.xDeviceCharacteristics.unwrap()(h), 0);
            check(
                &|| METHODS.xUnlock.unwrap()(h, SQLITE_LOCK_NONE),
                SQLITE_IOERR,
            );
            check(
                &|| METHODS.xWrite.unwrap()(h, data.as_ptr().cast(), 512, 0),
                SQLITE_IOERR_WRITE,
            );
            check(
                &|| METHODS.xTruncate.unwrap()(h, 512),
                SQLITE_IOERR_TRUNCATE,
            );
            check(
                &|| METHODS.xSync.unwrap()(h, SQLITE_SYNC_NORMAL),
                SQLITE_IOERR,
            );
            check(
                &|| METHODS.xLock.unwrap()(h, SQLITE_LOCK_SHARED),
                SQLITE_IOERR,
            );
        }
    }

    #[test]
    fn ignored_callback_error_still_prevents_authorizing_recovery() {
        use rusqlite::auto_extension;
        const CHILD: &str = "HERDR_TEST_PREVIEW_PANIC";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{out:?}"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("agent-events");
        let id = super::super::Store::open(&root).unwrap().id().unwrap();
        let main = File::open(root.join("events.db")).unwrap();
        let journal = tempfile::tempfile_in(&root).unwrap();
        unsafe extern "C" fn opened(
            _: *mut sqlite3,
            _: *mut *mut c_char,
            _: *const sqlite3_api_routines,
        ) -> i32 {
            // Simulate a callback whose result SQLite ignores.
            callback(SQLITE_OK, || panic!("synthetic preview fault"))
        }
        // SAFETY: the isolated child owns this observer and catches its injected panic.
        unsafe { auto_extension::register_auto_extension(opened) }.unwrap();
        assert_eq!(
            validate(&main, &journal, Some(&id)),
            Err(Failure("retry_storage"))
        );
        auto_extension::reset_auto_extension();
        validate(&main, &journal, Some(&id)).unwrap();
    }
}
