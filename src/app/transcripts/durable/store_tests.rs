use super::*;
struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(super::super::generation()))
    }
    fn open(&self) -> Store {
        Store::open(&self.0).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn bind(db: &mut Store) -> String {
    db.register("alpha", "first", &json!({"child":5})).unwrap()["log_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn events() -> Vec<Fact> {
    (0..600)
        .map(|id| {
            let kind = match id {
                10 => "request.open",
                11 => "request.withdraw",
                n if n % 3 == 0 => "reply",
                _ => "tool",
            };
            Fact::new(
                json!(["original", id]),
                json!({"type":kind,"turn_id":"turn","text":"same","id":id}),
            )
        })
        .collect()
}
#[test]
fn late_detach_checks_the_replacement_before_flushing_buffered_replies() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let binding = json!({"child":5,"pid":6,"boot":"same","born":42,"start_ticks":7,"cli":"agy","session":"main"});
    let register = |db: &mut Store, name: &str| {
        db.register(name, "r", &binding).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let old = register(&mut db, "first");
    let reply = |id| {
        Fact::new(
            json!(["file", "agy", "main", "reply", null, id, null]),
            json!({"type":"reply","id":id}),
        )
    };
    db.save(&old, 0, &json!({}), &[reply(1)]).unwrap();
    db.mark_gap(&old, "source_changed").unwrap();
    let new = register(&mut db, "second");
    db.save(&new, 0, &json!({}), &[reply(1), reply(2)]).unwrap();
    assert_eq!(db.read(&new, "r", None).unwrap()["last_seq"], 1);
    let exit = Fact::new(
        json!(["exit", "main"]),
        json!({"type":"exited","reason":"detached"}),
    );
    db.save(&old, 1, &json!({"closed":true}), &[reply(2), exit])
        .unwrap();
    let page = db.read(&old, "r", None).unwrap();
    assert_eq!(page["last_seq"], 2, "{page}");
    assert_eq!(page["events"][1]["event"]["type"], "exited");
    let end = |id| {
        Fact::new(
            json!(["file", "agy", "main", "turn.ended", id]),
            json!({"type":"turn.ended","final":reply(id).key}),
        )
    };
    db.save(&new, 1, &json!({}), &[end(1), end(2)]).unwrap();
    let page = db.read(&new, "r", None).unwrap();
    assert_eq!(page["events"][1]["event"]["final"], Value::Null);
    assert_eq!(page["events"][2]["event"]["final"], reply(2).key);
}

#[test]
fn a_turn_boundary_that_changes_on_replay_pauses_the_log() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let start = |inputs: &str| {
        Fact::new(
            json!(["file", "claude", "main", "turn.started", "turn"]),
            json!({"type":"turn.started","inputs":[inputs]}),
        )
    };
    assert_eq!(db.save(&log, 0, &json!({}), &[start("one")]).unwrap(), [1]);
    assert_eq!(db.save(&log, 1, &json!({}), &[start("one")]).unwrap(), [1]);
    assert_eq!(
        db.save(&log, 2, &json!({}), &[start("other")]),
        Err(Failure("source_conflict"))
    );
}

#[test]
fn replay_after_disconnect_is_exact_even_after_ack_loss() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    assert!(Store::open(&tmp.0).is_err());
    let facts = events();
    assert_eq!(
        db.save(&log, 0, &json!({"offset":999}), &facts).unwrap(),
        (1..=600).collect::<Vec<_>>()
    );
    drop(db);
    let mut db = tmp.open();
    assert_eq!(bind(&mut db), log);
    assert!(db.register("alpha", "first", &json!({"child":6})).is_err());
    assert_eq!(db.checkpoint(&log).unwrap(), (1, json!({"offset":999})));
    let second = db.register("alpha", "second", &json!({"child":5})).unwrap();
    assert_eq!(second["last_seq"], 600);
    assert_eq!(second["ack"], 0);
    let mut after = 0;
    assert!(db.ack(&log, "first", 600).is_err());
    while after < 600 {
        let batch = db.read(&log, "first", Some(after)).unwrap();
        assert_eq!(batch["after_seq"], after);
        let rows = batch["events"].as_array().unwrap();
        assert!(!rows.is_empty());
        for event in rows {
            let f = &facts[after as usize];
            after += 1;
            assert_eq!(event["seq"], after);
            assert_eq!(event["source_id"], f.key);
            assert_body(&event["event"], &f.event);
        }
    }
    assert!(db.read(&log, "unknown", None).is_err());
    assert!(db.read("other", "first", None).is_err());
    assert!(db.read(&log, "second", Some(400)).is_err());
    assert!(db.ack(&log, "first", 601).is_err());
    db.ack(&log, "first", 600).unwrap();
    drop(db);
    let mut db = tmp.open();
    assert_eq!(db.ack(&log, "first", 600).unwrap()["ack"], 600);
    assert_eq!(db.read(&log, "first", None).unwrap()["after_seq"], 600);
    assert_eq!(
        db.read(&log, "second", None).unwrap()["events"][0]["seq"],
        1
    );
    let mut n = 0;
    while n < 600 {
        n = db.read(&log, "second", None).unwrap()["through"]
            .as_u64()
            .unwrap();
        db.ack(&log, "second", n).unwrap();
    }
    assert!(matches!(
        db.read(&log, "first", Some(0)),
        Err(Failure("cursor_expired"))
    ));
    assert_eq!(db.append(&log, &facts[0]).unwrap(), 1);
    assert_eq!(db.append(&log, &facts[599]).unwrap(), 600);
    assert!(db
        .append(
            &log,
            &Fact::new(facts[0].key.clone(), json!({"type":"changed"}))
        )
        .is_err());
    assert!(db
        .append(&log, &Fact::new(json!("new"), json!({})))
        .is_err());
}
#[test]
fn transaction_abort_never_advances_checkpoint_or_receipt() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    db.conn.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON events WHEN new.seq=2 BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    let f = events();
    assert!(db.save(&log, 0, &json!(7), &f[..2]).is_err());
    assert_eq!(db.checkpoint(&log).unwrap(), (0, Value::Null));
    assert_eq!(db.read(&log, "first", None).unwrap()["last_seq"], 0);
    db.conn.execute_batch("DROP TRIGGER fail").unwrap();
    assert_eq!(db.save(&log, 0, &json!(7), &f[..2]).unwrap(), vec![1, 2]);
    assert!(db.save(&log, 0, &json!(8), &f[..3]).is_err());
    assert_eq!(db.checkpoint(&log).unwrap(), (1, json!(7)));
    db.conn
        .execute("DELETE FROM events WHERE seq=2", [])
        .unwrap();
    assert!(db.read(&log, "first", None).is_err());
}

