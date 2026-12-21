//! Darwin process and vnode evidence. A file lock conflict alone cannot identify
//! an agy writer: XNU reports no owner PID for BSD flock locks.
use super::{foreground_process_group_id, process_bsdinfo};
use crate::platform::{
    transcript_files::{matches, open_checked, read_registration, rollout_names},
    TranscriptOwner,
};
use std::{
    ffi::{CStr, OsStr},
    fs::{self, File},
    io,
    mem::size_of,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

const UNVERIFIED: &str = "ownership_unverified";
const NO_RECORDS: &str = "awaiting_records";
type Snapshot = (TranscriptOwner, File, u64);

pub(crate) fn journal_peer(stream: &crate::ipc::LocalStream) -> Option<(u32, i32)> {
    let crate::ipc::LocalStream::UdSocket(socket) = stream;
    let fd = socket.inner().as_raw_fd();
    let (mut uid, mut gid, mut pid) = (0, 0, 0i32);
    let mut len = size_of::<i32>() as libc::socklen_t;
    // SAFETY: the socket and sized output variables are live for both queries.
    unsafe {
        if libc::getpeereid(fd, &mut uid, &mut gid) != 0
            || libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                std::ptr::from_mut(&mut pid).cast(),
                &mut len,
            ) != 0
        {
            return None;
        }
    }
    (len as usize == size_of::<i32>() && pid > 0).then_some((uid, pid))
}

pub(crate) fn journal_boot() -> Option<String> {
    let mut buf = [0u8; 37];
    let mut n = buf.len();
    // SAFETY: sysctl receives a bounded writable buffer and no replacement.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut n,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || n != buf.len() {
        return None;
    }
    Some(
        CStr::from_bytes_with_nul(&buf)
            .ok()?
            .to_str()
            .ok()?
            .to_owned(),
    )
}

#[derive(Debug, PartialEq)]
pub(crate) enum JournalProcess {
    Running,
    Stopped,
    Gone,
}

fn start(info: &libc::proc_bsdinfo) -> Option<u64> {
    info.pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)
}
pub(crate) fn journal_birth(pid: u32) -> Option<u64> {
    let info = process_bsdinfo(pid)?;
    // SAFETY: geteuid reads the current effective user identity.
    if info.pbi_pid != pid || info.pbi_uid != unsafe { libc::geteuid() } {
        return None;
    }
    start(&info)
}
pub(crate) fn journal_process(pid: u32, born: u64) -> Result<JournalProcess, &'static str> {
    let Some(info) = process_bsdinfo(pid) else {
        // SAFETY: signal zero only queries existence. Never infer exit from EPERM.
        if pid > 0
            && pid <= i32::MAX as u32
            && unsafe { libc::kill(pid as i32, 0) } < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return Ok(JournalProcess::Gone);
        }
        return Err(UNVERIFIED);
    };
    if start(&info).ok_or(UNVERIFIED)? != born || info.pbi_status == libc::SZOMB {
        Ok(JournalProcess::Gone)
    } else if info.pbi_status == libc::SSTOP {
        Ok(JournalProcess::Stopped)
    } else {
        Ok(JournalProcess::Running)
    }
}

fn open_regular(path: &Path) -> Option<(File, fs::Metadata)> {
    if path.canonicalize().ok()? != path {
        return None;
    }
    // SAFETY: geteuid takes no arguments.
    open_checked(path, unsafe { libc::geteuid() })
}

