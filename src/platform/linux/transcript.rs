pub(super) mod agy_help;

use super::foreground_process_group_id;
use crate::platform::{AgyHelp, TranscriptOwner, AGY_HELP};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Debug, PartialEq)]
pub(crate) enum JournalProcess {
    Running,
    Stopped,
    Gone,
}

fn process_stat(pid: u32) -> std::io::Result<(u64, u8)> {
    let stat = fs::read(format!("/proc/{pid}/stat"))?;
    // comm may contain spaces, parentheses or non-UTF-8 bytes.
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let end = stat.iter().rposition(|b| *b == b')').ok_or_else(invalid)?;
    let tail = std::str::from_utf8(&stat[end + 1..]).map_err(|_| invalid())?;
    let mut fields = tail.split_ascii_whitespace();
    let state = fields
        .next()
        .and_then(|v| v.as_bytes().first())
        .copied()
        .ok_or_else(invalid)?;
    let ticks = fields
        .nth(18)
        .and_then(|v| v.parse().ok())
        .ok_or_else(invalid)?;
    Ok((ticks, state))
}

pub(crate) fn birth(pid: u32) -> Option<u64> {
    process_stat(pid).ok().map(|v| v.0)
}

pub(crate) fn journal_process(pid: u32, start: u64) -> Result<JournalProcess, &'static str> {
    match process_stat(pid) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(JournalProcess::Gone),
        Err(_) => Err(UNVERIFIED),
        Ok((born, state)) if born != start || matches!(state, b'Z' | b'X' | b'x') => {
            Ok(JournalProcess::Gone)
        }
        Ok((_, b'T' | b't')) => Ok(JournalProcess::Stopped),
        Ok(_) => Ok(JournalProcess::Running),
    }
}

pub(crate) fn journal_resume(pid: u32, cli: &str) -> Option<bool> {
    let args = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if args.is_empty() {
        return None;
    }
    Some(resume_args(&args, cli))
}