#[test]
fn private_files_and_missing_or_changed_databases_fail_closed() {
    use std::os::unix::fs::PermissionsExt;
    let a = Temp::new();
    let db = a.open();
    let file = a.0.join("events.db");
    assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&a.0).unwrap().mode() & 0o777, 0o700);
    drop(db);
    assert!(valid(&file, true).is_err());
    assert!(valid(&a.0, false).is_err());
    let link = a.0.join("other");
    fs::hard_link(&file, &link).unwrap();
    assert!(matches!(Store::open(&a.0), Err(Failure("unsafe_journal"))));
    fs::remove_file(link).unwrap();
    for path in [&a.0, &file] {
        let mode = fs::metadata(path).unwrap().mode() & 0o777;
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o040)).unwrap();
        assert!(matches!(Store::open(&a.0), Err(Failure("unsafe_journal"))));
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let b = Temp::new();
    std::os::unix::fs::symlink(&a.0, &b.0).unwrap();
    assert!(matches!(Store::open(&b.0), Err(Failure("unsafe_journal"))));
    fs::remove_file(&b.0).unwrap();
    fs::remove_file(&file).unwrap();
    assert!(matches!(Store::open(&a.0), Err(Failure("journal_missing"))));
    let f = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .unwrap();
    drop(f);
    assert!(matches!(Store::open(&a.0), Err(Failure("journal_invalid"))));
}

#[test]
fn out_of_order_and_cross_log_cursors_never_allow_reclamation() {
    let t = Temp::new();
    let mut db = t.open();
    let log = bind(&mut db);
    let log2 = db.register("beta", "first", &json!({"child":7})).unwrap()["log_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(db.register("", "first", &json!({})).is_err());
    assert!(db.register("foo", "", &json!({})).is_err());
    let f = events();
    db.save(&log, 0, &json!({}), &f).unwrap();
    assert_eq!(db.read(&log, "first", None).unwrap()["through"], 64);
    assert!(db.ack(&log2, "first", 64).is_err());
    assert_eq!(db.ack(&log, "first", 64).unwrap()["ack"], 64);
    assert_eq!(db.ack(&log, "first", 1).unwrap()["ack"], 64);
    assert_eq!(db.read(&log2, "first", None).unwrap()["events"], json!([]));
    db.conn
        .execute("DELETE FROM events WHERE seq=67", [])
        .unwrap();
    assert!(matches!(
        db.read(&log, "first", None),
        Err(Failure("journal_gap"))
    ));
}

#[test]
fn wrong_future_revision_cannot_skip_a_page() {
    let temp = Temp::new();
    let mut db = temp.open();
    let log = bind(&mut db);
    assert!(matches!(
        db.save(&log, 1, &json!(7), &events()[..1]),
        Err(Failure("checkpoint_changed"))
    ));
    assert_eq!(db.checkpoint(&log).unwrap(), (0, Value::Null));
    assert_eq!(db.read(&log, "first", None).unwrap()["last_seq"], 0);
}

#[test]
fn only_whole_segments_can_be_reclaimed() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    db.save(&log, 0, &json!({}), &events()[..100]).unwrap();
    db.read(&log, "first", None).unwrap();
    assert_eq!(db.ack(&log, "first", 32).unwrap()["floor"], 0);
    assert_eq!(
        db.read(&log, "first", Some(0)).unwrap()["events"][0]["seq"],
        1
    );
    assert!(valid(&tmp.0, false).is_err());
    let stream = tmp.0.join("socket");
    let _sock = std::os::unix::net::UnixListener::bind(&stream).unwrap();
    fs::set_permissions(&stream, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    assert!(valid(&stream, false).is_err());
}

#[test]
fn replacement_must_reopen_the_same_private_journal() {
    let tmp = Temp::new();
    let other = Temp::new();
    let a = tmp.open();
    let b = other.open();
    let identity = a.id().unwrap();
    assert_eq!(Store::inspect(&tmp.0).unwrap(), identity);
    assert_ne!(b.id().unwrap(), identity);
    drop(a);
    assert_eq!(tmp.open().id().unwrap(), identity);
}

#[test]
fn missing_database_or_a_modified_record_is_never_served() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let id = bind(&mut db);
    db.append(&id, &events()[0]).unwrap();
    db.conn.execute("UPDATE events SET body='{}'", []).unwrap();
    assert!(matches!(
        db.read(&id, "first", None),
        Err(Failure("journal_gap"))
    ));
    fs::rename(tmp.0.join("events.db"), tmp.0.join("old")).unwrap();
    assert!(matches!(
        db.append(&id, &events()[0]),
        Err(Failure("journal_missing"))
    ));
}

#[test]
fn home_alias_works_but_a_replaced_database_does_not() {
    let tmp = Temp::new();
    fs::create_dir(&tmp.0).unwrap();
    let alias = tmp.0.join("home");
    std::os::unix::fs::symlink(&tmp.0, &alias).unwrap();
    let root = alias.join("journal");
    let mut db = Store::open(&root).unwrap();
    assert_eq!(Store::inspect(&root).unwrap(), db.id().unwrap());
    let id = bind(&mut db);
    let file = root.join("events.db");
    fs::rename(&file, root.join("old")).unwrap();
    fs::copy(root.join("old"), &file).unwrap();
    assert_eq!(
        db.append(&id, &events()[0]),
        Err(Failure("journal_changed"))
    );
    assert_eq!(db.read(&id, "first", None), Err(Failure("journal_changed")));
    assert_eq!(db.ack(&id, "first", 0), Err(Failure("journal_changed")));
    assert_eq!(
        db.register("b", "second", &json!({})),
        Err(Failure("journal_changed"))
    );
}
#[test]
fn foreign_owner_is_rejected_even_with_private_modes() {
    let tmp = Temp::new();
    let _db = tmp.open();
    let m = fs::metadata(&tmp.0).unwrap();
    assert_eq!(
        valid_metadata(&m, true, m.uid().wrapping_add(1)),
        Err(Failure("unsafe_journal"))
    );
}

