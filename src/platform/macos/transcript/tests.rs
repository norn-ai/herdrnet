use super::*;
use std::process::Command;

#[test]
fn boot_process_and_peer_are_kernel_identities() {
    use interprocess::local_socket::traits::Listener as _;
    let boot = journal_boot().unwrap();
    assert_eq!(boot.len(), 36);
    assert_eq!(journal_boot(), Some(boot));
    let pid = std::process::id();
    let birth = journal_birth(pid).unwrap();
    assert_eq!(journal_process(pid, birth), Ok(JournalProcess::Running));
    assert_eq!(journal_process(pid, birth + 1), Ok(JournalProcess::Gone));
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let path = tmp.path().join("socket");
    let listener = crate::ipc::bind_local_listener(&path).unwrap();
    let _client = crate::ipc::connect_local_stream(&path).unwrap();
    let stream = listener.accept().unwrap();
    // SAFETY: geteuid only queries the current process.
    assert_eq!(
        journal_peer(&stream),
        Some((unsafe { libc::geteuid() }, pid as i32))
    );
}

#[test]
fn codex_requires_current_writable_vnode_and_detects_successors() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let path = home.join(".codex/sessions/2026/01/01/rollout-test-main.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"data").unwrap();
    let pid = std::process::id();
    let _reader = File::open(&path).unwrap();
    assert!(writable_transcript(pid, &home, "main").is_none());
    let writer = File::options().append(true).open(&path).unwrap();
    let (_, meta) = writable_transcript(pid, &home, "main").unwrap();
    assert_eq!(meta.ino(), writer.metadata().unwrap().ino());
    let mut owner = TranscriptOwner {
        pid,
        born: journal_birth(pid).unwrap(),
        since: 0,
        device: meta.dev(),
        inode: meta.ino(),
    };
    assert_eq!(
        WriterChecks::default().verify("codex", "main", owner),
        Ok(())
    );
    owner.born += 1;
    assert_eq!(
        WriterChecks::default().verify("codex", "main", owner),
        Err("writer_conflict")
    );
    fs::rename(&path, home.join("old")).unwrap();
    fs::write(&path, []).unwrap();
    assert!(writable_transcript(pid, &home, "main").is_none());
}

