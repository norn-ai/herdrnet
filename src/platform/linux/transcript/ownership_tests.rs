use super::*;
use std::{
    os::unix::{fs::symlink, process::CommandExt},
    process::{Command, Stdio},
};

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(crate::terminal::TerminalId::alloc().as_str());
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn path(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn regular_file_rejects_each_alias_and_wrong_uid() {
    let home = Home::new();
    let path = home.path("dir/session");
    fs::write(&path, b"sample").unwrap();
    let uid = fs::metadata(&path).unwrap().uid();
    assert!(open_regular(&path).is_some());
    assert!(open_checked(&path, uid ^ 1).is_none());
    assert!(open_regular(path.parent().unwrap()).is_none());
    let pipe = home.path("pipe");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    assert!(open_regular(&pipe).is_none());
    let alias = home.0.join("alias");
    symlink(path.parent().unwrap(), &alias).unwrap();
    assert!(open_regular(&alias.join("session")).is_none());
    let leaf = home.0.join("leaf");
    symlink(&path, &leaf).unwrap();
    // The last component could be swapped after canonicalization.
    assert!(open_checked(&leaf, uid).is_none());
    fs::hard_link(&path, home.0.join("link")).unwrap();
    assert!(open_regular(&path).is_none());
}

#[test]
fn lock_requires_writable_exclusive_whole_file_and_exact_owner() {
    let info = "flags:\t0100002\nlock:\t1: FLOCK ADVISORY WRITE 73 00:11:42 0 EOF";
    assert!(owns_lock(info, 73));
    assert!(owns_lock(&info.replace("0100002", "0100001"), 73));
    for (from, to) in [
        ("0100002", "0100000"),
        ("flags:", "other:"),
        ("lock:", "other:"),
        ("FLOCK", "POSIX"),
        ("ADVISORY", "MANDATORY"),
        ("WRITE", "READ"),
        ("73", "74"),
        ("0 EOF", "1 EOF"),
        ("EOF", "10"),
    ] {
        assert!(!owns_lock(&info.replace(from, to), 73), "{from}");
    }
}

#[test]
fn agy_path_checks_real_process_descriptor_and_lock() {
    for mode in [
        "valid",
        "readonly",
        "unlocked",
        "shared",
        "inherited",
        "other",
        "unsupported",
    ] {
        // A simultaneous fork can briefly inherit the previous open file
        // description. Give each scenario its own lock inode.
        let home = Home::new();
        let lock = home.path(".gemini/antigravity-cli/presence/main.lock");
        fs::write(&lock, b"").unwrap();
        let expected =
            home.path(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        fs::write(&expected, b"sample").unwrap();
        let file = File::options()
            .read(true)
            .write(mode != "readonly")
            .open(&lock)
            .unwrap();
        if mode == "inherited" {
            file.lock().unwrap();
        }
        let mut command = Command::new("cat");
        if mode == "unsupported" {
            command.arg("-u");
        }
        command.stdin(Stdio::piped()).stdout(file);
        if !matches!(mode, "unlocked" | "inherited") {
            let op = if mode == "shared" {
                libc::LOCK_SH
            } else {
                libc::LOCK_EX
            };
            lock_stdout(&mut command, op);
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let id = if mode == "other" { "different" } else { "main" };
        let path = agy_path(&home.0, pid, id);
        let owner = verify_owner(&home.0, "agy", id, || Some((pid, birth(pid)?)));
        assert!(child.wait().unwrap().success());
        assert_eq!(
            path.as_ref(),
            (mode == "valid").then_some(&expected),
            "{mode}"
        );
        assert_eq!(owner.is_some(), mode == "valid", "{mode}");
    }
}

#[test]
fn verified_file_requires_stable_process_and_session() {
    let home = Home::new();
    let pid = std::process::id();
    let born = birth(pid).unwrap();
    let registry = home.path(&format!(".claude/sessions/{pid}.json"));
    let path = home.path(".claude/projects/-sample/main.jsonl");
    fs::write(&path, b"sample").unwrap();
    for id in ["main", "", "bad_id"] {
        fs::write(&registry,serde_json::json!({"pid":pid,"procStart":born.to_string(),"sessionId":id,"kind":"interactive","entrypoint":"cli","cwd":"/sample"}).to_string()).unwrap();
        if id != "main" {
            fs::write(path.with_file_name(format!("{id}.jsonl")), b"sample").unwrap();
        }
        for after in [
            Some((pid, born)),
            Some((pid + 1, born)),
            Some((pid, born + 1)),
            None,
        ] {
            let mut observations = [Some((pid, born)), after].into_iter();
            let result = verify_owner(&home.0, "claude", id, || observations.next().unwrap());
            assert_eq!(
                result.is_some(),
                id == "main" && after == Some((pid, born)),
                "{id} {after:?}"
            );
            if let Some((owner, file)) = result {
                assert_eq!(observations.len(), 0);
                assert_eq!((owner.pid, owner.born), (pid, born));
                assert_eq!(owner.inode, fs::metadata(&path).unwrap().ino());
                assert_eq!(owner.device, file.metadata().unwrap().dev());
            }
        }
    }
}

#[test]
fn codex_file_identity_and_path_are_independent() {
    assert!(same_file((1, 2), (1, 2)));
    assert!(!same_file((2, 2), (1, 2)));
    assert!(!same_file((1, 3), (1, 2)));
    let root = Path::new("/home/example");
    for name in [
        "other-main.jsonl",
        "rollout-x-other.jsonl",
        "rollout-x-main.jsonl.bak",
    ] {
        assert!(!matches(
            &root.join(".codex/sessions/2026/01/01").join(name),
            root,
            "codex",
            "main"
        ));
    }
}

#[test]
fn owned_transcript_reads_foreground_writer() {
    // Set HOME only in an isolated test process with its own controlling PTY.
    const MARKER: &str = "HERDR_TEST_TRANSCRIPT_HOME";
    if let Some(home) = std::env::var_os(MARKER) {
        let home = PathBuf::from(home);
        assert_eq!(std::env::home_dir().unwrap(), home);
        let path = home.join(".codex/sessions/2026/01/01/rollout-time-main.jsonl");
        let writer = File::create_new(&path).unwrap();
        let pid = std::process::id();
        let (owner, file) = owned_transcript(pid, "codex", "main").unwrap();
        assert_eq!(owner.pid, pid);
        assert_eq!(
            file.metadata().unwrap().ino(),
            writer.metadata().unwrap().ino()
        );
        assert!(owned_transcript(pid, "codex", "other").is_none());
        assert!(owned_transcript(pid, "unknown", "main").is_none());
        assert!(owned_transcript(0, "codex", "main").is_none());
        fs::write(home.join("checked"), b"ok").unwrap();
        return;
    }
    let home = Home::new();
    home.path(".codex/sessions/2026/01/01/placeholder");
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize::default())
        .unwrap();
    let mut cmd = portable_pty::CommandBuilder::new(std::env::current_exe().unwrap());
    cmd.arg("owned_transcript_reads_foreground_writer");
    cmd.env("HOME", &home.0);
    cmd.env(MARKER, &home.0);
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    assert!(child.wait().unwrap().success());
    assert!(home.0.join("checked").exists());
}

#[test]
fn descriptor_must_still_match_a_canonical_regular_file() {
    let home = Home::new();
    let file = home.path("file");
    let other = home.path("other");
    let link = home.path("link");
    fs::write(&file, b"first").unwrap();
    fs::write(&other, b"second").unwrap();
    symlink(&file, &link).unwrap();
    assert!(open_descriptor(&file, &file).is_some());
    assert!(open_descriptor(&file, &other).is_none());
    assert!(open_descriptor(&link, &file).is_none());
    assert!(open_descriptor(&home.0, &home.0).is_none());
}

#[test]
fn claude_conflict_needs_another_live_registration_for_same_session() {
    let home = Home::new();
    let pid = std::process::id();
    let born = birth(pid).unwrap();
    let owner = TranscriptOwner {
        pid,
        born,
        since: 0,
        device: 1,
        inode: 1,
    };
    let root = home.path(".claude/sessions/placeholder");
    assert_eq!(
        WriterChecks::default().verify_in("claude", "main", owner, || None),
        Err("writer_check_failed")
    );
    fs::write(
        root.with_file_name(format!("{pid}.json")),
        serde_json::json!({"pid":pid,"sessionId":"main","procStart":born.to_string()}).to_string(),
    )
    .unwrap();
    let mut other_pid = owner;
    other_pid.pid = 0;
    assert_eq!(
        WriterChecks::default().verify_in("claude", "main", other_pid, || Some(home.0.clone())),
        Err("writer_conflict")
    );
    let mut reused = owner;
    reused.born += 1;
    assert_eq!(
        WriterChecks::default().verify_in("claude", "main", reused, || Some(home.0.clone())),
        Err("writer_conflict")
    );
    let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let other = child.id();
    let start = birth(other).unwrap();
    for (file_pid, reported, session, ticks, conflict) in [
        (pid, pid, "main", born, false),
        (other, other, "different", start, false),
        (other, pid, "main", start, false),
        (other, other, "main", start + 1, false),
        (other, other, "main", start, true),
    ] {
        fs::write(
            root.with_file_name(format!("{file_pid}.json")),
            serde_json::json!({
                "pid":reported,"procStart":ticks.to_string(),"sessionId":session
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            WriterChecks::default().verify_in("claude", "main", owner, || Some(home.0.clone())),
            if conflict {
                Err("writer_conflict")
            } else {
                Ok(())
            }
        );
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(
        WriterChecks::default().verify_in("claude", "main", owner, || Some(home.0.clone())),
        Ok(())
    );
}

#[test]
fn claude_snapshot_is_shared_across_workers_and_refreshed_next_poll() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let home = Home::new();
    let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let owners = [std::process::id(), child.id()].map(|pid| TranscriptOwner {
        pid,
        born: birth(pid).unwrap(),
        since: 0,
        device: 1,
        inode: 1,
    });
    for owner in owners {
        fs::write(
            home.path(&format!(".claude/sessions/{}.json", owner.pid)),
            serde_json::json!({
                "pid":owner.pid,"procStart":owner.born.to_string(),"sessionId":"shared"
            })
            .to_string(),
        )
        .unwrap();
    }
    let scans = AtomicUsize::new(0);
    let resolve = || {
        scans.fetch_add(1, Ordering::Relaxed);
        Some(home.0.clone())
    };
    let checks = WriterChecks::default();
    std::thread::scope(|scope| {
        for owner in &owners {
            scope.spawn(|| {
                assert_eq!(
                    checks.verify_in("claude", "shared", *owner, resolve),
                    Err("writer_conflict")
                );
                assert_eq!(
                    checks.verify_in("claude", "unrelated", *owner, resolve),
                    Ok(())
                );
            });
        }
    });
    assert_eq!(scans.load(Ordering::Relaxed), 1);
    assert!(child.wait().unwrap().success());
    assert_eq!(
        WriterChecks::default().verify_in("claude", "shared", owners[0], resolve),
        Ok(())
    );
    assert_eq!(scans.load(Ordering::Relaxed), 2);
}

#[test]
fn codex_conflict_uses_writable_inode_even_through_an_alias() {
    let home = Home::new();
    let path = home.path("main");
    let file = File::create_new(&path).unwrap();
    let meta = file.metadata().unwrap();
    let pid = std::process::id();
    let owner = TranscriptOwner {
        pid,
        born: birth(pid).unwrap(),
        device: meta.dev(),
        inode: meta.ino(),
        since: 0,
    };
    let mut reused = owner;
    reused.born += 1;
    assert_eq!(
        WriterChecks::default().verify("codex", "main", reused),
        Err("writer_conflict")
    );
    let alias = home.path("alias");
    fs::hard_link(&path, &alias).unwrap();
    for (output, conflict) in [
        (File::open(&alias).unwrap(), false),
        (File::create_new(home.path("other")).unwrap(), false),
        (File::options().write(true).open(&alias).unwrap(), true),
    ] {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(output)
            .spawn()
            .unwrap();
        let check = WriterChecks::default().verify("codex", "main", owner);
        assert!(child.wait().unwrap().success());
        assert_eq!(
            check,
            if conflict {
                Err("writer_conflict")
            } else {
                Ok(())
            }
        );
        assert_eq!(
            WriterChecks::default().verify("codex", "main", owner),
            Ok(())
        );
    }
}

fn lock_stdout(command: &mut Command, op: i32) {
    // SAFETY: only flock on the child's inherited descriptor before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::flock(libc::STDOUT_FILENO, op | libc::LOCK_NB) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
}

// Use real descriptors, locks, registry entries and process start times.
// The synthetic writers have no controlling TTY. Observe their own PIDs.
#[test]
fn measure_transcript_owner_checks() {
    use std::time::{Duration, Instant};
    fn thread_cpu() -> Duration {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: ts is a valid, writable timespec for this call.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) },
            0
        );
        Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
    }
    for cli in ["agy", "claude", "codex"] {
        let home = Home::new();
        let mut writers = Vec::new();
        for count in [1, 15, 40] {
            while writers.len() < count {
                let id = format!("sample-{}", writers.len());
                let mut command = Command::new("cat");
                command.stdin(Stdio::piped());
                match cli {
                    "agy" => {
                        let lock =
                            home.path(&format!(".gemini/antigravity-cli/presence/{id}.lock"));
                        command.stdout(File::create_new(lock).unwrap());
                        lock_stdout(&mut command, libc::LOCK_EX);
                        fs::write(home.path(&format!(".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl")), b"").unwrap();
                    }
                    "claude" => {
                        fs::write(
                            home.path(&format!(".claude/projects/-example/{id}.jsonl")),
                            b"",
                        )
                        .unwrap();
                    }
                    _ => {
                        let path = home.path(&format!(
                            ".codex/sessions/2026/01/01/rollout-time-{id}.jsonl"
                        ));
                        command.stdout(File::create_new(path).unwrap());
                    }
                }
                let child = command.spawn().unwrap();
                let pid = child.id();
                if cli == "claude" {
                    fs::write(
                        home.path(&format!(".claude/sessions/{pid}.json")),
                        serde_json::json!({
                            "pid":pid,"sessionId":id,"procStart":birth(pid).unwrap().to_string(),
                            "cwd":"/example","kind":"interactive","entrypoint":"cli"
                        })
                        .to_string(),
                    )
                    .unwrap();
                }
                writers.push((child, id));
            }
            let mut local = Duration::ZERO;
            let mut conflicts = Duration::ZERO;
            let cpu = thread_cpu();
            let start = Instant::now();
            for _ in 0..100 {
                let checks = WriterChecks::default();
                for (child, id) in &writers {
                    let pid = child.id();
                    let t = Instant::now();
                    let (owner, _file) =
                        verify_owner(&home.0, cli, id, || Some((pid, birth(pid)?))).unwrap();
                    local += t.elapsed();
                    let t = Instant::now();
                    checks
                        .verify_in(cli, id, owner, || Some(home.0.clone()))
                        .unwrap();
                    conflicts += t.elapsed();
                }
            }
            eprintln!(
                "{cli} {count} writers: {:?} per sweep, local {:?}, conflicts {:?}, thread CPU {:?}",
                start.elapsed() / 100, local / 100, conflicts / 100, (thread_cpu()-cpu)/100
            );
        }
        for (mut child, _) in writers {
            assert!(child.wait().unwrap().success());
        }
    }
}
