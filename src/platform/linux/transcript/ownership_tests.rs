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
    let home = Home::new();
    let lock = home.path(".gemini/antigravity-cli/presence/main.lock");
    fs::write(&lock, b"").unwrap();
    let expected =
        home.path(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
    fs::write(&expected, b"sample").unwrap();
    for mode in [
        "valid",
        "readonly",
        "unlocked",
        "shared",
        "inherited",
        "other",
        "unsupported",
    ] {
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