// Only the isolated child installs this observer. Keep the actual hot journal
// image so a missing directory barrier can be tested with real SQLite recovery.
#[test]
fn saved_position_survives_loss_of_unsynced_journal_deletion() {
    use rusqlite::ffi;
    use std::{ffi::CStr, os::unix::ffi::OsStrExt, sync::Mutex};

    const CHILD: &str = "HERDR_TEST_JOURNAL_POWER_CUT";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    use std::sync::atomic::{AtomicBool, Ordering};
    static FAIL_SYNC: AtomicBool = AtomicBool::new(false);
    static IMAGE: Mutex<Option<(Vec<u8>, bool)>> = Mutex::new(None);
    unsafe extern "C" fn observe(
        _vfs: *mut ffi::sqlite3_vfs,
        name: *const libc::c_char,
        sync: libc::c_int,
    ) -> libc::c_int {
        // SAFETY: SQLite supplies a terminated path. The built-in Unix VFS
        // stays registered for the lifetime of this dedicated test process.
        unsafe {
            let unix = ffi::sqlite3_vfs_find(c"unix".as_ptr());
            let path = Path::new(std::ffi::OsStr::from_bytes(CStr::from_ptr(name).to_bytes()));
            let image = fs::read(path);
            let Some(delete) = (*unix).xDelete else {
                return ffi::SQLITE_IOERR_DELETE;
            };
            if FAIL_SYNC.swap(false, Ordering::SeqCst) {
                // Model a directory sync error after a successful unlink.
                let rc = delete(unix, name, 0);
                return if rc == ffi::SQLITE_OK {
                    ffi::SQLITE_IOERR_DIR_FSYNC
                } else {
                    rc
                };
            }
            let rc = delete(unix, name, sync);
            if rc == ffi::SQLITE_OK {
                if let (Ok(bytes), Ok(mut slot)) = (image, IMAGE.lock()) {
                    *slot = Some((bytes, sync & 1 != 0));
                }
            }
            rc
        }
    }

    // SAFETY: copy the static Unix method table, changing only the name
    // and delete callback. The registered copy lives until child exit.
    unsafe {
        let unix = ffi::sqlite3_vfs_find(c"unix".as_ptr());
        assert!(!unix.is_null());
        let vfs = Box::leak(Box::new(std::ptr::read(unix)));
        vfs.zName = c"journal-power-cut".as_ptr();
        vfs.xDelete = Some(observe);
        assert_eq!(ffi::sqlite3_vfs_register(vfs, 1), ffi::SQLITE_OK);
    }
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let fact = Fact::new(
        json!(["hook", "one"]),
        json!({"type":"integration","action":"completed"}),
    );
    for expected in 1..=2 {
        let mode: String = db
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        let level: i32 = db
            .conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        eprintln!("journal_mode={mode} synchronous={level}");
        assert_eq!(mode, "delete");
        IMAGE.lock().unwrap().take();
        let event = Fact::new(json!([fact.key, expected]), fact.event.clone());
        let saved = db.append(&log, &event).unwrap();
        eprintln!("saved={saved}");
        assert_eq!(saved, expected);
        let (image, synced) = IMAGE
            .lock()
            .unwrap()
            .take()
            .expect("no journal deletion before receipt");
        assert!(image.starts_with(&[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]));
        drop(db);
        if !synced {
            // Match SQLite's private sidecar permissions so a lost unlink
            // exercises actual recovery rather than a permissions refusal.
            use std::io::Write;
            File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(tmp.0.join("events.db-journal"))
                .unwrap()
                .write_all(&image)
                .unwrap();
        }
        db = tmp.open();
        let page = db.read(&log, "first", Some(expected - 1)).unwrap();
        assert_eq!(page["last_seq"], saved, "acknowledged event rolled back");
        assert_eq!(page["events"][0]["source_id"], event.key);
        assert_body(&page["events"][0]["event"], &event.event);
        assert_eq!(db.append(&log, &event).unwrap(), saved);
    }
    FAIL_SYNC.store(true, Ordering::SeqCst);
    assert_eq!(db.append(&log, &fact), Err(Failure("retry_storage")));
    assert!(!FAIL_SYNC.load(Ordering::SeqCst));
    drop(db);
    let mut db = tmp.open();
    // The row is already visible despite the failed directory flush.
    // A duplicate INSERT may be a no-op, so its COMMIT provides no barrier.
    let directory = std::mem::replace(&mut db.directory, File::open("/dev/null").unwrap());
    assert_eq!(db.append(&log, &fact), Err(Failure("retry_storage")));
    db.directory = directory;
    assert_eq!(db.append(&log, &fact).unwrap(), 3);
    eprintln!("retried=3");
    assert_eq!(db.read(&log, "first", None).unwrap()["last_seq"], 3);
}

#[test]
fn configuration_restores_delete_on_a_private_connection() {
    let tmp = Temp::new();
    let db = tmp.open();
    let mode = |sql| {
        db.conn
            .query_row(sql, [], |r| r.get::<_, String>(0))
            .unwrap()
    };
    assert_eq!(mode("PRAGMA journal_mode=MEMORY"), "memory");
    configure_journal(&db.conn).unwrap();
    assert_eq!(mode("PRAGMA journal_mode"), "delete");
}

#[test]
fn refused_journal_mode_cannot_authorize_a_writer() {
    // SQLite accepts the pragma on a memory database but returns "memory".
    let conn = Connection::open_in_memory().unwrap();
    assert_eq!(configure_journal(&conn), Err(Failure("journal_invalid")));
}

#[test]
fn forked_descriptor_cannot_hold_a_closed_writer_hostage() {
    use std::os::fd::AsRawFd;
    let tmp = Temp::new();
    let db = tmp.open();
    // SAFETY: F_GETFL reads the open flags of this live descriptor.
    let mode = unsafe { libc::fcntl(db.lock.target().as_raw_fd(), libc::F_GETFL) };
    assert_eq!(mode & libc::O_ACCMODE, libc::O_RDONLY);
    // SAFETY: F_GETFD only inspects a valid descriptor.
    let flags = unsafe { libc::fcntl(db.lock.target().as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut byte = 0u8;
    // SAFETY: the child does nothing but close, read and _exit. The parent
    // retains the other socket until the competing lock probe has finished.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        unsafe {
            libc::close(a.as_raw_fd());
            libc::read(b.as_raw_fd(), (&mut byte as *mut u8).cast(), 1);
            libc::_exit(0)
        }
    }
    drop(db);
    let reopened = Store::open(&tmp.0);
    a.shutdown(std::net::Shutdown::Both).unwrap();
    // SAFETY: wait for the child just created, with no status output.
    unsafe {
        libc::waitpid(pid, std::ptr::null_mut(), 0);
    }
    let db = reopened.unwrap();
    assert!(matches!(Store::open(&tmp.0), Err(Failure("writer_busy"))));
    drop(db);
}