fn resume_args(args: &[u8], cli: &str) -> bool {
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

#[test]
fn journal_resume_requires_native_session() {
    for (cli, args) in [
        ("claude", "claude\0--resume\0old"),
        ("codex", "codex\0resume\0old"),
        ("agy", "agy\0--conversation=old"),
        ("agy", "agy\0-c"),
    ] {
        assert!(resume_args(args.as_bytes(), cli));
        assert!(!resume_args(b"cli\0--model\0new", cli));
    }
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

fn read_registration(registry: impl Read) -> Option<serde_json::Value> {
    serde_json::from_reader(std::io::BufReader::new(registry.take(65536))).ok()
}

// Claude closes the transcript between writes. Its interactive session
// registry binds the foreground PID and kernel start ticks to the session.
fn claude_path(home: &Path, pid: u32, born: u64, id: &str) -> Option<PathBuf> {
    let path = home.join(format!(".claude/sessions/{pid}.json"));
    let (registry, _) = open_regular(&path)?;
    let row = read_registration(registry)?;
    if row["pid"] != pid
        || row["procStart"].as_str()?.parse::<u64>().ok()? != born
        || row["sessionId"] != id
        || row["entrypoint"] != "cli"
        || row["kind"] != "interactive"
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
    open_checked(path, fs::metadata("/proc/self").ok()?.uid())
}

fn open_checked(path: &Path, uid: u32) -> Option<(File, fs::Metadata)> {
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

fn descriptor_inode(info: &str) -> Option<u64> {
    info.lines()
        .find_map(|line| line.strip_prefix("ino:"))?
        .trim()
        .parse()
        .ok()
}

fn writable(info: &str) -> bool {
    info.lines()
        .find_map(|s| s.strip_prefix("flags:"))
        .and_then(|s| i32::from_str_radix(s.trim(), 8).ok())
        .is_some_and(|flags| matches!(flags & libc::O_ACCMODE, libc::O_WRONLY | libc::O_RDWR))
}

// The presence lock identifies the conversation. Exclude only modes
// where local transcript records do not represent one interactive TUI.
impl AgyHelp {
    fn interactive_agy(&self, args: &[u8]) -> bool {
        let Some(raw) = args.strip_suffix(&[0]) else {
            return false;
        };
        let mut args = raw.split(|b| *b == 0);
        if args.next().is_none_or(|s| s.is_empty()) {
            return false;
        }
        self.commands
            .read()
            .is_ok_and(|commands| interactive_args(args, &commands))
    }
}

fn interactive_args<'a>(
    args: impl Iterator<Item = &'a [u8]>,
    commands: &std::collections::BTreeSet<String>,
) -> bool {
    let command = |word: &[u8]| std::str::from_utf8(word).is_ok_and(|s| commands.contains(s));
    // Go can consume a literal -- as the preceding option's value.
    // Keep checking both modes and subcommands through the end of argv.
    for arg in args {
        // Do not infer flag arity. An unknown option may take a value
        // before a command, and a command-like value is ambiguous too.
        if command(arg) {
            return false;
        }
        let Some(flag) = arg.strip_prefix(b"--").or_else(|| arg.strip_prefix(b"-")) else {
            continue;
        };
        let mut parts = flag.splitn(2, |b| *b == b'=');
        let name = parts.next().unwrap_or_default();
        let value = parts.next();
        if value.is_some_and(command) {
            return false;
        }
        match name {
            b"p" | b"print" | b"prompt" => return false,
            b"hub" | b"remote-agent"
                if !matches!(
                    value,
                    Some(b"0" | b"f" | b"F" | b"false" | b"False" | b"FALSE")
                ) =>
            {
                return false
            }
            _ => {}
        }
    }
    true
}

fn owns_lock(info: &str, pid: u32) -> bool {
    writable(info) && info.lines().any(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        matches!(fields.as_slice(), ["lock:", _, "FLOCK", "ADVISORY", "WRITE", owner, _, "0", "EOF"]
                if owner.parse::<u32>() == Ok(pid))
    })
}

fn agy_path(help: &AgyHelp, home: &Path, pid: u32, id: &str) -> Result<PathBuf, &'static str> {
    let path = locked_agy_path(home, pid, id).ok_or(UNVERIFIED)?;
    let refreshed = help.refresh(home, pid).ok_or("agy_help_unavailable")?;
    if refreshed && locked_agy_path(home, pid, id).as_ref() != Some(&path) {
        return Err(UNVERIFIED);
    }
    let args = fs::read(format!("/proc/{pid}/cmdline")).map_err(|_| UNVERIFIED)?;
    if !help.interactive_agy(&args) {
        return Err("agy_launch_excluded");
    }
    Ok(path)
}

fn locked_agy_path(home: &Path, pid: u32, id: &str) -> Option<PathBuf> {
    let root = home.join(".gemini/antigravity-cli");
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let lock = root.join(format!("presence/{id}.lock"));
    for entry in fs::read_dir(dir.join("fd")).ok()?.take(1024).flatten() {
        if fs::read_link(entry.path()).ok().as_ref() != Some(&lock) {
            continue;
        }
        let info = fs::read_to_string(dir.join("fdinfo").join(entry.file_name())).ok()?;
        if owns_lock(&info, pid) {
            return Some(root.join(format!(
                "brain/{id}/.system_generated/logs/transcript.jsonl"
            )));
        }
    }
    None
}

const UNVERIFIED: &str = "ownership_unverified";
const NO_RECORDS: &str = "awaiting_records";

pub(crate) fn owned_transcript(
    child: u32,
    cli: &str,
    id: &str,
    checks: &WriterChecks,
) -> Result<(TranscriptOwner, File, u64), &'static str> {
    let home = std::env::home_dir()
        .and_then(|path| path.canonicalize().ok())
        .ok_or(UNVERIFIED)?;
    verify_owner(&AGY_HELP, &home, cli, id, checks, || {
        let pid = foreground_process_group_id(child)?;
        Some((pid, birth(pid)?))
    })
}