// Claude uses LC_ALL=C TZ=UTC ps -o lstart=, whose precision is seconds.
// Also require the registry inode to have been created during this process
// instance, so a reused PID in the same second cannot inherit an old claim.
fn marker(born: u64) -> Option<String> {
    let t = time::OffsetDateTime::from_unix_timestamp((born / 1_000_000).try_into().ok()?).ok()?;
    Some(format!(
        "{} {} {:2} {:02}:{:02}:{:02} {:04}",
        &t.weekday().to_string()[..3],
        &t.month().to_string()[..3],
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.year()
    ))
}
fn registration(home: &Path, pid: u32, born: u64) -> Option<serde_json::Value> {
    let (file, meta) = open_regular(&home.join(format!(".claude/sessions/{pid}.json")))?;
    let row = read_registration(file)?;
    let created = meta
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    (created.as_micros() >= u128::from(born)
        && row["pid"] == pid
        && row["procStart"] == marker(born)?)
    .then_some(row)
}
fn claude_path(home: &Path, pid: u32, born: u64, id: &str) -> Option<PathBuf> {
    let row = registration(home, pid, born)?;
    if row["sessionId"] != id || row["entrypoint"] != "cli" || row["kind"] != "interactive" {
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

// Darwin <sys/proc_info.h>: libc exposes vnode_info_path, but not the
// proc_fileinfo header that precedes it in vnode_fdinfowithpath.
#[repr(C)]
struct VnodeFd {
    open_flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard_flags: u32,
    vnode: libc::vnode_info_path,
}
impl VnodeFd {
    fn writable(&self) -> bool {
        // libproc returns fileglob FWRITE, not the open(2) access mode.
        self.open_flags & 2 != 0
    }
    fn key(&self) -> (u64, u64) {
        let stat = &self.vnode.vip_vi.vi_stat;
        (u64::from(stat.vst_dev), stat.vst_ino)
    }
    fn path(&self) -> Option<PathBuf> {
        let bytes = self.vnode.vip_path.as_flattened();
        let end = bytes.iter().position(|b| *b == 0)?;
        let bytes: Vec<u8> = bytes[..end].iter().map(|b| *b as u8).collect();
        Some(Path::new(OsStr::from_bytes(&bytes)).to_owned())
    }
}
fn vnode(pid: u32, fd: i32) -> io::Result<VnodeFd> {
    read_vnode(pid, fd, true)
}

// Competitors need only FWRITE and (device,inode). Darwin checks
// mac_vnode_check_fsgetpath for PROC_PIDFDVNODEPATHINFO, even when a
// caller can read the same descriptor via PROC_PIDFDVNODEINFO.
fn writer_vnode(pid: u32, fd: i32) -> io::Result<VnodeFd> {
    read_vnode(pid, fd, false)
}

fn read_vnode(pid: u32, fd: i32, with_path: bool) -> io::Result<VnodeFd> {
    const PROC_PIDFDVNODEINFO: i32 = 1;
    const PROC_PIDFDVNODEPATHINFO: i32 = 2;
    // vnode_fdinfo is exactly the prefix preceding vip_path.
    let (flavor, size) = if with_path {
        (PROC_PIDFDVNODEPATHINFO, size_of::<VnodeFd>() as i32)
    } else {
        (
            PROC_PIDFDVNODEINFO,
            std::mem::offset_of!(VnodeFd, vnode.vip_path) as i32,
        )
    };
    let mut out = std::mem::MaybeUninit::<VnodeFd>::zeroed();
    // SAFETY: fixed-size C record, initialized only on a full read.
    let n = unsafe { libc::proc_pidfdinfo(pid as i32, fd, flavor, out.as_mut_ptr().cast(), size) };
    if n <= 0 {
        return Err(io::Error::last_os_error());
    }
    if n != size {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: the kernel filled the requested record. The optional integer path array is zeroed.
    Ok(unsafe { out.assume_init() })
}

fn descriptors(pid: u32) -> io::Result<Vec<i32>> {
    const PROX_FDTYPE_VNODE: u32 = 1;
    let mut count = 64;
    loop {
        let mut fds = vec![
            libc::proc_fdinfo {
                proc_fd: -1,
                proc_fdtype: 0
            };
            count
        ];
        let bytes = std::mem::size_of_val(fds.as_slice()) as i32;
        // SAFETY: writable array sized in bytes. Retry if the table filled it.
        let n = unsafe {
            // A process with no descriptors also returns zero on success.
            *libc::__error() = 0;
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                bytes,
            )
        };
        if n <= 0 {
            let e = io::Error::last_os_error();
            if n == 0 && e.raw_os_error() == Some(0) {
                return Ok(Vec::new());
            }
            return Err(e);
        }
        if n < bytes && n % libc::PROC_PIDLISTFD_SIZE == 0 {
            fds.truncate((n / libc::PROC_PIDLISTFD_SIZE) as usize);
            return Ok(fds
                .into_iter()
                .filter(|f| f.proc_fdtype == PROX_FDTYPE_VNODE)
                .map(|f| f.proc_fd)
                .collect());
        }
        if count >= 1 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        count *= 2;
    }
}
fn writable_transcript(pid: u32, home: &Path, id: &str) -> Option<(File, fs::Metadata)> {
    for fd in descriptors(pid).ok()? {
        let Ok(first) = vnode(pid, fd) else { continue };
        if !first.writable() {
            continue;
        }
        let Some(path) = first.path() else { continue };
        if !matches(&path, home, "codex", id) {
            continue;
        }
        let (file, meta) = open_regular(&path)?;
        let again = vnode(pid, fd).ok()?;
        let actual = (meta.dev(), meta.ino());
        return (first.key() == actual
            && again.key() == actual
            && again.writable()
            && again.path()? == path)
            .then_some((file, meta));
    }
    None
}
pub(crate) fn owned_transcript(
    child: u32,
    cli: &str,
    id: &str,
    checks: &WriterChecks,
) -> Result<Snapshot, &'static str> {
    verify_owner(cli, id, checks, || {
        let pid = foreground_process_group_id(child)?;
        Some((pid, journal_birth(pid)?))
    })
}
pub(crate) fn resumed_transcript(
    child: u32,
    pid: u32,
    born: u64,
    cli: &str,
    id: &str,
    checks: &WriterChecks,
) -> Result<Snapshot, &'static str> {
    verify_owner(cli, id, checks, || {
        // SAFETY: getsid reads kernel state without changing the session.
        let (shell, job) = unsafe { (libc::getsid(child as i32), libc::getsid(pid as i32)) };
        (shell > 0
            && job == shell
            && journal_birth(pid) == Some(born)
            && journal_process(pid, born).ok()? == JournalProcess::Running)
            .then_some((pid, born))
    })
}
fn verify_owner(
    cli: &str,
    id: &str,
    checks: &WriterChecks,
    mut observe: impl FnMut() -> Option<(u32, u64)>,
) -> Result<Snapshot, &'static str> {
    let home = std::env::home_dir()
        .and_then(|p| p.canonicalize().ok())
        .ok_or(UNVERIFIED)?;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err(UNVERIFIED);
    }
    let (pid, born) = observe().ok_or(UNVERIFIED)?;
    let source = match cli {
        "codex" => writable_transcript(pid, &home, id).ok_or_else(|| {
            let suffix = format!("-{id}.jsonl");
            if checks
                .names
                .get_or_init(|| rollout_names(&home))
                .as_ref()
                .is_some_and(|names| !names.iter().any(|n| n.ends_with(&suffix)))
            {
                NO_RECORDS
            } else {
                UNVERIFIED
            }
        }),
        "claude" => {
            let path = claude_path(&home, pid, born, id).ok_or(UNVERIFIED)?;
            let result = open_regular(&path).ok_or_else(|| match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => NO_RECORDS,
                _ => UNVERIFIED,
            });
            if claude_path(&home, pid, born, id).as_ref() != Some(&path) {
                return Err(UNVERIFIED);
            }
            result
        }
        _ => return Err(UNVERIFIED),
    };
    if observe() != Some((pid, born)) {
        return Err(UNVERIFIED);
    }
    let (file, meta) = source?;
    Ok((
        TranscriptOwner {
            pid,
            born,
            since: born / 1_000_000,
            device: meta.dev(),
            inode: meta.ino(),
        },
        file,
        meta.len(),
    ))
}

