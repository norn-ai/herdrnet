use super::*;
use std::{
    os::unix::{fs::symlink, process::CommandExt},
    process::{Command, Stdio},
};

struct Home(PathBuf, AgyHelp);
impl Home {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().canonicalize().unwrap();
        loop {
            let root = base.join(format!(
                "herdr-owner-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&root) {
                Ok(()) => return Self(root, AgyHelp::default()),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create ownership fixture: {err}"),
            }
        }
    }
    fn install_agy_help(&self, extra: &str) {
        self.install_agy_script(extra, "");
    }

    fn install_agy_script(&self, extra: &str, suffix: &str) {
        use std::{io::Write, os::unix::fs::PermissionsExt};
        let path = self.path(".local/bin/agy");
        let script = format!(
            r#"#!/bin/sh
test "$#" = 1 && test "$1" = --help || exit 1
echo call >> "$0.calls"
cat >&2 <<'HELP'
Usage of sample:
Available subcommands:
  acp  Protocol
  agentview  Viewer
{extra}
HELP
{suffix}
"#
        );
        // Concurrent fork tests can retain a writable fd until exec and
        // trigger ETXTBSY. Open the script for writing only in a child.
        let mut writer = Command::new("tee")
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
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
        "invalid-help",
        "lock-replaced",
    ] {
        // A simultaneous fork can briefly inherit the previous open file
        // description. Give each scenario its own lock inode.
        let home = Home::new();
        let lock = home.path(".gemini/antigravity-cli/presence/main.lock");
        fs::write(&lock, b"").unwrap();
        match mode {
            "invalid-help" => home.install_agy_help("broken"),
            "lock-replaced" => home.install_agy_script(
                "",
                r#"lock="$(dirname "$0")/../../.gemini/antigravity-cli/presence/main.lock"
mv "$lock" "$lock.old" && touch "$lock""#,
            ),
            _ => home.install_agy_help("  future-mode  New command"),
        }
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
            command = Command::new("sh");
            command.args([
                "-c",
                "read line || exit 0",
                "fake",
                "--future",
                "value",
                "future-mode",
            ]);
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
        let result = agy_path(&home.1, &home.0, pid, id);
        if mode == "invalid-help" {
            assert_eq!(result, Err("agy_help_unavailable"));
        } else if mode == "unsupported" {
            assert_eq!(result, Err("agy_launch_excluded"));
        }
        let path = result.ok();
        let owner = verify_owner(
            &home.1,
            &home.0,
            "agy",
            id,
            &WriterChecks::default(),
            || Some((pid, birth(pid)?)),
        );
        assert!(child.wait().unwrap().success());
        assert_eq!(
            path.as_ref(),
            (mode == "valid").then_some(&expected),
            "{mode}"
        );
        assert_eq!(owner.is_ok(), mode == "valid", "{mode}");
    }
}