// Only for a process already bound while in the foreground. A resumed
// background job must still share the shell's session and pass the same
// native registry, file and writer checks as a foreground job.
pub(crate) fn resumed_transcript(
    child: u32,
    pid: u32,
    start: u64,
    cli: &str,
    id: &str,
    checks: &WriterChecks,
) -> Result<(TranscriptOwner, File, u64), &'static str> {
    let home = std::env::home_dir()
        .and_then(|p| p.canonicalize().ok())
        .ok_or(UNVERIFIED)?;
    verify_owner(&AGY_HELP, &home, cli, id, checks, || {
        // SAFETY: getsid only queries kernel state for these process IDs.
        let (shell, job) = unsafe { (libc::getsid(child as i32), libc::getsid(pid as i32)) };
        (shell > 0 && job == shell && journal_process(pid, start).ok()? == JournalProcess::Running)
            .then_some((pid, start))
    })
}

fn open_session(path: &Path) -> Result<(File, fs::Metadata), &'static str> {
    open_regular(path).ok_or_else(|| match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => NO_RECORDS,
        _ => UNVERIFIED,
    })
}

fn verify_owner(
    help: &AgyHelp,
    home: &Path,
    cli: &str,
    id: &str,
    checks: &WriterChecks,
    mut observe: impl FnMut() -> Option<(u32, u64)>,
) -> Result<(TranscriptOwner, File, u64), &'static str> {
    let (pid, born) = observe().ok_or(UNVERIFIED)?;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err(UNVERIFIED);
    }
    // Only Codex keeps the transcript itself open across writes. The absence
    // check can explain a missing descriptor but can never authorize a read.
    let source = match cli {
        "codex" => writable_transcript(pid, home, cli, id).ok_or_else(|| {
            if checks.rollout_absent(home, id) {
                NO_RECORDS
            } else {
                UNVERIFIED
            }
        }),
        "claude" => open_session(&claude_path(home, pid, born, id).ok_or(UNVERIFIED)?),
        "agy" => open_session(&agy_path(help, home, pid, id)?),
        _ => return Err(UNVERIFIED),
    };
    let (current_pid, current_born) = observe().ok_or(UNVERIFIED)?;
    if current_born != born || current_pid != pid {
        return Err(UNVERIFIED);
    }
    let (file, actual) = source?;
    let boot = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|stat| {
            stat.lines()
                .find_map(|l| l.strip_prefix("btime "))?
                .parse::<u64>()
                .ok()
        })
        .ok_or(UNVERIFIED)?;
    // SAFETY: sysconf reads a constant and takes no pointers.
    let ticks =
        u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).map_err(|_| UNVERIFIED)?;
    Ok((
        TranscriptOwner {
            pid,
            born,
            since: boot + born.checked_div(ticks).ok_or(UNVERIFIED)?,
            device: actual.dev(),
            inode: actual.ino(),
        },
        file,
        // Captured when the fd was opened, before the second observation
        // of the foreground process. Later appends have no such proof.
        actual.len(),
    ))
}

fn same_file(actual: (u64, u64), target: (u64, u64)) -> bool {
    actual.0 == target.0 && actual.1 == target.1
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
        if !writable(&info) {
            continue;
        }
        return open_descriptor(&path, &entry.path(), &info);
    }
    None
}

fn open_descriptor(path: &Path, descriptor: &Path, info: &str) -> Option<(File, fs::Metadata)> {
    let target = fs::metadata(path).ok()?;
    if !target.is_file() || path.canonicalize().ok()? != path {
        return None;
    }
    let file = File::open(descriptor).ok()?;
    let actual = file.metadata().ok()?;
    if descriptor_inode(info)? != actual.ino()
        || !same_file((actual.dev(), actual.ino()), (target.dev(), target.ino()))
    {
        return None;
    }
    Some((file, actual))
}