#[test]
fn acknowledged_payloads_are_scrubbed_and_the_latest_range_summary_survives() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let marker = "synthetic-reclaimed-content";
    for n in 0..256 {
        let fact = Fact::new(json!([n]), json!({"text":marker}));
        db.save(
            &log,
            n,
            &json!({"position":n+1,"records":[[n,n+1,"published"]]}),
            &[fact],
        )
        .unwrap();
    }
    for n in [0, 64, 128, 192] {
        db.read(&log, "first", Some(n)).unwrap();
    }
    db.ack(&log, "first", 256).unwrap();
    assert!(!fs::read(tmp.0.join("events.db"))
        .unwrap()
        .windows(marker.len())
        .any(|w| w == marker.as_bytes()));
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM ranges", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.conn
            .query_row("SELECT rev FROM ranges", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        255
    );
    assert_eq!(
        db.append(&log, &Fact::new(json!([0]), json!({"text":marker})))
            .unwrap(),
        1
    );
}

#[test]
fn retain_decisions_until_all_readers_and_candidates_are_resolved() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    db.register("alpha", "second", &json!({"child":5})).unwrap();
    let count = |db: &Store| {
        db.conn
            .query_row("SELECT count(*) FROM ranges", [], |r| r.get::<_, u64>(0))
            .unwrap()
    };
    for n in 0..2 {
        db.save(
            &log,
            n,
            &json!({"records":[n]}),
            &[Fact::new(json!(n), json!({"text":"test"}))],
        )
        .unwrap();
    }
    db.read(&log, "first", None).unwrap();
    db.ack(&log, "first", 2).unwrap();
    assert_eq!(count(&db), 2);
    db.save(&log, 2, &json!({"records":[2],"pending":0}), &[])
        .unwrap();
    db.read(&log, "second", None).unwrap();
    db.ack(&log, "second", 2).unwrap();
    assert_eq!(count(&db), 3);
}

#[test]
fn zero_revision_cannot_restore_a_forged_checkpoint() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    db.conn
        .execute("UPDATE streams SET checkpoint='{}'", [])
        .unwrap();
    assert!(matches!(
        super::super::Lane::load(&db, &log),
        Err(Failure("journal_invalid"))
    ));
}

#[test]
fn release_and_reader_operations_reject_unpinned_files() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    db.register("alpha", "second", &json!({"child":5})).unwrap();
    let path = tmp.0.join("events.db");
    fs::rename(&path, tmp.0.join("old")).unwrap();
    assert_eq!(db.mark_transfer(), Err(Failure("journal_missing")));
    assert_eq!(db.claim_transfer(true), Err(Failure("journal_missing")));
    assert_eq!(
        db.retire_reader(&log, "first", 0, (1, 2)),
        Err(Failure("journal_missing"))
    );
    assert_eq!(db.binding(&log), Err(Failure("journal_missing")));
    drop(db);
    let tmp = Temp::new();
    assert!(Store::open_expected(&tmp.0, Some("expected")).is_err());
    assert!(!tmp.0.exists());
}

#[test]
fn transfer_proof_is_consumed_once_and_interruption_remains_visible() {
    let tmp = Temp::new();
    let db = tmp.open();
    db.mark_transfer().unwrap();
    assert_eq!(db.claim_transfer(true).unwrap(), Some("verified"));
    assert_eq!(
        db.claim_transfer(true).unwrap(),
        Some("release_unconfirmed")
    );
    db.mark_transfer().unwrap();
    assert_eq!(
        db.claim_transfer(false).unwrap(),
        Some("handoff_interrupted")
    );
    drop(db);
    let db = tmp.open();
    assert_eq!(
        db.claim_transfer(true).unwrap(),
        Some("handoff_interrupted")
    );
}

#[test]
fn retirement_and_reclamation_rollback_together() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    db.register("alpha", "second", &json!({"child":5})).unwrap();
    db.conn.execute_batch("CREATE TRIGGER reject_floor BEFORE UPDATE OF floor ON streams BEGIN SELECT RAISE(ABORT,'floor'); END;").unwrap();
    assert!(db.retire_reader(&log, "first", 0, (1, 2)).is_err());
    assert!(db.read(&log, "first", None).is_ok());
}

#[test]
fn on_demand_binding_cannot_use_another_stream_or_receipt() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let first = bind(&mut db);
    let second = db.register("other", "first", &json!({"child":6})).unwrap()["log_id"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(db);
    let db = tmp.open();
    assert_eq!(db.binding(&first).unwrap()["child"], 5);
    assert_eq!(db.binding(&second).unwrap()["child"], 6);
    assert_eq!(db.binding("unknown"), Err(Failure("unknown_log")));
}

#[test]
fn fresh_receipts_require_the_pinned_directory_after_commit() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let facts = events();
    // SQLite can report success even when its temporary directory open
    // failed. Make the independent, already-open descriptor fail fsync.
    let pinned = std::mem::replace(&mut db.directory, File::open("/dev/null").unwrap());
    assert_eq!(db.append(&log, &facts[0]), Err(Failure("retry_storage")));
    assert_eq!(db.read(&log, "first", None).unwrap()["last_seq"], 1);
    let checkpoint = json!({"position": 42});
    assert_eq!(
        db.save(&log, 0, &checkpoint, &facts[1..3]),
        Err(Failure("retry_storage"))
    );
    assert_eq!(db.checkpoint(&log).unwrap(), (1, checkpoint));
    db.directory = pinned;
    assert_eq!(db.append(&log, &facts[0]).unwrap(), 1);
    assert_eq!(db.append(&log, &facts[2]).unwrap(), 3);
    assert_eq!(db.read(&log, "first", None).unwrap()["last_seq"], 3);
}

