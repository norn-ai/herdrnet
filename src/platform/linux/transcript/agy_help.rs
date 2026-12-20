//! Refresh the exclusions on a blocking transcript worker, never during
//! agent.events.info. The pane supplies no executable, environment or options.
use crate::platform::with_agy_subcommands;
use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;

const LIMIT: u64 = 64 * 1024;
const RETRY: Duration = Duration::from_secs(2);

#[derive(PartialEq, Eq)]
struct Stamp(u64, u64, i64, i64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some(Stamp(m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

struct Sample {
    launcher: Stamp,
    foreground: Stamp,
    retry_at: Option<Instant>,
}

type Samples = Mutex<VecDeque<Sample>>;

fn launcher(home: &Path) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dir = std::iter::once(home.join(".local/bin")).chain(std::env::split_paths(&path));
    dir.filter(|p| p.is_absolute())
        .map(|p| p.join("agy"))
        .find(|p| p.is_file())
}

/// True when a subprocess ran and the presence lock needs a fresh check.
pub(super) fn refresh(home: &Path, pid: u32) -> Option<bool> {
    #[cfg(not(test))]
    {
        static SAMPLES: Samples = Mutex::new(VecDeque::new());
        refresh_cache(home, pid, &SAMPLES)
    }
    #[cfg(test)]
    {
        // Keep cache hits scoped to the matching test command set.
        thread_local! { static SAMPLES: Samples = const { Mutex::new(VecDeque::new()) }; }
        SAMPLES.with(|samples| refresh_cache(home, pid, samples))
    }
}

fn refresh_cache(home: &Path, pid: u32, cache: &Samples) -> Option<bool> {
    let path = launcher(home)?;
    let launcher = stamp(&path)?;
    // File identity invalidates cached help after an update. No executable
    // name, digest or version is used to authorize the transcript.
    let foreground = stamp(Path::new(&format!("/proc/{pid}/exe")))?;
    let mut samples = cache.lock().ok()?;
    if let Some(i) = samples
        .iter()
        .position(|s| s.launcher == launcher && s.foreground == foreground)
    {
        match samples[i].retry_at {
            None => return Some(false),
            Some(at) if Instant::now() < at => return None,
            _ => {
                samples.remove(i);
            }
        }
    }
    let result = query(&path).and_then(|commands| {
        with_agy_subcommands(|known| {
            let mut known = known.write().ok()?;
            if known.union(&commands).count() > 256 {
                return None;
            }
            known.extend(commands);
            Some(true)
        })
    });
    if samples.len() == 16 {
        samples.pop_front();
    }
    samples.push_back(Sample {
        launcher,
        foreground,
        retry_at: result.is_none().then(|| Instant::now() + RETRY),
    });
    result
}

fn query(path: &Path) -> Option<BTreeSet<String>> {
    // agy prints its Go flag help to stderr. Bound both runtime and output.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        tokio::time::timeout(RETRY, async {
            let mut child = tokio::process::Command::new(path)
                .arg("--help")
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .ok()?;
            let mut bytes = Vec::new();
            child
                .stderr
                .take()?
                .take(LIMIT + 1)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
            if bytes.len() as u64 > LIMIT || !child.wait().await.ok()?.success() {
                return None;
            }
            parse(std::str::from_utf8(&bytes).ok()?)
        })
        .await
        .ok()?
    })
}

fn parse(help: &str) -> Option<BTreeSet<String>> {
    let help = help.strip_suffix('\n')?;
    let (_, section) = help.split_once("\nAvailable subcommands:\n")?;
    let mut commands = BTreeSet::new();
    for line in section.lines().filter(|s| !s.trim().is_empty()) {
        let mut words = line.strip_prefix("  ")?.split_whitespace();
        let name = words.next()?;
        words.next()?;
        if name.len() > 64
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return None;
        }
        commands.insert(name.to_owned());
    }
    (!commands.is_empty()).then_some(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_incomplete_or_unrecognized_help() {
        assert_eq!(
            parse("Usage:\nAvailable subcommands:\n  next-mode  New mode\n").unwrap(),
            BTreeSet::from(["next-mode".to_owned()])
        );
        for bad in ["  unlisted", "  -bad?  Invalid", "no-indent  Bad"] {
            assert!(parse(&format!(
                "Usage:\nAvailable subcommands:\n  acp  Protocol\n{bad}\n"
            ))
            .is_none());
        }
        let long = "x".repeat(65);
        assert!(parse(&format!(
            "Usage:\nAvailable subcommands:\n  {long}  New mode\n"
        ))
        .is_none());
        assert!(parse("Usage:\nAvailable subcommands:\n\n").is_none());
        assert!(parse("Usage:\nAvailable subcommands:\n  truncated  par").is_none());
        assert!(parse("Usage:\nCommands:\n  other  Other\n").is_none());
    }
}
