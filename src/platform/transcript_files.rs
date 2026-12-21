use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) fn matches(path: &Path, home: &Path, cli: &str, id: &str) -> bool {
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

pub(super) fn read_registration(registry: impl Read) -> Option<serde_json::Value> {
    serde_json::from_reader(std::io::BufReader::new(registry.take(65536))).ok()
}

pub(super) fn open_checked(path: &Path, uid: u32) -> Option<(File, fs::Metadata)> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != uid {
        return None;
    }
    Some((file, meta))
}

// A missing rollout has no fd to locate it. Inspect names only, never
// contents, once per conflict round and only for Codex panes without a verified fd.
pub(super) fn rollout_names(home: &Path) -> Option<Vec<String>> {
    let root = home.join(".codex/sessions");
    if fs::symlink_metadata(&root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Some(Vec::new());
    }
    if root.canonicalize().ok()? != root {
        return None;
    }
    let mut dirs = vec![root];
    for _ in 0..3 {
        let mut next = Vec::new();
        for dir in dirs {
            for entry in fs::read_dir(dir).ok()? {
                let entry = entry.ok()?;
                let kind = entry.file_type().ok()?;
                if kind.is_symlink() {
                    return None;
                }
                if kind.is_dir() {
                    next.push(entry.path());
                }
            }
        }
        dirs = next;
    }
    let mut names = Vec::new();
    for dir in dirs {
        for entry in fs::read_dir(dir).ok()? {
            let name = entry.ok()?.file_name().into_string().ok()?;
            if name.starts_with("rollout-") {
                names.push(name);
            }
        }
    }
    Some(names)
}

pub(super) fn resume_args(args: &[u8], cli: &str) -> bool {
    args.split(|b| *b == 0).skip(1).any(|arg| {
        let name = arg.split(|b| *b == b'=').next().unwrap_or_default();
        match cli {
            "codex" => matches!(arg, b"resume" | b"fork"),
            "claude" | "agy" => {
                matches!(name, b"--resume" | b"-r" | b"--continue" | b"-c")
                    || cli == "agy" && name == b"--conversation"
            }
            _ => false,
        }
    })
}