#[test]
fn claude_ids_are_atomic_scoped_validated_and_removed_only_at_close() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let other = db.register("other", "first", &json!({})).unwrap()["log_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut reader = super::super::Reader::new("claude", "main", 0);
    let sample = crate::transcript::tests::candidate_rows("claude");
    reader.decisions = Some(Vec::new());
    reader.poll(
        std::io::Cursor::new(crate::transcript::tests::lines(&[
            sample[0].clone(),
            sample[5].clone(),
        ])),
        false,
        false,
    );
    let (snapshot, ids) = reader.claude_checkpoint(false);
    assert_eq!(ids.len(), 2);
    let count = |db: &Store, log: &str| {
        db.conn
            .query_row("SELECT count(*) FROM claude_ids WHERE log=?", [log], |r| {
                r.get::<_, u64>(0)
            })
            .unwrap()
    };
    let state = json!({"reader":snapshot});
    db.save_with_ids(&other, 0, &state, &[], &ids).unwrap();
    assert!(db.save_with_ids(&log, 1, &state, &[], &ids).is_err());
    assert_eq!(count(&db, &log), 0);
    db.save_with_ids(&log, 0, &state, &[], &ids).unwrap();
    db.restore_reader(&log, snapshot.clone()).unwrap();
    for key in ["/seen", "/evidence/blocks"] {
        let mut damaged = snapshot.clone();
        *damaged.pointer_mut(key).unwrap() = json!(0);
        assert!(matches!(
            db.restore_reader(&log, damaged),
            Err(Failure("journal_invalid"))
        ));
    }
    db.conn
        .execute(
            "UPDATE claude_ids SET ids=? WHERE log=?",
            params![json!([ids[0], ids[0], ids[1]]).to_string(), log],
        )
        .unwrap();
    assert!(matches!(
        db.restore_reader(&log, snapshot.clone()),
        Err(Failure("journal_invalid"))
    ));
    assert!(db.save(&log, 5, &json!({"closed":true}), &[]).is_err());
    assert_eq!(count(&db, &log), 1);
    db.save(&log, 1, &json!({"closed":true}), &[]).unwrap();
    assert_eq!(count(&db, &log), 0);
    assert_eq!(count(&db, &other), 1);
    assert!(matches!(
        db.restore_reader(&log, snapshot),
        Err(Failure("journal_invalid"))
    ));
}

#[test]
fn connection_close_still_owns_the_writer_lock() {
    use rusqlite::ffi;
    use std::ffi::c_void;
    struct Probe {
        contender: File,
        held: bool,
    }
    unsafe extern "C" fn closing(_: u32, ctx: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
        // SAFETY: the callback is synchronous and the probe outlives the connection.
        let probe = unsafe { &mut *ctx.cast::<Probe>() };
        probe.held = matches!(
            probe.contender.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        );
        0
    }
    let tmp = Temp::new();
    let mut probe;
    let db = tmp.open();
    probe = Probe {
        #[cfg(target_os = "linux")]
        contender: File::open(&db.path).unwrap(),
        #[cfg(target_os = "macos")]
        contender: File::open(&tmp.0).unwrap(),
        held: false,
    };
    // SAFETY: only SQLITE_TRACE_CLOSE is enabled and db drops before probe.
    let rc = unsafe {
        ffi::sqlite3_trace_v2(
            db.conn.handle(),
            ffi::SQLITE_TRACE_CLOSE,
            Some(closing),
            std::ptr::addr_of_mut!(probe).cast(),
        )
    };
    assert_eq!(rc, ffi::SQLITE_OK);
    drop(db);
    assert!(probe.held);
    probe.contender.try_lock().unwrap();
}

#[test]
fn inspect_does_not_wait_for_a_stalled_exclusive_transaction() {
    let tmp = Temp::new();
    let db = tmp.open();
    db.conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = std::time::Instant::now();
    let result = Store::inspect(&tmp.0);
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(result, Err(Failure("writer_busy")));
}