// One lazy snapshot per source per poll, shared by live and retiring workers.
// Keep all claimants, including the first caller, so every pane can exclude
// only its own process instance. Pane-specific ownership is checked separately.
type DescriptorIndex = HashMap<(u64, u64), Vec<(u32, PathBuf)>>;
type ClaudeIndex = HashMap<String, Vec<(u32, u64, PathBuf)>>;

#[derive(Default)]
pub(crate) struct WriterChecks {
    descriptors: OnceLock<Option<DescriptorIndex>>,
    rollout_names: Arc<OnceLock<Option<Vec<String>>>>,
    claude: OnceLock<Option<ClaudeIndex>>,
}

impl WriterChecks {
    // Only the missing-file diagnostic can use names from an earlier tick.
    // Neither writer index may outlive the poll that collected it.
    pub(crate) fn fresh_poll(&self) -> Self {
        Self {
            rollout_names: self.rollout_names.clone(),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn shares_inventory(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.rollout_names, &other.rollout_names)
    }

    pub(crate) fn verify(
        &self,
        cli: &str,
        id: &str,
        owner: TranscriptOwner,
    ) -> Result<(), &'static str> {
        self.verify_in(cli, id, owner, std::env::home_dir)
    }

    fn verify_in(
        &self,
        cli: &str,
        id: &str,
        owner: TranscriptOwner,
        home: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<(), &'static str> {
        let other = match cli {
            "agy" => home().and_then(|home| {
                let path = home
                    .canonicalize()
                    .ok()?
                    .join(format!(".gemini/antigravity-cli/presence/{id}.lock"));
                let (_lock, meta) = open_regular(&path)?;
                self.other_writer(
                    TranscriptOwner {
                        device: meta.dev(),
                        inode: meta.ino(),
                        ..owner
                    },
                    true,
                )
            }),
            "claude" => self
                .claude
                .get_or_init(|| claude_index(&home()?))
                .as_ref()
                .and_then(|sessions| {
                    let Some(claims) = sessions.get(id) else {
                        return Some(false);
                    };
                    for (pid, start, path) in claims {
                        if (*pid, *start) == (owner.pid, owner.born) {
                            continue;
                        }
                        // A TUI can switch sessions between indexing and lookup.
                        let Some(current) = claude_registration(path, *pid) else {
                            continue;
                        };
                        if current.session == id {
                            // Print sessions can write the same file. Never use
                            // the interactive reader admission rule here.
                            // Malformed claims fail closed only for this session.
                            current.kind.as_deref().filter(|k| !k.trim().is_empty())?;
                            return Some(true);
                        }
                    }
                    Some(false)
                }),
            "codex" => self.other_writer(owner, false),
            _ => None,
        };
        match other {
            Some(false) => Ok(()),
            Some(true) => Err("writer_conflict"),
            None => Err("writer_check_failed"),
        }
    }

    fn rollout_absent(&self, home: &Path, id: &str) -> bool {
        let suffix = format!("-{id}.jsonl");
        self.rollout_names
            .get_or_init(|| rollout_names(home))
            .as_ref()
            .is_some_and(|names| !names.iter().any(|name| name.ends_with(&suffix)))
    }