fn user_pids() -> Option<Vec<u32>> {
    const PROC_UID_ONLY: u32 = 4;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    let mut count = 1024;
    while count <= 1 << 20 {
        let mut pids = vec![0u32; count];
        let bytes = std::mem::size_of_val(pids.as_slice()) as i32;
        // SAFETY: the process list is a bounded array of 32-bit PID values.
        let n = unsafe { libc::proc_listpids(PROC_UID_ONLY, uid, pids.as_mut_ptr().cast(), bytes) };
        if n <= 0 || n % 4 != 0 {
            return None;
        }
        if n < bytes {
            pids.truncate(n as usize / 4);
            return pids.contains(&std::process::id()).then_some(pids);
        }
        count *= 2;
    }
    None
}

type FileKey = (u64, u64);
#[derive(Default)]
struct Writers {
    by_file: std::collections::HashMap<FileKey, Vec<(u32, i32)>>,
    protected_vnodes: bool,
}

impl Writers {
    fn scan(
        &mut self,
        pid: u32,
        fds: &[i32],
        mut query: impl FnMut(i32) -> io::Result<VnodeFd>,
    ) -> Option<()> {
        let mut control = None;
        let mut denied = Vec::new();
        for &fd in fds {
            let result = query(fd);
            if result.is_ok() {
                control = Some(fd);
            }
            match writer_evidence(result) {
                Ok(Some(key)) => self.by_file.entry(key).or_default().push((pid, fd)),
                Ok(None) => (),
                Err(e) if e.raw_os_error() == Some(libc::EPERM) => denied.push(fd),
                Err(_) => return None,
            }
        }
        if denied.is_empty() {
            return Some(());
        }
        // XNU proc_pidfdinfo checks the process and flavor before looking up
        // the fd. With PROC_PIDFDVNODEINFO the remaining permission check
        // is vn_stat against the calling credentials, independent of the
        // descriptor holder. Bracket retries with a successful query on
        // the same process instance. Never exempt an entire process.
        let born = journal_birth(pid)?;
        let control = control?;
        query(control).ok()?;
        for fd in denied {
            match writer_evidence(query(fd)) {
                Ok(Some(key)) => self.by_file.entry(key).or_default().push((pid, fd)),
                Ok(None) => (),
                Err(e) if e.raw_os_error() == Some(libc::EPERM) => self.protected_vnodes = true,
                Err(_) => return None,
            }
        }
        query(control).ok()?;
        (journal_birth(pid) == Some(born)).then_some(())
    }