#[test]
fn future_schema_is_rejected_before_journal_configuration() {
    for mode in ["delete", "wal"] {
        let tmp = Temp::new();
        let mut db = tmp.open();
        let log = bind(&mut db);
        let facts = events();
        db.save(&log, 0, &json!({"offset":42}), &facts[..1])
            .unwrap();
        let id = db.id().unwrap();
        db.conn.pragma_update(None, "user_version", 4).unwrap();
        let actual: String = db
            .conn
            .query_row(&format!("PRAGMA journal_mode={mode}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(actual, mode);
        drop(db);
        let path = tmp.0.join("events.db");
        let original = std::fs::read(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let watch = Watch::new(&tmp.0);
        assert_eq!(Store::inspect(&tmp.0), Err(Failure("journal_invalid")));
        for expected in [None, Some(id.as_str())] {
            assert!(matches!(
                Store::open_expected(&tmp.0, expected),
                Err(Failure("journal_invalid"))
            ));
            assert!(
                std::fs::read(&path).unwrap() == original,
                "changed {mode} database"
            );
        }
        watch.assert_unchanged();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
        // A read-only SQLite assertion would itself create WAL sidecars.
        if mode == "wal" {
            continue;
        }
        // Stand in for a compatible reader. Do not edit the version to reopen.
        let reader =
            Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let row: (i64, i64, String) = reader
            .query_row(
                "SELECT ack,seq,body FROM readers JOIN events USING(log) WHERE log=?",
                [&log],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((row.0, row.1), (0, 1));
        assert_eq!(
            serde_json::from_str::<Value>(&row.2).unwrap(),
            facts[0].event
        );
    }
}

#[test]
fn retirement_audit_is_atomic_and_bounded() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    for i in 0..34 {
        db.register("alpha", "short", &json!({"child":5})).unwrap();
        db.retire_reader(&log, "short", 0, (7, i)).unwrap();
    }
    let records = db.retirements().unwrap();
    assert_eq!(records.len(), 32);
    assert_eq!(records[0]["pid"], 33);
    assert_eq!(records[31]["pid"], 2);
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM retirements", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        32
    );
    db.register("alpha", "last", &json!({"child":5})).unwrap();
    db.conn.execute_batch("CREATE TRIGGER abort_audit BEFORE INSERT ON retirements BEGIN SELECT RAISE(ABORT,'audit'); END;").unwrap();
    assert!(db.retire_reader(&log, "last", 0, (7, 34)).is_err());
    assert!(db.read(&log, "last", None).is_ok());
    assert_eq!(db.retirements().unwrap(), records);
}

// An after-only directory listing misses WAL files removed at close.
#[cfg(target_os = "linux")]
struct Watch(File);
#[cfg(target_os = "linux")]
impl Watch {
    fn new(root: &Path) -> Self {
        use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
        let name = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
        // SAFETY: inotify_init1 returns a fresh descriptor on success.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: ownership of that descriptor moves to File exactly once.
        let file = unsafe { File::from_raw_fd(fd) };
        let mask =
            libc::IN_CREATE | libc::IN_DELETE | libc::IN_MODIFY | libc::IN_ATTRIB | libc::IN_MOVE;
        // SAFETY: fd is open and name is a live nul-terminated path.
        assert!(unsafe { libc::inotify_add_watch(fd, name.as_ptr(), mask) } >= 0);
        Self(file)
    }
    fn assert_unchanged(mut self) {
        use std::io::Read;
        let mut buf = [0; 4096];
        match self.0.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => (),
            other => panic!(
                "unexpected database directory activity {other:?} {:?}",
                String::from_utf8_lossy(&buf[..128])
            ),
        }
    }
}

#[test]
fn wal_and_wal_sidecars_are_rejected_without_transient_files() {
    for version in [3, 4] {
        for side in ["wal-mode", "-wal", "-shm"] {
            let tmp = Temp::new();
            let db = tmp.open();
            let id = db.id().unwrap();
            db.conn
                .pragma_update(None, "user_version", version)
                .unwrap();
            if side == "wal-mode" {
                let mode: String = db
                    .conn
                    .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(mode, "wal");
            }
            drop(db);
            if side != "wal-mode" {
                fs::write(tmp.0.join(format!("events.db{side}")), b"foreign").unwrap();
            }
            let before = fs::read(tmp.0.join("events.db")).unwrap();
            let watch = Watch::new(&tmp.0);
            let inspected = Store::inspect(&tmp.0);
            let cold = Store::open(&tmp.0);
            let transfer = Store::open_expected(&tmp.0, Some(&id));
            watch.assert_unchanged();
            assert_eq!(inspected, Err(Failure("journal_invalid")));
            assert!(matches!(cold, Err(Failure("journal_invalid"))));
            assert!(matches!(transfer, Err(Failure("journal_invalid"))));
            assert!(fs::read(tmp.0.join("events.db")).unwrap() == before);
        }
    }
}

#[test]
fn cold_open_never_migrates_an_unrelated_version_one_database() {
    let tmp = Temp::new();
    let db = tmp.open();
    db.conn.execute_batch("DROP TABLE claude_ids; DROP TABLE transfer; DROP INDEX blocked; DROP INDEX open_logs; ALTER TABLE readers DROP COLUMN blocked_since; DROP TABLE receipts; PRAGMA user_version=1;").unwrap();
    drop(db);
    let watch = Watch::new(&tmp.0);
    let opened = Store::open(&tmp.0);
    watch.assert_unchanged();
    assert!(matches!(opened, Err(Failure("journal_invalid"))));
}

#[test]
fn preflight_checks_each_header_field_before_sqlite() {
    use std::os::unix::fs::FileExt;
    let tmp = Temp::new();
    drop(tmp.open());
    let path = tmp.0.join("events.db");
    let f = File::options().read(true).write(true).open(&path).unwrap();
    let mut header = [0; 100];
    f.read_exact_at(&mut header, 0).unwrap();
    assert_eq!(preflight(&f, &path), Ok(()));
    for (at, value) in [(0, 0), (18, 2), (19, 2), (60, 1), (63, 4), (63, 0)] {
        f.write_all_at(&[value], at).unwrap();
        assert_eq!(
            preflight(&f, &path),
            Err(Failure("journal_invalid")),
            "offset {at}"
        );
        f.write_all_at(&header, 0).unwrap();
    }
    let other = tmp.0.join("other");
    fs::copy(&path, &other).unwrap();
    assert_eq!(preflight(&f, &other), Err(Failure("journal_changed")));
    f.set_len(99).unwrap();
    assert_eq!(preflight(&f, &path), Err(Failure("journal_invalid")));
}

#[test]
fn wal_only_upgrade_never_checkpoints_a_foreign_database() {
    let tmp = Temp::new();
    let id = tmp.open().id().unwrap();
    let path = tmp.0.join("events.db");
    let writer = Connection::open(&path).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    writer.execute_batch("PRAGMA user_version=4;").unwrap();
    let snapshot = || {
        ["events.db", "events.db-wal", "events.db-shm"]
            .map(|name| fs::read(tmp.0.join(name)).unwrap())
    };
    assert_eq!(
        writer
            .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        4
    );
    let before = snapshot();
    assert_eq!(&before[0][60..64], &3u32.to_be_bytes());
    let watch = Watch::new(&tmp.0);
    assert_eq!(Store::inspect(&tmp.0), Err(Failure("journal_invalid")));
    for expected in [Some(id.as_str()), None] {
        assert!(matches!(
            Store::open_expected(&tmp.0, expected),
            Err(Failure("journal_invalid"))
        ));
    }
    watch.assert_unchanged();
    assert!(snapshot() == before);
}

#[test]
fn recovered_image_is_validated_even_when_the_header_passed() {
    let tmp = Temp::new();
    let db = tmp.open();
    let id = db.id().unwrap();
    db.conn.pragma_update(None, "user_version", 4).unwrap();
    assert_eq!(
        validate_existing(&db.conn, Some(&id)),
        Err(Failure("journal_invalid"))
    );
}

#[test]
fn rollback_probe_rejects_a_substituted_main_or_journal() {
    let tmp = Temp::new();
    drop(tmp.open());
    let path = tmp.0.join("events.db");
    let journal = tmp.0.join("events.db-journal");
    std::os::unix::fs::symlink(&path, &journal).unwrap();
    let watch = Watch::new(&tmp.0);
    assert!(matches!(
        Store::open(&tmp.0),
        Err(Failure("unsafe_journal"))
    ));
    watch.assert_unchanged();
    fs::remove_file(&journal).unwrap();
    let f = File::open(&path).unwrap();
    fs::rename(&path, tmp.0.join("original")).unwrap();
    fs::copy(tmp.0.join("original"), &path).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&journal)
        .unwrap();
    assert_eq!(
        check_rollback(&f, &path, None),
        Err(Failure("journal_changed"))
    );
}