#[test]
fn claude_registry_matches_native_ps_and_rejects_wrong_session_and_birth() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let pid = std::process::id();
    let born = journal_birth(pid).unwrap();
    let ps = Command::new("/bin/ps")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    assert!(ps.status.success());
    let native = String::from_utf8(ps.stdout).unwrap();
    assert_eq!(marker(born).unwrap(), native.trim());
    assert_eq!(marker(0).unwrap(), "Thu Jan  1 00:00:00 1970");
    let path = home.join(format!(".claude/sessions/{pid}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut row = serde_json::json!({"kind":"interactive","pid":pid,"entrypoint":"cli","sessionId":"main","cwd":"/tmp","procStart":native.trim()});
    fs::write(&path, row.to_string()).unwrap();
    assert_eq!(
        claude_path(&home, pid, born, "main"),
        Some(home.join(".claude/projects/-tmp/main.jsonl"))
    );
    assert!(claude_path(&home, pid, born, "other").is_none());
    assert!(claude_path(&home, pid, born + 1_000_000, "main").is_none());
    row["procStart"] = serde_json::json!("stale");
    fs::write(&path, row.to_string()).unwrap();
    assert!(claude_path(&home, pid, born, "main").is_none());
}

#[test]
fn foreground_pty_checks_identity_before_and_after_open() {
    const CHILD: &str = "HERDR_DARWIN_PTY_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join(".claude/sessions")).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .env("HOME", &home)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && out.contains("1 passed"),
            "{out} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let home = std::env::home_dir().unwrap();
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize::default())
        .unwrap();
    let mut child = pair
        .slave
        .spawn_command(portable_pty::CommandBuilder::new("/bin/cat"))
        .unwrap();
    let pid = child.process_id().unwrap();
    let born = journal_birth(pid).unwrap();
    let row = serde_json::json!({"kind":"interactive","pid":pid,"entrypoint":"cli","sessionId":"main","cwd":"/tmp","procStart":marker(born).unwrap()});
    fs::write(
        home.join(format!(".claude/sessions/{pid}.json")),
        row.to_string(),
    )
    .unwrap();
    let read = || owned_transcript(pid, "claude", "main", &Default::default());
    assert_eq!(read().err(), Some(NO_RECORDS));
    let file = home.join(".claude/projects/-tmp/main.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, b"line\n").unwrap();
    let (owner, _, end) = read().unwrap();
    assert_eq!((owner.pid, owner.born, end), (pid, born, 5));
    let verify = || WriterChecks::default().verify("claude", "main", owner);
    assert_eq!(verify(), Ok(()));
    let other = std::process::id();
    let other_path = home.join(format!(".claude/sessions/{other}.json"));
    let claim = serde_json::json!({"kind":"print","pid":other,"sessionId":"main","procStart":marker(journal_birth(other).unwrap()).unwrap()});
    fs::write(&other_path, claim.to_string()).unwrap();
    assert_eq!(verify(), Err("writer_conflict"));
    fs::remove_file(other_path).unwrap();
    let resumed = || resumed_transcript(pid, pid, born, "claude", "main", &Default::default());
    assert!(resumed().is_ok());
    let mut status = 0;
    // SAFETY: the signals and wait target only the fixture child, with live status storage.
    unsafe {
        assert_eq!(libc::kill(pid as i32, libc::SIGSTOP), 0);
        assert_eq!(
            libc::waitpid(pid as i32, &mut status, libc::WUNTRACED),
            pid as i32
        );
        assert!(libc::WIFSTOPPED(status));
        assert_eq!(journal_process(pid, born), Ok(JournalProcess::Stopped));
        assert_eq!(resumed().err(), Some(UNVERIFIED));
        assert_eq!(libc::kill(pid as i32, libc::SIGCONT), 0);
    }
    let mut generation = born;
    assert_eq!(
        verify_owner("claude", "main", &Default::default(), || {
            generation += 1;
            Some((pid, generation - 1))
        })
        .err(),
        Some(UNVERIFIED)
    );
    assert_eq!(
        owned_transcript(pid, "agy", "main", &Default::default()).err(),
        Some(UNVERIFIED)
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(journal_process(pid, born), Ok(JournalProcess::Gone));
}

#[test]
fn writer_probe_uses_metadata_without_requesting_protected_paths() {
    let file = tempfile::tempfile().unwrap();
    let meta = file.metadata().unwrap();
    let probe = writer_vnode(std::process::id(), file.as_raw_fd()).unwrap();
    assert!(probe.writable());
    assert_eq!(probe.key(), (meta.dev(), meta.ino()));
    let denied = || Err(io::Error::from_raw_os_error(libc::EPERM));
    assert!(writer_evidence(denied()).is_err());
    assert!(
        writer_evidence(Err(io::Error::from_raw_os_error(libc::EBADF)))
            .unwrap()
            .is_none()
    );
}

#[test]
fn protected_metadata_needs_both_process_and_file_controls() {
    let file = tempfile::tempfile().unwrap();
    let meta = file.metadata().unwrap();
    let key = (meta.dev(), meta.ino());
    let pid = std::process::id();
    let denied = || Err(io::Error::from_raw_os_error(libc::EPERM));
    let mut writers = Writers::default();
    // No evidence that the process allows even a single fd query.
    assert!(writers.scan(pid, &[1], |_| denied()).is_none());
    let mut writers = Writers::default();
    let probe = |fd| {
        if fd == 1 {
            denied()
        } else {
            writer_vnode(pid, file.as_raw_fd())
        }
    };
    // The second, live descriptor remains a conflict even when its peer is hidden.
    assert!(writers.scan(pid, &[1, 2], probe).is_some());
    assert!(writers.by_file.contains_key(&key));
    assert!(writers.covers(key));
    assert!(!writers.covers((key.0, key.1 + 1)));
}