    fn covers(&self, key: FileKey) -> bool {
        if !self.protected_vnodes {
            return true;
        }
        // Rule out a protected vnode only after the same metadata query
        // succeeds on our pinned rollout in this poll.
        let pid = std::process::id();
        descriptors(pid).is_ok_and(|fds| {
            fds.into_iter()
                .any(|fd| writer_vnode(pid, fd).is_ok_and(|v| v.key() == key))
        })
    }
}

// Only disappearance proves a failed probe no longer identifies a writer.
// A caller must resolve permission errors separately or reject the snapshot.
fn writer_evidence(result: io::Result<VnodeFd>) -> io::Result<Option<(u64, u64)>> {
    match result {
        Ok(v) => Ok(v.writable().then(|| v.key())),
        Err(e) if matches!(e.raw_os_error(), Some(libc::EBADF | libc::ESRCH)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn writer_index() -> Option<Writers> {
    let mut index = Writers::default();
    for pid in user_pids()? {
        let fds = match descriptors(pid) {
            Ok(fds) => fds,
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => continue,
            Err(_) => return None,
        };
        index.scan(pid, &fds, |fd| writer_vnode(pid, fd))?;
    }
    Some(index)
}

#[derive(Default)]
pub(crate) struct WriterChecks {
    names: Arc<OnceLock<Option<Vec<String>>>>,
    writers: OnceLock<Option<Writers>>,
}
impl WriterChecks {
    pub(crate) fn fresh_poll(&self) -> Self {
        Self {
            names: self.names.clone(),
            ..Self::default()
        }
    }
    pub(crate) fn verify(
        &self,
        cli: &str,
        id: &str,
        owner: TranscriptOwner,
    ) -> Result<(), &'static str> {
        const FAILED: &str = "writer_check_failed";
        // Exit drains a pinned descriptor after the original writer is gone.
        // A successor with the same PID must still count as a competitor.
        match cli {
            "codex" => {
                let key = (owner.device, owner.inode);
                let writers = self
                    .writers
                    .get_or_init(writer_index)
                    .as_ref()
                    .ok_or(FAILED)?;
                if !writers.covers(key) {
                    return Err(FAILED);
                }
                for &(pid, fd) in writers.by_file.get(&key).into_iter().flatten() {
                    if pid == owner.pid && journal_birth(pid) == Some(owner.born) {
                        continue;
                    }
                    if writer_evidence(writer_vnode(pid, fd)).map_err(|_| FAILED)? == Some(key) {
                        return Err("writer_conflict");
                    }
                }
            }
            "claude" => {
                let home = std::env::home_dir()
                    .and_then(|p| p.canonicalize().ok())
                    .ok_or(FAILED)?;
                for entry in fs::read_dir(home.join(".claude/sessions")).map_err(|_| FAILED)? {
                    let path = entry.map_err(|_| FAILED)?.path();
                    if path.extension() != Some(OsStr::new("json")) {
                        continue;
                    }
                    let Some(pid) = path
                        .file_stem()
                        .and_then(|n| n.to_str()?.parse::<u32>().ok())
                    else {
                        continue;
                    };
                    // A malformed or stale marker can never authorize a read.
                    // A live competing claim still blocks the exit drain until
                    // it can be ruled out, including print-mode writers.
                    let Some(row) =
                        open_regular(&path).and_then(|(file, _)| read_registration(file))
                    else {
                        continue;
                    };
                    if row["sessionId"] != id {
                        continue;
                    }
                    match journal_birth(pid) {
                        Some(born) if (pid, born) == (owner.pid, owner.born) => continue,
                        Some(born) if registration(&home, pid, born).is_some() => {
                            return Err("writer_conflict")
                        }
                        None if journal_process(pid, 0) == Ok(JournalProcess::Gone) => continue,
                        _ => return Err(FAILED),
                    }
                }
            }
            _ => return Err(UNVERIFIED),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
