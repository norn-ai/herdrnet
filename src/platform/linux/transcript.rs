use super::foreground_process_group_id;
use crate::platform::TranscriptOwner;
use crate::transcript::{AGY_SHA256, CLAUDE_SHA256, CLAUDE_VERSION, CODEX_SHA256};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

fn birth(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

fn matches(path: &Path, home: &Path, cli: &str, id: &str) -> bool {
    let Ok(relative) = path.strip_prefix(home) else {
        return false;
    };
    let Some(relative) = relative.to_str() else {
        return false;
    };
    let parts: Vec<_> = relative.split('/').collect();
    match (cli, parts.as_slice()) {
        ("codex", [".codex", "sessions", _, _, _, name]) => {
            name.starts_with("rollout-") && name.ends_with(&format!("-{id}.jsonl"))
        }
        ("claude", [".claude", "projects", _, name]) => *name == format!("{id}.jsonl"),
        (
            "agy",
            [".gemini", "antigravity-cli", "brain", session, ".system_generated", "logs", "transcript.jsonl"],
        ) => *session == id,
        _ => false,
    }
}

// Claude closes the transcript between writes. Its interactive session
// registry binds the foreground PID and kernel start ticks to the session.
fn claude_path(home: &Path, pid: u32, born: u64, id: &str) -> Option<PathBuf> {
    let path = home.join(format!(".claude/sessions/{pid}.json"));
    let (registry, _) = open_regular(&path)?;
    let row: serde_json::Value = serde_json::from_reader(registry.take(65536)).ok()?;
    if row["pid"] != pid
        || row["procStart"].as_str()?.parse::<u64>().ok()? != born
        || row["sessionId"] != id
        || row["entrypoint"] != "cli"
        || row["kind"] != "interactive"
        || row["version"] != CLAUDE_VERSION
    {
        return None;
    }
    let cwd = row["cwd"].as_str()?;
    if !Path::new(cwd).is_absolute() {
        return None;
    }
    let project = cwd.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    Some(
        home.join(".claude/projects")
            .join(project)
            .join(format!("{id}.jsonl")),
    )
}

fn open_regular(path: &Path) -> Option<(File, fs::Metadata)> {
    if path.canonicalize().ok()? != path {
        return None;
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != fs::metadata("/proc/self").ok()?.uid()
    {
        return None;
    }
    Some((file, meta))
}

// Never run an executable supplied by a pane to ask for its version. Cache
// the build check by file identity so a poll never rehashes an unchanged binary.
fn verified_build(exe: &Path, cli: &str) -> Option<fs::Metadata> {
    use std::sync::Mutex;
    // An upgrade can leave several builds running concurrently. A rejected
    // build must not evict a running build on every poll.
    type Cache = Mutex<std::collections::VecDeque<(fs::Metadata, bool)>>;
    static CLAUDE: Cache = Mutex::new(std::collections::VecDeque::new());
    static CODEX: Cache = Mutex::new(std::collections::VecDeque::new());
    static AGY: Cache = Mutex::new(std::collections::VecDeque::new());
    let (cache, expected) = match cli {
        "claude" => (&CLAUDE, CLAUDE_SHA256),
        "codex" => (&CODEX, CODEX_SHA256),
        "agy" => (&AGY, AGY_SHA256),
        _ => return None,
    };
    let mut binary = File::open(exe).ok()?;
    let meta = binary.metadata().ok()?;
    let mut cache = cache.lock().ok()?;
    if let Some((_, verified)) = cache.iter().find(|(old, _)| same_build(old, &meta)) {
        return verified.then_some(meta);
    }
    let mut hash = Sha256::new();
    std::io::copy(&mut binary, &mut hash).ok()?;
    let verified = format!("{:x}", hash.finalize()) == expected;
    if cache.len() == 16 {
        cache.pop_front();
    }
    cache.push_back((meta.clone(), verified));
    verified.then_some(meta)
}

fn same_build(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

// Restrict agy to the interactive launch options we verified. In particular,
// print, hub and remote-agent processes cannot authorize a local transcript.
fn interactive_agy(args: &[u8]) -> bool {
    let Some(raw) = args.strip_suffix(&[0]) else {
        return false;
    };
    let mut args = raw.split(|b| *b == 0);
    if args.next().is_none_or(|s| s.is_empty()) {
        return false;
    }
    while let Some(flag) = args.next() {
        if !matches!(flag, b"--model" | b"--settings" | b"--conversation")
            || !args
                .next()
                .is_some_and(|v| !v.is_empty() && !v.starts_with(b"-"))
        {
            return false;
        }
    }
    true
}

fn agy_path(home: &Path, pid: u32, id: &str) -> Option<PathBuf> {
    let root = home.join(".gemini/antigravity-cli");
    let dir = PathBuf::from(format!("/proc/{pid}"));
    if !interactive_agy(&fs::read(dir.join("cmdline")).ok()?) {
        return None;
    }
    let lock = root.join(format!("presence/{id}.lock"));
    for entry in fs::read_dir(dir.join("fd")).ok()?.take(1024).flatten() {
        if fs::read_link(entry.path()).ok().as_ref() != Some(&lock) {
            continue;
        }
        let info = fs::read_to_string(dir.join("fdinfo").join(entry.file_name())).ok()?;
        if info.lines().any(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            matches!(fields.as_slice(), ["lock:", _, "FLOCK", "ADVISORY", "WRITE", owner, _, "0", "EOF"]
                if owner.parse::<u32>() == Ok(pid))
        }) {
            return Some(root.join(format!("brain/{id}/.system_generated/logs/transcript.jsonl")));
        }
    }
    None
}

pub(crate) fn owned_transcript(child: u32, cli: &str, id: &str) -> Option<(TranscriptOwner, File)> {
    let pid = foreground_process_group_id(child)?;
    let born = birth(pid)?;
    let exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let build = verified_build(&exe, cli)?;
    let home = std::env::home_dir()?.canonicalize().ok()?;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return None;
    }
    let (file, actual) = match cli {
        "codex" => writable_transcript(pid, &home, cli, id)?,
        "claude" => open_regular(&claude_path(&home, pid, born, id)?)?,
        "agy" => open_regular(&agy_path(&home, pid, id)?)?,
        _ => return None,
    };
    if !same_build(&build, &fs::metadata(exe).ok()?) {
        return None;
    }
    if birth(pid)? != born || foreground_process_group_id(child)? != pid {
        return None;
    }
    let boot = fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .parse::<u64>()
        .ok()?;
    // SAFETY: sysconf reads a constant and takes no pointers.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    Some((
        TranscriptOwner {
            pid,
            born,
            since: boot + born.checked_div(ticks)?,
            device: actual.dev(),
            inode: actual.ino(),
        },
        file,
    ))
}