#[test]
fn missing_transcripts_are_distinct_from_unverified_sources() {
    let home = Home::new();
    let pid = std::process::id();
    let born = birth(pid).unwrap();
    let reason = |cli, id| {
        verify_owner(&home.1, &home.0, cli, id, &WriterChecks::default(), || {
            Some((pid, born))
        })
        .err()
    };
    assert_eq!(reason("claude", "main"), Some(UNVERIFIED));
    let registry = home.path(&format!(".claude/sessions/{pid}.json"));
    fs::write(
        &registry,
        serde_json::json!({
            "pid":pid,"procStart":born.to_string(),"sessionId":"main",
            "kind":"interactive","entrypoint":"cli","cwd":"/sample"
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(reason("claude", "main"), Some(NO_RECORDS));
    assert_eq!(reason("claude", "other"), Some(UNVERIFIED));
    let path = home.path(".claude/projects/-sample/main.jsonl");
    fs::write(&path, b"").unwrap();
    // ENOTDIR is a broken path, even though the requested leaf is absent.
    assert_eq!(open_session(&path.join("child")).err(), Some(UNVERIFIED));
    assert_eq!(reason("claude", "main"), None);
    fs::hard_link(&path, home.path("alias")).unwrap();
    assert_eq!(reason("claude", "main"), Some(UNVERIFIED));
    fs::remove_file(&path).unwrap();
    symlink(home.path("absent"), &path).unwrap();
    assert_eq!(reason("claude", "main"), Some(UNVERIFIED));

    home.install_agy_help("");
    assert_eq!(reason("agy", "main"), Some(UNVERIFIED));
    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped())
        .stdout(File::create_new(home.path(".gemini/antigravity-cli/presence/main.lock")).unwrap());
    lock_stdout(&mut cmd, libc::LOCK_EX);
    let mut child = cmd.spawn().unwrap();
    let result = verify_owner(
        &home.1,
        &home.0,
        "agy",
        "main",
        &WriterChecks::default(),
        || Some((child.id(), birth(child.id())?)),
    );
    assert!(child.wait().unwrap().success());
    assert_eq!(result.err(), Some(NO_RECORDS));
}

#[test]
fn missing_rollout_never_authorizes_or_hides_an_existing_unowned_file() {
    let home = Home::new();
    let pid = std::process::id();
    let check = |checks: &WriterChecks| {
        verify_owner(&home.1, &home.0, "codex", "main", checks, || {
            Some((pid, birth(pid)?))
        })
        .err()
    };
    assert_eq!(check(&WriterChecks::default()), Some(NO_RECORDS));
    let dir = ".codex/sessions/2026/01/01";
    for name in ["rollout-time-other.jsonl", "other-time-main.jsonl"] {
        fs::write(home.path(&format!("{dir}/{name}")), b"").unwrap();
    }
    let poll = WriterChecks::default();
    assert_eq!(check(&poll), Some(NO_RECORDS));
    let path = home.path(&format!("{dir}/rollout-time-main.jsonl"));
    fs::write(&path, b"sample").unwrap();
    let next = poll.fresh_poll();
    assert_eq!(check(&next), Some(NO_RECORDS));
    assert_eq!(check(&WriterChecks::default()), Some(UNVERIFIED));
    let writer = File::options().write(true).open(&path).unwrap();
    assert_eq!(check(&next), None);
    drop(writer);
    fs::remove_file(path).unwrap();
    let link = home.path(".codex/sessions/other");
    symlink(&home.0, &link).unwrap();
    assert_eq!(check(&WriterChecks::default()), Some(UNVERIFIED));
}

#[test]
fn owner_snapshot_excludes_growth_during_identity_recheck() {
    let home = Home::new();
    let pid = std::process::id();
    let path = home.path(".codex/sessions/2026/01/01/rollout-time-main.jsonl");
    let mut writer = File::create_new(&path).unwrap();
    use std::io::Write;
    writer.write_all(b"before").unwrap();
    let mut first = true;
    let (_, file, end) = verify_owner(
        &home.1,
        &home.0,
        "codex",
        "main",
        &WriterChecks::default(),
        || {
            if !first {
                writer.write_all(b"after").unwrap();
            }
            first = false;
            Some((pid, birth(pid)?))
        },
    )
    .unwrap();
    assert_eq!(file.metadata().unwrap().len(), 11);
    assert_eq!(end, 6);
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
            let result = verify_owner(
                &home.1,
                &home.0,
                "claude",
                id,
                &WriterChecks::default(),
                || observations.next().unwrap(),
            );
            assert_eq!(
                result.is_ok(),
                id == "main" && after == Some((pid, born)),
                "{id} {after:?}"
            );
            if let Ok((owner, file, end)) = result {
                assert_eq!(observations.len(), 0);
                assert_eq!(end, 6);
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
        let (owner, file, _) =
            owned_transcript(pid, "codex", "main", &WriterChecks::default()).unwrap();
        assert_eq!(owner.pid, pid);
        assert_eq!(
            file.metadata().unwrap().ino(),
            writer.metadata().unwrap().ino()
        );
        assert!(owned_transcript(pid, "codex", "other", &WriterChecks::default()).is_err());
        assert!(owned_transcript(pid, "unknown", "main", &WriterChecks::default()).is_err());
        assert!(owned_transcript(0, "codex", "main", &WriterChecks::default()).is_err());
        let checks = WriterChecks::default();
        let owner = |cli, id| crate::platform::foreground_session_owner(pid, cli, id, &checks);
        assert_eq!(owner("codex", "main"), None);

        let row = serde_json::json!({
            "pid": pid, "procStart": birth(pid).unwrap().to_string(), "sessionId": "main",
            "kind": "interactive", "entrypoint": "cli", "cwd": "/sample"
        });
        fs::write(
            home.join(format!(".claude/sessions/{pid}.json")),
            row.to_string(),
        )
        .unwrap();
        fs::write(home.join(".claude/projects/-sample/main.jsonl"), b"{}\n").unwrap();
        assert_eq!(owner("claude", "main"), Some(pid));
        assert_eq!(owner("claude", "other"), None);

        let lock =
            File::create_new(home.join(".gemini/antigravity-cli/presence/main.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(owner("agy", "main"), Some(pid));
        assert_eq!(owner("agy", "other"), None);
        drop(lock);
        assert_eq!(owner("agy", "main"), None);
        fs::write(home.join("checked"), b"ok").unwrap();
        return;
    }
    let home = Home::new();
    home.path(".codex/sessions/2026/01/01/placeholder");
    home.path(".claude/sessions/placeholder");
    home.path(".claude/projects/-sample/placeholder");
    home.path(".gemini/antigravity-cli/presence/placeholder");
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
    let ino = fs::metadata(&file).unwrap().ino();
    let info = format!("ino:\t{ino}\n");
    assert!(open_descriptor(&file, &file, &info).is_some());
    assert!(open_descriptor(&file, &file, "ino: 0").is_none());
    assert!(open_descriptor(&file, &file, "").is_none());
    let other_info = format!("ino: {}", fs::metadata(&other).unwrap().ino());
    assert!(open_descriptor(&file, &other, &other_info).is_none());
    assert!(open_descriptor(&link, &file, &info).is_none());
    assert!(open_descriptor(
        &home.0,
        &home.0,
        &format!("ino: {}", fs::metadata(&home.0).unwrap().ino())
    )
    .is_none());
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
        serde_json::json!({"pid":pid,"sessionId":"main","procStart":born.to_string(),"kind":"interactive"}).to_string(),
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
                "pid":reported,"procStart":ticks.to_string(),"sessionId":session,"kind":"interactive"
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
fn claude_print_writers_contend_and_malformed_kinds_cannot_authorize_reads() {
    let home = Home::new();
    let pid = std::process::id();
    let born = birth(pid).unwrap();
    let owner = TranscriptOwner {
        pid: 0,
        born: 0,
        since: 0,
        device: 1,
        inode: 1,
    };
    let path = home.path(&format!(".claude/sessions/{pid}.json"));
    let checks = WriterChecks::default();
    for (kind, reason) in [
        (Some(serde_json::json!("interactive")), "writer_conflict"),
        (Some(serde_json::json!("print")), "writer_conflict"),
        (None, "writer_check_failed"),
        (Some(serde_json::json!("  ")), "writer_check_failed"),
        (Some(serde_json::json!(false)), "writer_check_failed"),
    ] {
        let mut row = serde_json::json!({
            "pid":pid,"sessionId":"main","procStart":born.to_string(),
            "entrypoint":"sdk-cli","cwd":"/sample"
        });
        if let Some(value) = kind {
            row["kind"] = value;
        }
        fs::write(&path, row.to_string()).unwrap();
        assert!(claude_path(&home.0, pid, born, "main").is_none());
        for snapshot in [&checks, &WriterChecks::default()] {
            let verify = |id| snapshot.verify_in("claude", id, owner, || Some(home.0.clone()));
            assert_eq!(verify("main"), Err(reason));
            assert_eq!(verify("unrelated"), Ok(()));
        }
    }
}

#[test]
fn codex_snapshot_skips_departed_process_and_still_checks_remaining_writers() {
    use std::os::fd::AsRawFd;
    let home = Home::new();
    let file = File::create_new(home.path("rollout")).unwrap();
    let meta = file.metadata().unwrap();
    let owner = TranscriptOwner {
        pid: 0,
        born: 0,
        since: 0,
        device: meta.dev(),
        inode: meta.ino(),
    };
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(file.try_clone().unwrap())
        .spawn()
        .unwrap();
    let pid = child.id();
    let gone = PathBuf::from(format!("/proc/{pid}/fd/1"));
    let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/1")).unwrap();
    let checks = WriterChecks::default();
    let mut entries = vec![(pid, gone.clone())];
    let snapshot = |checks: &WriterChecks, entries: Vec<_>| {
        checks
            .descriptors
            .set(Some(HashMap::from([(
                (owner.device, owner.inode),
                entries,
            )])))
            .unwrap();
    };
    snapshot(&checks, entries.clone());
    assert_eq!(
        checks.verify("codex", "main", owner),
        Err("writer_conflict")
    );
    let with_live = WriterChecks::default();
    entries.push((
        std::process::id(),
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd())),
    ));
    snapshot(&with_live, entries);
    assert!(child.wait().unwrap().success());
    assert_eq!(checks.verify("codex", "main", owner), Ok(()));
    assert_eq!(competing_descriptor(&info, &gone, owner), Some(false));
    assert_eq!(
        with_live.verify("codex", "main", owner),
        Err("writer_conflict")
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
                "pid":owner.pid,"procStart":owner.born.to_string(),"sessionId":"shared","kind":"interactive"
            })
            .to_string(),
        )
        .unwrap();
    }
    let alias = home.path("home-alias");
    symlink(&home.0, &alias).unwrap();
    let scans = AtomicUsize::new(0);
    let resolve = || {
        scans.fetch_add(1, Ordering::Relaxed);
        Some(alias.clone())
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

#[test]
fn claude_switch_releases_old_session_even_with_an_existing_snapshot() {
    let home = Home::new();
    let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let pid = child.id();
    let start = birth(pid).unwrap();
    let owner_pid = std::process::id();
    let owner = TranscriptOwner {
        pid: owner_pid,
        born: birth(owner_pid).unwrap(),
        since: 0,
        device: 1,
        inode: 1,
    };
    let register = |pid, start: u64, id: &str| {
        fs::write(home.path(&format!(".claude/sessions/{pid}.json")),serde_json::json!({
            "pid":pid,"procStart":start.to_string(),"sessionId":id,"entrypoint":"cli","kind":"interactive","cwd":"/sample"
        }).to_string()).unwrap();
    };
    let check =
        |checks: &WriterChecks, id| checks.verify_in("claude", id, owner, || Some(home.0.clone()));
    register(pid, start, "original");
    let first = WriterChecks::default();
    assert_eq!(check(&first, "original"), Err("writer_conflict"));
    // /clear, then /resume in the same process. Another pane resumes
    // the released session before this poll's snapshot expires.
    register(pid, start, "second");
    assert_eq!(check(&first, "original"), Ok(()));
    let second = WriterChecks::default();
    assert_eq!(check(&second, "second"), Err("writer_conflict"));
    register(pid, start, "original");
    register(owner_pid, owner.born, "second");
    assert_eq!(check(&second, "second"), Ok(()));
    let third = WriterChecks::default();
    assert_eq!(check(&third, "second"), Ok(()));
    assert_eq!(check(&third, "original"), Err("writer_conflict"));
    assert!(child.wait().unwrap().success());
}

#[test]
fn codex_reused_descriptor_must_match_flags_inode_and_current_file() {
    use std::os::fd::AsRawFd;
    let home = Home::new();
    let slot = File::create_new(home.path("rollout")).unwrap();
    let other = File::create_new(home.path("other")).unwrap();
    let fd = slot.as_raw_fd();
    let path = PathBuf::from(format!("/proc/self/fd/{fd}"));
    let read_info = || fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap();
    let meta = slot.metadata().unwrap();
    let owner = TranscriptOwner {
        pid: 0,
        born: 0,
        since: 0,
        device: meta.dev(),
        inode: meta.ino(),
    };
    let old = read_info();
    assert_eq!(competing_descriptor(&old, &path, owner), Some(true));
    assert_eq!(competing_descriptor("flags: 0100002", &path, owner), None);
    let checks = WriterChecks::default();
    // Only this slot is being replaced. Other tests may fork while it is
    // open, leaving another live copy of the original file in a child.
    checks
        .descriptors
        .set(Some(HashMap::from([(
            (owner.device, owner.inode),
            vec![(std::process::id(), path.clone())],
        )])))
        .unwrap();
    assert_eq!(
        checks.verify("codex", "main", owner),
        Err("writer_conflict")
    );
    // Replace the writable slot between indexing and reading fdinfo.
    // SAFETY: both descriptors are live and private to this test.
    assert_eq!(
        unsafe { libc::dup3(other.as_raw_fd(), fd, libc::O_CLOEXEC) },
        fd
    );
    let new = read_info();
    assert_eq!(competing_descriptor(&old, &path, owner), Some(false));
    assert_eq!(checks.verify("codex", "main", owner), Ok(()));
    // A second swap can restore the original inode after reading fdinfo.
    let original = home.0.join("rollout");
    assert_eq!(competing_descriptor(&new, &original, owner), Some(false));
    assert_eq!(
        competing_descriptor(
            &old,
            &original,
            TranscriptOwner {
                device: owner.device ^ 1,
                ..owner
            }
        ),
        Some(false)
    );
}

fn with_fork_window<T>(
    observe: impl FnOnce(u32, &Path, TranscriptOwner, &[(u32, PathBuf)]) -> T,
) -> (T, bool) {
    use std::{
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixStream},
    };
    let home = Home::new();
    let writer = File::create_new(home.path("rollout")).unwrap();
    let meta = writer.metadata().unwrap();
    let pid = std::process::id();
    let owner = TranscriptOwner {
        pid,
        born: birth(pid).unwrap(),
        since: 0,
        device: meta.dev(),
        inode: meta.ino(),
    };
    let fd = writer.as_raw_fd();
    let (mut control, child_end) = UnixStream::pair().unwrap();
    control
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    child_end
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped());
    // SAFETY: only async-signal-safe syscalls run between fork and exec.
    // The child waits for the test, then deliberately retains the slot
    // across exec to exercise a genuine second writer with the same PID.
    unsafe {
        cmd.pre_exec(move || {
            let socket = child_end.as_raw_fd();
            let bytes = libc::getpid().to_ne_bytes();
            let mut ack = 0u8;
            if libc::write(socket, bytes.as_ptr().cast(), bytes.len()) != bytes.len() as isize
                || libc::read(socket, (&mut ack as *mut u8).cast(), 1) != 1
                || libc::fcntl(fd, libc::F_SETFD, 0) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let spawn = std::thread::spawn(move || cmd.spawn().unwrap());
    let mut bytes = [0; 4];
    control.read_exact(&mut bytes).unwrap();
    let child = u32::from_ne_bytes(bytes);
    let path = PathBuf::from(format!("/proc/{child}/fd/{fd}"));
    let entries = [(pid, PathBuf::from(format!("/proc/{pid}/fd/{fd}")))];
    // Release and reap before asserting so a failed guard cannot strand a child.
    let observed = observe(child, &path, owner, &entries);
    control.write_all(b"x").unwrap();
    let mut running = spawn.join().unwrap();
    let after = inherited_before_exec(child, &path, owner, &entries);
    assert!(running.wait().unwrap().success());
    assert_eq!(running.id(), child);
    (observed, after)
}

#[test]
fn codex_fork_window_ends_at_exec_even_for_the_same_child_and_slot() {
    let (before, after) = with_fork_window(inherited_before_exec);
    assert!(before);
    assert!(!after);
}

#[test]
fn codex_fork_exemption_is_used_by_writer_check() {
    let (result, _) = with_fork_window(|child, path, owner, entries| {
        let checks = WriterChecks::default();
        let mut slots = entries.to_vec();
        slots.push((child, path.to_owned()));
        checks
            .descriptors
            .set(Some(HashMap::from([((owner.device, owner.inode), slots)])))
            .unwrap();
        checks.verify("codex", "main", owner)
    });
    assert_eq!(result, Ok(()));
}

#[test]
fn codex_fork_requires_same_parent_start() {
    let (exempt, _) = with_fork_window(|child, path, owner, entries| {
        inherited_before_exec(
            child,
            path,
            TranscriptOwner {
                born: owner.born + 1,
                ..owner
            },
            entries,
        )
    });
    assert!(!exempt);
}

#[test]
fn codex_fork_requires_parent_slot() {
    let (exempt, _) = with_fork_window(|child, path, owner, _| {
        inherited_before_exec(child, path, owner, &[(child, path.to_owned())])
    });
    assert!(!exempt);
}

#[test]
fn codex_fork_requires_same_descriptor_number() {
    let (exempt, _) = with_fork_window(|child, path, owner, entries| {
        inherited_before_exec(child, &path.with_file_name("0"), owner, entries)
    });
    assert!(!exempt);
}

#[test]
fn codex_fork_requires_actual_parent() {
    let (exempt, _) = with_fork_window(|child, path, owner, _| {
        inherited_before_exec(
            child,
            path,
            TranscriptOwner {
                pid: child,
                born: birth(child).unwrap(),
                ..owner
            },
            &[(child, path.to_owned())],
        )
    });
    assert!(!exempt);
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
    for (agy, claude, codex) in [
        (1, 0, 0),
        (15, 0, 0),
        (40, 0, 0),
        (0, 1, 0),
        (0, 15, 0),
        (0, 40, 0),
        (0, 0, 1),
        (0, 0, 15),
        (0, 0, 40),
        (5, 3, 2),
    ] {
        let home = Home::new();
        home.install_agy_help("");
        let mut writers = Vec::new();
        for (cli, count) in [("agy", agy), ("claude", claude), ("codex", codex)] {
            for _ in 0..count {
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
                    let registration = serde_json::json!({
                        "pid":pid,"sessionId":id,"procStart":birth(pid).unwrap().to_string(),
                        "cwd":"/example","kind":"interactive","entrypoint":"cli"
                    })
                    .to_string();
                    fs::write(
                        home.path(&format!(".claude/sessions/{pid}.json")),
                        format!("{registration:<692}"),
                    )
                    .unwrap();
                }
                writers.push((child, id, cli));
            }
        }
        for interval in [1, 8] {
            let mut local = Duration::ZERO;
            let mut conflicts = Duration::ZERO;
            let cpu = thread_cpu();
            let start = Instant::now();
            for round in 0..80 {
                let checks = WriterChecks::default();
                for (child, id, cli) in &writers {
                    let pid = child.id();
                    let t = Instant::now();
                    let (owner, _file, _) =
                        verify_owner(&home.1, &home.0, cli, id, &checks, || {
                            Some((pid, birth(pid)?))
                        })
                        .unwrap();
                    local += t.elapsed();
                    if *cli == "agy" || round % interval != 0 {
                        continue;
                    }
                    let t = Instant::now();
                    checks
                        .verify_in(cli, id, owner, || Some(home.0.clone()))
                        .unwrap();
                    conflicts += t.elapsed();
                }
            }
            eprintln!(
                "agy={agy} claude={claude} codex={codex} interval={interval}: {:?} per sweep, local {:?}, conflicts {:?}, thread CPU {:?}",
                start.elapsed() / 80, local / 80, conflicts / 80, (thread_cpu()-cpu)/80
            );
        }
        for (mut child, _, _) in writers {
            assert!(child.wait().unwrap().success());
        }
    }
}

#[test]
fn rollout_inventory_reuse_never_reuses_writer_evidence() {
    let first = WriterChecks::default();
    first.descriptors.set(Some(Default::default())).unwrap();
    first.claude.set(Some(Default::default())).unwrap();
    let next = first.fresh_poll();
    assert!(first.shares_inventory(&next));
    assert!(next.descriptors.get().is_none());
    assert!(next.claude.get().is_none());
}

#[test]
fn measure_missing_rollout_inventory() {
    let home = Home::new();
    for i in 0..2297 {
        File::create_new(home.path(&format!(
            ".codex/sessions/2026/01/{:02}/rollout-time-{i}.jsonl",
            1 + i % 31
        )))
        .unwrap();
    }
    for interval in [1, 8] {
        let mut round = WriterChecks::default();
        let start = std::time::Instant::now();
        let mut scans = 0;
        for tick in 0..80 {
            if tick % interval == 0 {
                round = WriterChecks::default();
            }
            let checks = round.fresh_poll();
            scans += usize::from(checks.rollout_names.get().is_none());
            assert!(checks.rollout_absent(&home.0, "unwritten"));
        }
        assert_eq!(scans, 80 / interval);
        eprintln!(
            "2297 names, {scans} inventories in 80 ticks: {:.3} ms/tick",
            start.elapsed().as_secs_f64() * 1000.0 / 80.0
        );
    }
}

fn running_cat() -> std::process::Child {
    // Confirm the replacement executable is running before sampling /proc.
    use std::io::Write;
    let mut process = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    process.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    let mut echo = [0];
    process
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut echo)
        .unwrap();
    assert_eq!(echo, *b"x");
    process
}

#[test]
fn agy_help_tracks_launcher_and_process_updates() {
    let home = Home::new();
    let pid = std::process::id();
    let path = home.path(".local/bin/agy");
    home.install_agy_help("  new-one  First");
    assert_eq!(home.1.refresh(&home.0, pid), Some(true));
    assert_eq!(home.1.refresh(&home.0, pid), Some(false));
    assert_eq!(
        fs::read_to_string(home.path(".local/bin/agy.calls")).unwrap(),
        "call\n"
    );
    let mut process = running_cat();
    let refreshed = home.1.refresh(&home.0, process.id());
    process.wait().unwrap();
    assert_eq!(refreshed, Some(true));
    fs::rename(&path, path.with_extension("old")).unwrap();
    home.install_agy_help("  new-two  Second");
    assert_eq!(home.1.refresh(&home.0, pid), Some(true));
    for sub in ["new-one", "new-two"] {
        assert!(!home
            .1
            .interactive_agy(format!("agy\0--unknown\0value\0{sub}\0").as_bytes()));
        assert!(home.1.excluded_launch_modes().iter().any(|s| s == sub));
    }
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                assert!(!home.1.interactive_agy(b"agy\0new-one\0"));
                assert!(!home.1.interactive_agy(b"agy\0new-two\0"));
                assert_eq!(home.1.refresh(&home.0, pid), Some(false));
                assert!(home
                    .1
                    .excluded_launch_modes()
                    .iter()
                    .any(|s| s == "new-two"));
            })
            .join()
            .unwrap();
    });
    fs::rename(&path, path.with_extension("last")).unwrap();
    home.install_agy_help("invalid-help");
    assert_eq!(home.1.refresh(&home.0, pid), None);
    let calls = home.path(".local/bin/agy.calls");
    let before = fs::read(&calls).unwrap();
    assert_eq!(home.1.refresh(&home.0, pid), None);
    assert_eq!(fs::read(calls).unwrap(), before);
}