    fn other_writer(&self, owner: TranscriptOwner, presence_lock: bool) -> Option<bool> {
        let index = self.descriptors.get_or_init(descriptor_index).as_ref()?;
        let Some(entries) = index.get(&(owner.device, owner.inode)) else {
            return Some(false);
        };
        for (pid, fd) in entries {
            if *pid == owner.pid && birth(*pid) == Some(owner.born) {
                continue;
            }
            // Check fork state before reading fdinfo. If exec already ran,
            // the inherited close-on-exec descriptors will have disappeared.
            if inherited_before_exec(*pid, fd, owner, entries) {
                continue;
            }
            let info_path = PathBuf::from(format!("/proc/{pid}/fdinfo")).join(fd.file_name()?);
            let info = match fs::read_to_string(info_path) {
                Ok(info) => info,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            if competing_descriptor(&info, fd, owner)? && (!presence_lock || owns_lock(&info, *pid))
            {
                return Some(true);
            }
        }
        Some(false)
    }
}

// fdinfo ties the access flags to the inode in the same observation.
// Check the device and inode again in case the slot changed since then.
fn competing_descriptor(info: &str, fd: &Path, owner: TranscriptOwner) -> Option<bool> {
    if !writable(info) || descriptor_inode(info)? != owner.inode {
        return Some(false);
    }
    match fs::metadata(fd) {
        Ok(meta) => Some(same_file(
            (meta.dev(), meta.ino()),
            (owner.device, owner.inode),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

// Linux include/linux/sched.h. /proc/PID/stat fields 4 and 9 follow
// the parenthesized comm and the state. A child that execs loses this flag.
fn fork_parent(stat: &str) -> Option<u32> {
    const PF_FORKNOEXEC: u32 = 0x40;
    let mut fields = stat.rsplit_once(") ")?.1.split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let flags = fields.nth(4)?.parse::<u32>().ok()?;
    (flags & PF_FORKNOEXEC != 0).then_some(parent)
}

fn inherited_before_exec(
    pid: u32,
    fd: &Path,
    owner: TranscriptOwner,
    entries: &[(u32, PathBuf)],
) -> bool {
    // Only the same slot on this inode in the verified parent qualifies.
    entries
        .iter()
        .any(|(p, path)| *p == owner.pid && path.file_name() == fd.file_name())
        && fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .as_deref()
            .and_then(fork_parent)
            == Some(owner.pid)
        && birth(owner.pid) == Some(owner.born)
}

// A missing rollout has no fd to locate it. Inspect names only, never
// contents, once per conflict round and only for Codex panes without a verified fd.
fn rollout_names(home: &Path) -> Option<Vec<String>> {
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

fn descriptor_index() -> Option<DescriptorIndex> {
    let mut index = DescriptorIndex::new();
    for proc in fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = proc.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // Other users' or non-dumpable processes can hide their descriptors.
        let Ok(fds) = fs::read_dir(proc.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(meta) = fs::metadata(fd.path()) else {
                continue;
            };
            if meta.is_file() {
                index
                    .entry((meta.dev(), meta.ino()))
                    .or_default()
                    .push((pid, fd.path()));
            }
        }
    }
    Some(index)
}

fn claude_index(home: &Path) -> Option<ClaudeIndex> {
    // Match owned_transcript even when HOME itself is an alias. Keep the
    // registry directory and each file subject to open_regular's checks.
    let home = home.canonicalize().ok()?;
    let mut sessions = ClaudeIndex::new();
    for entry in fs::read_dir(home.join(".claude/sessions")).ok()?.flatten() {
        let path = entry.path();
        if path.extension() != Some(std::ffi::OsStr::new("json")) {
            continue;
        }
        let Some(pid) = path
            .file_stem()
            .and_then(|v| v.to_str()?.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some(row) = claude_registration(&path, pid) {
            sessions
                .entry(row.session)
                .or_default()
                .push((pid, row.start, path));
        }
    }
    Some(sessions)
}

struct ClaudeRegistration {
    start: u64,
    session: String,
    kind: Option<String>,
}

fn claude_registration(path: &Path, pid: u32) -> Option<ClaudeRegistration> {
    let start = birth(pid)?;
    let (registry, _) = open_regular(path)?;
    let row = read_registration(registry)?;
    if row["pid"] != pid || row["procStart"].as_str()?.parse::<u64>().ok()? != start {
        return None;
    }
    Some(ClaudeRegistration {
        start,
        session: row["sessionId"].as_str()?.to_owned(),
        kind: row["kind"].as_str().map(str::to_owned),
    })
}

#[cfg(test)]
mod ownership_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn interactive_agy(args: &[u8]) -> bool {
        AgyHelp::default().interactive_agy(args)
    }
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
    fn agy_go_flags_distinguish_modes_values_and_subcommands() {
        let interactive =
            |args: &str| interactive_agy(format!("agy\0{}\0", args.replace(' ', "\0")).as_bytes());
        for prefix in ["-", "--"] {
            for name in ["p", "print", "prompt", "hub", "remote-agent"] {
                for suffix in ["", "=true", "=1", "=T"] {
                    let arg = format!("{prefix}{name}{suffix}");
                    assert!(!interactive(&arg), "{arg}");
                }
            }
            for name in ["hub", "remote-agent"] {
                for value in ["0", "f", "F", "false", "False", "FALSE"] {
                    let arg = format!("{prefix}{name}={value}");
                    assert!(interactive(&arg), "{arg}");
                }
            }
            for name in [
                "model",
                "unknown",
                "future-option",
                "i",
                "prompt-interactive",
            ] {
                assert!(!interactive(&format!("{prefix}{name} acp")), "{name}");
                assert!(!interactive(&format!("{prefix}{name}=acp")), "{name}");
                assert!(
                    !interactive(&format!("{prefix}{name} value agentview")),
                    "{name}"
                );
            }
            for name in ["i", "prompt-interactive", "r", "resume", "conversation"] {
                assert!(interactive(&format!("{prefix}{name} sample")), "{name}");
                assert!(interactive(&format!("{prefix}{name}=sample")), "{name}");
            }
        }
        for sub in [
            "acp",
            "agent",
            "agents",
            "agentview",
            "changelog",
            "conversations",
            "help",
            "install",
            "login",
            "logout",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "server",
            "update",
            "usage",
        ] {
            assert!(
                !interactive(&format!("--dangerously-skip-permissions {sub}")),
                "{sub}"
            );
            assert!(!interactive(&format!("-- future {sub}")), "{sub}");
            assert!(!interactive(&format!("--new-option value {sub}")), "{sub}");
            assert!(!interactive(&format!("--new-option={sub}")), "{sub}");
        }
        assert!(!interactive("--model x ordinary acp"));
        assert!(!interactive(
            "--unknown=value --prompt-interactive agentview"
        ));
        assert!(!interactive("--unknown acp"));
        assert!(!interactive("--unknown value -print=sample"));
        assert!(interactive("--remote-control --server --model acp-plus"));
        assert!(interactive("--unknown=value ordinary"));
        assert!(!interactive("-- --print"));
        assert!(!interactive("-- --print agentview"));
        assert!(!interactive("--model x --hub=True"));
    }

    #[test]
    fn agy_ambiguous_values_cannot_hide_launch_modes() {
        let interactive =
            |args: &str| interactive_agy(format!("agy\0{}\0", args.replace(' ', "\0")).as_bytes());
        for prefix in ["-", "--"] {
            for value in ["0", "f", "F", "false", "False", "FALSE"] {
                // Go boolean flags only consume a value after '='.
                for mode in ["hub", "remote-agent"] {
                    let arg = format!("{prefix}{mode} {value}");
                    assert!(!interactive(&arg), "{arg}");
                }
                // Print aliases take a string, even when it looks boolean.
                for mode in ["p", "print", "prompt"] {
                    let arg = format!("{prefix}{mode}={value}");
                    assert!(!interactive(&arg), "{arg}");
                }
            }
        }
        // An option value can itself look like a flag. Never consume or
        // skip the next word on that basis, even for interactive prompts.
        for arg in [
            "--model --conversation acp",
            "-i -p",
            "--future -x agentview",
        ] {
            assert!(!interactive(arg), "{arg}");
        }
        assert!(interactive("-i -ordinary"));
        assert!(interactive("--remote-control"));
        assert!(interactive("--remote-control=true"));
        assert!(!interactive("remote-control"));
    }

    #[test]
    fn agy_double_dash_cannot_hide_noninteractive_modes() {
        let interactive =
            |args: &str| interactive_agy(format!("agy\0{}\0", args.replace(' ', "\0")).as_bytes());
        for arg in [
            "--log-file -- --print hello",
            "-i -- --remote-agent",
            "--model -- -p x",
            "-- --print",
            "-- -- --hub=true",
            "-i help",
            "--project server",
            "--add-dir plugins",
        ] {
            assert!(!interactive(arg), "{arg}");
        }
        for prefix in ["-", "--"] {
            for mode in ["p", "print", "prompt", "hub", "remote-agent"] {
                for suffix in ["", "=true"] {
                    let arg = format!("--future -- {prefix}{mode}{suffix}");
                    assert!(!interactive(&arg), "{arg}");
                }
            }
        }
        assert!(interactive("-- --hub=false --remote-agent=0"));
        assert!(interactive("-- --remote-control -i ordinary"));
    }

    #[test]
    fn agy_mode_must_be_a_verified_interactive_launch() {
        for argv in [
            b"agy\0".as_slice(),
            b"agy\0--model\0sample\0--settings\0{}\0--conversation\0main\0",
            b"agy\0--dangerously-skip-permissions\0--conversation=main\0",
            b"agy\0--unknown\0sample\0--other=value\0--settings={}\0--model=abc\0",
            b"agy\0-i\0sample\0--remote-control\0--print-timeout=3\0",
            b"agy\0--hub=false\0--remote-agent=0\0--\0ordinary\0",
        ] {
            assert!(interactive_agy(argv), "{argv:?}");
        }
        for argv in [
            b"agy\0-p\0sample\0".as_slice(),
            b"agy\0--unknown\0--prompt=sample\0",
            b"agy\0--print\0sample\0",
            b"agy\0--model=abc\0--print=sample\0",
            b"agy",
            b"agy\0--hub\0",
            b"agy\0--remote-agent=true\0",
            b"agy\0acp\0",
            b"agy\0agentview\0",
            b"\0",
        ] {
            assert!(!interactive_agy(argv), "{argv:?}");
        }
    }

    #[test]
    fn claude_registration_buffers_small_reads() {
        struct Counted {
            bytes: std::io::Cursor<Vec<u8>>,
            calls: usize,
        }
        impl Read for Counted {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.calls += 1;
                self.bytes.read(buf)
            }
        }
        let mut input = Counted {
            bytes: std::io::Cursor::new(format!("{:<692}", "{}").into_bytes()),
            calls: 0,
        };
        assert!(read_registration(&mut input).is_some());
        assert_eq!(input.calls, 2); // one payload read and EOF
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
        let record = serde_json::json!({
            "pid":42,"procStart":"17","sessionId":"main","kind":"interactive",
            "entrypoint":"cli","version":"99.0.0","cwd":"/example/sample"
        });
        fs::write(&path, record.to_string()).unwrap();
        assert_eq!(
            claude_path(&home, 42, 17, "main").unwrap(),
            home.join(".claude/projects/-example-sample/main.jsonl")
        );
        assert!(claude_path(&home, 42, 18, "main").is_none());
        assert!(claude_path(&home, 42, 17, "other").is_none());
        for (field, value) in [
            ("pid", serde_json::json!(43)),
            ("entrypoint", serde_json::json!("sdk-cli")),
            ("kind", serde_json::json!("other")),
            ("cwd", serde_json::json!("relative")),
        ] {
            let mut bad = record.clone();
            bad[field] = value;
            fs::write(&path, bad.to_string()).unwrap();
            assert!(claude_path(&home, 42, 17, "main").is_none(), "{field}");
        }
        fs::write(&path, record.to_string()).unwrap();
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