fn writable_transcript(pid: u32, home: &Path, cli: &str, id: &str) -> Option<(File, fs::Metadata)> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    for entry in fs::read_dir(dir.join("fd")).ok()?.take(1024).flatten() {
        let Ok(path) = fs::read_link(entry.path()) else {
            continue;
        };
        if !matches(&path, home, cli, id) {
            continue;
        }
        let info = fs::read_to_string(dir.join("fdinfo").join(entry.file_name())).ok()?;
        let flags = i32::from_str_radix(
            info.lines().find_map(|s| s.strip_prefix("flags:"))?.trim(),
            8,
        )
        .ok()?;
        if flags & libc::O_ACCMODE == libc::O_RDONLY {
            continue;
        }
        let target = fs::metadata(&path).ok()?;
        if !target.is_file() || path.canonicalize().ok()? != path {
            return None;
        }
        let file = File::open(entry.path()).ok()?;
        let actual = file.metadata().ok()?;
        if actual.dev() != target.dev() || actual.ino() != target.ino() {
            return None;
        }
        return Some((file, actual));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writable_file_only_and_never_follow_a_replaced_path() {
        use std::io::Write;
        let pid = std::process::id();
        let home = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "herdr-transcript-{pid}-{}",
            crate::terminal::TerminalId::alloc()
        ));
        let path = home.join(".codex/sessions/2026/01/01/rollout-time-main.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut writer = File::create_new(&path).unwrap();
        writer.write_all(b"{}\n").unwrap();
        assert!(writable_transcript(pid, &home, "codex", "other").is_none());
        let (file, meta) = writable_transcript(pid, &home, "codex", "main").unwrap();
        assert_eq!(meta.ino(), writer.metadata().unwrap().ino());
        fs::rename(&path, path.with_extension("old")).unwrap();
        fs::write(&path, "{}").unwrap();
        let _read_only = File::open(&path).unwrap();
        assert!(writable_transcript(pid, &home, "codex", "main").is_none());
        assert_eq!(file.metadata().unwrap().len(), 3);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn agy_mode_must_be_a_verified_interactive_launch() {
        assert!(interactive_agy(b"agy\0"));
        assert!(interactive_agy(
            b"agy\0--model\0sample\0--settings\0{}\0--conversation\0main\0"
        ));
        for argv in [
            b"agy\0-p\0sample\0".as_slice(),
            b"agy\0--hub\0",
            b"agy\0--settings\0",
            b"agy\0--settings\0--print\0",
            b"agy\0acp\0",
            b"\0",
        ] {
            assert!(!interactive_agy(argv));
        }
    }

    #[test]
    fn claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files() {
        let home = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "herdr-registry-{}-{}",
            std::process::id(),
            crate::terminal::TerminalId::alloc()
        ));
        let path = home.join(".claude/sessions/42.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut record = serde_json::json!({
            "pid":42,"procStart":"17","sessionId":"main","kind":"interactive",
            "entrypoint":"cli","version":CLAUDE_VERSION,"cwd":"/example/sample"
        });
        fs::write(&path, record.to_string()).unwrap();
        assert_eq!(
            claude_path(&home, 42, 17, "main").unwrap(),
            home.join(".claude/projects/-example-sample/main.jsonl")
        );
        assert!(claude_path(&home, 42, 18, "main").is_none());
        assert!(claude_path(&home, 42, 17, "other").is_none());
        record["kind"] = serde_json::json!("other");
        fs::write(&path, record.to_string()).unwrap();
        assert!(claude_path(&home, 42, 17, "main").is_none());
        fs::rename(&path, path.with_extension("old")).unwrap();
        std::os::unix::fs::symlink(path.with_extension("old"), &path).unwrap();
        assert!(open_regular(&path).is_none());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_default_main_paths() {
        let home = Path::new("/example");
        for (cli, path) in [
            ("claude", ".claude/projects/sample/main.jsonl"),
            (
                "codex",
                ".codex/sessions/2026/01/01/rollout-time-main.jsonl",
            ),
            (
                "agy",
                ".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl",
            ),
        ] {
            assert!(matches(&home.join(path), home, cli, "main"));
            assert!(!matches(&home.join(path), home, cli, "other"));
            assert!(!matches(&home.join("child").join(path), home, cli, "main"));
        }
    }
}