#[test]
fn agy_help_rejects_failed_or_oversized_probes() {
    let home = Home::new();
    let pid = std::process::id();
    let path = home.path(".local/bin/agy");
    let many = (0..257)
        .map(|n| format!("  mode{n}  Description"))
        .collect::<Vec<_>>()
        .join("\n");
    for (i, (extra, suffix)) in [
        ("  failed-mode  New command".to_owned(), "exit 1"),
        ("\n".repeat(65536), ""),
        (many, ""),
    ]
    .into_iter()
    .enumerate()
    {
        home.install_agy_script(&extra, suffix);
        assert_eq!(home.1.refresh(&home.0, pid), None, "{i}");
        assert!(!home
            .1
            .excluded_launch_modes()
            .iter()
            .any(|mode| mode == "failed-mode"));
        fs::rename(&path, path.with_extension(i.to_string())).unwrap();
    }
}

#[test]
fn agy_help_timeout_kills_the_stalled_launcher() {
    use std::time::{Duration, Instant};
    let home = Home::new();
    // Emit valid help first. Without the timeout this would succeed after
    // six seconds. The launcher itself holds the lock, even after exec.
    home.install_agy_script(
        "  timeout-mode  New command",
        r#"if test -f "$0.ready"; then exit 0; fi
exec 9>"$0.lock"
flock -x 9 || exit 1
echo ready > "$0.ready"
exec sleep 6"#,
    );
    let start = Instant::now();
    let result = home.1.refresh(&home.0, std::process::id());
    let elapsed = start.elapsed();
    assert!(home.path(".local/bin/agy.ready").exists());
    assert_eq!(result, None);
    assert!(
        (Duration::from_secs(2)..Duration::from_secs(5)).contains(&elapsed),
        "{elapsed:?}"
    );
    // The same launcher would now succeed. A second None must come
    // from the failed probe's retry window, not another execution.
    let pid = std::process::id();
    let calls = || fs::read_to_string(home.path(".local/bin/agy.calls")).unwrap();
    let visible = || {
        home.1
            .excluded_launch_modes()
            .iter()
            .any(|mode| mode == "timeout-mode")
    };
    assert!(!visible());
    assert_eq!(home.1.refresh(&home.0, pid), None);
    assert_eq!(calls(), "call\n");
    // Sending SIGKILL and releasing the lock need not be synchronous.
    let lock = File::open(home.path(".local/bin/agy.lock")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while let Err(err) = lock.try_lock() {
        assert!(
            Instant::now() < deadline,
            "launcher survived timeout: {err}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The timeout and the subsequent retry delay each take two seconds.
    // Poll for recovery without changing the launcher or its identity.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(ran) = home.1.refresh(&home.0, pid) {
            assert!(ran);
            let elapsed = start.elapsed();
            assert!(elapsed >= Duration::from_secs(4), "{elapsed:?}");
            break;
        }
        assert!(Instant::now() < deadline, "retry did not run");
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(visible());
    assert_eq!(calls(), "call\ncall\n");
}

#[test]
fn agy_concurrent_panes_wait_for_one_probe() {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let home = Home::new();
    let mut panes = [running_cat(), running_cat()];
    let [pid, other] = panes.each_ref().map(std::process::Child::id);
    let gate = File::create(home.path(".local/bin/agy.gate")).unwrap();
    gate.lock().unwrap();
    home.install_agy_script(
        "  queued-mode  Later",
        r#"echo ready > "$0.ready"
exec flock -x "$0.gate" true"#,
    );
    std::thread::scope(|scope| {
        let first = scope.spawn(|| home.1.refresh(&home.0, pid));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !home.0.join(".local/bin/agy.ready").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        let (started, rx) = mpsc::channel();
        let (done, answer) = mpsc::channel();
        let home = &home;
        scope.spawn(move || {
            started.send(()).unwrap();
            done.send(home.1.refresh(&home.0, other)).unwrap();
        });
        rx.recv().unwrap();
        let waiting = answer.recv_timeout(Duration::from_millis(50));
        let before = home.1.excluded_launch_modes();
        gate.unlock().unwrap();
        assert_eq!(waiting, Err(mpsc::RecvTimeoutError::Timeout));
        assert!(!before.iter().any(|s| s == "queued-mode"));
        assert_eq!(first.join().unwrap(), Some(true));
        assert_eq!(answer.recv().unwrap(), Some(false));
        assert_eq!(
            fs::read_to_string(home.path(".local/bin/agy.calls")).unwrap(),
            "call\n"
        );
        assert!(!home.1.interactive_agy(b"agy\0queued-mode\0"));
    });
    for pane in &mut panes {
        pane.wait().unwrap();
    }
}

impl AgyHelp {
    pub(crate) fn with_foreground_agy(test: &str, check: impl FnOnce()) {
        const MARKER: &str = "HERDR_TEST_AGY_HOME";
        if let Some(root) = std::env::var_os(MARKER) {
            let home = PathBuf::from(root);
            assert_eq!(std::env::home_dir().unwrap(), home);
            let lock =
                File::create_new(home.join(".gemini/antigravity-cli/presence/main.lock")).unwrap();
            lock.lock().unwrap();
            check();
            fs::write(home.join("checked"), b"ok").unwrap();
            return;
        }

        let home = Home::new();
        home.install_agy_help("  global-fixture  New command");
        home.path(".gemini/antigravity-cli/presence/main.lock");
        let log =
            home.path(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        fs::write(log, b"sample").unwrap();
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        let mut cmd = portable_pty::CommandBuilder::new(std::env::current_exe().unwrap());
        cmd.arg("--exact");
        cmd.arg(test);
        cmd.env("HOME", &home.0);
        cmd.env(MARKER, &home.0);
        cmd.env("RUST_BACKTRACE", "0");
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        if !child.wait().unwrap().success() {
            let mut output = String::new();
            let _ = pair
                .master
                .try_clone_reader()
                .unwrap()
                .take(8192)
                .read_to_string(&mut output);
            panic!("isolated agy probe failed: {output}");
        }
        assert!(home.0.join("checked").exists());
        assert_eq!(
            fs::read_to_string(home.path(".local/bin/agy.calls")).unwrap(),
            "call\n"
        );
    }

    pub(crate) fn load_fixture_commands(&self) {
        let home = Home::new();
        home.install_agy_help("  info-fixture  New command");
        assert_eq!(self.refresh(&home.0, std::process::id()), Some(true));
    }
}