#[test]
fn rejected_header_never_opens_sqlite_and_recovery_rechecks_sidecar_identity() {
    use rusqlite::{auto_extension, ffi};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        OnceLock,
    };
    const CHILD: &str = "HERDR_TEST_PREFLIGHT_OBSERVER";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    static OPENS: AtomicUsize = AtomicUsize::new(0);
    static SWAP: OnceLock<std::path::PathBuf> = OnceLock::new();
    unsafe extern "C" fn opened(
        _: *mut ffi::sqlite3,
        _: *mut *mut std::ffi::c_char,
        _: *const ffi::sqlite3_api_routines,
    ) -> i32 {
        OPENS.fetch_add(1, Ordering::SeqCst);
        if let Some(path) = SWAP.get() {
            if fs::rename(path.with_file_name("replacement"), path).is_err() {
                return ffi::SQLITE_IOERR;
            }
        }
        ffi::SQLITE_OK
    }
    let tmp = Temp::new();
    let id = tmp.open().id().unwrap();
    let path = tmp.0.join("events.db");
    let raw = File::options().read(true).write(true).open(&path).unwrap();
    // SAFETY: this child owns its process-wide observer. It never calls SQLite,
    // retains connection pointers or unwinds through the C boundary.
    unsafe { auto_extension::register_auto_extension(opened) }.unwrap();
    raw.write_all_at(&4u32.to_be_bytes(), 60).unwrap();
    assert_eq!(Store::inspect(&tmp.0), Err(Failure("journal_invalid")));
    assert!(matches!(
        Store::open_expected(&tmp.0, Some(&id)),
        Err(Failure("journal_invalid"))
    ));
    assert!(matches!(
        Store::open(&tmp.0),
        Err(Failure("journal_invalid"))
    ));
    assert_eq!(OPENS.load(Ordering::SeqCst), 0);
    raw.write_all_at(&3u32.to_be_bytes(), 60).unwrap();
    let journal = tmp.0.join("events.db-journal");
    for name in ["events.db-journal", "replacement"] {
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(tmp.0.join(name))
            .unwrap();
    }
    SWAP.set(journal).unwrap();
    // Opening the rollback preview replaces the original sidecar.
    // The live database must never be opened with the replacement.
    assert!(matches!(
        Store::open_expected(&tmp.0, Some(&id)),
        Err(Failure("journal_changed"))
    ));
    assert_eq!(OPENS.load(Ordering::SeqCst), 1);
}

#[test]
fn cold_sqlite_contention_is_bounded_and_classified() {
    let t = Temp::new();
    drop(t.open());
    let conn = Connection::open(t.0.join("events.db")).unwrap();
    for mode in ["EXCLUSIVE", "IMMEDIATE"] {
        conn.execute_batch(&format!("BEGIN {mode}")).unwrap();
        let start = std::time::Instant::now();
        let result = Store::open(&t.0);
        assert!(
            matches!(result, Err(Failure("writer_busy"))),
            "{:?}",
            result.err()
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        conn.execute_batch("ROLLBACK").unwrap();
    }
    drop(t.open());
}
#[test]
fn interrupted_first_schema_never_publishes_an_empty_journal() {
    use rusqlite::{auto_extension, ffi};
    const CHILD: &str = "HERDR_TEST_CRASH_SCHEMA";
    if let Some(p) = std::env::var_os(CHILD) {
        unsafe extern "C" fn opened(
            _: *mut ffi::sqlite3,
            _: *mut *mut std::ffi::c_char,
            _: *const ffi::sqlite3_api_routines,
        ) -> i32 {
            std::process::exit(73)
        }
        // SAFETY: only this single-test child installs the callback. It exits without unwinding.
        unsafe { auto_extension::register_auto_extension(opened) }.unwrap();
        let _ = Store::open(Path::new(&p));
        panic!("no SQLite open");
    }
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join("db");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    assert!(!path.exists());
    let id = Store::open(&path).unwrap().id().unwrap();
    assert_eq!(Store::open(&path).unwrap().id().unwrap(), id);
}
#[test]
fn permanent_source_fault_exposes_gap_on_every_replay() {
    let t = Temp::new();
    let mut db = t.open();
    let log = bind(&mut db);
    db.save(&log, 0, &json!({"position":777}), &[]).unwrap();
    assert!(db.read(&log, "first", None).unwrap()["gap_from_byte"].is_null());
    for code in ["binding_changed", "file_truncated", "source_changed"] {
        db.mark_gap(&log, code).unwrap();
        assert_eq!(db.read(&log, "first", None).unwrap()["gap_from_byte"], 777);
    }
}

#[test]
fn initialization_cannot_replace_an_existing_empty_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let existing = tmp.path().join("published");
    fs::create_dir(&existing).unwrap();
    let stage = tmp.path().join("stage");
    fs::create_dir(&stage).unwrap();
    let ino = fs::metadata(&existing).unwrap().ino();
    assert!(publish(&stage, &existing).is_err());
    assert_eq!(fs::metadata(existing).unwrap().ino(), ino);
}

#[test]
fn initialization_sync_failure_never_authorizes_an_unsynced_retry() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("journal");
    let fail = |_: &Path| Err(Failure("retry_storage"));
    assert!(matches!(
        Store::open_synced(&root, None, fail),
        Err(Failure("retry_storage"))
    ));
    assert!(!root.exists());
    let mut count = 0;
    let result = Store::open_synced(&root, None, |p| {
        count += 1;
        if count == 1 {
            assert!(p.join("events.db").is_file());
            assert!(!root.exists());
            sync_dir(p)
        } else {
            assert_eq!(p, parent.path());
            assert!(root.join("events.db").is_file());
            fail(p)
        }
    });
    assert_eq!(count, 2);
    assert!(matches!(result, Err(Failure("retry_storage"))));
    let id = Store::inspect(&root).unwrap();
    assert!(matches!(
        Store::open_synced(&root, None, fail),
        Err(Failure("retry_storage"))
    ));
    assert_eq!(Store::open(&root).unwrap().id().unwrap(), id);
}

#[test]
fn pinned_does_not_create_after_loss_of_the_directory() {
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join("lost");
    assert!(matches!(
        Store::open_expected(&path, Some("pinned")),
        Err(Failure("journal_missing"))
    ));
    assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
}

