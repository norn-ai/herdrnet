use super::foreground_process_group_id;
use crate::platform::TranscriptOwner;
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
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

// Only the foreground leader's own writable descriptor is authority. Do not
// follow a path supplied by a hook or scan the user's history for an id.
pub(crate) fn owned_transcript(child: u32, cli: &str, id: &str) -> Option<(TranscriptOwner, File)> {
    let pid = foreground_process_group_id(child)?;
    let born = birth(pid)?;
    let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    if exe.file_name()?.to_str()? != cli {
        return None;
    }
    let home = std::env::home_dir()?.canonicalize().ok()?;
    let (file, actual) = writable_transcript(pid, &home, cli, id)?;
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