#[test]
fn killed_preview_leaves_no_plaintext_copy_or_directory_activity() {
    use rusqlite::{auto_extension, ffi};
    use std::{os::unix::process::ExitStatusExt, process::Command};
    const CHILD: &str = "HERDR_TEST_PREVIEW";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = std::path::PathBuf::from(root);
        if std::env::var_os("HERDR_TEST_SPILL").is_some() {
            let c = Connection::open(root.join("events.db")).unwrap();
            c.execute_batch("PRAGMA cache_size=2; BEGIN IMMEDIATE; UPDATE identity SET id='dirty'; CREATE TABLE spill(b BLOB); INSERT INTO spill VALUES(zeroblob(1000000));").unwrap();
            std::process::exit(23);
        }
        unsafe extern "C" fn opened(
            db: *mut ffi::sqlite3,
            _: *mut *mut std::ffi::c_char,
            _: *const ffi::sqlite3_api_routines,
        ) -> i32 {
            // SAFETY: the connection and filename are live during this callback.
            let p = unsafe { ffi::sqlite3_db_filename(db, c"main".as_ptr()) };
            if p.is_null() || unsafe { std::ffi::CStr::from_ptr(p) } != c"/herdr-preview.db" {
                return ffi::SQLITE_ERROR;
            }
            // SAFETY: the trace callback has no borrowed state.
            unsafe {
                ffi::sqlite3_trace_v2(
                    db,
                    ffi::SQLITE_TRACE_PROFILE,
                    Some(profile),
                    std::ptr::null_mut(),
                )
            }
        }
        unsafe extern "C" fn profile(
            _: u32,
            _: *mut std::ffi::c_void,
            stmt: *mut std::ffi::c_void,
            _: *mut std::ffi::c_void,
        ) -> i32 {
            // SAFETY: PROFILE supplies a valid prepared statement until return.
            let sql = unsafe { ffi::sqlite3_sql(stmt.cast()) };
            if !sql.is_null()
                && unsafe { std::ffi::CStr::from_ptr(sql) }
                    .to_bytes()
                    .starts_with(b"SELECT id FROM identity")
            {
                // SAFETY: terminate only this isolated test child, after rollback playback.
                unsafe { libc::raise(libc::SIGKILL) };
            }
            0
        }
        // SAFETY: only this isolated child installs the observer.
        unsafe { auto_extension::register_auto_extension(opened) }.unwrap();
        let _ = Store::open_expected(&root, Some("foreign"));
        std::process::exit(24);
    }
    let tmp = Temp::new();
    let id = tmp.open().id().unwrap();
    let child = || {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, &tmp.0);
        c
    };
    assert_eq!(
        child()
            .env("HERDR_TEST_SPILL", "1")
            .status()
            .unwrap()
            .code(),
        Some(23)
    );
    let pair = || ["events.db", "events.db-journal"].map(|s| fs::read(tmp.0.join(s)).unwrap());
    let before = pair();
    let watch = Watch::new(&tmp.0);
    assert_eq!(child().status().unwrap().signal(), Some(libc::SIGKILL));
    assert!(matches!(
        Store::open_expected(&tmp.0, Some("foreign")),
        Err(Failure("journal_changed"))
    ));
    watch.assert_unchanged();
    assert!(before == pair());
    assert_eq!(
        Store::open_expected(&tmp.0, Some(&id))
            .unwrap()
            .id()
            .unwrap(),
        id
    );
}

fn assert_body(actual: &Value, expected: &Value) {
    let mut body = actual.clone();
    let map = body.as_object_mut().unwrap();
    assert!(map.remove("committed_at_ms").unwrap().is_number());
    for key in ["observed_at_ms", "source_at_ms"] {
        assert_eq!(map.remove(key), Some(Value::Null));
    }
    assert_eq!(&body, expected);
}
#[test]
fn clocks_survive_replay_without_affecting_receipts_or_order() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let event = |id, at| {
        Fact::new(
            json!(["file", id]),
            json!({"type":"reply","source_at_ms":at,"observed_at_ms":at+1,"committed_at_ms":10}),
        )
    };
    assert_eq!(db.append(&log, &event(1, 99)).unwrap(), 1);
    assert_eq!(db.append(&log, &event(2, 11)).unwrap(), 2);
    let page = db.read(&log, "first", None).unwrap();
    let e = &page["events"][0]["event"];
    assert_eq!(e["source_at_ms"], 99);
    assert_eq!(e["observed_at_ms"], 100);
    assert!(e["committed_at_ms"].as_i64().unwrap() > 10);
    drop(db);
    let mut db = tmp.open();
    assert_eq!(db.append(&log, &event(1, 0)).unwrap(), 1);
    assert_eq!(db.read(&log, "first", None).unwrap(), page);
}

#[test]
fn journal_wait_only_signals_a_committed_advance() {
    let tmp = Temp::new();
    let mut db = tmp.open();
    let log = bind(&mut db);
    let signalled = crate::api::journal_wait::watch(&log);
    let facts = events();
    assert_eq!(
        db.save(&log, 99, &json!({}), &facts[..1]),
        Err(Failure("checkpoint_changed"))
    );
    assert!(!signalled());
    assert_eq!(db.read(&log, "first", None).unwrap()["last_seq"], 0);
    db.append(&log, &facts[0]).unwrap();
    assert!(signalled());
    let retry = crate::api::journal_wait::watch(&log);
    db.append(&log, &facts[0]).unwrap();
    assert!(!retry());
}

#[cfg(target_os = "macos")]
struct Watch(File, File);
#[cfg(target_os = "macos")]
impl Watch {
    fn new(root: &Path) -> Self {
        use std::os::fd::{AsRawFd, FromRawFd};
        let dir = File::open(root).unwrap();
        // SAFETY: kqueue creates a new descriptor, transferred to File on success.
        let fd = unsafe { libc::kqueue() };
        assert!(fd >= 0);
        let queue = unsafe { File::from_raw_fd(fd) };
        let change = libc::kevent {
            ident: dir.as_raw_fd() as usize,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_ATTRIB | libc::NOTE_DELETE | libc::NOTE_RENAME,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: both descriptors and the single change remain live.
        assert_eq!(
            unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) },
            0
        );
        Self(queue, dir)
    }
    fn assert_unchanged(self) {
        use std::os::fd::AsRawFd;
        let mut event = std::mem::MaybeUninit::uninit();
        let zero = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: storage for one result and the timeout are valid through the call.
        let count = unsafe {
            libc::kevent(
                self.0.as_raw_fd(),
                std::ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &zero,
            )
        };
        drop(self.1);
        assert_eq!(count, 0, "unexpected database directory activity");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn sqlite_commit_and_read_are_compatible_with_the_writer_lease() {
    let tmp = Temp::new();
    let db = tmp.open();
    db.conn
        .execute_batch(
            "BEGIN IMMEDIATE; CREATE TABLE probe(value); INSERT INTO probe VALUES(1); COMMIT;",
        )
        .unwrap();
    assert_eq!(Store::inspect(&tmp.0).unwrap(), db.id().unwrap());
    assert!(matches!(Store::open(&tmp.0), Err(Failure("writer_busy"))));
    drop(db);
    assert_eq!(
        tmp.open()
            .conn
            .query_row("SELECT value FROM probe", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn independent_process_cannot_acquire_the_live_journal() {
    const CHILD: &str = "HERDR_TEST_JOURNAL_CONTENDER";
    if let Some(root) = std::env::var_os(CHILD) {
        assert!(matches!(
            Store::open(Path::new(&root)),
            Err(Failure("writer_busy"))
        ));
        return;
    }
    let tmp = Temp::new();
    let db = tmp.open();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, &tmp.0)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = db.id().unwrap();
    drop(db);
    assert_eq!(tmp.open().id().unwrap(), id);
}
