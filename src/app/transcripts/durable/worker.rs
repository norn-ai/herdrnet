//! The UI only samples terminal state. A single session worker owns all
//! descriptors, parser checkpoints and SQLite transactions.
use super::*;
use crate::api::schema::{JournalStart, Method, Request, ResponseResult};
use crate::app::api::responses::{encode_error, encode_success};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PendingHook {
    owner: Option<Identity>,
    deadline_ms: i64,
}
type Reply = mpsc::Sender<String>;
#[derive(Clone)]
struct Pane {
    imported_without_epoch: bool,
    child: u32,
    epoch: u64,
    cli: Option<String>,
    session: Option<String>,
    held: bool,
    status: Status,
    exited: bool,
    waiting: HashMap<u64, Arc<AtomicBool>>,
}
type Panes = HashMap<String, Pane>;
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug)]
pub(super) struct Identity {
    pub(super) child: u32,
    pub(super) born: u64,
    pub(super) boot: String,
    pub(super) pid: u32,
    pub(super) start_ticks: u64,
    epoch: u64,
    pub(super) cli: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fresh: Option<Boundary>,
    start: JournalStart,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug)]
struct Boundary {
    at: std::time::SystemTime,
    prefix: Option<StartupPrefix>,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug)]
struct StartupPrefix {
    device: u64,
    inode: u64,
    end: u64,
    digest: String,
}
impl Boundary {
    // Some CLIs create a rollout with startup metadata before the first
    // prompt. Pin only an entirely recognized, complete metadata prefix.
    fn capture(i: &Identity) -> Result<Self> {
        use std::os::unix::fs::FileExt;
        let mut boundary = Self {
            at: std::time::SystemTime::now(),
            prefix: None,
        };
        if i.session.is_empty() {
            return Ok(boundary);
        }
        let snapshot = platform::owned_transcript(i.child, &i.cli, &i.session, &Default::default());
        match snapshot {
            Ok((owner, file, end)) if (owner.pid, owner.born) == (i.pid, i.start_ticks) => {
                if end > 512 * 1024 {
                    return Ok(boundary);
                }
                let mut bytes = vec![0; end as usize];
                file.read_exact_at(&mut bytes, 0)
                    .map_err(|_| Failure("read_failed"))?;
                if bytes.split_inclusive(|c| *c == 10).all(|line| {
                    line.ends_with(b"\n")
                        && serde_json::from_slice::<Value>(line).is_ok_and(|v| {
                            matches!(
                                (i.cli.as_str(), v["type"].as_str()),
                                ("codex", Some("session_meta"))
                                    | ("claude", Some("file-history-snapshot"))
                            )
                        })
                }) {
                    boundary.prefix = Some(StartupPrefix {
                        device: owner.device,
                        inode: owner.inode,
                        end,
                        digest: format!("{:x}", Sha256::digest(&bytes)),
                    });
                }
            }
            Err("awaiting_records") => {}
            _ => return Err(Failure("ownership_unverified")),
        }
        Ok(boundary)
    }
    fn verify(&self, (owner, file, end): &Snapshot) -> Result<()> {
        if let Some(prefix) = &self.prefix {
            use std::os::unix::fs::FileExt;
            if prefix.end > 512 * 1024
                || (owner.device, owner.inode) != (prefix.device, prefix.inode)
                || *end < prefix.end
            {
                return Err(Failure("history_conflict"));
            }
            let mut bytes = vec![0; prefix.end as usize];
            file.read_exact_at(&mut bytes, 0)
                .map_err(|_| Failure("read_failed"))?;
            if format!("{:x}", Sha256::digest(&bytes)) != prefix.digest {
                return Err(Failure("history_conflict"));
            }
        } else if file
            .metadata()
            .and_then(|m| m.created())
            .map_err(|_| Failure("ownership_unverified"))?
            < self.at
        {
            return Err(Failure("history_conflict"));
        }
        Ok(())
    }
}
impl Identity {
    fn registration(p: &Pane, open: &crate::api::schema::JournalOpen, db: &Store) -> Result<Self> {
        if let Some(id) = &open.session_id {
            let mut current = Self::capture(p, id, open.start.clone())?;
            if let Some(value) = db.existing(&open.instance)? {
                let stored: Self =
                    serde_json::from_value(value).map_err(|_| Failure("journal_invalid"))?;
                current.fresh = stored.fresh;
            }
            return Ok(current);
        }
        if open.start != JournalStart::Process {
            return Err(Failure("session_required"));
        }
        let mut current = Self::process(p, p.session.as_deref(), JournalStart::Process)?;
        if let Some(value) = db.existing(&open.instance)? {
            let stored: Self =
                serde_json::from_value(value).map_err(|_| Failure("journal_invalid"))?;
            if stored.fresh.is_none()
                || (!stored.session.is_empty()
                    && p.session.as_ref().is_some_and(|s| s != &stored.session))
            {
                return Err(Failure("instance_conflict"));
            }
            current.fresh = stored.fresh;
            current.session = stored.session;
        } else {
            if platform::journal_resume(current.pid, &current.cli)
                .ok_or(Failure("ownership_unverified"))?
            {
                return Err(Failure("session_required"));
            }
            current.fresh = Some(Boundary::capture(&current)?);
        }
        Ok(current)
    }
    fn capture(p: &Pane, session: &str, start: JournalStart) -> Result<Self> {
        Self::process(p, Some(session), start)
    }
    fn process(p: &Pane, known: Option<&str>, start: JournalStart) -> Result<Self> {
        let session = known.unwrap_or_default();
        let cli = p.cli.as_deref().ok_or(Failure("ownership_unverified"))?;
        if p.exited
            || !matches!(cli, "agy" | "claude" | "codex")
            || known == Some("")
            || !session
                .bytes()
                .all(|x| x.is_ascii_alphanumeric() || x == b'-')
            || p.session.as_ref().is_some_and(|s| s != session)
        {
            return Err(Failure("binding_mismatch"));
        }
        if !platform::transcript_ownership(cli) {
            return Err(Failure("ownership_unverified"));
        }
        let pid = platform::foreground_process_group_id(p.child)
            .ok_or(Failure("ownership_unverified"))?;
        let born = |pid| platform::journal_birth(pid).ok_or(Failure("ownership_unverified"));
        Ok(Self {
            child: p.child,
            born: born(p.child)?,
            pid,
            start_ticks: born(pid)?,
            boot: boot()?,
            epoch: p.epoch,
            cli: cli.into(),
            session: session.into(),
            fresh: None,
            start,
        })
    }
    fn binding(&self) -> Binding {
        Binding {
            child: self.child,
            epoch: self.epoch,
            cli: self.cli.clone(),
            session: self.session.clone(),
        }
    }
    fn matches(&self, p: &Pane) -> bool {
        p.child == self.child
            && p.epoch == self.epoch
            && p.cli.as_ref() == Some(&self.cli)
            && p.session.as_ref().is_none_or(|s| s == &self.session)
    }
}
#[cfg(target_os = "macos")]
fn boot() -> Result<String> {
    platform::journal_boot().ok_or(Failure("ownership_unverified"))
}
#[cfg(target_os = "linux")]
fn boot() -> Result<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| Failure("ownership_unverified"))
}

struct Active {
    identity: Identity,
    lane: Lane,
    error: Option<&'static str>,
    retry: Option<Instant>,
    waiting_since: Option<Instant>,
    suspended: bool,
    reported: Option<&'static str>,
    takeover_idle: Option<IdleSample>,
}
/// One look at an idle pane after a takeover: the state change of the pane and
/// how far the transcript was written and read. The next look has to agree.
type IdleSample = (u64, (u64, u64));
impl Active {
    fn pending_ownership(&self) -> bool {
        self.identity.session.is_empty()
            || self.identity.fresh.is_some()
                && (self.lane.rev == 0
                    || self.reported == Some("not_sampled")
                    || self.error.is_some())
    }
    /// Whether a prompt still has to wait for the pane after a takeover. The
    /// streams that replace the one opened then take over this duty as well.
    fn guarding_takeover(&self) -> bool {
        let lane = &self.lane;
        !lane.closed
            && (lane.rev > 0 || self.identity.start == JournalStart::Process)
            && lane
                .takeover
                .as_ref()
                .is_some_and(|t| t.guard != Guard::Over)
    }
    /// Whether the transcript is read, or waits for the session report that
    /// the next prompt brings. Returning to the foreground repeats no report,
    /// and an agy process proves its session itself.
    fn reads_transcript(&self, p: &Pane) -> bool {
        p.session.is_some()
            || platform::owner_proves_session(&self.identity.cli)
            || self.lane.saved["resumed"] == true
    }
    /// How far the transcript was written and read, unless more of it can be
    /// read at once. An unfinished line stays unread for as long as it takes.
    fn transcript_position(&self) -> Option<(u64, u64)> {
        let scan = &self.lane.scan;
        let Some(file) = &scan.file else {
            // The first prompt creates the transcript.
            return scan.owner.is_none().then_some((0, 0));
        };
        let (end, reader) = (scan.verified_end?, scan.reader.as_ref()?);
        let current = file.metadata().is_ok_and(|m| m.len() == end);
        (current && self.lane.replay.is_none()).then_some((end, reader.offset))
    }
    /// After a takeover a prompt has to wait until the pane has read idle in
    /// two samples in a row. This does not depend on what the transcript says
    /// or on why the stream is paused, as long as a next turn is possible: the
    /// transcript can end a turn or begin one while the agent works, and an
    /// idle agent must accept a prompt whatever its last turn contained.
    fn guard_prompt(
        &mut self,
        db: &Store,
        log: &str,
        pane: Option<&Pane>,
        result: Result<()>,
    ) -> Result<()> {
        let previous = self.takeover_idle.take();
        let reader = self.lane.scan.reader.as_ref();
        if !self.guarding_takeover() {
            return match result {
                // Nothing was lost and nothing runs, so this is no pause.
                Err(Failure("waiting_for_clean_turn")) if reader.is_some_and(Reader::resting) => {
                    Ok(())
                }
                Ok(()) if self.lane.replay.is_some() => Err(Failure("not_sampled")),
                result => result,
            };
        }
        let failure = result.as_ref().err().map(|e| self.page_recovery(e.0));
        if failure == Some("retry") {
            return result;
        }
        // A failed stream reads nothing any more. Its reason stays visible,
        // but it must not keep the pane from a prompt for good.
        let failed = failure.is_some_and(|recovery| recovery != "next_turn");
        self.takeover_idle = pane.filter(|p| !p.held && !p.exited).and_then(|p| {
            if failed || !self.reads_transcript(p) {
                Some((p.status.idle?, (0, 0)))
            } else {
                Some((self.lane.status.idle?, self.transcript_position()?))
            }
        });
        let idle = self.takeover_idle.is_some() && self.takeover_idle == previous;
        let begun = reader.is_some_and(Reader::left_takeover);
        let Some(takeover) = self.lane.takeover.as_mut() else {
            return result;
        };
        let guard = match takeover.guard {
            Guard::Waiting if !idle => Guard::Waiting,
            _ if failed || begun => Guard::Over,
            _ => Guard::Idle,
        };
        if guard != takeover.guard {
            let next = Takeover {
                guard,
                ..takeover.clone()
            };
            db.set_takeover(log, &next)?;
            *takeover = next;
        }
        if failed || guard == Guard::Over {
            result
        } else if idle {
            Ok(())
        } else {
            Err(Failure("waiting_for_idle"))
        }
    }
    fn sample(
        &mut self,
        db: &mut Store,
        log: &str,
        pane: Option<&Pane>,
        sweep: &Sweep,
    ) -> Result<()> {
        let result = self.step(db, log, pane, sweep);
        self.guard_prompt(db, log, pane, result)
    }

    // A Claude hook can itself be blocking creation of the first record.
    // Prove the live interactive registration independently of the scan.
    // This never establishes a file checkpoint or authorizes transcript reads.
    fn verified_startup_hook(&self) -> bool {
        let i = &self.identity;
        let scan = &self.lane.scan;
        let Some(reason @ ("awaiting_records" | "awaiting_metadata")) = self.error else {
            return false;
        };
        if !matches!(i.cli.as_str(), "claude" | "codex")
            || i.session.is_empty()
            || self.page_recovery(reason) != "next_turn"
            || self.lane.retiring.is_some()
            || boot().ok().as_ref() != Some(&i.boot)
            || platform::journal_birth(i.child) != Some(i.born)
            || platform::journal_process(i.pid, i.start_ticks)
                != Ok(platform::JournalProcess::Running)
            || platform::foreground_process_group_id(i.child) != Some(i.pid)
        {
            return false;
        }
        let checks = platform::WriterChecks::default();
        if i.cli == "claude"
            && checks
                .verify_claude_session(&i.session, i.pid, i.start_ticks)
                .is_err()
        {
            return false;
        }
        match platform::owned_transcript(i.child, &i.cli, &i.session, &checks) {
            Err("awaiting_records") if i.cli == "claude" => {
                self.lane.rev == 0
                    && i.fresh.as_ref().is_none_or(|b| b.prefix.is_none())
                    && scan.owner.is_none()
                    && scan.verified_end.is_none()
                    && platform::foreground_process_group_id(i.child) == Some(i.pid)
                    && platform::journal_birth(i.pid) == Some(i.start_ticks)
            }
            Ok((owner, _, end)) => {
                (owner.pid, owner.born) == (i.pid, i.start_ticks)
                    && scan.owner == Some(owner)
                    && scan.verified_end == Some(end)
                    && checks.verify(&i.cli, &i.session, owner).is_ok()
            }
            _ => false,
        }
    }
    fn page_recovery(&self, reason: &str) -> &'static str {
        let scan = &self.lane.scan;
        // A first prompt can create the transcript or complete startup metadata.
        // Never invite input to finish a partial record or bypass takeover.
        let startup = match reason {
            "awaiting_records" => {
                scan.owner.is_none()
                    || scan.reader.as_ref().is_some_and(|r| {
                        scan.verified_end == Some(r.offset)
                            && r.readiness() == Some("awaiting_records")
                    })
            }
            "awaiting_metadata" | "awaiting_metadata_timeout" => {
                self.identity.cli == "claude"
                    && scan.reader.as_ref().is_some_and(|r| {
                        scan.verified_end == Some(r.offset)
                            && r.readiness() == Some("awaiting_metadata")
                    })
            }
            _ => false,
        };
        if startup
            && self.identity.start == JournalStart::Process
            && !self.suspended
            && !self.lane.closed
            && !scan.contested
        {
            "next_turn"
        } else {
            recovery(reason)
        }
    }
    fn step(
        &mut self,
        db: &mut Store,
        log: &str,
        pane: Option<&Pane>,
        sweep: &Sweep,
    ) -> Result<()> {
        let i = &self.identity;
        let b = i.binding();
        if self.lane.closed {
            return Ok(());
        }
        // Losing the foreground process group (Ctrl-Z) is not an exit.
        // An unreadable stat must not authorize either retirement or a read.
        use platform::JournalProcess;
        if self.lane.retiring.is_some() || boot()? != i.boot {
            return self.lane.retire(db, log, &b, sweep);
        }
        let process = platform::journal_process(i.pid, i.start_ticks).map_err(Failure)?;
        if process == JournalProcess::Gone {
            return self.lane.retire(db, log, &b, sweep);
        }
        if process == JournalProcess::Stopped || pane.is_some_and(|p| p.exited) {
            self.lane.observed = None;
            if !self.suspended {
                db.suspend(log, self.lane.rev)?;
                self.lane.saved["suspended"] = json!(true);
                self.suspended = true;
            }
            if process == JournalProcess::Stopped {
                return Err(Failure("agent_suspended"));
            }
        }
        if platform::journal_birth(i.child) != Some(i.born) {
            return Err(Failure("ownership_unverified"));
        }
        if let Some(p) = pane {
            if !i.session.is_empty() && p.session.as_ref().is_some_and(|s| s != &i.session)
                || p.imported_without_epoch && (!i.matches(p) || p.session.is_none())
                || p.epoch != i.epoch && !self.suspended
            {
                return Err(Failure("binding_changed"));
            }
        }
        if i.start == JournalStart::Takeover && self.lane.rev == 0 {
            return Err(Failure("takeover_pending"));
        }
        if i.session.is_empty() {
            let p = pane.ok_or(Failure("ownership_unverified"))?;
            let Some(session) = p.session.as_deref() else {
                return Ok(());
            };
            let mut next = Identity::capture(p, session, JournalStart::Process)?;
            next.fresh = i.fresh.clone();
            let mut expected = i.clone();
            expected.session = session.into();
            // A foreground return can precede the first native session ID.
            // Bind both in one CAS after comparing the original process.
            if self.suspended {
                expected.epoch = p.epoch;
            }
            if next != expected {
                return Err(Failure("binding_changed"));
            }
            db.bind_session(log, &json!(i), &json!(next))?;
            self.identity = next;
        }
        let i = &self.identity;
        let b = i.binding();
        let p = pane.ok_or(Failure("ownership_unverified"))?;
        let background = self.suspended
            && (p.exited || platform::foreground_process_group_id(p.child) != Some(i.pid));
        if self.suspended {
            // fg does not repeat SessionStart. A candidate file alone has never
            // been confirmed, so it cannot substitute for the missing report.
            if (!background && p.cli.as_ref() != Some(&i.cli))
                || (p.session.is_none() && self.lane.scan.verified_end.is_none())
            {
                return Err(Failure("agent_suspended"));
            }
        } else if !i.matches(p) {
            return Err(Failure("ownership_unverified"));
        }
        self.lane.status = if background {
            Status::default()
        } else {
            p.status
        };
        let snapshot = if background {
            platform::resumed_transcript(
                b.child,
                i.pid,
                i.start_ticks,
                &b.cli,
                &b.session,
                &sweep.writers,
            )
        } else {
            platform::owned_transcript(b.child, &b.cli, &b.session, &sweep.writers)
        }
        .map_err(Failure)?;
        if (snapshot.0.pid, snapshot.0.born) != (i.pid, i.start_ticks) {
            return Err(Failure("ownership_unverified"));
        }
        // A pane reports its session through hooks. For agy the snapshot above
        // already proves it: it exists only while this process holds the
        // presence lock of the bound session, which a resumed agy holds from
        // startup, before its hooks report anything.
        let session_proven = p.session.is_some() || platform::owner_proves_session(&i.cli);
        if let Some(boundary) = &i.fresh {
            if !background && p.session.is_none() {
                return Err(Failure("ownership_unverified"));
            }
            if self.lane.rev == 0 {
                boundary.verify(&snapshot)?;
            }
            self.lane
                .scan
                .reader
                .get_or_insert_with(|| {
                    // Native turn starts have second precision. File birth or
                    // a pinned metadata prefix covers the overlapping second.
                    let since = boundary
                        .at
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    Reader::new(&b.cli, &b.session, snapshot.0.since.max(since))
                })
                .fresh = true;
        }
        // A path can rotate between polls. Freeze the old descriptor and
        // reconcile its tail before reporting the unknown successor boundary.
        if self.lane.scan.owner.is_some_and(|old| old != snapshot.0) {
            if let (Some(old), Some(file)) = (self.lane.scan.owner, self.lane.scan.file.as_ref()) {
                let file = file.try_clone().map_err(|_| Failure("read_failed"))?;
                let end = *self
                    .lane
                    .rotation
                    .get_or_insert(file.metadata().map_err(|_| Failure("read_failed"))?.len());
                let before = self.lane.scan.reader.as_ref().map_or(0, |r| r.offset);
                let status = std::mem::take(&mut self.lane.status);
                let drained =
                    self.lane
                        .page(db, log, &b, (old, file, end), session_proven, false, sweep);
                self.lane.status = status;
                // Such a pause ends with the next turn, and the old file gets
                // none. The new one has it, which only another stream reads.
                if let Err(e) = drained {
                    if recovery(e.0) != "next_turn" {
                        return Err(e);
                    }
                }
                if self.lane.scan.deferred
                    || self.lane.replay.is_some()
                    || self
                        .lane
                        .scan
                        .reader
                        .as_ref()
                        .is_some_and(|r| r.backpressured || (before < r.offset && r.offset < end))
                {
                    return Ok(());
                }
            }
            return Err(Failure("source_changed"));
        }
        if self.suspended && !background {
            // Only the original process owning the same native session and
            // pinned file may resume after the terminal advanced its epoch.
            db.resume_epoch(log, &json!(i), p.epoch)?;
            self.identity.epoch = p.epoch;
            if let Some(state) = self.lane.saved.as_object_mut() {
                state.remove("suspended");
                state.insert("resumed".into(), json!(true));
            }
            self.suspended = false;
        }
        if self.takeover_idle.is_some() && self.reported.is_some() {
            self.lane.scan.checked_round = None;
        }
        self.lane.page(
            db,
            log,
            &self.identity.binding(),
            snapshot,
            background || self.reads_transcript(p),
            !background && p.held,
            sweep,
        )
    }
}
type Takeovers = HashMap<u32, Option<u64>>;
fn recovery(reason: &str) -> &'static str {
    match reason {
        "not_sampled"
        | "agent_suspended"
        | "awaiting_metadata_timeout"
        | "writer_busy"
        | "retry_storage"
        | "checkpoint_changed"
        | "takeover_pending"
        | "waiting_for_idle" => "retry",
        "source_changed" => "new_binding",
        other => crate::transcript::recovery(other),
    }
}
fn reconcile_result(result: Result<Value>) -> Result<()> {
    // Propagate writer failures. A stream rejection must not prevent
    // reconciliation of other logs in the same snapshot.
    match result {
        Err(e @ Failure("writer_busy" | "retry_storage")) => Err(e),
        _ => Ok(()),
    }
}
struct Session {
    awaiting_sample: bool,
    recovered: std::collections::HashSet<String>,
    verified: std::collections::BTreeSet<String>,
    db: Store,
    active: HashMap<String, Active>,
    imports: HashMap<u32, Identity>,
    round: Instant,
    next: Option<String>,
    transfer: Option<&'static str>,
    retirements: std::collections::VecDeque<Value>,
}
impl Session {
    fn takeovers(&self) -> Takeovers {
        let mut gates = Takeovers::new();
        for a in self.active.values().filter(|a| a.guarding_takeover()) {
            let idle = a
                .takeover_idle
                .filter(|_| a.reported.is_none())
                .map(|(seq, _)| seq);
            gates
                .entry(a.identity.child)
                .and_modify(|v| {
                    if *v != idle {
                        *v = None;
                    }
                })
                .or_insert(idle);
        }
        gates
    }
    #[cfg(test)]
    fn open(root: &std::path::Path) -> Result<Self> {
        Self::resume(Store::open(root)?, false)
    }
    fn resume(db: Store, expected: bool) -> Result<Self> {
        let mut s = Self {
            awaiting_sample: true,
            recovered: Default::default(),
            retirements: db.retirements()?,
            verified: Default::default(),
            db,
            active: HashMap::new(),
            imports: HashMap::new(),
            round: Instant::now(),
            next: Some(String::new()),
            transfer: None,
        };
        s.load_page()?;
        s.transfer = s.db.claim_transfer(expected)?;
        Ok(s)
    }
    // Resolve the missing field once per live imported pane, before both
    // request reconciliation and file polling. Keep ordinary epoch zero exact.
    fn resolve_imports(&mut self, panes: &mut Panes) -> Result<()> {
        for pane in panes
            .values_mut()
            .filter(|p| p.imported_without_epoch && !p.exited)
        {
            let Some(session) = pane.session.as_deref() else {
                continue;
            };
            let entry = self.imports.entry(pane.child);
            let id = match entry {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let Ok(mut identity) = Identity::capture(pane, session, JournalStart::Process)
                    else {
                        continue;
                    };
                    match self.db.import_epoch(&identity) {
                        Ok(Some(epoch)) => identity.epoch = epoch,
                        Ok(None) | Err(Failure("binding_changed")) => {}
                        Err(error) => return Err(error),
                    }
                    e.insert(identity)
                }
            };
            if pane.cli.as_ref() == Some(&id.cli) && session == id.session {
                pane.epoch = id.epoch;
            }
        }
        Ok(())
    }
    fn interrupted(&self) -> bool {
        matches!(
            self.transfer,
            Some("handoff_interrupted" | "release_unconfirmed")
        )
    }
    fn load_page(&mut self) -> Result<()> {
        let Some(cursor) = self.next.as_ref() else {
            return Ok(());
        };
        let rows = self.db.bindings(cursor)?;
        let next = if rows.len() == 32 {
            rows.last().map(|(log, _)| log.clone())
        } else {
            None
        };
        for (log, value) in rows {
            self.load(&log, value)?;
        }
        self.next = next;
        Ok(())
    }
    /// The takeover that a new stream has to respect because it replaces the
    /// one opened then. What was excluded stays excluded, and the running turn
    /// still has to end before a prompt. In another conversation of the same
    /// process there is no such turn.
    fn replaced_takeover(&self, log: &str, identity: &Identity) -> Result<Option<Takeover>> {
        let mut takeover = self.db.last_takeover(log, identity)?;
        if let Some(other) = takeover.as_mut().filter(|t| t.session != identity.session) {
            other.guard = Guard::Over;
        }
        Ok(takeover)
    }
    fn load(&mut self, log: &str, value: Value) -> Result<()> {
        if !self.active.contains_key(log) {
            let identity: Identity =
                serde_json::from_value(value).map_err(|_| Failure("journal_invalid"))?;
            let mut lane = Lane::load(&self.db, log)?;
            if lane.takeover.is_none() {
                lane.takeover = if identity.start == JournalStart::Takeover {
                    lane.unrecorded_takeover(&identity.binding())
                } else if lane.rev == 0 && identity.fresh.is_none() {
                    self.replaced_takeover(log, &identity)?
                } else {
                    None
                };
                if let Some(takeover) = &lane.takeover {
                    self.db.set_takeover(log, takeover)?;
                }
            }
            let error = self.db.fault(log)?;
            let mut active = Active {
                identity,
                suspended: lane.saved["suspended"] == true,
                lane,
                error,
                retry: None,
                waiting_since: None,
                takeover_idle: None,
                reported: error,
            };
            if active.guarding_takeover() && active.reported.is_none() {
                active.reported = Some("waiting_for_idle");
            }
            if !active.lane.closed && active.reported.is_none() {
                active.reported = Some("not_sampled");
            }
            self.active.insert(log.to_owned(), active);
        }
        Ok(())
    }
    fn api(&mut self, method: Method, panes: &Panes) -> Result<Value> {
        match method {
            Method::AgentJournalOpen(p) => {
                let pane = panes
                    .get(&p.target)
                    .ok_or(Failure("ownership_unverified"))?;
                let identity = Identity::registration(pane, &p, &self.db)?;
                self.db.check_instance(&p.instance, &identity)?;
                let binding =
                    serde_json::to_value(&identity).map_err(|_| Failure("journal_invalid"))?;
                let mut result = self.db.register(&p.instance, &p.reader, &binding)?;
                let log = result["log_id"]
                    .as_str()
                    .ok_or(Failure("journal_invalid"))?
                    .to_string();
                // register already committed. If loading fails, another full
                // pass must account for this registration before a negative
                // lookup can authorize a prompt.
                if let Err(e) = self.load(&log, binding) {
                    self.next = Some(String::new());
                    return Err(e);
                }
                let active = self.active.get_mut(&log).ok_or(Failure("unknown_log"))?;
                let requested =
                    crate::transcript::features::Features::requested(&identity.cli, &p.features, 0);
                active.lane.request_features(&self.db, &log, requested)?;
                if identity.start == JournalStart::Takeover && active.lane.rev == 0 {
                    active.lane.takeover(
                        &mut self.db,
                        &log,
                        &identity.binding(),
                        (identity.pid, identity.start_ticks),
                        pane.status,
                    )?;
                    active.reported = Some("waiting_for_idle");
                }
                result["version"] = json!(1);
                Ok(result)
            }
            Method::AgentJournalRead(p) => {
                let mut page = self.db.read(&p.log_id, &p.reader, p.after_seq)?;
                // A reconnect can beat the worker's paged startup scan.
                if self.next.is_some()
                    && !self.active.contains_key(&p.log_id)
                    && self.db.checkpoint(&p.log_id)?.1["closed"] != true
                {
                    self.load(&p.log_id, self.db.binding(&p.log_id)?)?;
                }
                if page["paused"].is_null() {
                    page["paused"] = json!(self.active.get(&p.log_id).and_then(|a| a.reported));
                }
                if let Some(a) = self.active.get(&p.log_id) {
                    if a.error.is_none()
                        && a.lane.first_settled.is_some_and(|first| {
                            page["events"].as_array().is_some_and(|events| {
                                events.iter().any(|e| {
                                    e["seq"].as_u64() >= Some(first)
                                        && e["event"]["type"] == "turn.ended"
                                        && e["event"]["reason"] == "completed"
                                })
                            })
                        })
                    {
                        self.verified.insert(a.identity.cli.clone());
                    }
                }
                page["recovery"] = json!(page["paused"].as_str().map(|reason| self
                    .active
                    .get(&p.log_id)
                    .map_or_else(|| recovery(reason), |a| a.page_recovery(reason))));
                page["continuity_verified"] = json!(
                    page["gap_from_byte"].is_null()
                        && (!self.interrupted()
                            || self.recovered.contains(&p.log_id)
                            || self.db.checkpoint(&p.log_id)?.1["closed"] == true)
                );
                Ok(page)
            }
            Method::AgentJournalAck(p) => self.db.ack(&p.log_id, &p.reader, p.through),
            Method::AgentJournalClose(p) => {
                let log = &p.log_id;
                self.db.verify_instance(log, &p.instance)?;
                let mut lane = Lane::load(&self.db, log)?;
                if !lane.closed {
                    let identity: Identity = serde_json::from_value(self.db.binding(log)?)
                        .map_err(|_| Failure("journal_invalid"))?;
                    lane.close_unread(&mut self.db, log, &identity.binding(), "detached")?;
                }
                self.active.remove(log);
                self.recovered.remove(log);
                Ok(json!({"log_id":log,"instance":p.instance,"closed":true}))
            }
            Method::AgentJournalRetireReader(p) => {
                if !p.confirm {
                    return Err(Failure("confirmation_required"));
                }
                let peer = p.peer.ok_or(Failure("peer_unavailable"))?;
                let entry = self
                    .db
                    .retire_reader(&p.log_id, &p.reader, p.through, peer)?;
                self.retirements.push_front(entry.clone());
                self.retirements.truncate(32);
                Ok(
                    json!({"log_id":p.log_id,"retired":p.reader,"floor":entry["floor"],"reclaimed":entry["reclaimed"]}),
                )
            }
            Method::AgentIngest(p) => {
                if let Some(saved) = saved_ingest(&self.db, &p)? {
                    return Ok(saved);
                }
                self.ingest_live(p, panes, false)
            }
            _ => Err(Failure("invalid_request")),
        }
    }
    fn ingest_live(&mut self, p: Ingest, panes: &Panes, reconciling: bool) -> Result<Value> {
        if !self.active.contains_key(&p.log_id) {
            let binding = self.db.binding(&p.log_id)?;
            if self.db.checkpoint(&p.log_id)?.1["closed"] == true {
                return Err(Failure("stream_closed"));
            }
            self.load(&p.log_id, binding)?;
        }
        let active = self
            .active
            .get_mut(&p.log_id)
            .ok_or(Failure("unknown_log"))?;
        let i = &active.identity;
        if !i.session.is_empty() && p.session_id != i.session {
            return Err(Failure("invalid_source"));
        }
        if active.lane.closed {
            return Err(Failure("stream_closed"));
        }
        if boot()? != i.boot
            || platform::journal_process(i.pid, i.start_ticks).map_err(Failure)?
                == platform::JournalProcess::Gone
        {
            return Err(Failure("agent_exited"));
        }
        if let Some(reason) = active
            .error
            .filter(|reason| recovery(reason) == "new_binding")
        {
            return Err(Failure(if reason == "source_conflict" {
                "stream_fault"
            } else {
                reason
            }));
        }
        // The persisted revision may predate a suspension or restart.
        // A pending row already proves this request was journaled. Its
        // liveness can end before the first transcript record. External
        // ingest still requires a verified scan, including for retries.
        if !reconciling && active.pending_ownership() {
            return Err(Failure("pending_ownership"));
        }
        let waiting = panes
            .values()
            .filter(|v| {
                !v.exited
                    && v.session.as_ref() == Some(&i.session)
                    && (i.matches(v)
                        || (active.suspended
                            && v.child == i.child
                            && v.cli.as_ref() == Some(&i.cli)
                            && platform::journal_birth(v.child) == Some(i.born)
                            && platform::foreground_process_group_id(v.child) == Some(i.pid)
                            && platform::journal_birth(i.pid) == Some(i.start_ticks)))
            })
            .any(|v| {
                p.request_id
                    .and_then(|id| v.waiting.get(&id))
                    .is_some_and(|w| w.load(Ordering::Acquire))
            })
            && !active.lane.closed;
        let result = ingest(&mut self.db, p, &i.session, waiting);
        if matches!(result, Err(Failure("source_conflict"))) {
            active.error = Some("source_conflict");
        }
        result
    }

    fn reconcile_one(&mut self, request: Ingest, panes: &Panes) -> Result<Value> {
        // Reconciliation is a liveness check, never a replay of request_open.
        match self.ingest_live(request.clone(), panes, true) {
            Err(Failure("agent_exited")) => {}
            result => return result,
        }
        let session = request.session_id.clone();
        ingest(&mut self.db, request, &session, false)
    }

    // The hook was waiting when the app accepted it, even if it was
    // answered before this worker ran. Reconciliation writes the end.
    fn record_hook(&mut self, id: u64, owner: &Identity) -> Result<()> {
        let Some((log, a)) = self.active.iter().find(|(_, a)| {
            let i = &a.identity;
            !a.lane.closed
                && i.child == owner.child
                && i.born == owner.born
                && i.boot == owner.boot
                && i.pid == owner.pid
                && i.start_ticks == owner.start_ticks
                && i.cli == owner.cli
                && i.session == owner.session
                && i.epoch == owner.epoch
        }) else {
            return Err(Failure("pending_ownership"));
        };
        // A stream that waits for idle after a takeover has passed all checks
        // of its last sample. Its turn can still ask for permission.
        let failed = a.error.is_some_and(|e| e != "waiting_for_idle");
        let needs_proof = a.pending_ownership()
            || (a.identity.cli == "claude"
                && (failed || a.lane.scan.owner.is_none() || a.reported == Some("not_sampled")));
        if needs_proof && !a.verified_startup_hook() {
            return Err(Failure("pending_ownership"));
        }
        let key = format!("request-{id}");
        let p = Ingest {
            version: 1,
            log_id: log.clone(),
            session_id: a.identity.session.clone(),
            id: key.clone(),
            turn_id: key,
            action: JournalAction::RequestOpen,
            request_id: Some(id),
        };
        ingest(&mut self.db, p, &a.identity.session, true).map(|_| ())
    }
    fn reconcile_requests(&mut self, panes: &Panes) -> Result<()> {
        for (log, event) in self.db.pending()? {
            let request = Ingest {
                version: 1,
                log_id: log,
                session_id: event["session_id"]
                    .as_str()
                    .ok_or(Failure("journal_invalid"))?
                    .into(),
                turn_id: event["turn_id"]
                    .as_str()
                    .ok_or(Failure("journal_invalid"))?
                    .into(),
                id: event["id"]
                    .as_str()
                    .ok_or(Failure("journal_invalid"))?
                    .into(),
                request_id: event["request_id"].as_u64(),
                action: JournalAction::RequestOpen,
            };
            reconcile_result(self.reconcile_one(request, panes))?;
        }
        Ok(())
    }
    fn sample_streams(&mut self, panes: &Panes, reply_child: Option<u32>) -> Vec<Value> {
        let now = Instant::now();
        if now.duration_since(self.round) >= CONFLICT_INTERVAL {
            self.round = now
        }
        let sweep = Sweep {
            round: self.round,
            writers: Default::default(),
        };
        let interrupted = self.interrupted();
        let mut states = Vec::new();
        for (log, a) in &mut self.active {
            if reply_child.is_some_and(|child| child != a.identity.child) {
                continue;
            }
            if a.lane.closed && a.error.is_none() {
                continue;
            }
            let permanent = matches!(
                a.error,
                Some(
                    "history_conflict"
                        | "source_conflict"
                        | "binding_changed"
                        | "source_changed"
                        | "file_truncated"
                        | "journal_invalid"
                        | "journal_changed"
                        | "journal_missing"
                        | "unsafe_journal"
                )
            );
            if reply_child.is_some() {
                // A Stop hook can be the last chance to check this process.
                // Do not reuse a pre-reply sweep or wait for a transient retry.
                a.lane.scan.checked_round = None;
                a.retry = None;
            }
            if !permanent && a.retry.is_none_or(|at| at <= now) {
                let pane = panes.values().find(|p| p.child == a.identity.child);
                let mut initial = false;
                let result = (|| {
                    if matches!(
                        a.error,
                        Some(
                            "retry_storage" | "writer_busy" | "checkpoint_changed" | "read_failed"
                        )
                    ) {
                        let mut loaded = Lane::load(&self.db, log)?;
                        if loaded.scan.owner == a.lane.scan.owner {
                            loaded.scan.file = a.lane.scan.file.take();
                            loaded.retiring = loaded.retiring.or(a.lane.retiring);
                            loaded.rotation = a.lane.rotation;
                        }
                        a.lane = loaded;
                    }
                    // page() persists even an empty snapshot. Check the revision
                    // after any reload, before this scan creates the checkpoint.
                    initial = a.lane.rev == 0;
                    a.sample(&mut self.db, log, pane, &sweep)
                })();
                // An initial process binding has no previous file boundary to
                // recover. Its first input may be what creates the file.
                if interrupted
                    && a.identity.start == JournalStart::Process
                    && a.lane.rev == 0
                    && !a.lane.closed
                    && !a.suspended
                    && a.lane.scan.owner.is_none()
                    && !a.lane.scan.contested
                    && a.identity.fresh.as_ref().is_none_or(|b| b.prefix.is_none())
                    && (matches!(result, Err(Failure("awaiting_records")))
                        || (a.identity.session.is_empty() && result.is_ok()))
                {
                    self.recovered.insert(log.clone());
                }
                if interrupted
                    && !a.lane.closed
                    && !a.lane.scan.deferred
                    && !a.lane.scan.contested
                    && a.lane.scan.verified_end.is_some()
                    && a.lane.scan.file.is_some()
                    && (result.is_ok()
                        || matches!(result,Err(Failure(reason)) if recovery(reason)=="next_turn"
                            // A takeover waits for idle after a complete scan.
                            || reason == "waiting_for_idle")
                        || (initial
                            && a.lane.scan.verified_end == Some(0)
                            && matches!(result, Err(Failure("awaiting_records")))
                            && a.page_recovery("awaiting_records") == "next_turn"))
                {
                    self.recovered.insert(log.clone());
                }
                a.error = result.err().map(|e| e.0);
                a.retry = None;
                if let Some(reason) = a.error {
                    if !matches!(
                        reason,
                        "awaiting_records"
                            | "awaiting_metadata"
                            | "waiting_for_idle"
                            | "waiting_for_clean_turn"
                            | "not_sampled"
                            | "agent_suspended"
                    ) {
                        a.retry = Some(now + CONFLICT_INTERVAL);
                    }
                    if matches!(
                        reason,
                        "history_conflict" | "source_changed" | "file_truncated"
                    ) {
                        if let Err(e) = self.db.mark_gap(log, reason) {
                            a.error = Some(e.0);
                        }
                    }
                }
            }
            if let Some(reason) = a.error.filter(|_| permanent) {
                // The stream is not sampled any more, but its pane still is.
                let pane = panes.values().find(|p| p.child == a.identity.child);
                let _ = a.guard_prompt(&self.db, log, pane, Err(Failure(reason)));
            }
            if a.error == Some("binding_changed") && !a.lane.closed {
                if let Err(e) =
                    a.lane
                        .close_unread(&mut self.db, log, &a.identity.binding(), "binding_changed")
                {
                    a.error = Some(e.0);
                }
            }
            if !matches!(a.error, Some("awaiting_metadata" | "checking")) {
                a.waiting_since = None;
            } else {
                a.waiting_since.get_or_insert(now);
            }
            let elapsed = a.waiting_since.map(|t| now.saturating_duration_since(t));
            let paused = if elapsed.is_some_and(|d| d >= METADATA_TIMEOUT) {
                Some("awaiting_metadata_timeout")
            } else {
                a.error
            };
            if a.reported != paused {
                a.reported = paused;
                crate::api::journal_wait::notify(log);
            }
            let gap = matches!(
                paused,
                Some("history_conflict" | "source_changed" | "binding_changed" | "file_truncated")
            )
            .then(|| a.lane.saved["position"].as_u64().unwrap_or(0));
            states.push(json!({"log_id":log,"cli":a.identity.cli,"session_id":(!a.identity.session.is_empty()).then_some(&a.identity.session),"paused":paused,"recovery":paused.map(|reason|a.page_recovery(reason)),"continuity_verified":gap.is_none() && (!interrupted || self.recovered.contains(log)),"elapsed_ms":elapsed.map(|d|d.as_millis()),"gap_from_byte":gap,"position":a.lane.saved["position"],"pending":a.lane.saved["pending"]}));
        }
        states
    }
    fn poll(&mut self, panes: &Panes) -> Value {
        if let Err(failure) = self.db.check_file() {
            return json!({"error":failure.0});
        }
        if let Err(e) = self.load_page() {
            return json!({"error":e.0});
        }
        let error = self.reconcile_requests(panes).err().map(|e| e.0);
        let interrupted = self.interrupted();
        let states = self.sample_streams(panes, None);
        if interrupted
            && self.next.is_none()
            && !states.is_empty()
            && states
                .iter()
                .all(|state| state["continuity_verified"] == true)
        {
            if let Err(e) = self.db.finish_recovery() {
                return json!({"error":e.0});
            }
            self.transfer = Some("recovered");
            self.recovered.clear();
        }
        self.active
            .retain(|_, entry| !entry.lane.closed || entry.error.is_some());
        let mut blocked = match self.db.blocked() {
            Ok(rows) => rows,
            Err(e) => return json!({"error":e.0}),
        };
        let more = blocked.len() > 64;
        blocked.truncate(64);
        self.awaiting_sample = false;
        json!({"version":1,"verified":self.verified,"streams":states,"error":error,"journal_id":self.db.id().ok(),"transfer":self.transfer,"loading":self.next.is_some(),"recent_retirements":self.retirements,"blocked_readers":blocked,"more_blocked_readers":more})
    }
}

// One lock protects the entire session journal. Ordinary handoff contention
// is short. Allow forty nominal poll intervals before requiring attention.
const WRITER_STALL_LIMIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct WriterWait {
    since: Option<Instant>,
    warned: bool,
}
impl WriterWait {
    fn failure(&mut self, error: Failure, handoff: bool, now: Instant) -> (Failure, Value) {
        if error != Failure("writer_busy") {
            *self = Self::default();
            return (Failure(error.0), json!({"error":error.0}));
        }
        let elapsed = now.saturating_duration_since(*self.since.get_or_insert(now));
        let stalled = elapsed >= WRITER_STALL_LIMIT;
        let code = if stalled {
            "writer_lock_stalled"
        } else {
            "writer_busy"
        };
        let mut info = json!({"error":code, "elapsed_ms":elapsed.as_millis()});
        if stalled {
            let reason = if handoff {
                "previous_writer_not_released"
            } else {
                "writer_lock_held"
            };
            info["reason"] = json!(reason);
            info["action_required"] = json!(true);
            if !self.warned {
                tracing::error!(
                    reason,
                    elapsed_ms = elapsed.as_millis() as u64,
                    "journal writer lock stalled; inspect the lock holder"
                );
                self.warned = true;
            }
        }
        (Failure(code), info)
    }
}

// Share one opening budget across polls, API calls and handoff fences.
// A retry never sleeps on the worker and never defers release or notice.
#[derive(Default)]
struct OpenRetry {
    lock: WriterWait,
    delay: Duration,
    pending: Option<(Instant, &'static str)>,
    logged: bool,
    logged_super: bool,
}
impl OpenRetry {
    fn blocked(&self, now: Instant) -> Option<Failure> {
        self.pending
            .and_then(|(due, code)| (now < due).then_some(Failure(code)))
    }
    fn failure(&mut self, error: Failure, handoff: bool, now: Instant) -> (Failure, Value) {
        const MAX: Duration = Duration::from_secs(8);
        let (error, mut info) = self.lock.failure(error, handoff, now);
        self.delay = (self.delay * 2).clamp(Duration::from_millis(250), MAX);
        // Always probe at the escalation deadline even if backoff straddles it.
        let mut due = now + self.delay;
        if error.0 == "writer_busy" {
            if let Some(since) = self.lock.since {
                due = due.min(since + WRITER_STALL_LIMIT);
            }
        } else if error.0 == "super_journal_requires_review" {
            if !self.logged_super {
                tracing::warn!(
                    reason = error.0,
                    "journal recovery requires super-journal review"
                );
                self.logged_super = true;
            }
        } else if error.0 != "writer_lock_stalled" && !self.logged {
            tracing::warn!(
                reason = error.0,
                "journal open failed, retrying with backoff"
            );
            self.logged = true;
        }
        if error.0 == "super_journal_requires_review" {
            info["action_required"] = json!(true);
        }
        info["retry_delay_ms"] = json!(due.duration_since(now).as_millis());
        self.pending = Some((due, error.0));
        (error, info)
    }
}

// One optional byte following the committed line. Never use the notice
// itself as evidence of ownership. Only the locked reopen grants that.
const RELEASED: u8 = b'R';
const PENDING: u8 = b'P';
const FAILED: u8 = b'F';

// The legacy hook acknowledges even ignored reports. Preserve that response
// on every worker error, including a full queue or shutdown during handoff.
struct HookReply(Reply, String);
impl Drop for HookReply {
    fn drop(&mut self) {
        let _ = self.0.send(std::mem::take(&mut self.1));
    }
}

enum Work {
    ReplyCheckpoint(u32, HookReply),
    Notice(std::os::unix::net::UnixStream),
    Release(mpsc::Sender<Result<()>>),
    Fence(mpsc::Sender<Result<Option<String>>>),
    Tick,
    Call(Box<Request>, Reply),
}
impl Work {
    fn unavailable(self, error: Failure) {
        match self {
            Work::Call(req, reply) => respond(reply, req.id, Err(error)),
            Work::Fence(tx) => {
                let _ = tx.send(Err(error));
            }
            Work::Tick | Work::Release(_) | Work::Notice(_) | Work::ReplyCheckpoint(..) => {}
        }
    }
}
// An empty set is authoritative only after the worker has ruled out
// an existing journal or finished restoring the open registrations.
#[derive(Default)]
struct PromptTargets {
    checking: bool,
    children: std::collections::HashSet<u32>,
}

impl PromptTargets {
    fn lookup(&self, child: u32) -> Option<bool> {
        if self.children.contains(&child) {
            Some(true)
        } else if self.checking {
            None
        } else {
            Some(false)
        }
    }
}

#[derive(Default)]
pub(in crate::app::transcripts) struct Journal {
    tx: Option<mpsc::SyncSender<Work>>,
    handle: Option<std::thread::JoinHandle<()>>,
    expected: Option<String>,
    known: Arc<std::sync::OnceLock<String>>,
    transfer_error: Option<String>,
    notice: Arc<std::sync::OnceLock<&'static str>>,
    panes: Arc<Mutex<Panes>>,
    takeovers: Arc<Mutex<Takeovers>>,
    reports: Arc<Mutex<std::collections::BTreeMap<u64, PendingHook>>>,
    tracked: Arc<Mutex<PromptTargets>>,
    status: Arc<Mutex<Value>>,
    scheduled: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
}
fn respond(tx: Reply, id: String, result: Result<Value>) {
    let response = match result {
        Ok(stream) => encode_success(id, ResponseResult::AgentEvents { stream }),
        Err(Failure("pending_ownership")) => encode_error(id, "ownership_unverified", "retry"),
        Err(Failure(reason)) => encode_error(
            id,
            reason,
            match reason {
                "writer_busy" | "retry_storage" | "journal_busy" | "checkpoint_changed" => "retry",
                "source_conflict" => "review",
                "unknown_log" => "register",
                "writer_lock_stalled"
                | "journal_invalid"
                | "journal_failed"
                | "journal_missing"
                | "journal_changed"
                | "journal_gap"
                | "unsafe_journal"
                | "super_journal_requires_review"
                | "unsupported_ingest_version"
                | "sequence_exhausted" => "unavailable",
                _ => "rejected",
            },
        ),
    };
    let _ = tx.send(response);
}
impl Journal {
    pub(in crate::app::transcripts) fn info(&self) -> Value {
        if self.handle.as_ref().is_some_and(|h| h.is_finished()) {
            return json!({"error":"journal_failed"});
        }
        let mut info = match self.status.try_lock() {
            Ok(state) if state.is_null() => json!({"error":"journal_checking"}),
            Ok(state) => state.clone(),
            Err(std::sync::TryLockError::WouldBlock) => json!({"error":"journal_busy"}),
            Err(std::sync::TryLockError::Poisoned(_)) => json!({"error":"journal_failed"}),
        };
        if let Some(id) = self.expected.as_ref().filter(|_| info["error"].is_string()) {
            info["journal_id"] = json!(id);
        }
        if let Some(release) = self.notice.get() {
            info["release"] = json!(release);
            // A queued release can outlive the old process. We know it
            // relinquished the lock because claim_transfer ran under it.
            if *release == "pending" && info["transfer"] == "release_unconfirmed" {
                info["transfer"] = json!("recovered");
            }
        }
        if let Some(reason) = &self.transfer_error {
            info["handoff_error"] = json!(reason);
        }
        info
    }
    pub(in crate::app::transcripts) fn supported(&self, status: &Value) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
            && status["error"].is_null()
            && status["journal_id"].is_string()
    }
    fn open_checked(
        root: &std::path::Path,
        expected: Option<&str>,
        known: &std::sync::OnceLock<String>,
    ) -> Result<Session> {
        let db = match expected {
            Some(_) => Store::open_expected(root, expected)?,
            None => Store::open(root)?,
        };
        let id = db.id()?;
        let session = Session::resume(db, expected.is_some())?;
        let _ = known.set(id);
        Ok(session)
    }
    fn check_transfer(root: &std::path::Path, id: &str) -> Result<()> {
        match Store::inspect(root) {
            Ok(actual) if actual == id => Ok(()),
            Ok(_) => Err(Failure("journal_changed")),
            // Only SQLite's explicit read-only rollback condition may defer
            // the check to the locked read-write open.
            Err(Failure("rollback_required")) => Ok(()),
            Err(e) => Err(e),
        }
    }
    fn submit(&self, job: Work) -> Result<()> {
        self.tx
            .as_ref()
            .ok_or(Failure("journal_failed"))?
            .try_send(job)
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => Failure("journal_busy"),
                mpsc::TrySendError::Disconnected(_) => Failure("journal_failed"),
            })
    }
    fn fence(&self, budget: Duration) -> Result<Option<String>> {
        let (tx, rx) = mpsc::channel();
        self.submit(Work::Fence(tx))?;
        rx.recv_timeout(budget).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => Failure("journal_busy"),
            mpsc::RecvTimeoutError::Disconnected => Failure("journal_failed"),
        })?
    }
    #[cfg(test)]
    fn wait_for_open(&self) -> Result<Option<String>> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match self.fence(Duration::from_secs(5)) {
                Err(Failure("writer_busy")) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                result => return result,
            }
        }
    }
    #[cfg(test)]
    fn close(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
    fn start(&mut self, root: PathBuf) {
        self.start_with_clock(root, Instant::now);
    }
    fn start_with_clock(&mut self, root: PathBuf, now: impl Fn() -> Instant + Send + 'static) {
        let expected = self.expected.clone();
        let known = self.known.clone();
        let recovering = expected.is_some() || self.transfer_error.is_some();
        let (tx, rx) = mpsc::sync_channel(64);
        let panes = self.panes.clone();
        let takeovers = self.takeovers.clone();
        let reports = self.reports.clone();
        let status = self.status.clone();
        let tracked = self.tracked.clone();
        // Set this on the app thread, before a prompt can race worker startup.
        *tracked.lock().unwrap() = PromptTargets {
            checking: true,
            ..Default::default()
        };
        let scheduled = self.scheduled.clone();
        let notice = self.notice.clone();
        let active = self.active.clone();
        let run = move || {
            let mut session = None;
            let mut retry = OpenRetry::default();
            let existing = recovering
                || !root
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if !existing {
                tracked.lock().unwrap().checking = false;
                if let Ok(mut state) = status.lock() {
                    *state = json!({"error":"journal_not_open"});
                }
            }
            active.store(existing, Ordering::Release);
            while let Ok(mut job) = rx.recv() {
                if let Work::Notice(stream) = &mut job {
                    let mut byte = [0];
                    let result = crate::platform::unix_read::timed(
                        stream,
                        Duration::from_secs(2),
                        |reader| reader.read_exact(&mut byte),
                    );
                    let _ = notice.set(match (result, byte[0]) {
                        (Ok(()), RELEASED) => "confirmed",
                        (Ok(()), PENDING) => "pending",
                        (Ok(()), FAILED) => "failed",
                        _ => "unknown",
                    });
                    if session.is_some() {
                        continue;
                    }
                    // A release or disconnect can change lock availability.
                    // Probe now and restart the delay, preserving escalation
                    // and log suppression if the previous writer still owns it.
                    retry.pending = None;
                    retry.delay = Duration::ZERO;
                }
                if let Work::Release(tx) = job {
                    let result = session
                        .take()
                        .map_or(Ok(()), |s: Session| s.db.mark_transfer());
                    let _ = tx.send(result);
                    break;
                }
                if matches!(job, Work::Tick) {
                    scheduled.store(false, Ordering::Release)
                }
                let absent = session.is_none()
                    && root
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                if session.is_none() {
                    let creating = matches!(&job,Work::Call(req,_) if matches!(req.method,Method::AgentJournalOpen(_)));
                    if absent && !recovering && !creating {
                        if let Ok(mut state) = status.lock() {
                            *state = json!({"error":"journal_not_open"});
                        }
                        match job {
                            Work::Call(req, reply) => {
                                respond(reply, req.id, Err(Failure("journal_missing")))
                            }
                            Work::Fence(tx) => {
                                let _ = tx.send(Ok(None));
                            }
                            Work::Tick
                            | Work::Release(_)
                            | Work::Notice(_)
                            | Work::ReplyCheckpoint(..) => {}
                        }
                        continue;
                    }
                    // A failed first creation has no identity to transfer.
                    if let Some(error) = retry.blocked(now()) {
                        job.unavailable(error);
                        continue;
                    }
                }
                let batch = reports.lock().unwrap().clone();
                let Ok(mut snapshot) = panes.lock().map(|v| v.clone()) else {
                    break;
                };
                if session.is_none() {
                    let opened = if absent && recovering {
                        Err(Failure("journal_missing"))
                    } else {
                        expected
                            .as_deref()
                            .map_or(Ok(()), |id| Self::check_transfer(&root, id))
                            .and_then(|()| Self::open_checked(&root, expected.as_deref(), &known))
                    };
                    match opened {
                        Ok(mut s) => {
                            s.awaiting_sample = existing || !s.active.is_empty();
                            if let Ok(mut state) = status.lock() {
                                *state = json!({"version":1,"journal_id":known.get(),"transfer":s.transfer,"recent_retirements":s.retirements});
                            }
                            let gates = s.takeovers();
                            *takeovers.lock().unwrap() = gates;
                            session = Some(s);
                            active.store(true, Ordering::Release);
                        }
                        Err(e) => {
                            let (e, info) = retry.failure(e, recovering, now());
                            if let Ok(mut state) = status.lock() {
                                *state = info;
                            }
                            job.unavailable(e);
                            continue;
                        }
                    }
                }
                let Some(s) = session.as_mut() else { continue };
                if !matches!(job, Work::Fence(_) | Work::Notice(_)) {
                    if let Err(e) = s.resolve_imports(&mut snapshot) {
                        if let Ok(mut state) = status.lock() {
                            *state = json!({"error":e.0});
                        }
                        job.unavailable(e);
                        continue;
                    }
                }
                for (id, report) in batch {
                    let Some(owner) = report.owner else { continue };
                    if report.deadline_ms > crate::wall_clock::now_unix_ms()
                        && s.record_hook(id, &owner).is_ok()
                    {
                        reports.lock().unwrap().remove(&id);
                    }
                }
                let publish_targets = |s: &Session| {
                    let children = s
                        .active
                        .values()
                        .filter(|a| {
                            !a.lane.closed || a.error.is_some() && a.lane.saved["closed"] != true
                        })
                        .map(|a| a.identity.child)
                        .collect();
                    if let Ok(mut tracked) = tracked.lock() {
                        *tracked = PromptTargets {
                            checking: s.awaiting_sample || s.next.is_some(),
                            children: if !s.awaiting_sample {
                                children
                            } else {
                                Default::default()
                            },
                        };
                    }
                };
                match job {
                    Work::Notice(_) => continue,
                    Work::Release(_) => break,
                    Work::Fence(tx) => {
                        let _ = tx.send(s.db.check_file().and_then(|()| s.db.id()).map(Some));
                    }
                    Work::ReplyCheckpoint(child, ack) => {
                        // The hook supplies timing only. Capture bytes through the
                        // same live identity, inode and writer checks as a tick.
                        if s.db.check_file().is_ok() {
                            s.sample_streams(&snapshot, Some(child));
                        }
                        drop(ack);
                    }
                    Work::Tick => {
                        let info = s.poll(&snapshot);
                        let gates = s.takeovers();
                        *takeovers.lock().unwrap() = gates;
                        publish_targets(s);
                        if let Ok(mut state) = status.lock() {
                            *state = info
                        }
                    }
                    Work::Call(req, reply) => {
                        let Request { id, method } = *req;
                        let opening = matches!(
                            method,
                            Method::AgentJournalOpen(_) | Method::AgentJournalClose(_)
                        ) || matches!(&method, Method::AgentJournalRead(p) if s.next.is_some() && !s.active.contains_key(&p.log_id));
                        if opening {
                            tracked.lock().unwrap().checking = true;
                        }
                        let retiring = matches!(method, Method::AgentJournalRetireReader(_));
                        let Ok(result) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                s.api(method, &snapshot)
                            }))
                        else {
                            respond(reply, id, Err(Failure("journal_failed")));
                            break;
                        };
                        if opening {
                            let gates = s.takeovers();
                            *takeovers.lock().unwrap() = gates;
                            publish_targets(s);
                        }
                        if let Ok(mut status) = status.lock() {
                            if retiring && result.is_ok() {
                                status["recent_retirements"] = json!(s.retirements);
                            }
                        }
                        respond(reply, id, result)
                    }
                }
            }
        };
        if let Ok(handle) = std::thread::Builder::new()
            .name("event-journal".into())
            .spawn(run)
        {
            self.handle = Some(handle);
            self.tx = Some(tx)
        } else if let Ok(mut state) = self.status.lock() {
            *state = json!({"error":"journal_failed"});
        }
    }
}
/// The state change sequence of an agent whose own turn is not running: it
/// reads idle, or only background work keeps it working.
fn journal_idle(t: &TerminalState) -> Option<u64> {
    (t.state == crate::detect::AgentState::Idle
        || (t.agy_proof.background.is_some()
            && t.state == crate::detect::AgentState::Working
            && t.fallback_state == crate::detect::AgentState::Idle
            && t.pending_background_work_active())
        || claude_waits_on_background_work(t))
    .then_some(t.last_agent_state_change_seq.unwrap_or_default())
}

/// Whether Claude reads working only because of background work. After its
/// Stop, background subagents and shells keep its title busy and its
/// screen reporting them until the last one ends, but its prompt is open:
/// screen detection sets those signals aside for the input (see
/// [`crate::detect::rule_reports_background_work`]), so an open input of a
/// working Claude means its own turn is not running. Claude's official
/// hooks never take the state from the screen; a custom hook that does
/// hides the input, and the turn then waits for idle as before.
fn claude_waits_on_background_work(t: &TerminalState) -> bool {
    t.state == crate::detect::AgentState::Working
        && t.effective_known_agent() == Some(crate::detect::Agent::Claude)
        && t.input_open_since().is_some()
}
impl App {
    pub(in crate::app) fn takeover_blocks_prompt(
        &self,
        child: Option<u32>,
        terminal: &TerminalState,
    ) -> bool {
        let Some(pid) = child else {
            return false;
        };
        // Input opens a turn that the journal reads back, so nothing is
        // submitted while the open registrations are being restored. A
        // takeover may still be on a later page of them.
        if self.journal_tracks(pid).is_none() {
            return true;
        }
        let Ok(gates) = self.transcripts.journal.takeovers.lock() else {
            return true;
        };
        gates.get(&pid).is_some_and(|idle| {
            idle.is_none()
                || *idle != journal_idle(terminal)
                || !terminal.agent_requests().is_empty()
        })
    }

    // A failed journal must not prevent PTY transfer. The successor verifies
    // the pinned identity on its worker before advertising durable support.
    pub(crate) fn journal_fence(&self) -> (Option<String>, Option<String>) {
        let journal = &self.transcripts.journal;
        match journal.fence(Duration::from_millis(50)) {
            Ok(id) => (id, None),
            Err(Failure(reason)) => {
                tracing::warn!(reason, "transferring panes with degraded journal");
                (
                    journal
                        .known
                        .get()
                        .cloned()
                        .or_else(|| journal.expected.clone()),
                    Some(reason.to_owned()),
                )
            }
        }
    }
    pub(crate) fn receive_journal_release(&self, stream: std::os::unix::net::UnixStream) {
        let _ = self.transcripts.journal.submit(Work::Notice(stream));
    }
    pub(crate) fn release_journal(&mut self) -> u8 {
        // Never join a possibly stalled worker on the service loop. The
        // successor retries the exclusive lock while pending calls finish.
        let j = &mut self.transcripts.journal;
        let (tx, rx) = mpsc::channel();
        let release = if j.submit(Work::Release(tx)).is_err() {
            FAILED
        } else {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(())) => RELEASED,
                Err(mpsc::RecvTimeoutError::Timeout) => PENDING,
                _ => FAILED,
            }
        };
        if release == FAILED {
            tracing::warn!("durable journal release failed during handoff");
        }
        j.tx.take();
        j.handle.take();
        release
    }
    pub(crate) fn expect_journal(mut self, id: Option<String>, issue: Option<String>) -> Self {
        let j = &mut self.transcripts.journal;
        if id.is_some() || issue.is_some() {
            j.tracked.lock().unwrap().checking = true;
            if let Ok(mut state) = j.status.lock() {
                *state =
                    json!({"error":issue.as_deref().unwrap_or("journal_checking"),"journal_id":id});
            }
        }
        j.expected = id;
        j.transfer_error = issue;
        self
    }
    pub(crate) fn journal_tracks(&self, child: u32) -> Option<bool> {
        let journal = &self.transcripts.journal;
        if journal.handle.as_ref().is_some_and(|h| h.is_finished()) {
            return None;
        }
        journal.tracked.lock().ok()?.lookup(child)
    }
    pub(crate) fn start_journal(&mut self) {
        self.transcripts
            .journal
            .start(crate::session::data_dir().join("agent-events"));
    }
    #[cfg(test)]
    pub(super) fn sample_status_for_test(
        &self,
        id: &crate::terminal::TerminalId,
    ) -> (Status, bool) {
        let samples = self.sample_panes();
        let pane = &samples[&id.to_string()];
        (pane.status, pane.held)
    }
    pub(crate) fn journal_hook(
        &self,
        terminal: &crate::terminal::TerminalId,
        id: u64,
        reported: Option<&str>,
    ) {
        let j = &self.transcripts.journal;
        let panes = self.sample_panes();
        let Some(pane) = panes.get(&terminal.to_string()) else {
            return;
        };
        if self.journal_tracks(pane.child) == Some(false) {
            return;
        }
        let owner = reported
            .or(pane.session.as_deref())
            .and_then(|session| Identity::capture(pane, session, JournalStart::Process).ok());
        *j.panes.lock().unwrap() = panes;
        // Bound admission only. Once journaled, the hook keeps its original
        // answer deadline. Carry the admission deadline across live handoff.
        let deadline_ms = crate::wall_clock::now_unix_ms().saturating_add(5000);
        j.reports
            .lock()
            .unwrap()
            .insert(id, PendingHook { owner, deadline_ms });
        self.poll_journal();
    }
    pub(crate) fn expired_journal_hooks(&self) -> std::collections::HashSet<u64> {
        let now = crate::wall_clock::now_unix_ms();
        let mut expired = std::collections::HashSet::new();
        self.transcripts
            .journal
            .reports
            .lock()
            .unwrap()
            .retain(|id, r| {
                if now < r.deadline_ms {
                    return true;
                }
                expired.insert(*id);
                false
            });
        expired
    }
    pub(crate) fn export_hook_reports(&self) -> Option<Value> {
        let batch = self.transcripts.journal.reports.lock().unwrap();
        (!batch.is_empty()).then(|| json!(*batch))
    }
    pub(crate) fn import_hook_reports(&self, batch: Value) -> std::io::Result<()> {
        *self.transcripts.journal.reports.lock().unwrap() = serde_json::from_value(batch)?;
        Ok(())
    }

    fn sample_panes(&self) -> Panes {
        self.terminal_runtimes
            .iter()
            .filter_map(|(id, rt)| {
                let child = rt.child_pid()?;
                let t = self.state.terminals.get(id)?;
                let waiting = t
                    .agent_requests()
                    .ids()
                    .filter_map(|n| {
                        self.agent_request_waiters
                            .get(&n)?
                            .journal_waiter(id)
                            .map(|v| (n, v))
                    })
                    .collect();
                Some((
                    id.to_string(),
                    Pane {
                        child,
                        epoch: t.conversation_epoch,
                        imported_without_epoch: t.imported_without_epoch,
                        cli: t.effective_agent_label().map(str::to_owned),
                        session: Binding::current(t, child).map(|b| b.session),
                        status: Status {
                            idle: journal_idle(t),
                            background: claude_waits_on_background_work(t),
                            agy: t.agy_proof,
                        },
                        held: !t.agent_requests().is_empty(),
                        exited: t.agent_process_exited_within(Instant::now(), Duration::MAX),
                        waiting,
                    },
                ))
            })
            .collect()
    }
    pub(crate) fn acknowledge_reply_hook(&self, pane: &str, tx: Reply, response: String) {
        let journal = &self.transcripts.journal;
        let ack = HookReply(tx, response);
        if !journal.active.load(Ordering::Acquire) {
            return;
        }
        let Some((ws, id)) = self.parse_pane_id(pane) else {
            return;
        };
        let Some(child) = self
            .state
            .runtime_for_pane_in_workspace(&self.terminal_runtimes, ws, id)
            .and_then(|rt| rt.child_pid())
        else {
            return;
        };
        // A coalesced periodic tick could already have sampled this file.
        if let Ok(mut panes) = journal.panes.lock() {
            *panes = self.sample_panes();
        }
        let _ = journal.submit(Work::ReplyCheckpoint(child, ack));
    }

    pub(in crate::app::transcripts) fn poll_journal(&self) {
        let j = &self.transcripts.journal;
        if !j.active.load(Ordering::Acquire) || j.scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut panes) = j.panes.lock() {
            *panes = self.sample_panes();
        }
        if j.tx
            .as_ref()
            .is_none_or(|tx| tx.try_send(Work::Tick).is_err())
        {
            j.scheduled.store(false, Ordering::Release)
        }
    }
    pub(crate) fn dispatch_journal(&self, mut request: Request, response: Reply) {
        if let Method::AgentJournalOpen(p) = &mut request.method {
            let Ok(target) = self.resolve_terminal_target(&p.target) else {
                return respond(response, request.id, Err(Failure("invalid_target")));
            };
            p.target = target.terminal_id;
        }
        let j = &self.transcripts.journal;
        if !matches!(
            request.method,
            Method::AgentJournalRead(_) | Method::AgentJournalAck(_)
        ) {
            if let Ok(mut panes) = j.panes.lock() {
                *panes = self.sample_panes();
            }
        }
        let id = request.id.clone();
        if let Err(error) = j.submit(Work::Call(Box::new(request), response.clone())) {
            respond(response, id, Err(error))
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod takeover_tests;
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::transcript::tests::{candidate_rows, lines};
    use std::fs;

    #[test]
    fn slash_exit_and_pane_close_drain_before_binding_changes() {
        exercise_exit(&["pane close", "/exit", "exit observed"]);
    }
    #[test]
    fn finished_successor_cannot_extend_retired_stream() {
        exercise_exit(&["resume"]);
    }
    #[test]
    fn writer_wait_cannot_extend_retired_stream() {
        exercise_exit(&["busy resume"]);
    }
    #[test]
    fn stopped_agent_is_not_an_exit() {
        exercise_exit(&["stopped"]);
    }
    #[test]
    fn claude_cost_state_after_unregister_is_not_a_gap() {
        exercise_exit(&["cost exit", "cost close"]);
    }
    fn exercise_exit(cases: &[&str]) {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let Some(home) = crate::app::transcripts::tests::isolated_home() else {
            return;
        };
        let presence = home.join(".gemini/antigravity-cli/presence");
        fs::create_dir_all(&presence).unwrap();
        fs::File::create(presence.join("main.lock")).unwrap();
        for cli in ["claude", "agy"] {
            for &close in cases {
                let cost = close.starts_with("cost");
                if cost && cli != "claude" {
                    continue;
                }
                let successor = close.ends_with("resume");
                let root = home.join(generation());
                let mut s = Session::open(&root).unwrap();
                let mut agent = Command::new("/bin/sh")
                    .env("FIXTURE_HOME", &*home)
                    .env("COST", if cost { "1" } else { "0" })
                    .args([
                        "-c",
                        r#"read -r line && test "$line" = /exit || exit 1
if [ "$COST" = 1 ]; then
  cd "$FIXTURE_HOME" || exit 1
  unlink ".claude/sessions/$$.json" || exit 1
  printf '%s\n' '{"type":"cost-state","sessionId":"main"}' >> transcript
  echo flushed
  read -r done
fi
exit 0"#,
                    ])
                    .stdout(Stdio::piped())
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                let pid = agent.id();
                let child = if close == "pane close" {
                    pid
                } else {
                    std::process::id()
                };
                let identity = Identity {
                    child,
                    born: platform::journal_birth(child).unwrap(),
                    pid,
                    start_ticks: platform::journal_birth(pid).unwrap(),
                    boot: boot().unwrap(),
                    epoch: 1,
                    cli: cli.into(),
                    session: "main".into(),
                    fresh: None,
                    start: JournalStart::Process,
                };
                let value = serde_json::to_value(&identity).unwrap();
                let log = s.db.register("instance", "reader", &value).unwrap()["log_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                s.load(&log, value).unwrap();
                let rows = candidate_rows(cli);
                let path = home.join("transcript");
                fs::write(&path, lines(&rows[..1])).unwrap();
                let file = fs::File::open(&path).unwrap();
                let meta = file.metadata().unwrap();
                let owner = TranscriptOwner {
                    pid,
                    born: identity.start_ticks,
                    device: meta.dev(),
                    inode: meta.ino(),
                    since: 0,
                };
                s.active
                    .get_mut(&log)
                    .unwrap()
                    .lane
                    .page(
                        &mut s.db,
                        &log,
                        &identity.binding(),
                        (owner, file, meta.len()),
                        true,
                        false,
                        &Sweep::new(Instant::now()),
                    )
                    .unwrap();
                let reported = close == "exit observed";
                let sampled = s.active[&log].lane.scan.checked_round.unwrap();
                if !reported && !successor && close != "stopped" {
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap()
                        .write_all(lines(&rows[1..]).as_bytes())
                        .unwrap();
                    // File growth before /exit can occur in the same conflict sweep.
                    s.active
                        .get_mut(&log)
                        .unwrap()
                        .lane
                        .page(
                            &mut s.db,
                            &log,
                            &identity.binding(),
                            (
                                owner,
                                fs::File::open(&path).unwrap(),
                                path.metadata().unwrap().len(),
                            ),
                            true,
                            false,
                            &Sweep::new(sampled),
                        )
                        .unwrap();
                }
                if close == "stopped" {
                    assert!(Command::new("kill")
                        .args(["-STOP", &pid.to_string()])
                        .status()
                        .unwrap()
                        .success());
                    let mut status = 0;
                    // SAFETY: wait on this test's live child and a valid status pointer.
                    assert_eq!(
                        unsafe { libc::waitpid(pid as i32, &mut status, libc::WUNTRACED) },
                        pid as i32
                    );
                    assert!(libc::WIFSTOPPED(status));
                    s.active.get_mut(&log).unwrap().lane.observed =
                        Some((7, meta.len(), Instant::now()));
                    let stopped = Pane {
                        status: Status::default(),
                        child,
                        epoch: 2,
                        session: None,
                        cli: None,
                        exited: false,
                        held: false,
                        waiting: HashMap::new(),
                        imported_without_epoch: false,
                    };
                    let paused = s.poll(&Panes::from([("shell".into(), stopped)]));
                    assert!(Command::new("kill")
                        .args(["-CONT", &pid.to_string()])
                        .status()
                        .unwrap()
                        .success());
                    let live = s.active.contains_key(&log);
                    agent.stdin.take().unwrap().write_all(b"/exit\n").unwrap();
                    agent.wait().unwrap();
                    assert!(s.active[&log].lane.observed.is_none());
                    assert_eq!(paused["streams"][0]["paused"], "agent_suspended");
                    assert!(
                        live && s.db.read(&log, "reader", None).unwrap()["events"] == json!([])
                    );
                    continue;
                }
                let mut panes = Panes::new();
                if cost {
                    use std::io::BufRead;
                    let dir = home.join(".claude/sessions");
                    fs::create_dir_all(&dir).unwrap();
                    let registry = dir.join(format!("{pid}.json"));
                    fs::write(&registry, br#"{"sessionId":"main"}"#).unwrap();
                    agent.stdin.as_mut().unwrap().write_all(b"/exit\n").unwrap();
                    let mut line = String::new();
                    std::io::BufReader::new(agent.stdout.take().unwrap())
                        .read_line(&mut line)
                        .unwrap();
                    assert_eq!(line.trim(), "flushed");
                    assert!(!registry.exists());
                    if close == "cost close" {
                        agent.kill().unwrap();
                    } else {
                        drop(agent.stdin.take());
                    }
                } else if close == "pane close" {
                    agent.kill().unwrap();
                } else {
                    agent.stdin.take().unwrap().write_all(b"/exit\n").unwrap();
                    panes.insert(
                        "shell".into(),
                        Pane {
                            child,
                            epoch: 2,
                            session: None,
                            cli: None,
                            exited: reported,
                            status: Status::default(),
                            held: false,
                            waiting: HashMap::new(),
                            imported_without_epoch: false,
                        },
                    );
                }
                if reported {
                    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
                    // SAFETY: observe exit without reaping this test child.
                    assert_eq!(
                        unsafe {
                            libc::waitid(
                                libc::P_PID,
                                pid,
                                info.as_mut_ptr(),
                                libc::WEXITED | libc::WNOWAIT,
                            )
                        },
                        0
                    );
                    s.poll(&panes);
                    assert!(!s.active.contains_key(&log));
                }
                let status = agent.wait().unwrap();
                if successor {
                    let other = rusqlite::Connection::open(root.join("events.db")).unwrap();
                    if close == "busy resume" {
                        other.execute_batch("BEGIN IMMEDIATE").unwrap();
                        s.poll(&panes);
                        assert!(s.active[&log].error.is_some());
                    }
                    let mut resumed = Command::new("/bin/sh")
                        .args(["-c", r#"cat >> "$1""#, "--resume"])
                        .arg(&path)
                        .stdin(Stdio::piped())
                        .spawn()
                        .unwrap();
                    resumed
                        .stdin
                        .take()
                        .unwrap()
                        .write_all(lines(&rows[1..]).as_bytes())
                        .unwrap();
                    assert!(resumed.wait().unwrap().success());
                    if close == "busy resume" {
                        other.execute_batch("ROLLBACK").unwrap();
                        s.active.get_mut(&log).unwrap().retry = None;
                    }
                }
                assert_eq!(
                    status.success(),
                    !matches!(close, "pane close" | "cost close")
                );
                s.poll(&panes);
                s.poll(&panes);
                let page = s.db.read(&log, "reader", None).unwrap();
                let events = page["events"].as_array().unwrap();
                assert!(page["paused"].is_null(), "{cli} {close}: {page}");
                let (exit, prefix) = events.split_last().unwrap();
                if successor {
                    assert_eq!(
                        exit["event"]["inputs"],
                        json!([if cli == "claude" { "input" } else { "0" }])
                    );
                    assert!(prefix.is_empty(), "{cli} {close}: {page}");
                    assert_eq!(exit["event"]["type"], "exited");
                    assert_eq!(exit["event"]["drain_complete"], false);
                    assert_eq!(exit["event"]["gap_from_byte"], meta.len());
                    assert_eq!(page["gap_from_byte"], meta.len());
                    assert!(!s.active.contains_key(&log));
                    continue;
                }
                if reported {
                    assert!(prefix.is_empty());
                } else {
                    assert!(
                        prefix.iter().any(|e| e["event"]["text"] == "Choose?"),
                        "{cli} {close}: {page}"
                    );
                }
                let input = if cli == "claude" { "input" } else { "0" };
                assert_eq!(exit["event"]["turn_id"], input);
                assert_eq!(exit["event"]["inputs"], json!([input]));
                assert!(prefix.iter().all(|e| e["event"]["type"] == "reply"));
                assert_eq!(exit["event"]["type"], "exited");
                assert_eq!(exit["event"]["drain_complete"], true, "{page}");
                assert!(page["gap_from_byte"].is_null());
                assert!(exit["event"]["tail_excluded"].is_null());
                assert!(exit["event"]["drain_error"].is_null());
                assert!(!s.active.contains_key(&log));
            }
        }
    }

    #[test]
    fn takeover_signals_idle_before_it_accepts_a_prompt() {
        platform::AgyHelp::with_foreground_agy(
            "app::transcripts::durable::worker::tests::takeover_signals_idle_before_it_accepts_a_prompt",
            exercise_takeover);
    }
    fn exercise_takeover() {
        let home = std::env::home_dir().unwrap();
        let path =
            home.join(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        let root = home.join("journal");
        let mut s = Session::open(&root).unwrap();
        let p = Pane {
            status: Status::default(),
            child: std::process::id(),
            epoch: 1,
            imported_without_epoch: false,
            cli: Some("agy".into()),
            session: Some("main".into()),
            held: false,
            exited: false,
            waiting: HashMap::new(),
        };
        let mut panes = Panes::from([("pane".into(), p)]);
        let mut rows = candidate_rows("agy");
        for row in &mut rows {
            row["created_at"] = json!("2099-01-01T00:00:00Z");
        }
        fs::write(&path, lines(&rows[..1])).unwrap();
        let open = Method::AgentJournalOpen(crate::api::schema::JournalOpen {
            target: "pane".into(),
            instance: "take".into(),
            session_id: Some("main".into()),
            reader: "r".into(),
            start: JournalStart::Takeover,
            features: Vec::new(),
        });
        let log = s.api(open.clone(), &panes).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let read = |s: &mut Session| {
            s.api(
                serde_json::from_value::<Request>(
                    json!({"id":"q","method":"agent.events","params":{"reader":"r","log_id":log}}),
                )
                .unwrap()
                .method,
                &Panes::new(),
            )
            .unwrap()
        };
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        assert_eq!(s.takeovers()[&std::process::id()], None);
        s.active.clear();
        assert_eq!(s.api(open, &panes).unwrap()["log_id"], log);
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        fs::write(&path, lines(&rows)).unwrap();
        assert_eq!(s.poll(&panes)["streams"][0]["paused"], "waiting_for_idle");
        let idle = |panes: &mut Panes| panes.get_mut("pane").unwrap().status.idle = Some(2);
        idle(&mut panes);
        // Even if the last foreground session and idle proof are still visible,
        // the background job cannot accept input on this terminal.
        panes.get_mut("pane").unwrap().exited = true;
        for _ in 0..2 {
            s.poll(&panes);
            assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
            assert_eq!(s.takeovers()[&std::process::id()], None);
        }
        panes.get_mut("pane").unwrap().exited = false;

        s.poll(&panes);
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        drop(s);
        let mut s = Session::open(&root).unwrap();
        // A reader may reconnect before the background loader reaches this log.
        s.active.clear();
        s.next = Some(String::new());
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        s.poll(&panes);
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        let awake = crate::api::journal_wait::watch(&log);
        assert_eq!(s.poll(&panes)["streams"][0]["paused"], Value::Null);
        assert!(awake());
        let page = read(&mut s);
        assert_eq!(page["paused"], Value::Null);
        // Without a verified Stop the turn has no end yet. Its idle pane
        // accepts input all the same.
        let replies = page["events"].as_array().unwrap();
        assert_eq!(replies.len(), 4, "{page}");
        assert!(replies.iter().all(|e| e["event"]["turn_id"] == "0"));
        assert_eq!(s.takeovers()[&std::process::id()], Some(2));
        let wake = crate::api::journal_wait::watch(&log);
        panes.get_mut("pane").unwrap().held = true;
        s.poll(&panes);
        assert!(wake());
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        panes.get_mut("pane").unwrap().held = false;
        s.poll(&panes);
        s.poll(&panes);
        assert!(read(&mut s)["paused"].is_null());
        // New bytes and a changed terminal sequence invalidate idle. A line
        // that nobody finishes does not keep the prompt closed.
        let mut old = rows[4].clone();
        old["step_index"] = json!(5);
        let old_line = lines(&[old.clone()]);
        fs::write(&path, format!("{}{}", lines(&rows), old_line.trim_end())).unwrap();
        s.poll(&panes);
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        s.poll(&panes);
        assert!(read(&mut s)["paused"].is_null());
        rows.push(old);
        fs::write(&path, lines(&rows)).unwrap();
        s.poll(&panes);
        panes.get_mut("pane").unwrap().status.idle = Some(3);
        s.poll(&panes);
        assert_eq!(read(&mut s)["paused"], "waiting_for_idle");
        s.poll(&panes);
        assert!(read(&mut s)["paused"].is_null());
        let mut input = rows[0].clone();
        input["step_index"] = json!(6);
        let mut answer = rows[4].clone();
        answer["step_index"] = json!(7);
        rows.extend([input, answer]);
        fs::write(&path, lines(&rows)).unwrap();
        s.poll(&panes);
        let page = read(&mut s);
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 7, "{page}");
        assert_eq!(events[5]["event"]["type"], "turn.ended");
        assert_eq!(events[5]["event"]["turn_id"], "0");
        assert_eq!(events[5]["event"]["reason"], "unconfirmed");
        assert_eq!(events[6]["event"]["inputs"], json!(["6"]));
        assert!(s.takeovers().is_empty());
    }

    #[test]
    fn opt_in_events_follow_the_latest_open_of_an_agy_log() {
        platform::AgyHelp::with_foreground_agy(
            "app::transcripts::durable::worker::tests::opt_in_events_follow_the_latest_open_of_an_agy_log",
            exercise_opt_in_events,
        );
    }
    fn exercise_opt_in_events() {
        let home = std::env::home_dir().unwrap();
        let path =
            home.join(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        let root = home.join("journal");
        let mut s = Session::open(&root).unwrap();
        let panes = Panes::from([(
            "pane".into(),
            Pane {
                status: Status::default(),
                child: std::process::id(),
                epoch: 1,
                imported_without_epoch: false,
                cli: Some("agy".into()),
                session: Some("main".into()),
                held: false,
                exited: false,
                waiting: HashMap::new(),
            },
        )]);
        let open = |features: &[&str]| {
            Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                target: "pane".into(),
                instance: "opt-in".into(),
                session_id: Some("main".into()),
                reader: "r".into(),
                start: JournalStart::Process,
                features: features.iter().map(|f| f.to_string()).collect(),
            })
        };
        // One prompt, one planner step with a tool call and its result.
        let turn = |step: u64| {
            [
                json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":"private"}),
                json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"",
                    "tool_calls":[{"name":"run_command","args":"private"}]}),
                json!({"type":"GENERIC","source":"MODEL","status":"DONE","exit_code":0,"content":"private"}),
            ]
            .into_iter()
            .enumerate()
            .map(|(n, mut row)| {
                row["step_index"] = json!(step + n as u64);
                row["created_at"] = json!("2099-01-01T00:00:00Z");
                row
            })
            .collect::<Vec<_>>()
        };
        let mut rows = turn(0);
        fs::write(&path, lines(&rows)).unwrap();
        let opened = s
            .api(
                open(&["turn_started", "tool_calls", "not_yet_known"]),
                &panes,
            )
            .unwrap();
        let log = opened["log_id"].as_str().unwrap().to_owned();
        // A client compares the binding on every reopen. Features are not
        // part of it, so changing them never looks like a new binding.
        assert!(opened["binding"].get("features").is_none(), "{opened}");
        let binding = opened["binding"].clone();
        let read = |s: &mut Session| {
            let page = s
                .api(
                    serde_json::from_value::<Request>(
                        json!({"id":"q","method":"agent.events","params":{"reader":"r","log_id":log}}),
                    )
                    .unwrap()
                    .method,
                    &Panes::new(),
                )
                .unwrap();
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| {
                    let e = &e["event"];
                    format!("{} {} {}", e["type"], e["turn_id"], e["phase"])
                })
                .collect::<Vec<_>>()
        };
        s.poll(&panes);
        let first = [
            r#""turn.started" "0" null"#,
            r#""tool" "0" "start""#,
            r#""tool" "0" "end""#,
        ];
        assert_eq!(read(&mut s), first);

        // A restart loads the features with the log and republishes nothing.
        drop(s);
        let mut s = Session::open(&root).unwrap();
        s.poll(&panes);
        assert_eq!(read(&mut s), first);

        // The latest open decides. Without features only default events follow.
        let reopened = s.api(open(&[]), &panes).unwrap();
        assert_eq!(reopened["log_id"], log);
        assert_eq!(reopened["binding"], binding);
        rows.extend(turn(3));
        fs::write(&path, lines(&rows)).unwrap();
        s.poll(&panes);
        let mut expected = first.to_vec();
        expected.push(r#""turn.ended" "0" null"#);
        assert_eq!(read(&mut s), expected);

        // Requesting them again covers only records written after that open.
        let reopened = s
            .api(open(&["tool_calls", "turn_started"]), &panes)
            .unwrap();
        assert_eq!(reopened["binding"], binding);
        rows.extend(turn(6));
        fs::write(&path, lines(&rows)).unwrap();
        s.poll(&panes);
        expected.extend([
            r#""turn.ended" "3" null"#,
            r#""turn.started" "6" null"#,
            r#""tool" "6" "start""#,
            r#""tool" "6" "end""#,
        ]);
        assert_eq!(read(&mut s), expected);
    }

    #[test]
    fn foreground_return_continues_the_same_stream() {
        resumption("fg");
    }
    #[test]
    fn foreground_return_requires_the_bound_agent_and_session() {
        resumption("wrong-agent");
    }
    #[test]
    fn foreground_return_cannot_confirm_a_candidate_file() {
        resumption("candidate");
    }
    #[test]
    fn suspended_handoff_resumes_the_original_log() {
        resumption("handoff");
    }
    #[test]
    fn suspended_restart_resumes_the_original_log() {
        resumption("restart");
    }
    #[test]
    fn bg_keeps_reading_the_original_owner() {
        resumption("bg");
    }
    #[test]
    fn accepted_hook_uses_only_the_original_process_even_if_already_answered() {
        resumption("official");
    }
    #[test]
    fn permission_before_the_first_foreground_tick_is_not_withdrawn() {
        resumption("request");
    }
    #[test]
    fn duplicate_process_registration_is_rejected() {
        resumption("duplicate");
    }
    #[test]
    fn binding_change_closes_old_stream_once() {
        resumption("change");
    }
    #[test]
    fn interrupted_transfer_does_not_admit_old_empty_or_truncated_checkpoints() {
        resumption("old_checkpoint");
    }
    #[test]
    fn interrupted_transfer_verifies_each_stream() {
        resumption("transfer");
    }
    #[test]
    fn close_is_conditional_and_reopen_skips_old_receipts() {
        resumption("close");
    }
    #[test]
    fn permanent_fault_allows_process_recovery_without_duplicates() {
        resumption("fault");
    }
    #[test]
    fn first_read_waits_for_worker_sample() {
        resumption("unsampled");
    }
    #[test]
    fn reconciliation_contains_stream_errors() {
        for code in [
            "source_conflict",
            "journal_gap",
            "invalid_record",
            "journal_invalid",
            "journal_changed",
        ] {
            assert_eq!(reconcile_result(Err(Failure(code))), Ok(()), "{code}");
        }
        assert_eq!(
            reconcile_result(Err(Failure("retry_storage"))),
            Err(Failure("retry_storage"))
        );
    }
    #[test]
    fn conflicting_ingest_pauses_only_its_own_stream() {
        resumption("conflict");
    }
    #[test]
    fn startup_session_before_first_record_allows_one_input() {
        resumption("startup");
    }
    fn resumption(mode: &str) {
        platform::AgyHelp::with_foreground_agy(std::thread::current().name().unwrap(), || {
            let home = std::env::home_dir().unwrap();
            let path = home
                .join(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
            let mut s = Session::open(&home.join("journal")).unwrap();
            let mut p = Pane {
                status: Status::default(),
                child: std::process::id(),
                epoch: 1,
                imported_without_epoch: false,
                cli: Some("agy".into()),
                session: Some("main".into()),
                held: false,
                exited: false,
                waiting: HashMap::new(),
            };
            if mode == "startup" {
                fs::remove_file(&path).unwrap();
                let pid = p.child;
                fs::create_dir_all(home.join(".claude/sessions")).unwrap();
                fs::write(home.join(format!(".claude/sessions/{pid}.json")),json!({"pid":pid,"procStart":platform::journal_birth(pid).unwrap().to_string(),"sessionId":"main","entrypoint":"cli","kind":"interactive","cwd":"/fixture"}).to_string()).unwrap();
                let claude = home.join(".claude/projects/-fixture/main.jsonl");
                fs::create_dir_all(claude.parent().unwrap()).unwrap();
                let rollout = home.join(".codex/sessions/2026/01/01/rollout-time-main.jsonl");
                fs::create_dir_all(rollout.parent().unwrap()).unwrap();
                for (cli, file) in [("agy", path), ("claude", claude), ("codex", rollout)] {
                    p.cli = Some(cli.into());
                    let panes = Panes::from([("pane".into(), p.clone())]);
                    let method = |m: &str, params: Value| {
                        serde_json::from_value::<Request>(
                            json!({"method":m,"params":params,"id":"q"}),
                        )
                        .unwrap()
                        .method
                    };
                    let open = method(
                        "agent.events.open",
                        json!({"target":"pane","instance":cli,"start":"process","reader":"r"}),
                    );
                    let log = s.api(open, &panes).unwrap()["log_id"].clone();
                    let check = |s: &mut Session, reason: &str, how: &str| {
                        s.round = Instant::now() - CONFLICT_INTERVAL;
                        let state = s.poll(&panes);
                        let page = s
                            .api(
                                method("agent.events", json!({"log_id":log,"reader":"r"})),
                                &panes,
                            )
                            .unwrap();
                        assert_eq!(page["paused"], reason, "{cli} {page}");
                        assert_eq!(page["recovery"], how, "{cli} {page}");
                        let stream = state["streams"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|v| v["log_id"] == log)
                            .unwrap();
                        assert_eq!(stream["recovery"], how);
                    };
                    assert!(!file.exists());
                    s.transfer = Some("handoff_interrupted");
                    check(&mut s, "awaiting_records", "next_turn");
                    let page = s
                        .api(
                            method("agent.events", json!({"log_id":log,"reader":"r"})),
                            &panes,
                        )
                        .unwrap();
                    assert_eq!(page["continuity_verified"], true, "{cli}: {page}");
                    if cli == "codex" {
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    fs::write(&file, "").unwrap();
                    check(&mut s, "awaiting_records", "next_turn");
                    if cli == "claude" {
                        fs::write(&file, lines(&[json!({"type":"file-history-snapshot"})]))
                            .unwrap();
                        check(&mut s, "awaiting_metadata", "next_turn");
                        let a = s.active.get_mut(log.as_str().unwrap()).unwrap();
                        a.identity.cli = "codex".into();
                        assert_eq!(a.page_recovery("awaiting_metadata"), "retry");
                        a.identity.cli = "claude".into();
                        s.active
                            .get_mut(log.as_str().unwrap())
                            .unwrap()
                            .waiting_since = Some(Instant::now() - METADATA_TIMEOUT);
                        check(&mut s, "awaiting_metadata_timeout", "next_turn");
                    } else {
                        fs::write(&file, "{").unwrap();
                        check(&mut s, "awaiting_records", "retry");
                    }
                    let mut rows = candidate_rows(cli);
                    for row in &mut rows {
                        row[if cli == "agy" {
                            "created_at"
                        } else {
                            "timestamp"
                        }] = json!("2099-01-01T00:00:00Z");
                    }
                    use std::io::Write;
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&file)
                        .unwrap()
                        .write_all(&lines(&rows).as_bytes()[usize::from(cli == "agy")..])
                        .unwrap();
                    s.round = Instant::now() - CONFLICT_INTERVAL;
                    s.poll(&panes);
                    let page = s
                        .api(
                            method("agent.events", json!({"log_id":log,"reader":"r"})),
                            &panes,
                        )
                        .unwrap();
                    assert!(
                        page["paused"].is_null() && page["last_seq"].as_u64().unwrap() > 0,
                        "{page}"
                    );
                    s.api(
                        method("agent.events.close", json!({"instance":cli,"log_id":log})),
                        &panes,
                    )
                    .unwrap();
                }
                return;
            }
            let mut rows = candidate_rows("agy");
            for row in &mut rows {
                row["created_at"] = json!("2099-01-01T00:00:00Z");
            }
            fs::write(&path, lines(&rows[..1])).unwrap();
            if mode == "old_checkpoint" {
                fs::write(&path, "").unwrap();
            }
            let id = Identity::capture(&p, "main", JournalStart::Process).unwrap();
            let log = s.db.register("instance", "reader", &json!(id)).unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_owned();
            s.load(&log, json!(id)).unwrap();
            let poll = |s: &mut Session, p: &Pane| {
                s.poll(&Panes::from([("pane".into(), p.clone())]));
            };
            let method = |m: &str, params: Value| {
                serde_json::from_value::<Request>(json!({"method":m,"params":params,"id":"check"}))
                    .unwrap()
                    .method
            };
            let read = |log: &str| method("agent.events", json!({"log_id":log,"reader":"reader"}));
            if mode == "unsampled" {
                let page = s.api(read(&log), &Panes::new()).unwrap();
                assert_eq!(page["paused"], "not_sampled");
                assert_eq!(page["recovery"], "retry");
                poll(&mut s, &p);
                assert!(s.api(read(&log), &Panes::new()).unwrap()["paused"].is_null());
                return;
            }
            if mode == "candidate" {
                // agy's presence lock confirms any file present at the first
                // sample. agy writes its transcript only with the first
                // response, so a job stopped before then has no verified prefix.
                p.session = None;
                fs::remove_file(&path).unwrap();
            }
            poll(&mut s, &p);
            if mode == "old_checkpoint" {
                for truncated in [false, true] {
                    if truncated {
                        fs::write(&path, lines(&rows[..1])).unwrap();
                        poll(&mut s, &p);
                        assert!(s.active[&log].lane.scan.verified_end.unwrap() > 0);
                        fs::write(&path, "").unwrap();
                    }
                    assert!(s.active[&log].lane.rev > 0);
                    s.db.mark_transfer().unwrap();
                    drop(s);
                    s = Session::resume(Store::open(&home.join("journal")).unwrap(), false)
                        .unwrap();
                    poll(&mut s, &p);
                    let page = s.api(read(&log), &Panes::new()).unwrap();
                    assert_eq!(page["continuity_verified"], false, "{page}");
                    assert_eq!(s.transfer, Some("handoff_interrupted"));
                    if truncated {
                        assert_eq!(s.db.fault(&log).unwrap(), Some("file_truncated"));
                    } else {
                        assert_eq!(page["paused"], "awaiting_records");
                    }
                }
                return;
            }
            if mode == "official" {
                for other in [
                    Identity {
                        start_ticks: id.start_ticks + 1,
                        ..id.clone()
                    },
                    Identity {
                        session: "other".into(),
                        ..id.clone()
                    },
                    Identity {
                        epoch: id.epoch + 1,
                        ..id.clone()
                    },
                ] {
                    assert!(s.record_hook(4, &other).is_err());
                }
                assert!(s.db.pending().unwrap().is_empty());
                s.record_hook(5, &id).unwrap();
                s.record_hook(5, &id).unwrap();
                assert_eq!(s.db.pending().unwrap().len(), 1);
                poll(&mut s, &p);
                assert!(s.db.pending().unwrap().is_empty());
                let page = s.api(read(&log), &Panes::new()).unwrap();
                let actions: Vec<_> = page["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|e| e["event"]["action"].as_str())
                    .collect();
                assert_eq!(actions, ["request_open", "request_withdraw"], "{page}");
                return;
            }
            if mode == "conflict" {
                for id in [11, 12] {
                    p.waiting.insert(id, Arc::new(AtomicBool::new(true)));
                }
                let panes = Panes::from([("pane".into(), p)]);
                let ask = |id: u64| {
                    method(
                        "agent.ingest",
                        json!({"log_id":log,"session_id":"main","turn_id":"t","id":"ask","action":"request_open","version":1,"request_id":id}),
                    )
                };
                s.api(ask(11), &panes).unwrap();
                assert_eq!(s.api(ask(12), &panes), Err(Failure("source_conflict")));
                assert_eq!(s.active[&log].error, Some("source_conflict"));
                assert_eq!(s.reconcile_requests(&panes), Ok(()));
                assert!(s.poll(&panes)["error"].is_null());
                return;
            }
            if matches!(mode, "fault" | "close") {
                let panes = Panes::from([("pane".into(), p.clone())]);
                fs::write(&path, lines(&rows[..3])).unwrap();
                poll(&mut s, &p);
                let old = s.api(read(&log), &panes).unwrap();
                assert_eq!(old["last_seq"], 2);
                s.db.ack(&log, "reader", 1).unwrap();
                if mode == "fault" {
                    fs::write(&path, "").unwrap();
                    poll(&mut s, &p);
                    assert_eq!(s.db.fault(&log).unwrap(), Some("file_truncated"));
                } else {
                    let close = |instance: &str| {
                        method(
                            "agent.events.close",
                            json!({"log_id":log,"instance":instance}),
                        )
                    };
                    assert_eq!(
                        s.api(close("other"), &panes),
                        Err(Failure("instance_mismatch"))
                    );
                    let result = s.api(close("instance"), &panes).unwrap();
                    assert_eq!(
                        result,
                        json!({"log_id":log,"instance":"instance","closed":true})
                    );
                    drop(s);
                    s = Session::open(&home.join("journal")).unwrap();
                    assert_eq!(s.api(close("instance"), &panes).unwrap(), result);
                    let page = s.api(read(&log), &panes).unwrap();
                    assert_eq!(page["ack"], 1);
                    assert_eq!(page["events"][0], old["events"][1]);
                    assert_eq!(page["events"][1]["event"]["reason"], "detached");
                }
                fs::write(&path, lines(&rows)).unwrap();
                let open = || {
                    method(
                        "agent.events.open",
                        json!({"target":"pane","instance":"new","reader":"reader","session_id":"main","start":"process"}),
                    )
                };
                let new = s.api(open(), &panes).unwrap()["log_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert_ne!(new, log);
                poll(&mut s, &p);
                drop(s);
                s = Session::open(&home.join("journal")).unwrap();
                assert_eq!(s.api(open(), &panes).unwrap()["log_id"], new);
                poll(&mut s, &p);
                let page = s.api(read(&new), &panes).unwrap();
                assert_eq!(page["last_seq"], 2, "{page}");
                assert_eq!(page["events"][1]["event"]["text"], "Choose?");
                // The original log can be detached after the replacement
                // already finished. Neither order may settle an input twice.
                let mut inputs = Vec::new();
                for (id, instance) in [(&new, "new"), (&log, "instance")] {
                    s.api(
                        method(
                            "agent.events.close",
                            json!({"log_id":id,"instance":instance}),
                        ),
                        &panes,
                    )
                    .unwrap();
                    let page = s.api(read(id), &panes).unwrap();
                    let rows = page["events"].as_array().unwrap();
                    assert_eq!(rows.last().unwrap()["event"]["type"], "exited");
                    for row in rows {
                        if matches!(row["event"]["type"].as_str(), Some("turn.ended" | "exited")) {
                            inputs.extend(
                                row["event"]["inputs"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .cloned(),
                            );
                        }
                    }
                }
                assert_eq!(inputs, vec![json!("0")], "{mode}");
                return;
            }
            if mode == "change" {
                p.epoch += 1;
                poll(&mut s, &p);
                drop(s);
                let mut s = Session::open(&home.join("journal")).unwrap();
                poll(&mut s, &p);
                let page = s.db.read(&log, "reader", None).unwrap();
                let events = page["events"].as_array().unwrap();
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e["event"]["type"] == "exited")
                        .count(),
                    1,
                    "{page}"
                );
                let exit = &events.last().unwrap()["event"];
                assert_eq!(exit["reason"], "binding_changed");
                assert_eq!(exit["turn_id"], "0");
                return;
            }
            if mode == "transfer" {
                for expected in [false, true] {
                    if !expected {
                        s.db.mark_transfer().unwrap();
                    }
                    drop(s);
                    s = Session::resume(Store::open(&home.join("journal")).unwrap(), expected)
                        .unwrap();
                    let read = || {
                        serde_json::from_value::<Request>(json!({"method":"agent.events","id":"q","params":{"log_id":log,"reader":"reader"}})).unwrap().method
                    };
                    assert_eq!(
                        s.api(read(), &Panes::new()).unwrap()["continuity_verified"],
                        false
                    );
                    let state = s.poll(&Panes::from([("pane".into(), p.clone())]));
                    assert_eq!(state["streams"][0]["continuity_verified"], true, "{state}");
                    assert_eq!(
                        s.api(read(), &Panes::new()).unwrap()["continuity_verified"],
                        true
                    );
                    assert_eq!(state["transfer"], "recovered");
                }
                return;
            }
            if mode == "duplicate" {
                let open = Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                    target: "pane".into(),
                    instance: "another".into(),
                    session_id: Some("main".into()),
                    reader: "other".into(),
                    start: JournalStart::Process,
                    features: Vec::new(),
                });
                assert_eq!(
                    s.api(open, &Panes::from([("pane".into(), p)])),
                    Err(Failure("instance_conflict"))
                );
                return;
            }
            p.epoch = 2;
            p.exited = true;
            // Keep the existing session for the pre-tick permission race.
            // The other jobs lose the pane's session when the shell returns.
            if mode != "request" {
                p.session = None;
            }
            poll(&mut s, &p);
            if matches!(mode, "restart" | "handoff") {
                if mode == "handoff" {
                    s.db.mark_transfer().unwrap();
                }
                drop(s);
                s = Session::resume(
                    Store::open(&home.join("journal")).unwrap(),
                    mode == "handoff",
                )
                .unwrap();
            }
            if mode == "bg" {
                use std::os::unix::process::CommandExt;
                let mut shell = std::process::Command::new("/bin/sleep")
                    .arg("20")
                    .process_group(0)
                    .spawn()
                    .unwrap();
                // SAFETY: this isolated PTY and its job group belong to the test.
                let rc = unsafe { libc::tcsetpgrp(0, shell.id() as i32) };
                p.status.idle = Some(71);
                p.status.agy.reply(u64::MAX, "Choose?");
                fs::write(&path, lines(&rows)).unwrap();
                poll(&mut s, &p);
                poll(&mut s, &p);
                assert!(s.active[&log].lane.observed.is_none());
                let page = s.db.read(&log, "reader", None).unwrap();
                shell.kill().unwrap();
                shell.wait().unwrap();
                assert_eq!(rc, 0);
                assert_eq!(page["last_seq"], 4, "{page}");
                return;
            }
            p.epoch = 3;
            p.exited = false;
            if mode == "wrong-agent" {
                p.cli = Some("codex".into());
                poll(&mut s, &p);
                assert_eq!(s.active[&log].reported, Some("agent_suspended"));
                p.cli = Some("agy".into());
                p.session = Some("another".into());
                poll(&mut s, &p);
                let page = s.db.read(&log, "reader", None).unwrap();
                assert_eq!(page["events"][0]["event"]["reason"], "binding_changed");
                return;
            }
            if mode == "candidate" {
                fs::write(&path, lines(&rows)).unwrap();
                poll(&mut s, &p);
                assert_eq!(s.active[&log].reported, Some("agent_suspended"));
                assert_eq!(s.db.read(&log, "reader", None).unwrap()["last_seq"], 0);
                return;
            }
            if mode == "request" {
                p.waiting.insert(9, Arc::new(AtomicBool::new(true)));
                let request = Method::AgentIngest(Ingest {
                    version: 1,
                    log_id: log.clone(),
                    session_id: "main".into(),
                    turn_id: "one".into(),
                    id: "ask".into(),
                    request_id: Some(9),
                    action: JournalAction::RequestOpen,
                });
                let panes = Panes::from([("pane".into(), p)]);
                assert_eq!(s.api(request, &panes).unwrap()["action"], "request_open");
                s.poll(&panes);
                assert_eq!(s.db.read(&log, "reader", None).unwrap()["last_seq"], 1);
                return;
            }
            poll(&mut s, &p);
            assert_eq!(s.db.checkpoint(&log).unwrap().1["resumed"], true);
            // No second SessionStart. Verify a later append too, after the
            // suspended flag has been cleared and the epoch persisted.
            fs::write(&path, lines(&rows[..3])).unwrap();
            poll(&mut s, &p);
            assert_eq!(s.db.read(&log, "reader", None).unwrap()["last_seq"], 2);
            fs::write(&path, lines(&rows)).unwrap();
            poll(&mut s, &p);
            let page = s.db.read(&log, "reader", None).unwrap();
            assert_eq!(page["last_seq"], 4, "{page}");
            assert_eq!(page["events"][3]["event"]["text"], "Choose?");
            assert!(page["paused"].is_null());
            assert_eq!(s.active[&log].identity.epoch, p.epoch);
            drop(s);
            let mut reopened = Session::open(&home.join("journal")).unwrap();
            assert_eq!(reopened.active[&log].lane.saved["resumed"], true);
            poll(&mut reopened, &p);
            assert_eq!(reopened.active[&log].identity.epoch, p.epoch);
            let page = reopened.db.read(&log, "reader", None).unwrap();
            assert_eq!(page["last_seq"], 4);
            assert!(page["paused"].is_null());
        });
    }

    // A resumed agy can finish its first turn before its hooks report the
    // conversation. The presence lock it holds from startup names the
    // conversation, so its stream reads without waiting for the report. A
    // conversation whose lock this process does not hold is never read, and a
    // Claude file still waits for the pane to report its session.
    #[test]
    fn agy_presence_lock_confirms_the_session_before_the_pane_reports_it() {
        platform::AgyHelp::with_foreground_agy(std::thread::current().name().unwrap(), || {
            let home = std::env::home_dir().unwrap();
            let pid = std::process::id();
            let brain = home.join(".gemini/antigravity-cli/brain");
            let mut agy_rows = candidate_rows("agy");
            for row in &mut agy_rows {
                row["created_at"] = json!("2099-01-01T00:00:00Z");
            }
            for session in ["main", "other"] {
                let path = brain.join(format!("{session}/.system_generated/logs/transcript.jsonl"));
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, lines(&agy_rows)).unwrap();
            }
            // The Claude registry proves which file this process writes.
            fs::create_dir_all(home.join(".claude/sessions")).unwrap();
            let registry = json!({"pid":pid,"procStart":platform::journal_birth(pid).unwrap().to_string(),
                "sessionId":"main","entrypoint":"cli","kind":"interactive","cwd":"/fixture"});
            fs::write(
                home.join(format!(".claude/sessions/{pid}.json")),
                registry.to_string(),
            )
            .unwrap();
            let claude = home.join(".claude/projects/-fixture/main.jsonl");
            fs::create_dir_all(claude.parent().unwrap()).unwrap();
            let mut claude_rows = candidate_rows("claude");
            for row in &mut claude_rows {
                row["timestamp"] = json!("2099-01-01T00:00:00.123Z");
            }
            fs::write(&claude, lines(&claude_rows)).unwrap();

            let pane = |cli: &str, session: Option<&str>| {
                Panes::from([(
                    "pane".to_string(),
                    Pane {
                        child: pid,
                        epoch: 1,
                        imported_without_epoch: false,
                        cli: Some(cli.into()),
                        session: session.map(String::from),
                        held: false,
                        status: Status::default(),
                        exited: false,
                        waiting: HashMap::new(),
                    },
                )])
            };
            let open = |s: &mut Session, panes: &Panes, session: &str| {
                let opened = s.api(
                    Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                        target: "pane".into(),
                        instance: session.into(),
                        reader: "r".into(),
                        session_id: Some(session.into()),
                        start: JournalStart::Process,
                        features: Vec::new(),
                    }),
                    panes,
                );
                opened.unwrap()["log_id"].as_str().unwrap().to_owned()
            };

            // Every step of the open turn is read without any report.
            let unreported = pane("agy", None);
            let mut s = Session::open(&home.join("journal-agy")).unwrap();
            let log = open(&mut s, &unreported, "main");
            let state = s.poll(&unreported);
            let page = s.db.read(&log, "r", None).unwrap();
            assert_eq!(page["last_seq"], 4, "{page}");
            assert_eq!(page["events"][3]["event"]["text"], "Choose?", "{page}");
            assert!(state["streams"][0]["paused"].is_null(), "{state}");
            // The lock also confirms the tail of a renamed file, read from its
            // pinned descriptor before the new name is reported.
            let path = brain.join("main/.system_generated/logs/transcript.jsonl");
            let mut tail = agy_rows[4].clone();
            tail["step_index"] = json!(5);
            tail["content"] = json!("after");
            use std::io::Write;
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(lines(&[tail]).as_bytes())
                .unwrap();
            let renamed = path.with_extension("next");
            fs::write(&renamed, lines(&agy_rows)).unwrap();
            fs::rename(&renamed, &path).unwrap();
            let state = s.poll(&unreported);
            let page = s.db.read(&log, "r", None).unwrap();
            assert_eq!(page["last_seq"], 5, "{page}");
            assert_eq!(page["events"][4]["event"]["text"], "after", "{page}");
            assert_eq!(state["streams"][0]["paused"], "source_changed", "{state}");

            // The process holds no lock for this conversation.
            let mut s = Session::open(&home.join("journal-other")).unwrap();
            let log = open(&mut s, &unreported, "other");
            let state = s.poll(&unreported);
            assert_eq!(s.db.read(&log, "r", None).unwrap()["last_seq"], 0);
            assert_eq!(
                state["streams"][0]["paused"], "ownership_unverified",
                "{state}"
            );

            // Claude's owner names a file, not the session the pane runs.
            let mut s = Session::open(&home.join("journal-claude")).unwrap();
            let log = open(&mut s, &pane("claude", None), "main");
            for _ in 0..2 {
                s.poll(&pane("claude", None));
            }
            assert_eq!(s.db.read(&log, "r", None).unwrap()["last_seq"], 0);
            s.poll(&pane("claude", Some("main")));
            let page = s.db.read(&log, "r", None).unwrap();
            assert!(page["last_seq"].as_u64().unwrap() > 0, "{page}");
        });
    }

    #[test]
    fn managed_pty_recovers_offline_and_reopens_exclusively() {
        platform::AgyHelp::with_foreground_agy("app::transcripts::durable::worker::tests::managed_pty_recovers_offline_and_reopens_exclusively", exercise_offline);
    }
    #[test]
    fn status_handoff_requires_a_new_idle_observation_without_a_client() {
        platform::AgyHelp::with_foreground_agy("app::transcripts::durable::worker::tests::status_handoff_requires_a_new_idle_observation_without_a_client", exercise_status_handoff);
    }

    #[test]
    fn fresh_binding_preserves_boundary_across_restart() {
        platform::AgyHelp::with_foreground_agy("app::transcripts::durable::worker::tests::fresh_binding_preserves_boundary_across_restart",exercise_fresh);
    }
    fn exercise_fresh() {
        let home = std::env::home_dir().unwrap();
        let path =
            home.join(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        let mut rows = candidate_rows("agy");
        for row in &mut rows {
            row["created_at"] = json!("2099-01-01T00:00:00Z");
        }
        let mut panes = Panes::from([(
            "pane".into(),
            Pane {
                child: std::process::id(),
                epoch: 7,
                imported_without_epoch: false,
                cli: Some("agy".into()),
                session: None,
                held: false,
                exited: false,
                status: Status {
                    idle: Some(1),
                    background: false,
                    agy: {
                        let mut proof = crate::terminal::state::AgyProof::default();
                        proof.reply(u64::MAX, "Choose?");
                        proof
                    },
                },
                waiting: HashMap::new(),
            },
        )]);
        let open = |start| {
            Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                target: "pane".into(),
                instance: "fresh".into(),
                reader: "r".into(),
                session_id: None,
                start,
                features: Vec::new(),
            })
        };
        for case in ["existing", "known", "copied", "new", "resumed"] {
            let root = home.join(case);
            let mut s = Session::open(&root).unwrap();
            assert_eq!(
                s.api(open(JournalStart::Takeover), &panes),
                Err(Failure("session_required"))
            );
            panes.get_mut("pane").unwrap().session = (case == "known").then(|| "main".into());
            if matches!(case, "existing" | "known") {
                fs::write(&path, lines(&rows)).unwrap()
            } else {
                fs::remove_file(&path).unwrap();
            }
            let result = s.api(open(JournalStart::Process), &panes).unwrap();
            let log = result["log_id"].as_str().unwrap();
            assert_eq!(result["binding"]["session"].is_null(), case != "known");
            drop(s);
            std::thread::sleep(Duration::from_millis(20));
            if matches!(case, "new" | "resumed") {
                fs::write(&path, lines(&rows)).unwrap()
            }
            if case == "copied" {
                let mut old = rows.clone();
                old[0]["created_at"] = json!("2000-01-01T00:00:00Z");
                fs::write(&path, lines(&old)).unwrap()
            }
            let mut s = Session::open(&root).unwrap();
            assert_eq!(s.api(open(JournalStart::Process), &panes).unwrap(), result);
            s.poll(&panes);
            assert_eq!(s.db.read(log, "r", None).unwrap()["last_seq"], 0);
            if case == "resumed" {
                panes.get_mut("pane").unwrap().exited = true;
                s.poll(&panes);
                drop(s);
                s = Session::open(&root).unwrap();
                let pane = panes.get_mut("pane").unwrap();
                pane.exited = false;
                pane.epoch += 1;
            }
            panes.get_mut("pane").unwrap().session = Some("main".into());
            s.poll(&panes);
            s.poll(&panes);
            assert_eq!(s.db.binding(log).unwrap()["session"], "main");
            assert!(s.verified.is_empty());
            drop(s);
            let mut s = Session::open(&root).unwrap();
            s.poll(&panes);
            let page = s.db.read(log, "r", None).unwrap();
            if case == "new" {
                let p = panes.get_mut("pane").unwrap();
                p.exited = true;
                p.session = None;
                let state = s.poll(&panes);
                assert!(state["streams"][0]["paused"].is_null(), "{state}");
                let p = panes.get_mut("pane").unwrap();
                p.exited = false;
                p.session = Some("main".into());
                s.poll(&panes);
            }
            if !matches!(case, "new" | "resumed") {
                assert_eq!(page["paused"], "history_conflict", "{case}");
                assert_eq!(page["last_seq"], 0);
                assert_eq!(page["gap_from_byte"], 0);
                if case == "existing" {
                    let Method::AgentJournalOpen(mut next) = open(JournalStart::Process) else {
                        unreachable!()
                    };
                    next.instance = "replacement".into();
                    next.session_id = Some("main".into());
                    let result = s.api(Method::AgentJournalOpen(next), &panes).unwrap();
                    s.poll(&panes);
                    assert!(
                        s.db.read(result["log_id"].as_str().unwrap(), "r", None)
                            .unwrap()["last_seq"]
                            .as_u64()
                            .unwrap()
                            > 0
                    );
                }
            } else {
                assert_eq!(page["last_seq"], 5, "{page}");
                let Method::AgentJournalOpen(mut explicit) = open(JournalStart::Process) else {
                    unreachable!()
                };
                explicit.session_id = Some("main".into());
                assert_eq!(
                    s.api(Method::AgentJournalOpen(explicit), &panes).unwrap()["log_id"],
                    log
                );
                assert_eq!(
                    page["events"][4]["event"]["final"],
                    page["events"][3]["source_id"]
                );
                let read = || {
                    Method::AgentJournalRead(crate::api::schema::JournalRead {
                        log_id: log.into(),
                        reader: "r".into(),
                        after_seq: None,
                        wait_ms: None,
                        wait_while_paused: None,
                    })
                };
                s.api(read(), &panes).unwrap();
                assert!(s.verified.is_empty());
                panes.get_mut("pane").unwrap().session = Some("different".into());
                s.poll(&panes);
                assert_eq!(s.db.fault(log).unwrap(), Some("binding_changed"));
                assert_eq!(s.db.binding(log).unwrap()["session"], "main");
            }
        }
    }

    fn exercise_status_handoff() {
        let home = std::env::home_dir().unwrap();
        let root = home.join("journal");
        let path =
            home.join(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        let mut rows = candidate_rows("agy");
        for row in &mut rows {
            row["created_at"] = json!("2099-01-01T00:00:00Z");
        }
        fs::write(&path, lines(&rows)).unwrap();
        let mut panes = Panes::from([(
            "pane".into(),
            Pane {
                child: std::process::id(),
                epoch: 7,
                imported_without_epoch: false,
                cli: Some("agy".into()),
                session: Some("main".into()),
                held: false,
                exited: false,
                status: Status {
                    idle: Some(1),
                    background: false,
                    agy: {
                        let mut proof = crate::terminal::state::AgyProof::default();
                        proof.reply(u64::MAX, "Choose?");
                        proof
                    },
                },
                waiting: HashMap::new(),
            },
        )]);
        let mut original = Session::open(&root).unwrap();
        let stream = original
            .api(
                Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                    target: "pane".into(),
                    instance: "lab".into(),
                    reader: "offline".into(),
                    session_id: Some("main".into()),
                    start: JournalStart::Process,
                    features: Vec::new(),
                }),
                &panes,
            )
            .unwrap();
        let log = stream["log_id"].as_str().unwrap();
        original.poll(&panes);
        assert_eq!(original.active[log].lane.observed.unwrap().0, 1);
        original.db.mark_transfer().unwrap();
        assert!(matches!(Store::open(&root), Err(Failure("writer_busy"))));
        drop(original);
        let mut successor = Session::resume(Store::open(&root).unwrap(), true).unwrap();
        assert_eq!(successor.transfer, Some("verified"));
        panes.get_mut("pane").unwrap().status = Status {
            idle: Some(2),
            ..Default::default()
        };
        successor.poll(&panes);
        assert_eq!(
            successor.db.read(log, "offline", None).unwrap()["last_seq"],
            4
        );
        successor.poll(&panes);
        successor.poll(&panes);
        assert!(successor.verified.is_empty());
        let page = successor
            .api(
                Method::AgentJournalRead(crate::api::schema::JournalRead {
                    log_id: log.into(),
                    reader: "offline".into(),
                    after_seq: None,
                    wait_ms: None,
                    wait_while_paused: None,
                }),
                &panes,
            )
            .unwrap();
        assert!(successor.verified.contains("agy"));
        assert_eq!(page["last_seq"], 5);
        assert_eq!(
            page["events"][4]["event"]["final"],
            page["events"][3]["source_id"]
        );
    }

    fn exercise_offline() {
        let home = std::env::home_dir().unwrap();
        let root = home.join("journal");
        let path =
            home.join(".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl");
        let mut s = Session::open(&root).unwrap();
        let wait = Arc::new(AtomicBool::new(true));
        let pane = Pane {
            child: std::process::id(),
            epoch: 7,
            imported_without_epoch: false,
            cli: Some("agy".into()),
            session: None,
            held: false,
            status: Status::default(),
            exited: false,
            waiting: HashMap::from([(99, wait.clone())]),
        };
        let mut panes = Panes::from([("pane".to_string(), pane)]);
        let rows = candidate_rows("agy");
        let mut events = vec![rows[0].clone()];
        for n in 1..=300 {
            let mut e = rows[1].clone();
            e["step_index"] = json!(n);
            events.push(e);
        }
        for event in &mut events {
            event["created_at"] = json!("2099-01-01T00:00:00Z");
        }
        fs::write(&path, lines(&events)).unwrap();
        let open = || {
            Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                target: "pane".into(),
                instance: "first".into(),
                reader: "adapter".into(),
                session_id: Some("main".into()),
                start: JournalStart::Process,
                features: Vec::new(),
            })
        };
        let pane = &panes["pane"];
        for bad in ["", "../main"] {
            assert_eq!(
                Identity::capture(pane, bad, JournalStart::Process),
                Err(Failure("binding_mismatch"))
            );
        }
        let identity = Identity::capture(pane, "main", JournalStart::Process).unwrap();
        assert!(identity.matches(pane));
        for wrong in [
            Pane {
                cli: Some("shell".into()),
                ..pane.clone()
            },
            Pane {
                exited: true,
                ..pane.clone()
            },
            Pane {
                session: Some("foreign".into()),
                ..pane.clone()
            },
        ] {
            assert_eq!(
                Identity::capture(&wrong, "main", JournalStart::Process),
                Err(Failure("binding_mismatch"))
            );
        }
        for wrong in [
            Pane {
                child: pane.child + 1,
                ..pane.clone()
            },
            Pane {
                cli: Some("codex".into()),
                ..pane.clone()
            },
            Pane {
                epoch: pane.epoch + 1,
                ..pane.clone()
            },
            Pane {
                session: Some("foreign".into()),
                ..pane.clone()
            },
        ] {
            assert!(!identity.matches(&wrong));
        }
        let id = s.api(open(), &panes).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.poll(&panes);
        s.poll(&panes);
        // The presence lock confirms the session before the pane reports it.
        let before_report = s.db.read(&id, "adapter", None).unwrap()["last_seq"].clone();
        assert!(before_report.as_u64().unwrap() > 0, "{before_report}");
        panes.get_mut("pane").unwrap().session = Some("main".into());
        for _ in 0..12 {
            s.poll(&panes);
        }
        assert_eq!(s.db.read(&id, "adapter", None).unwrap()["last_seq"], 300);
        let send = |s: &mut Session, action, idn: usize, request_id| {
            s.api(
                Method::AgentIngest(Ingest {
                    log_id: id.clone(),
                    version: 1,
                    session_id: "main".into(),
                    turn_id: "turn".into(),
                    id: format!("id-{idn}"),
                    action,
                    request_id,
                }),
                &panes,
            )
            .unwrap()["seq"]
                .as_u64()
                .unwrap()
        };
        for n in 0..300 {
            assert_eq!(
                send(&mut s, JournalAction::ToolStart, n, None),
                301 + n as u64
            );
        }
        assert_eq!(send(&mut s, JournalAction::RequestOpen, 300, Some(99)), 601);
        assert!(Session::open(&root).is_err());
        drop(s);
        wait.store(false, Ordering::Release);
        let mut s = Session::open(&root).unwrap();
        s.poll(&panes);
        assert_eq!(s.api(open(), &panes).unwrap()["log_id"], id);
        assert_eq!(s.db.read(&id, "adapter", None).unwrap()["last_seq"], 602);
        assert_eq!(send(&mut s, JournalAction::RequestOpen, 300, Some(99)), 602);
        let mut n = 0;
        while n < 602 {
            let page = s.db.read(&id, "adapter", Some(n)).unwrap();
            let entries = page["events"].as_array().unwrap();
            assert!(!entries.is_empty());
            for e in entries {
                n += 1;
                assert_eq!(e["seq"], n);
                let body = &e["event"];
                match n {
                    1..=300 => {
                        assert_eq!(body["step_index"], n);
                        assert_eq!(body["text"], "waiting");
                    }
                    301..=600 => {
                        assert_eq!(body["id"], format!("id-{}", n - 301));
                        assert_eq!(body["action"], "tool_start");
                    }
                    601 => assert_eq!(body["action"], "request_open"),
                    602 => assert_eq!(body["action"], "request_withdraw"),
                    _ => panic!("unexpected duplicate"),
                }
            }
        }
        s.db.ack(&id, "adapter", 602).unwrap();
        drop(s);
        let mut s = Session::open(&root).unwrap();
        assert_eq!(
            s.db.read(&id, "adapter", None).unwrap()["events"],
            json!([])
        );
        assert_eq!(s.db.ack(&id, "adapter", 602).unwrap()["ack"], 602);
        let pane = &panes["pane"];
        let original = s.active[&id].identity.clone();
        let a = s.active.get_mut(&id).unwrap();
        let rev = a.lane.rev;
        a.error = Some("retry_storage");
        a.lane.rev = rev + 1;
        a.lane.closed = true;
        s.poll(&panes);
        assert_eq!(s.active[&id].lane.rev, rev);
        let a = s.active.get_mut(&id).unwrap();
        a.error = Some("awaiting_metadata");
        a.waiting_since = Some(Instant::now() - METADATA_TIMEOUT);
        a.retry = Some(Instant::now() + CONFLICT_INTERVAL);
        assert_eq!(
            s.poll(&panes)["streams"][0]["paused"],
            "awaiting_metadata_timeout"
        );
        let a = s.active.get_mut(&id).unwrap();
        a.retry = None;
        let saved = std::mem::take(&mut a.lane);
        a.identity.start = JournalStart::Takeover;
        assert_eq!(
            a.step(&mut s.db, &id, Some(pane), &Sweep::new(Instant::now())),
            Err(Failure("takeover_pending"))
        );
        // SAFETY: getppid returns the current process's parent.
        let parent = unsafe { libc::getppid() } as u32;
        a.identity = Identity {
            pid: parent,
            start_ticks: platform::journal_birth(parent).unwrap(),
            ..original.clone()
        };
        assert_eq!(
            a.step(&mut s.db, &id, Some(pane), &Sweep::new(Instant::now())),
            Err(Failure("ownership_unverified"))
        );
        a.identity = original.clone();
        a.lane = saved;
        for broken in [
            Identity {
                boot: "different".into(),
                ..original.clone()
            },
            Identity {
                born: 0,
                ..original.clone()
            },
            Identity {
                start_ticks: 0,
                ..original.clone()
            },
        ] {
            let log =
                s.db.register(&generation(), "a", &serde_json::to_value(&broken).unwrap())
                    .unwrap()["log_id"]
                    .as_str()
                    .unwrap()
                    .to_string();
            let mut active = Active {
                identity: broken,
                lane: Lane::default(),
                error: None,
                retry: None,
                waiting_since: None,
                suspended: false,
                takeover_idle: None,
                reported: None,
            };
            let result = active.step(&mut s.db, &log, Some(pane), &Sweep::new(Instant::now()));
            if active.identity.born == 0 {
                // A different shell identity does not prove the agent died.
                assert_eq!(result, Err(Failure("ownership_unverified")));
                assert!(!active.lane.closed);
                assert_eq!(s.db.read(&log, "a", None).unwrap()["events"], json!([]));
                continue;
            }
            result.unwrap();
            assert!(active.lane.closed);
            assert_eq!(
                s.db.read(&log, "a", None).unwrap()["events"][0]["event"]["type"],
                "exited"
            );
        }
        for altered in [
            Pane {
                epoch: 0,
                ..pane.clone()
            },
            Pane {
                session: Some("other".into()),
                ..pane.clone()
            },
        ] {
            assert_eq!(
                s.active.get_mut(&id).unwrap().step(
                    &mut s.db,
                    &id,
                    Some(&altered),
                    &Sweep::new(Instant::now())
                ),
                Err(Failure("binding_changed"))
            );
        }
        let mut legacy = panes.clone();
        let old = legacy.get_mut("pane").unwrap();
        old.epoch = 0;
        old.imported_without_epoch = true;
        s.resolve_imports(&mut legacy).unwrap();
        assert_eq!(legacy["pane"].epoch, 7);
        assert_eq!(s.api(open(), &legacy).unwrap()["log_id"], id);
        let mut current = panes.clone();
        current.get_mut("pane").unwrap().epoch = 0;
        s.resolve_imports(&mut current).unwrap();
        assert_eq!(s.api(open(), &current), Err(Failure("instance_conflict")));
        // Only the low-level fixture can create two checkpoints for the
        // same process. Exercise API reopens before injecting the second.
        let mut takeover = Lane::default();
        let b = original.binding();
        assert_eq!(
            takeover.takeover(
                &mut s.db,
                &id,
                &b,
                (0, original.start_ticks),
                Status::default()
            ),
            Err(Failure("ownership_unverified"))
        );
        let new_log =
            s.db.register(
                "takeover",
                "reader",
                &serde_json::to_value(&original).unwrap(),
            )
            .unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_string();
        takeover
            .takeover(
                &mut s.db,
                &new_log,
                &b,
                (original.pid, original.start_ticks),
                Status::default(),
            )
            .unwrap();
        let snap =
            platform::owned_transcript(b.child, &b.cli, &b.session, &Default::default()).unwrap();
        takeover
            .page(
                &mut s.db,
                &new_log,
                &b,
                snap,
                true,
                false,
                &Sweep::new(Instant::now()),
            )
            .ok();
        assert_eq!(s.db.read(&new_log, "reader", None).unwrap()["last_seq"], 0);
        s.poll(&panes);
        let mut extra = events.last().unwrap().clone();
        extra["step_index"] = json!(301);
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(lines(&[extra]).as_bytes())
            .unwrap();
        let old = path.with_extension("old");
        fs::rename(&path, old).unwrap();
        fs::write(&path, lines(&events)).unwrap();
        let state = s.poll(&panes);
        assert_eq!(state["streams"][0]["paused"], "source_changed");
        assert!(state["streams"][0]["gap_from_byte"].is_number());
        let page = s.db.read(&id, "adapter", None).unwrap();
        assert_eq!(page["events"][0]["event"]["step_index"], 301);
        assert_eq!(page["paused"], "source_changed");
        drop(s);
        let s = Session::open(&root).unwrap();
        assert_eq!(s.active[&id].error, Some("source_changed"));
        // The takeover checkpoint still names the old inode, but this
        // imported worker has no old descriptor from which to drain it.
        let mut s = s;
        s.resolve_imports(&mut legacy).unwrap();
        s.poll(&legacy);
        let page = s.db.read(&new_log, "reader", None).unwrap();
        assert_eq!(page["paused"], "source_changed", "{page}");
        assert!(page["gap_from_byte"].is_number(), "{page}");
        assert_eq!(page["events"], json!([]));
    }
}

#[cfg(test)]
mod owned_rollouts {
    use super::*;
    use crate::api::schema::JournalOpen;
    use crate::transcript::tests::{codex, lines, message};
    use std::{
        fs,
        io::{BufRead, BufReader},
        process::Command,
    };

    #[tokio::test]
    async fn reply_hook_verifies_the_last_reply_before_exit() {
        hook_exit(false);
    }

    #[tokio::test]
    async fn reply_hook_does_not_admit_a_finished_successor() {
        hook_exit(true);
    }

    fn hook_exit(successor: bool) {
        use crate::transcript::tests::{complete, start};
        use std::{io::Write, os::unix::fs::OpenOptionsExt};

        struct Fixture(Box<dyn portable_pty::Child + Send + Sync>);
        impl Fixture {
            fn finish(mut self) {
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    if let Some(status) = self.0.try_wait().unwrap() {
                        assert!(status.success(), "{status:?}");
                        return;
                    }
                    assert!(Instant::now() < until, "fixture did not exit");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                if matches!(self.0.try_wait(), Ok(None)) {
                    let _ = self.0.kill();
                    let until = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < until && matches!(self.0.try_wait(), Ok(None)) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }

        let Some(home) = crate::app::transcripts::tests::isolated_home() else {
            return;
        };
        let path = home.join(".codex/sessions/2099/01/01/rollout-test-main.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut rows = codex();
        rows[1]["payload"]["started_at"] = json!(4102444800_u64);
        fs::write(&path, lines(&rows)).unwrap();
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        // Keep the PTY for foreground ownership, but keep both commands
        // off its line discipline. The shell holds fd 3 until the ack.
        let control = home.join("control");
        let written = home.join("written");
        Fixture(Box::new(
            Command::new("mkfifo").arg(&control).spawn().unwrap(),
        ))
        .finish();
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.args([
            "-ec",
            r#"exec 3>>"$1" 4<"$3"
read -r go <&4
test "$go" = write
printf '%s' "$2" >&3
: > "$4"
read -r line <&4
test "$line" = /exit"#,
            "fixture",
            path.to_str().unwrap(),
            &lines(&[
                message("one", "last", "final_answer", "original"),
                complete("one", "original"),
            ]),
            control.to_str().unwrap(),
            written.to_str().unwrap(),
        ]);
        let child = Fixture(pair.slave.spawn_command(cmd).unwrap());
        drop(pair.slave);
        let pid = child.0.process_id().unwrap();
        // Opening the writer succeeds only after the shell has opened
        // the transcript and reached the FIFO reader.
        let until = Instant::now() + Duration::from_secs(10);
        let mut input = loop {
            match fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&control)
            {
                Ok(file) => break file,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("fixture control: {e}"),
            }
        };
        let root = home.join("journal");
        let (mut app, terminal, target) = crate::app::transcripts::tests::bound_app();
        app.terminal_runtimes
            .get(&terminal)
            .unwrap()
            .test_set_child_pid(pid);
        app.transcripts.journal.start(root.clone());
        let (tx, rx) = mpsc::channel();
        app.dispatch_journal(
            Request {
                id: "open".into(),
                method: Method::AgentJournalOpen(JournalOpen {
                    target: target.clone(),
                    instance: "test".into(),
                    reader: "reader".into(),
                    session_id: Some("main".into()),
                    start: JournalStart::Process,
                    features: Vec::new(),
                }),
            },
            tx.clone(),
        );
        let receive = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let opened: Value = serde_json::from_str(&receive()).unwrap();
        let log = opened["result"]["stream"]["log_id"].as_str().unwrap();
        app.poll_journal();
        app.transcripts.journal.wait_for_open().unwrap();
        // No periodic tick runs between writing the reply and reaping the process.
        writeln!(input, "write").unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !written.exists() {
            assert!(Instant::now() < until, "fixture did not write the reply");
            std::thread::sleep(Duration::from_millis(5));
        }
        let end = path.metadata().unwrap().len();
        // A reply with the journal temporarily unavailable must still get its
        // normal response and leave the live reader untouched.
        if successor {
            fs::rename(root.join("events.db"), root.join("moved")).unwrap();
            app.acknowledge_reply_hook(&target, tx.clone(), "unavailable".into());
            assert_eq!(receive(), "unavailable");
            fs::rename(root.join("moved"), root.join("events.db")).unwrap();
        }
        app.transcripts.journal.panes.lock().unwrap().clear();
        app.acknowledge_reply_hook(&target, tx, "ack".into());
        assert_eq!(receive(), "ack");
        writeln!(input, "/exit").unwrap();
        child.finish();
        if successor {
            let mut late = start("two");
            late[0]["payload"]["started_at"] = json!(4102444801_u64);
            late.push(message("two", "late", "commentary", "foreign"));
            Fixture(Box::new(
                Command::new("/bin/sh")
                    .args(["-c", r#"printf '%s' "$2" >> "$1""#, "successor"])
                    .arg(&path)
                    .arg(lines(&late))
                    .spawn()
                    .unwrap(),
            ))
            .finish();
        }
        app.poll_journal();
        app.transcripts.journal.close();
        let page = Store::open(&root)
            .unwrap()
            .read(log, "reader", None)
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert!(!events.is_empty(), "{page}");
        assert_eq!(events[0]["event"]["text"], "original", "{page}");
        assert_eq!(events[0]["event"]["phase"], "final");
        assert_eq!(events[1]["event"]["type"], "turn.ended");
        assert_eq!(events.len(), 3, "{page}");
        let exit = &events[2]["event"];
        assert_eq!(exit["type"], "exited");
        assert_eq!(exit["drain_complete"], !successor, "{page}");
        if successor {
            assert_eq!(exit["tail_excluded"], true);
            assert_eq!(exit["gap_from_byte"], end);
            assert_eq!(page["gap_from_byte"], end);
        } else {
            assert!(page["gap_from_byte"].is_null());
        }
    }

    // A version that rejects the first line of a rollout stops at offset 0, and
    // that line never changes. A later version that accepts it must continue
    // the same stream from there, with the turns that ended during the pause.
    #[test]
    fn stream_paused_on_an_unverified_thread_continues_once_it_is_accepted() {
        let Some(home) = crate::app::transcripts::tests::isolated_home() else {
            return;
        };
        for start in [JournalStart::Process, JournalStart::Takeover] {
            accepted_thread(&home, start);
        }
    }
    fn accepted_thread(home: &std::path::Path, start: JournalStart) {
        use crate::transcript::tests::{complete, start as turn};
        use std::{io::Write, os::unix::fs::FileExt};
        let takeover = start == JournalStart::Takeover;
        let session = if takeover { "taken" } else { "kept" };
        let text = |rows: &[Value]| lines(rows).replace("main", session);
        let mut rows = codex();
        rows[0]["payload"]["source"] = json!("vscode");
        rows[0]["payload"]["originator"] = json!("Codex Desktop");
        rows[1]["payload"]["started_at"] = json!(4102444800_u64);
        let accepted = text(&rows[..1]);
        // The checkpoint does not record which field was rejected, so an
        // unknown source of the same length stands for the earlier version.
        let rejected = accepted.replace("vscode", "reject");
        assert_eq!(accepted.len(), rejected.len());
        // A takeover checks the 4 KiB before it, which must not change either.
        let padding = json!({"type":"response_item","payload":{"private":"x".repeat(4096)}});

        let dir = home.join(".codex/sessions/2099/01/01");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-fixture-{session}.jsonl"));
        fs::write(&path, rejected + &text(&[padding]) + &text(&rows[1..])).unwrap();
        let length = || path.metadata().unwrap().len();
        // Only the shell keeps the rollout open while the worker reads it.
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.args([
            "-c",
            "exec 3>>\"$1\"; echo ready; read -r line",
            "fixture",
            path.to_str().unwrap(),
        ]);
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut ready = String::new();
        BufReader::new(pair.master.try_clone_reader().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        let panes = Panes::from([(
            "pane".into(),
            Pane {
                child: child.process_id().unwrap(),
                epoch: 1,
                imported_without_epoch: false,
                cli: Some("codex".into()),
                session: Some(session.into()),
                held: false,
                status: Status::default(),
                exited: false,
                waiting: HashMap::new(),
            },
        )]);

        let root = home.join(format!("journal-{session}"));
        let mut s = Session::open(&root).unwrap();
        let opened = s.api(
            Method::AgentJournalOpen(JournalOpen {
                target: "pane".into(),
                instance: "instance".into(),
                reader: "reader".into(),
                session_id: Some(session.into()),
                start,
                features: Vec::new(),
            }),
            &panes,
        );
        let log = opened.unwrap()["log_id"].as_str().unwrap().to_owned();
        s.poll(&panes);
        let mut second = turn("two");
        second[0]["payload"]["started_at"] = json!(4102444801_u64);
        second.push(message("two", "b", "final_answer", "second"));
        second.push(complete("two", "second"));
        let first = vec![
            message("one", "a", "final_answer", "first"),
            complete("one", "first"),
        ];
        for rows in [first, second] {
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(text(&rows).as_bytes())
                .unwrap();
            // Sample again at once, so the checkpoint covers the whole file.
            s.round = Instant::now() - CONFLICT_INTERVAL;
            s.active.get_mut(&log).unwrap().retry = None;
            let state = s.poll(&panes);
            assert_eq!(state["streams"][0]["paused"], "unverified_thread");
            assert_eq!(state["streams"][0]["position"], 0, "{state}");
        }
        assert_eq!(s.db.read(&log, "reader", None).unwrap()["last_seq"], 0);
        assert_eq!(
            s.db.checkpoint(&log).unwrap().1["verified_end"],
            length(),
            "{session}"
        );
        drop(s);

        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .write_all_at(accepted.as_bytes(), 0)
            .unwrap();
        let mut s = Session::open(&root).unwrap();
        let state = s.poll(&panes);
        // The pane of this test never reads idle, which a takeover waits for.
        let paused = takeover.then_some("waiting_for_idle");
        assert_eq!(state["streams"][0]["paused"], json!(paused), "{state}");
        assert_eq!(state["streams"][0]["log_id"], log, "{state}");
        assert_eq!(state["streams"][0]["continuity_verified"], true, "{state}");
        assert_eq!(state["streams"][0]["position"], length(), "{state}");
        let page = s.db.read(&log, "reader", None).unwrap();
        let published: Vec<_> = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let e = &e["event"];
                json!([e["turn_id"], e["type"], e["phase"], e["text"], e["reason"]])
            })
            .collect();
        // The first turn ran when the takeover began, and answered after it.
        let expected = [
            json!(["one", "reply", "final", "first", null]),
            json!(["one", "turn.ended", null, null, "completed"]),
            json!(["two", "reply", "final", "second", null]),
            json!(["two", "turn.ended", null, null, "completed"]),
        ];
        assert_eq!(published, expected, "{page}");
        drop(pair.master);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn journal_cost_with_one_and_fifteen_owned_rollouts() {
        let Some(path) = std::env::var_os("HERDR_JOURNAL_FIXTURE") else {
            let root = std::env::temp_dir().join(generation());
            fs::create_dir(&root).unwrap();
            let out=Command::new(std::env::current_exe().unwrap()).args(["--exact","app::transcripts::durable::worker::owned_rollouts::journal_cost_with_one_and_fifteen_owned_rollouts","--nocapture"])
                .env("HERDR_JOURNAL_FIXTURE",&root).env("HOME",&root).output().unwrap();
            fs::remove_dir_all(root).unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            println!("{text}");
            assert!(
                out.status.success() && text.contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        };
        let home = PathBuf::from(path);
        assert_eq!(std::env::home_dir().unwrap(), home);
        let dir = home.join(".codex/sessions/2099/01/01");
        fs::create_dir_all(&dir).unwrap();
        for count in [1, 15] {
            let mut session = Session::open(&home.join(count.to_string())).unwrap();
            let mut panes = Panes::new();
            let mut writers = Vec::new();
            let mut logs = Vec::new();
            for n in 0..count {
                let name = format!("stream-{count}-{n}");
                let mut rows = codex();
                rows[1]["payload"]["started_at"] = json!(4102444800_u64);
                rows.push(message("one", "initial", "commentary", "hello"));
                let path = dir.join(format!("rollout-fixture-{name}.jsonl"));
                fs::write(&path, lines(&rows).replace("main", &name)).unwrap();
                let pair = portable_pty::native_pty_system()
                    .openpty(portable_pty::PtySize::default())
                    .unwrap();
                let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
                cmd.args([
                    "-c",
                    "exec 3>>\"$1\"; echo ready; read -r line",
                    "fixture",
                    path.to_str().unwrap(),
                ]);
                let child = pair.slave.spawn_command(cmd).unwrap();
                drop(pair.slave);
                let mut ready = String::new();
                BufReader::new(pair.master.try_clone_reader().unwrap())
                    .read_line(&mut ready)
                    .unwrap();
                assert_eq!(ready.trim(), "ready");
                panes.insert(
                    name.clone(),
                    Pane {
                        child: child.process_id().unwrap(),
                        epoch: 1,
                        imported_without_epoch: false,
                        cli: Some("codex".into()),
                        session: Some(name.clone()),
                        held: false,
                        status: Status::default(),
                        exited: false,
                        waiting: HashMap::new(),
                    },
                );
                writers.push((child, pair.master));
                let result = session
                    .api(
                        Method::AgentJournalOpen(JournalOpen {
                            target: name.clone(),
                            instance: name.clone(),
                            reader: "reader".into(),
                            session_id: Some(name.clone()),
                            start: JournalStart::Process,
                            features: Vec::new(),
                        }),
                        &panes,
                    )
                    .unwrap();
                logs.push(result["log_id"].as_str().unwrap().to_owned());
            }
            let start = Instant::now();
            let status = session.poll(&panes);
            let elapsed = start.elapsed();
            for log in &logs {
                assert_eq!(
                    session.db.read(log, "reader", None).unwrap()["events"][0]["event"]["text"],
                    "hello",
                    "{status}"
                );
            }
            let start = Instant::now();
            for round in 0..40 {
                if round % 8 == 0 {
                    session.round = Instant::now() - CONFLICT_INTERVAL;
                }
                session.poll(&panes);
            }
            println!(
                "panes={count} first_commit={elapsed:?} mean_idle_tick={:?}",
                start.elapsed() / 40
            );
            for (mut child, master) in writers {
                drop(master);
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(test)]
mod transfer {
    use super::*;
    #[test]
    fn replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event() {
        let root = std::env::temp_dir().join(generation());
        let mut db = Store::open(&root).unwrap();
        let i = Identity {
            child: 1,
            born: 1,
            pid: 1,
            start_ticks: 1,
            boot: "other".into(),
            epoch: 1,
            cli: "codex".into(),
            session: "main".into(),
            fresh: None,
            start: JournalStart::Process,
        };
        let r = db
            .register("instance", "a", &serde_json::to_value(i).unwrap())
            .unwrap();
        let log = r["log_id"].as_str().unwrap().to_string();
        db.append(
            &log,
            &Fact::new(json!("stable"), json!({"type":"reply","text":"once"})),
        )
        .unwrap();
        let id = db.id().unwrap();
        drop(db);
        let mut old = Journal::default();
        old.start(root.clone());
        assert!(!old.supported(&old.info()));
        assert_eq!(old.fence(Duration::from_secs(5)).unwrap(), Some(id.clone()));
        assert!(old.supported(&old.info()));
        let rpc = |j: &Journal, params: Value| {
            let req: Request = serde_json::from_value(params).unwrap();
            let (tx, rx) = mpsc::channel();
            j.tx.as_ref()
                .unwrap()
                .send(Work::Call(Box::new(req), tx))
                .unwrap();
            serde_json::from_str::<Value>(&rx.recv_timeout(Duration::from_secs(5)).unwrap())
                .unwrap()
        };
        let read = json!({"method":"agent.events","id":"q","params":{"log_id":log,"reader":"a"}});
        assert_eq!(
            rpc(&old, read.clone())["result"]["stream"]["events"][0]["seq"],
            1
        );
        // A live writer owns flock. Skipping the preliminary identity
        // check here would misreport a foreign database as merely busy.
        let mut wrong = Journal {
            expected: Some("foreign".into()),
            ..Default::default()
        };
        wrong.start(root.clone());
        assert_eq!(
            rpc(&wrong, read.clone())["error"]["code"],
            "journal_changed"
        );
        wrong.close();
        assert!(Journal::check_transfer(&root, "wrong").is_err());
        Journal::check_transfer(&root, &id).unwrap();
        let mut new = Journal {
            expected: Some(id.clone()),
            ..Default::default()
        };
        new.start(root.clone());
        assert_eq!(rpc(&new, read.clone())["error"]["code"], "writer_busy");
        old.close();
        assert_eq!(new.wait_for_open().unwrap(), Some(id));
        let r = rpc(&new, read.clone());
        assert_eq!(r["result"]["stream"]["events"][0]["event"]["text"], "once");
        let ack =
            json!({"method":"agent.ack","id":"q","params":{"log_id":log,"reader":"a","through":1}});
        assert_eq!(rpc(&new, ack.clone())["result"]["stream"]["ack"], 1);
        new.close();
        assert!(!new.supported(&new.info()));
        let mut reopened = Journal::default();
        reopened.start(root.clone());
        assert_eq!(rpc(&reopened, ack)["result"]["stream"]["ack"], 1);
        assert_eq!(
            rpc(&reopened, read)["result"]["stream"]["events"],
            json!([])
        );
        reopened.close();
        let mut wrong = Journal {
            expected: Some("foreign".into()),
            ..Default::default()
        };
        assert!(matches!(
            Journal::open_checked(&root, Some("foreign"), &Default::default()),
            Err(Failure("journal_changed"))
        ));
        wrong.start(root.clone());
        assert_eq!(
            wrong.fence(Duration::from_secs(5)),
            Err(Failure("journal_changed"))
        );
        wrong.close();
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod fault_tests {
    use super::*;
    #[test]
    fn super_journal_backs_off_and_restarts_the_lock_clock() {
        use std::{fs, io::Write, os::unix::fs::OpenOptionsExt};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("agent-events");
        let id = Store::open(&root).unwrap().id().unwrap();
        let path = root.join("events.db-journal");
        let mut file = fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        // Even an alias of the virtual WAL path must not be treated as absent.
        let name = b"/herdr-preview.db-wal";
        let mut log = vec![1; 512];
        log.extend(name);
        log.extend((name.len() as u32).to_be_bytes());
        log.extend(name.iter().map(|&b| b as u32).sum::<u32>().to_be_bytes());
        log.extend([0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]);
        file.write_all(&log).unwrap();
        drop(file);
        let before = store::PREVIEWS.get();
        for _ in 0..3 {
            assert!(matches!(
                Store::open(&root),
                Err(Failure("super_journal_requires_review"))
            ));
        }
        assert_eq!(store::PREVIEWS.get() - before, 1);
        let replacement = root.join("replacement");
        fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&replacement)
            .unwrap()
            .write_all(&log)
            .unwrap();
        fs::rename(replacement, &path).unwrap();
        assert!(matches!(
            Store::open(&root),
            Err(Failure("super_journal_requires_review"))
        ));
        assert_eq!(store::PREVIEWS.get() - before, 2);
        #[cfg(target_os = "linux")]
        let lock = fs::File::open(root.join("events.db")).unwrap();
        #[cfg(target_os = "macos")]
        let lock = fs::File::open(&root).unwrap();
        lock.try_lock().unwrap();
        let mut j = Journal::default();
        let base = Instant::now();
        let clock = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticks = clock.clone();
        j.start_with_clock(root, move || {
            base + Duration::from_millis(ticks.load(Ordering::Acquire) as u64)
        });
        let probe = |at| {
            clock.store(at, Ordering::Release);
            j.fence(Duration::from_secs(5))
        };
        assert_eq!(probe(0), Err(Failure("writer_busy")));
        lock.unlock().unwrap();
        assert_eq!(probe(9500), Err(Failure("super_journal_requires_review")));
        assert!(j.active.load(Ordering::Acquire));
        assert_eq!(j.info()["action_required"], true);
        assert_eq!(j.info()["retry_delay_ms"], 500);
        assert_eq!(fs::read(&path).unwrap(), log);
        fs::remove_file(path).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(probe(9999), Err(Failure("super_journal_requires_review")));
        assert_eq!(probe(10000), Err(Failure("writer_busy")));
        assert_eq!(j.info()["elapsed_ms"], 0);
        assert_eq!(probe(19999), Err(Failure("writer_busy")));
        assert_eq!(probe(20000), Err(Failure("writer_lock_stalled")));
        lock.unlock().unwrap();
        clock.store(28000, Ordering::Release);
        j.submit(Work::Tick).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while j.info()["journal_id"] != id {
            assert!(Instant::now() < until, "{}", j.info());
            std::thread::sleep(Duration::from_millis(5));
        }
        j.close();
    }

    #[test]
    fn preview_failure_throttles_ticks_calls_and_fences() {
        use std::{fs, process::Command};
        const CHILD: &str = "HERDR_TEST_RETRY_SPILL";
        if let Some(root) = std::env::var_os(CHILD) {
            let conn = rusqlite::Connection::open(PathBuf::from(root).join("events.db")).unwrap();
            conn.execute_batch("PRAGMA cache_size=2; BEGIN IMMEDIATE; UPDATE identity SET id='dirty'; CREATE TABLE spill(b BLOB); INSERT INTO spill VALUES(zeroblob(1000000));").unwrap();
            std::process::exit(23);
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("agent-events");
        let good = dir.path().join("right");
        let id = Store::open(&good).unwrap().id().unwrap();
        drop(Store::open(&root).unwrap());
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, &root)
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(23));
        assert_eq!(Store::inspect(&root), Err(Failure("rollback_required")));
        let mut j = Journal {
            expected: Some(id.clone()),
            ..Default::default()
        };
        let base = Instant::now();
        let clock = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticks = clock.clone();
        j.start_with_clock(root.clone(), move || {
            base + Duration::from_millis(ticks.load(Ordering::Acquire) as u64)
        });
        let fence = |j: &Journal| j.fence(Duration::from_secs(5));
        assert_eq!(fence(&j), Err(Failure("journal_changed")));
        assert_eq!(j.info()["retry_delay_ms"], 250);
        assert!(!j.supported(&j.info()));
        fs::rename(&root, dir.path().join("foreign")).unwrap();
        fs::rename(good, &root).unwrap();
        j.submit(Work::Tick).unwrap();
        let (tx, rx) = mpsc::channel();
        let request = Request {
            id: "read".into(),
            method: read(),
        };
        j.submit(Work::Call(Box::new(request), tx)).unwrap();
        let reply: Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
        assert_eq!(reply["error"]["code"], "journal_changed");
        assert_eq!(fence(&j), Err(Failure("journal_changed")));
        clock.store(250, Ordering::Release);
        j.submit(Work::Tick).unwrap();
        assert_eq!(fence(&j), Ok(Some(id)));
        assert!(j.supported(&j.info()));
        assert!(j.info()["retry_delay_ms"].is_null());
        j.close();
    }
    #[test]
    fn release_notice_reopens_in_the_same_job_even_at_maximum_backoff() {
        use std::{io::Write, os::unix::net::UnixStream};
        for (byte, held) in [
            (PENDING, true),
            (RELEASED, false),
            (PENDING, false),
            (FAILED, false),
            (0, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("agent-events");
            let db = Store::open(&root).unwrap();
            let id = db.id().unwrap();
            let mut j = Journal {
                expected: Some(id.clone()),
                ..Default::default()
            };
            let base = Instant::now();
            let clock = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let ticks = clock.clone();
            j.start_with_clock(root.clone(), move || {
                base + Duration::from_millis(ticks.load(Ordering::Acquire) as u64)
            });
            let context = || {
                format!(
                    "notice={byte} held={held} clock_ms={} elapsed={:?} info={}",
                    clock.load(Ordering::Acquire),
                    base.elapsed(),
                    j.info()
                )
            };
            for at in [0, 250, 750, 1750, 3750, 7750, 10000] {
                clock.store(at, Ordering::Release);
                let error = if at < 10000 {
                    "writer_busy"
                } else {
                    "writer_lock_stalled"
                };
                assert_eq!(
                    j.fence(Duration::from_secs(5)),
                    Err(Failure(error)),
                    "{}",
                    context()
                );
            }
            assert_eq!(j.info()["retry_delay_ms"], 8000, "{}", context());
            if byte == RELEASED {
                db.mark_transfer().unwrap();
            }
            let holder = held.then_some(db);
            let (mut old, new) = UnixStream::pair().unwrap();
            j.submit(Work::Notice(new)).unwrap();
            let start = Instant::now();
            if byte != 0 {
                old.write_all(&[byte]).unwrap();
            }
            drop(old);
            if held {
                assert_eq!(
                    j.fence(Duration::from_secs(5)),
                    Err(Failure("writer_lock_stalled")),
                    "{}",
                    context()
                );
                let status = j.info();
                assert_eq!(status["elapsed_ms"], 10000, "{}", context());
                assert_eq!(status["retry_delay_ms"], 250, "{}", context());
                drop(holder);
                clock.store(10249, Ordering::Release);
                assert_eq!(
                    j.fence(Duration::from_secs(5)),
                    Err(Failure("writer_lock_stalled")),
                    "{}",
                    context()
                );
                clock.store(10250, Ordering::Release);
                assert_eq!(
                    j.fence(Duration::from_secs(5)),
                    Ok(Some(id)),
                    "{}",
                    context()
                );
                j.close();
                continue;
            }
            // Observe only cached status. No poll, request or clock advancement.
            let status = loop {
                let info = j.info();
                if j.supported(&info) {
                    break info;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "{info} {}",
                    context()
                );
                std::thread::yield_now();
            };
            eprintln!("notice={byte} ready_us={}", start.elapsed().as_micros());
            assert_eq!(status["journal_id"], id, "{}", context());
            assert!(status["retry_delay_ms"].is_null(), "{}", context());
            assert!(
                matches!(Store::open(&root), Err(Failure("writer_busy"))),
                "{}",
                context()
            );
            j.close();
        }
    }
    #[test]
    fn reserved_writer_backoff_preserves_the_ten_second_alarm_and_poll_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("agent-events");
        let id = Store::open(&root).unwrap().id().unwrap();
        let other = rusqlite::Connection::open(root.join("events.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut j = Journal::default();
        let base = Instant::now();
        let clock = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticks = clock.clone();
        j.start_with_clock(root, move || {
            base + Duration::from_millis(ticks.load(Ordering::Acquire) as u64)
        });
        for (at, delay) in [
            (0, 250),
            (250, 500),
            (750, 1000),
            (1750, 2000),
            (3750, 4000),
            (7750, 2250),
            (10000, 8000),
            (18000, 8000),
        ] {
            let error = if at < 10000 {
                "writer_busy"
            } else {
                "writer_lock_stalled"
            };
            clock.store(at, Ordering::Release);
            assert_eq!(j.fence(Duration::from_secs(5)), Err(Failure(error)));
            assert_eq!(j.info()["retry_delay_ms"], delay);
            assert_eq!(j.info()["elapsed_ms"], at);
            clock.store(at + delay - 1, Ordering::Release);
            assert_eq!(j.fence(Duration::from_secs(5)), Err(Failure(error)));
            assert_eq!(j.info()["elapsed_ms"], at);
        }
        other.execute_batch("ROLLBACK").unwrap();
        assert_eq!(
            j.fence(Duration::from_secs(5)),
            Err(Failure("writer_lock_stalled"))
        );
        clock.store(26000, Ordering::Release);
        j.submit(Work::Tick).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !j.supported(&j.info()) {
            assert!(Instant::now() < until, "{}", j.info());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(j.info()["journal_id"], id);
        assert!(j.info()["action_required"].is_null());
        assert!(j.info()["retry_delay_ms"].is_null());
        j.close();
    }
    #[test]
    fn opening_errors_log_one_reason_and_back_off_even_when_the_cause_changes() {
        use tracing_subscriber::prelude::*;
        #[derive(Clone, Default)]
        struct Warnings(Arc<Mutex<Vec<String>>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if event.metadata().level() == &tracing::Level::WARN {
                    event.record(
                        &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                            if field.name() == "reason" {
                                self.0.lock().unwrap().push(format!("{value:?}"));
                            }
                        },
                    );
                }
            }
        }
        let warnings = Warnings::default();
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(warnings.clone()),
            || {
                let mut now = Instant::now();
                let mut retry = OpenRetry::default();
                for (index, delay) in [250, 500, 1000, 2000, 4000, 8000, 8000, 8000]
                    .into_iter()
                    .enumerate()
                {
                    let code = if index % 2 == 0 {
                        "retry_storage"
                    } else {
                        "journal_changed"
                    };
                    let (e, info) = retry.failure(Failure(code), true, now);
                    assert_eq!(info["error"], code);
                    assert_eq!(info["retry_delay_ms"], delay);
                    now += Duration::from_millis(delay);
                    assert_eq!(retry.blocked(now - Duration::from_millis(1)), Some(e));
                    assert_eq!(retry.blocked(now), None);
                }
                assert_eq!(*warnings.0.lock().unwrap(), [r#""retry_storage""#]);
                for _ in 0..2 {
                    retry.failure(Failure("super_journal_requires_review"), true, now);
                }
                assert_eq!(
                    *warnings.0.lock().unwrap(),
                    [r#""retry_storage""#, r#""super_journal_requires_review""#]
                );
            },
        );
    }
    #[test]
    fn one_actual_alarm_per_lock_episode() {
        use std::sync::atomic::AtomicUsize;
        #[derive(Clone, Default)]
        struct Count(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Count {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if event.metadata().level() == &tracing::Level::ERROR {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        use tracing_subscriber::prelude::*;
        let count = Count::default();
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(count.clone()),
            || {
                let t = Instant::now();
                let mut w = WriterWait::default();
                for i in [0, 10, 11, 12] {
                    w.failure(Failure("writer_busy"), false, t + Duration::from_secs(i));
                }
                assert_eq!(count.0.load(Ordering::Relaxed), 1);
            },
        );
    }
    #[test]
    fn writer_wait_resets_on_a_different_failure_and_preserves_the_grace_period() {
        let t = Instant::now();
        let mut wait = WriterWait::default();
        let busy = || Failure("writer_busy");
        assert_eq!(wait.failure(busy(), false, t).0, busy());
        assert_eq!(
            wait.failure(busy(), false, t + Duration::from_millis(9999))
                .0,
            busy()
        );
        let (_, status) = wait.failure(busy(), false, t + Duration::from_secs(10));
        assert_eq!(status["error"], "writer_lock_stalled");
        assert_eq!(status["reason"], "writer_lock_held");
        assert!(wait.warned);
        let (failure, status) = wait.failure(
            Failure("journal_invalid"),
            false,
            t + Duration::from_secs(11),
        );
        assert_eq!(failure, Failure("journal_invalid"));
        assert_eq!(status, json!({"error":"journal_invalid"}));
        assert!(!wait.warned);
        let (failure, status) = wait.failure(busy(), true, t + Duration::from_secs(12));
        assert_eq!(failure, busy());
        assert_eq!(status["elapsed_ms"], 0);
    }

    #[tokio::test]
    async fn journal_info_never_waits_for_the_status_publisher() {
        let (mut app, _, _) = crate::app::transcripts::tests::bound_app();
        let status = app.transcripts.journal.status.clone();
        let (ready, wait) = mpsc::channel();
        let (done, release) = mpsc::channel();
        app.transcripts.journal.handle = Some(std::thread::spawn(move || {
            let _guard = status.lock().unwrap();
            ready.send(()).unwrap();
            let _ = release.recv_timeout(Duration::from_secs(2));
        }));
        wait.recv().unwrap();
        let now = Instant::now();
        let info = app.transcripts.info();
        let _ = done.send(());
        assert!(now.elapsed() < Duration::from_secs(1));
        assert_eq!(info["journal"]["error"], "journal_busy");
        assert_eq!(info["durable_accept"], false);
        app.transcripts.journal.close();
    }

    #[tokio::test]
    async fn release_does_not_join_a_stalled_writer() {
        let (mut app, _, _) = crate::app::transcripts::tests::bound_app();
        let (tx, rx) = mpsc::sync_channel(1);
        let (done, release) = mpsc::channel();
        let (observed, check) = mpsc::channel();
        app.transcripts.journal.tx = Some(tx);
        app.transcripts.journal.handle = Some(std::thread::spawn(move || {
            let Ok(Work::Release(reply)) = rx.recv() else {
                return;
            };
            observed.send(()).unwrap();
            let _ = release.recv_timeout(Duration::from_secs(2));
            drop(reply);
        }));
        let now = Instant::now();
        assert_eq!(app.release_journal(), PENDING);
        let elapsed = now.elapsed();
        let _ = done.send(());
        check.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    }

    #[tokio::test]
    async fn stalled_predecessor_escalates_then_recovers_without_stealing_the_lock() {
        let root = std::env::temp_dir().join(generation());
        let db = Store::open(&root).unwrap();
        let id = db.id().unwrap();
        let (app, _, _) = crate::app::transcripts::tests::bound_app();
        let mut app = app.expect_journal(Some(id.clone()), None);
        app.transcripts.journal.start(root.clone());
        assert_eq!(send(&app, read())["error"]["code"], "writer_busy");
        assert_ne!(app.transcripts.info()["journal"]["action_required"], true);
        // No journal RPC should be needed to trigger the escalation or recovery.
        let wait_for = |code: Value| {
            let start = Instant::now();
            loop {
                app.poll_journal();
                std::thread::sleep(Duration::from_millis(250));
                let info = app.transcripts.info();
                if info["journal"]["error"] == code {
                    break info;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(15),
                    "{}",
                    info["journal"]
                );
            }
        };
        let info = wait_for(json!("writer_lock_stalled"));
        let error = send(&app, read())["error"].clone();
        assert_eq!(
            error,
            json!({"code":"writer_lock_stalled","message":"unavailable"})
        );
        let state = &info["journal"];
        assert_eq!(state["error"], "writer_lock_stalled");
        assert_eq!(state["journal_id"], id);
        assert_eq!(state["reason"], "previous_writer_not_released");
        assert_eq!(state["action_required"], true);
        assert!(state["elapsed_ms"].as_u64().unwrap() >= 10_000);
        assert_eq!(info["durable_accept"], false);
        assert_eq!(
            app.journal_fence(),
            (Some(id.clone()), Some("writer_lock_stalled".into()))
        );
        drop(db);
        let state = wait_for(Value::Null);
        assert_eq!(send(&app, read())["error"]["code"], "unknown_reader");
        assert!(state["journal"]["error"].is_null());
        assert!(state["journal"]["action_required"].is_null());
        assert_eq!(state["journal"]["journal_id"], id);
        assert_eq!(state["durable_accept"], true);
        for cli in ["claude", "agy"] {
            let caps = &state["integrations"][cli];
            if !platform::transcript_ownership(cli) {
                assert_eq!(caps["complete"], false);
                assert_eq!(caps["final"], false);
                continue;
            }
            assert_eq!(caps["complete"], "status");
            assert!(caps.get("complete_paused").is_none());
            assert_eq!(caps["final"], "turn.ended.final");
        }
        app.transcripts.journal.close();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ingestion_errors_distinguish_repair_registration_review_and_retry() {
        for (code, action) in [
            ("sequence_exhausted", "unavailable"),
            ("checkpoint_changed", "retry"),
            ("journal_busy", "retry"),
            ("writer_lock_stalled", "unavailable"),
            ("writer_busy", "retry"),
            ("retry_storage", "retry"),
            ("source_conflict", "review"),
            ("unknown_log", "register"),
            ("journal_invalid", "unavailable"),
            ("journal_failed", "unavailable"),
            ("journal_missing", "unavailable"),
            ("journal_changed", "unavailable"),
            ("journal_gap", "unavailable"),
            ("unsafe_journal", "unavailable"),
            ("super_journal_requires_review", "unavailable"),
            ("invalid_source", "rejected"),
            ("invalid_fact", "rejected"),
            ("unsupported_ingest_version", "unavailable"),
        ] {
            let (tx, rx) = mpsc::channel();
            respond(tx, "call".into(), Err(Failure(code)));
            let v: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
            assert_eq!(v["error"], json!({"code":code,"message":action}));
        }
    }
    fn send(app: &App, method: Method) -> Value {
        let (tx, rx) = mpsc::channel();
        app.dispatch_journal(
            Request {
                id: "wire".into(),
                method,
            },
            tx,
        );
        // Dispatch transfers the only reply sender. A worker exit closes the
        // channel. Disk latency during the initial durable open is unbounded.
        serde_json::from_str(&rx.recv().unwrap()).unwrap()
    }
    fn read() -> Method {
        let req: Request = serde_json::from_value(
            json!({"id":"read","method":"agent.events","params":{"log_id":"missing","reader":"a"}}),
        )
        .unwrap();
        req.method
    }
    #[tokio::test]
    async fn pending_release_requires_exclusive_reopen_and_matching_identity() {
        use std::{io::Write, os::unix::net::UnixStream};
        for (byte, notice, transfer) in [
            (b'P', "pending", "recovered"),
            (b'F', "failed", "release_unconfirmed"),
            (b'R', "confirmed", "release_unconfirmed"),
            (0, "unknown", "release_unconfirmed"),
        ] {
            let root = std::env::temp_dir().join(generation());
            let db = Store::open(&root).unwrap();
            let id = db.id().unwrap();
            let (app, _, _) = crate::app::transcripts::tests::bound_app();
            let mut app = app.expect_journal(Some(id.clone()), None);
            app.transcripts.journal.start(root.clone());
            let (mut old, new) = UnixStream::pair().unwrap();
            if byte != 0 {
                old.write_all(&[byte]).unwrap();
            }
            drop(old);
            app.receive_journal_release(new);
            assert_eq!(send(&app, read())["error"]["code"], "writer_busy");
            let status = app.transcripts.info();
            assert_eq!(status["journal"]["release"], notice);
            assert!(status["journal"]["transfer"].is_null());
            assert_eq!(status["handoff"], false);
            drop(db);
            assert_eq!(
                app.transcripts.journal.wait_for_open().unwrap(),
                Some(id.clone())
            );
            assert_eq!(send(&app, read())["error"]["code"], "unknown_reader");
            let status = app.transcripts.info();
            assert_eq!(status["journal"]["transfer"], transfer);
            assert_eq!(status["journal"]["journal_id"], id);
            assert_eq!(status["handoff"], true);
            app.transcripts.journal.close();
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn failed_first_create_does_not_pin_an_absent_journal_at_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("missing");
        let root = parent.join("agent-events");
        let open = |target| {
            Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                target,
                instance: "fixture".into(),
                reader: "reader".into(),
                session_id: Some("main".into()),
                start: JournalStart::Process,
                features: Vec::new(),
            })
        };
        let (mut app, _, target) = crate::app::transcripts::tests::bound_app();
        let now = Instant::now();
        app.transcripts
            .journal
            .start_with_clock(root.clone(), move || now);
        assert_eq!(send(&app, open(target))["error"]["code"], "retry_storage");
        std::fs::create_dir(&parent).unwrap();
        let (id, issue) = app.journal_fence();
        assert_eq!(app.release_journal(), RELEASED);
        let (next, terminal, target) = crate::app::transcripts::tests::bound_app();
        let mut next = next.expect_journal(id, issue);
        next.transcripts.journal.start(root.clone());
        // Give ownership verification a real foreground process in a private PTY.
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        let mut child = pair
            .slave
            .spawn_command(portable_pty::CommandBuilder::new("cat"))
            .unwrap();
        next.terminal_runtimes
            .get(&terminal)
            .unwrap()
            .test_set_child_pid(child.process_id().unwrap());
        let reply = send(&next, open(target));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(reply["result"]["stream"]["log_id"].is_string(), "{reply}");
        assert_eq!(
            next.journal_fence(),
            (Some(Store::inspect(&root).unwrap()), None)
        );
        next.transcripts.journal.close();
    }

    #[tokio::test]
    async fn journal_capabilities_require_a_successful_open() {
        let root = std::env::temp_dir().join(generation());
        let db = Store::open(&root).unwrap();
        let id = db.id().unwrap();
        drop(db);
        let (mut app, _, _) = crate::app::transcripts::tests::bound_app();
        app.transcripts.journal.start(root.clone());
        let info = app.transcripts.info();
        assert_eq!(info["durable_accept"], false);
        assert_eq!(info["handoff"], false);
        assert_eq!(info["journal"]["error"], "journal_checking");
        // Opt-in journal events exist only where agent.events.open works.
        for cli in ["claude", "codex", "agy"] {
            assert_eq!(info["integrations"][cli]["features"], json!([]), "{cli}");
        }
        assert!(!app.transcripts.journal.supported(&json!({"error":null})));
        assert_eq!(
            app.transcripts.journal.fence(Duration::from_secs(5)),
            Ok(Some(id))
        );
        let info = app.transcripts.info();
        assert_eq!(info["durable_accept"], true);
        assert_eq!(info["integrations"]["codex"]["features"], json!([]));
        for cli in ["claude", "agy"] {
            // Clients check `tools` for the legacy reader. Opt-in events
            // are declared only through `features`.
            assert_eq!(info["integrations"][cli]["tools"], false, "{cli}");
            assert_eq!(
                info["integrations"][cli]["features"],
                if platform::transcript_ownership(cli) {
                    json!(["turn_started", "tool_calls"])
                } else {
                    json!([])
                },
                "{cli}"
            );
        }
        let status = app.transcripts.journal.status.clone();
        let healthy = json!({"journal_id":"test","verified":["agy","codex","claude"],"streams":[],"loading":false});
        for (field, value) in [
            ("verified", json!(["agy", "claude"])),
            (
                "streams",
                json!([{"cli":"codex","paused":"awaiting_metadata"}]),
            ),
            ("error", json!("journal_failed")),
            ("journal_id", Value::Null),
            ("loading", json!(true)),
            ("transfer", json!("handoff_interrupted")),
        ] {
            *status.lock().unwrap() = healthy.clone();
            let before = app.transcripts.info();
            assert_eq!(before["ready"], platform::transcript_ownership("agy"));
            for cli in ["claude", "codex"] {
                assert_eq!(before["integrations"][cli]["ready"], true);
            }
            status.lock().unwrap()[field] = value;
            let info = app.transcripts.info();
            assert_eq!(info["ready"], false, "{field}");
            assert_eq!(info["integrations"]["codex"]["ready"], false);
            assert_eq!(
                info["integrations"]["agy"]["ready"],
                platform::transcript_ownership("agy") && matches!(field, "verified" | "streams")
            );
        }
        *status.lock().unwrap() = healthy;
        status.lock().unwrap()["handoff_error"] = json!("failed");
        assert_eq!(
            app.transcripts.info()["integrations"]["codex"]["ready"],
            true
        );
        for cli in ["claude", "agy"] {
            let caps = &app.transcripts.info()["integrations"][cli];
            if !platform::transcript_ownership(cli) {
                assert_eq!(caps["complete"], false);
                assert_eq!(caps["final"], false);
                continue;
            }
            assert_eq!(caps["continuation"], "turn.started.continues_turn_id");
            assert_eq!(caps["background"], "turn.ended.background_pending");
            assert_eq!(
                caps["end_reasons"],
                json!(["completed", "cancelled", "unconfirmed"])
            );
        }
        #[cfg(target_os = "macos")]
        {
            let info = app.transcripts.info();
            for (cli, supported) in [("claude", true), ("codex", true), ("agy", false)] {
                for flag in ["ownership", "public_messages"] {
                    assert_eq!(info["integrations"][cli][flag], supported);
                }
            }
            assert_eq!(info["integrations"]["agy"]["complete"], false);
        }
        app.transcripts.journal.close();
        assert_eq!(app.transcripts.info()["ready"], false);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn foreign_v1_is_rejected_before_any_migration() {
        let root = std::env::temp_dir().join(generation());
        drop(Store::open(&root).unwrap());
        let path = root.join("events.db");
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch("DROP TABLE claude_ids; DROP TABLE transfer; DROP INDEX blocked; DROP INDEX open_logs; ALTER TABLE readers DROP COLUMN blocked_since; PRAGMA user_version=1;").unwrap();
        drop(c);
        let before = std::fs::read(&path).unwrap();
        let known = std::sync::OnceLock::new();
        assert!(matches!(
            Journal::open_checked(&root, Some("foreign"), &known),
            Err(Failure("journal_changed"))
        ));
        assert!(known.get().is_none());
        assert!(std::fs::read(&path).unwrap() == before);
        drop(Store::open(&root).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inspection_reports_a_missing_database_in_an_existing_directory() {
        let root = std::env::temp_dir().join(generation());
        drop(Store::open(&root).unwrap());
        std::fs::remove_file(root.join("events.db")).unwrap();
        assert_eq!(
            Journal::check_transfer(&root, "missing"),
            Err(Failure("journal_missing"))
        );
        assert!(matches!(
            Store::open(&root),
            Err(Failure("journal_missing"))
        ));
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn reply_hook_ack_waits_for_the_worker_but_survives_queue_failure() {
        let (mut app, _, target) = crate::app::transcripts::tests::bound_app();
        let (tx, rx) = mpsc::sync_channel(1);
        app.transcripts.journal.tx = Some(tx);
        let (reply, responses) = mpsc::channel();
        app.acknowledge_reply_hook(&target, reply.clone(), "inactive".into());
        assert_eq!(responses.try_recv().as_deref(), Ok("inactive"));
        app.transcripts
            .journal
            .active
            .store(true, Ordering::Release);
        app.acknowledge_reply_hook("unknown", reply.clone(), "ignored".into());
        assert_eq!(responses.try_recv().as_deref(), Ok("ignored"));
        app.acknowledge_reply_hook(&target, reply.clone(), "queued".into());
        assert!(responses.try_recv().is_err());
        app.acknowledge_reply_hook(&target, reply, "full".into());
        assert_eq!(responses.try_recv().as_deref(), Ok("full"));
        let job = rx.try_recv().unwrap();
        assert!(matches!(job, Work::ReplyCheckpoint(40000, _)));
        assert!(responses.try_recv().is_err());
        job.unavailable(Failure("writer_busy"));
        assert_eq!(responses.try_recv().as_deref(), Ok("queued"));
    }

    #[tokio::test]
    async fn disconnected_worker_is_not_a_busy_worker() {
        let (mut app, _, _) = crate::app::transcripts::tests::bound_app();
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(Work::Tick).unwrap();
        app.transcripts.journal.tx = Some(tx);
        assert_eq!(send(&app, read())["error"]["code"], "journal_busy");
        drop(rx);
        let thread = std::thread::spawn(|| panic!("synthetic worker failure"));
        while !thread.is_finished() {
            std::thread::yield_now();
        }
        app.transcripts.journal.handle = Some(thread);
        assert_eq!(send(&app, read())["error"]["code"], "journal_failed");
        let info: Value = serde_json::from_str(&app.handle_api_request(Request {
            id: "info".into(),
            method: Method::AgentEventsInfo(Default::default()),
        }))
        .unwrap();
        let info = &info["result"]["info"];
        assert_eq!(info["journal"]["error"], "journal_failed");
        for flag in ["durable_accept", "continuous_replay", "ack", "handoff"] {
            assert_eq!(info[flag], false);
        }
        assert_eq!(
            app.transcripts.journal.fence(Duration::from_secs(5)),
            Err(Failure("journal_failed"))
        );
    }

    #[tokio::test]
    async fn takeover_refuses_a_prompt_before_pty_submission() {
        let (mut app, id, target) = crate::app::transcripts::tests::bound_app();
        let (runtime, mut bytes) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        runtime.test_set_child_pid(40000);
        app.terminal_runtimes.insert(id.clone(), runtime);
        let prompt = |app: &mut App| {
            let (tx, rx) = mpsc::channel();
            let request=serde_json::from_value(json!({"id":"q","method":"agent.prompt","params":{"target":target,"text":"new input"}})).unwrap();
            app.handle_deferred_agent_api_request(request, tx);
            serde_json::from_str::<Value>(&rx.recv_timeout(Duration::from_secs(2)).unwrap())
                .unwrap()
        };
        // A partial registry cannot exclude a takeover for this child.
        app.transcripts.journal.tracked.lock().unwrap().checking = true;
        assert!(app.takeover_blocks_prompt(Some(40000), &app.state.terminals[&id]));
        app.transcripts.journal.tracked.lock().unwrap().checking = false;
        // A takeover has not yet observed a stable idle terminal.
        app.transcripts
            .journal
            .takeovers
            .lock()
            .unwrap()
            .insert(40000, None);
        let response = prompt(&mut app);
        assert_eq!(response["error"]["code"], "agent_busy", "{response}");
        assert!(bytes.try_recv().is_err());
        app.transcripts
            .journal
            .takeovers
            .lock()
            .unwrap()
            .insert(40000, Some(7));
        // The sampled idle sequence is stale if the terminal is working again.
        assert_eq!(prompt(&mut app)["error"]["code"], "agent_busy");
        let t = app.state.terminals.get_mut(&id).unwrap();
        t.set_detected_state(
            Some(crate::detect::Agent::Codex),
            crate::detect::AgentState::Idle,
        );
        let idle = journal_idle(t).unwrap();
        app.transcripts
            .journal
            .takeovers
            .lock()
            .unwrap()
            .insert(40000, Some(idle));
        assert!(!app.takeover_blocks_prompt(Some(40000), &app.state.terminals[&id]));
        assert!(bytes.try_recv().is_err());
    }

    #[tokio::test]
    async fn app_drives_durable_sampling_dispatch_fence_and_release() {
        use std::{fs, process::Command};
        let Some(root) = std::env::var_os("HERDR_TEST_APP_JOURNAL") else {
            let home = std::env::temp_dir().join(generation());
            fs::create_dir(&home).unwrap();
            let out=Command::new(std::env::current_exe().unwrap()).args(["--exact","app::transcripts::durable::worker::fault_tests::app_drives_durable_sampling_dispatch_fence_and_release","--nocapture"])
                .env("HERDR_TEST_APP_JOURNAL",&home).env("HOME",&home).env("XDG_CONFIG_HOME",&home).output().unwrap();
            fs::remove_dir_all(home).unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        };
        let dir = crate::session::data_dir();
        assert!(dir.starts_with(root));
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("agent-events");
        let (mut app, id, target) = crate::app::transcripts::tests::bound_app();
        app.start_journal();
        let open = |target| {
            Method::AgentJournalOpen(crate::api::schema::JournalOpen {
                target,
                instance: "fixture".into(),
                reader: "reader".into(),
                session_id: Some("foreign".into()),
                start: JournalStart::Process,
                features: Vec::new(),
            })
        };
        assert_eq!(
            send(&app, open("invalid".into()))["error"]["code"],
            "invalid_target"
        );
        assert_eq!(
            send(&app, open(target))["error"]["code"],
            "binding_mismatch"
        );
        let check = |app: &App| {
            let panes = app.transcripts.journal.panes.lock().unwrap();
            let p = &panes[&id.to_string()];
            assert_eq!(p.child, 40000);
            assert_eq!(p.epoch, app.state.terminals[&id].conversation_epoch);
            assert_eq!(p.cli.as_deref(), Some("codex"));
            assert_eq!(p.session.as_deref(), Some("main"));
            assert!(!p.held && !p.exited);
        };
        check(&app);
        app.transcripts.journal.panes.lock().unwrap().clear();
        app.poll_transcripts(Instant::now());
        check(&app);
        let identity = Store::inspect(&root).unwrap();
        assert_eq!(
            app.transcripts.journal.fence(Duration::from_secs(5)),
            Ok(Some(identity.clone()))
        );
        assert_eq!(app.transcripts.info()["journal"]["streams"], json!([]));
        assert_eq!(app.journal_fence(), (Some(identity.clone()), None));
        assert!(matches!(Store::open(&root), Err(Failure("writer_busy"))));
        let moved = root.join("moved");
        std::fs::rename(root.join("events.db"), &moved).unwrap();
        assert_eq!(
            app.journal_fence(),
            (Some(identity.clone()), Some("journal_missing".into()))
        );
        std::fs::rename(moved, root.join("events.db")).unwrap();
        app.release_journal();
        assert!(app.transcripts.journal.tx.is_none());
        assert!(app.transcripts.journal.handle.is_none());
        assert!(!app
            .transcripts
            .journal
            .supported(&app.transcripts.journal.info()));
        let until = Instant::now() + Duration::from_secs(3);
        let db = loop {
            match Store::open(&root) {
                Ok(db) => break db,
                Err(Failure("writer_busy")) if Instant::now() < until => std::thread::yield_now(),
                _ => panic!("writer not released"),
            }
        };
        assert_eq!(db.id().unwrap(), identity);
        let (pinned, error) = app.journal_fence();
        assert_eq!(pinned.as_ref(), Some(&identity));
        assert_eq!(error.as_deref(), Some("journal_failed"));
        let (replacement, _, _) = crate::app::transcripts::tests::bound_app();
        let mut replacement = replacement.expect_journal(pinned, error);
        assert_eq!(
            replacement.transcripts.info()["journal"]["error"],
            "journal_failed"
        );
        replacement.start_journal();
        assert_eq!(send(&replacement, read())["error"]["code"], "writer_busy");
        assert!(!replacement
            .transcripts
            .journal
            .supported(&replacement.transcripts.journal.info()));
        drop(db);
        assert_eq!(
            replacement.transcripts.journal.wait_for_open().unwrap(),
            Some(identity.clone())
        );
        assert_eq!(
            send(&replacement, read())["error"]["code"],
            "unknown_reader"
        );
        assert!(replacement
            .transcripts
            .journal
            .supported(&replacement.transcripts.journal.info()));
        replacement.transcripts.journal.close();
        let (other, _, _) = crate::app::transcripts::tests::bound_app();
        let mut other = other.expect_journal(Some("wrong".into()), None);
        assert_eq!(
            other.transcripts.info()["journal"]["error"],
            "journal_checking"
        );
        let db = Store::open(&root).unwrap();
        other.start_journal();
        assert_eq!(send(&other, read())["error"]["code"], "journal_changed");
        assert_eq!(
            other.journal_fence(),
            (Some("wrong".into()), Some("journal_changed".into()))
        );
        other.transcripts.journal.close();
        drop(db);
        fs::remove_dir_all(&root).unwrap();
        for id in [None, Some(identity)] {
            let (unbound, _, target) = crate::app::transcripts::tests::bound_app();
            let mut unbound = unbound.expect_journal(id, Some("journal_failed".into()));
            unbound.start_journal();
            assert_eq!(
                send(&unbound, open(target))["error"]["code"],
                "journal_missing"
            );
            assert!(!root.exists());
            unbound.transcripts.journal.close();
        }
    }

    #[tokio::test]
    async fn handoff_survives_contention_corruption_worker_exit_and_timeout() {
        let (mut app, _, _) = crate::app::transcripts::tests::bound_app();
        let root = std::env::temp_dir().join(generation());
        let db = Store::open(&root).unwrap();
        app.transcripts.journal.start(root.clone());
        assert_eq!(send(&app, read())["error"]["code"], "writer_busy");
        assert_eq!(app.journal_fence(), (None, Some("writer_busy".into())));
        app.transcripts.journal.close();
        drop(db);
        std::fs::write(root.join("events.db"), b"synthetic damage").unwrap();
        app.transcripts.journal.start(root.clone());
        assert_eq!(send(&app, read())["error"]["code"], "journal_invalid");
        assert_eq!(app.journal_fence(), (None, Some("journal_invalid".into())));
        app.transcripts.journal.close();
        assert_eq!(app.journal_fence(), (None, Some("journal_failed".into())));
        let (tx, rx) = mpsc::sync_channel(1);
        app.transcripts.journal.tx = Some(tx);
        let (done, release) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let Work::Fence(reply) = rx.recv().unwrap() else {
                panic!("missing fence")
            };
            let _ = release.recv_timeout(Duration::from_secs(2));
            let _ = reply.send(Ok(None));
        });
        let now = Instant::now();
        let result = app.journal_fence();
        let _ = done.send(());
        worker.join().unwrap();
        assert_eq!(result, (None, Some("journal_busy".into())));
        assert!(now.elapsed() < Duration::from_secs(1));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod recovery_tests {
    #[tokio::test]
    async fn restored_prompt_waits_for_registration_before_first_sample() {
        let Some(home) = crate::app::transcripts::tests::isolated_home() else {
            return;
        };
        let script = home.join("codex");
        fs::write(&script, "echo ready; read -r line\n").unwrap();
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.arg(&script);
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        let mut ready = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(pair.master.try_clone_reader().unwrap()),
            &mut ready,
        )
        .unwrap();
        assert_eq!(ready.trim(), "ready");
        let pid = child.process_id().unwrap();
        for handoff in [true, false] {
            let (mut app, id, target) = crate::app::transcripts::tests::bound_app();
            let (runtime, mut bytes) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
            runtime.test_set_child_pid(pid);
            app.terminal_runtimes.insert(id.clone(), runtime);
            let root = home.join(if handoff { "transfer" } else { "restart" });
            let mut db = Store::open(&root).unwrap();
            let identity = Identity::capture(
                &app.sample_panes()[&id.to_string()],
                "main",
                JournalStart::Process,
            )
            .unwrap();
            db.register("instance", "reader", &json!(identity)).unwrap();
            if handoff {
                db.mark_transfer().unwrap();
                app = app.expect_journal(Some(db.id().unwrap()), None);
            }
            drop(db);
            app.transcripts.journal.start(root);
            // Fence opens the database synchronously without submitting a Tick.
            app.transcripts.journal.wait_for_open().unwrap().unwrap();
            let prompt = |app: &mut App| {
                let (tx, rx) = mpsc::channel();
                let req = serde_json::from_value(json!({
                    "id":"retry", "method":"agent.prompt",
                    "params":{"target":target,"text":"new input"}
                }))
                .unwrap();
                assert!(app.handle_deferred_agent_api_request(req, tx));
                rx
            };
            let reply = prompt(&mut app);
            let response =
                serde_json::from_str::<Value>(&reply.recv_timeout(Duration::from_secs(3)).unwrap())
                    .unwrap();
            assert_eq!(response["error"]["code"], "agent_busy", "{response}");
            assert!(bytes.try_recv().is_err());
            app.poll_journal();
            app.transcripts
                .journal
                .fence(Duration::from_secs(5))
                .unwrap();
            let reply = prompt(&mut app);
            let result = reply.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(result.contains("agent_prompted"), "{result}");
            assert_eq!(bytes.try_recv().unwrap().as_ref(), b"new input");
            assert_eq!(bytes.try_recv().unwrap().as_ref(), b"\r");
            app.terminal_runtimes
                .get(&id)
                .unwrap()
                .test_process_pty_bytes("❯ unsent draft".as_bytes());
            let reply = prompt(&mut app);
            let res: Value =
                serde_json::from_str(&reply.recv_timeout(Duration::from_secs(3)).unwrap()).unwrap();
            assert_eq!(res["error"]["code"], "agent_busy", "{res}");
            assert!(bytes.try_recv().is_err());
            app.transcripts.journal.close();
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }

    use super::*;
    use std::fs;
    fn identity() -> Value {
        json!({"child":1,"born":1,"pid":1,"start_ticks":1,"boot":"gone","epoch":1,"cli":"codex","session":"main","start":"process"})
    }

    #[test]
    fn unbound_exit_has_an_empty_source_session_and_no_event_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("journal")).unwrap();
        let mut i = identity();
        i["session"] = json!("");
        let log = s.db.register("fresh", "reader", &i).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.load(&log, i).unwrap();
        s.poll(&Panes::new());
        let page = s.db.read(&log, "reader", None).unwrap();
        let row = &page["events"][0];
        assert_eq!(row["source_id"], json!(["exit", ""]));
        assert_eq!(row["event"]["type"], "exited");
        assert!(row["event"].get("session_id").is_none());
        assert_eq!(row["event"]["drain_complete"], false);
        assert_eq!(row["event"]["gap_from_byte"], 0);
    }

    #[test]
    fn reply_hook_retries_only_the_reporting_child() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("db")).unwrap();
        let log = s.db.register("instance", "reader", &identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.load(&log, identity()).unwrap();
        let active = s.active.get_mut(&log).unwrap();
        active.retry = Some(Instant::now() + Duration::from_secs(60));
        active.lane.scan.checked_round = Some(s.round);
        // The synthetic binding is from another boot. Sampling it closes it.
        s.sample_streams(&Panes::new(), Some(2));
        assert!(!s.active[&log].lane.closed);
        s.sample_streams(&Panes::new(), Some(1));
        assert!(s.active[&log].lane.closed);
        assert!(s.active[&log].lane.scan.checked_round.is_none());
    }

    #[test]
    fn read_reports_the_last_sample_even_without_events() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("db")).unwrap();
        let log = s.db.register("instance", "reader", &identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.load(&log, identity()).unwrap();
        let read = || {
            serde_json::from_value::<Request>(
                json!({"method":"agent.events","id":"q","params":{"log_id":log,"reader":"reader"}}),
            )
            .unwrap()
            .method
        };
        for reason in [
            "missing_block",
            "missing_identity",
            "unknown_phase",
            "agent_suspended",
            "waiting_for_clean_turn",
            "invalid_record",
            "session_mismatch",
            "oversized_record",
            "awaiting_metadata",
        ] {
            let a = s.active.get_mut(&log).unwrap();
            a.error = Some(reason);
            a.retry = Some(Instant::now() + Duration::from_secs(60));
            a.waiting_since = Some(Instant::now() - METADATA_TIMEOUT);
            let info = s.poll(&Panes::new());
            let page = s.api(read(), &Panes::new()).unwrap();
            assert_eq!(page["events"], json!([]));
            assert_eq!(page["paused"], info["streams"][0]["paused"]);
            assert_eq!(page["recovery"], info["streams"][0]["recovery"]);
            assert_eq!(
                page["recovery"],
                match reason {
                    "missing_block"
                    | "missing_identity"
                    | "unknown_phase"
                    | "waiting_for_clean_turn" => "next_turn",
                    "agent_suspended" | "awaiting_metadata" => "retry",
                    _ => "new_binding",
                }
            );
            assert_eq!(
                page["paused"],
                if reason == "awaiting_metadata" {
                    "awaiting_metadata_timeout"
                } else {
                    reason
                }
            );
        }
    }

    #[test]
    fn a_broken_receipt_does_not_disable_other_logs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let mut db = Store::open(&root).unwrap();
        let log = db.register("instance", "reader", &identity()).unwrap()["log_id"].clone();
        db.append(
            log.as_str().unwrap(),
            &Fact::new(json!("id"), json!({"type":"reply"})),
        )
        .unwrap();
        drop(db);
        rusqlite::Connection::open(root.join("events.db"))
            .unwrap()
            .execute("UPDATE events SET body='{}'", [])
            .unwrap();
        let mut j = Journal::default();
        j.start(root);
        j.fence(Duration::from_secs(5)).unwrap();
        let req = serde_json::from_value(
            json!({"method":"agent.events","id":"q","params":{"log_id":log,"reader":"reader"}}),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        j.submit(Work::Call(Box::new(req), tx)).unwrap();
        let response: Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
        assert_eq!(response["error"]["code"], "journal_gap");
        assert!(j.supported(&j.info()), "{}", j.info());
        j.close();
    }

    fn live_identity() -> Value {
        let mut v = identity();
        let pid = std::process::id();
        v["pid"] = json!(pid);
        v["start_ticks"] = json!(platform::journal_birth(pid).unwrap());
        v["boot"] = json!(boot().unwrap());
        v
    }
    #[test]
    fn saved_hooks_replay_and_pending_permissions_withdraw_after_termination() {
        for case in ["closed", "gone", "fault", "conflict"] {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Session::open(&dir.path().join("db")).unwrap();
            let binding = if case == "gone" {
                identity()
            } else {
                live_identity()
            };
            let log = s.db.register(case, "r", &binding).unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let fact = |action| Ingest {
                log_id: log.clone(),
                session_id: "main".into(),
                turn_id: "t".into(),
                id: "operation".into(),
                version: 1,
                action,
                request_id: Some(42),
            };
            let receipt = ingest(&mut s.db, fact(JournalAction::Completed), "main", true).unwrap();
            ingest(&mut s.db, fact(JournalAction::RequestOpen), "main", true).unwrap();
            if case == "conflict" {
                let mut changed = fact(JournalAction::Completed);
                changed.request_id = Some(50);
                assert_eq!(
                    ingest(&mut s.db, changed, "main", true),
                    Err(Failure("source_conflict"))
                );
            }
            if matches!(case, "closed" | "conflict") {
                s.api(
                    Method::AgentJournalClose(crate::api::schema::JournalClose {
                        log_id: log.clone(),
                        instance: case.into(),
                    }),
                    &Panes::new(),
                )
                .unwrap();
            }
            if case == "fault" {
                s.db.mark_gap(&log, "history_conflict").unwrap();
            }
            let high = s.db.read(&log, "r", None).unwrap()["last_seq"]
                .as_u64()
                .unwrap();
            assert_eq!(
                s.api(
                    Method::AgentIngest(fact(JournalAction::Completed)),
                    &Panes::new()
                )
                .unwrap(),
                receipt,
                "{case}"
            );
            let mut changed = fact(JournalAction::Completed);
            changed.request_id = Some(41);
            assert!(s.api(Method::AgentIngest(changed), &Panes::new()).is_err());
            if case == "fault" {
                continue;
            }
            s.reconcile_requests(&Panes::new()).unwrap();
            assert!(s.db.pending().unwrap().is_empty(), "{case}");
            if matches!(case, "closed" | "conflict") {
                assert!(!s.active.contains_key(&log));
            }
            s.reconcile_requests(&Panes::new()).unwrap();
            let page = s.db.read(&log, "r", None).unwrap();
            let withdrawn = if matches!(case, "closed" | "conflict") {
                assert_eq!(page["last_seq"], high);
                assert_eq!(page["events"][high as usize - 1]["event"]["type"], "exited");
                high - 1
            } else {
                assert_eq!(page["last_seq"], high + 1);
                high + 1
            };
            assert_eq!(
                page["events"][withdrawn as usize - 1]["event"]["action"],
                "request_withdraw"
            );
            assert_eq!(
                s.api(
                    Method::AgentIngest(fact(JournalAction::RequestOpen)),
                    &Panes::new()
                )
                .unwrap()["seq"],
                withdrawn
            );
        }
    }

    #[test]
    fn reconciliation_skips_a_stream_with_a_local_fault() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("db")).unwrap();
        for name in ["bad", "good"] {
            let log = s.db.register(name, "r", &live_identity()).unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_owned();
            ingest(
                &mut s.db,
                Ingest {
                    log_id: log.clone(),
                    version: 1,
                    session_id: "main".into(),
                    turn_id: "t".into(),
                    id: name.into(),
                    request_id: Some(1),
                    action: JournalAction::RequestOpen,
                },
                "main",
                true,
            )
            .unwrap();
            s.load(&log, live_identity()).unwrap();
            if name == "bad" {
                s.active.get_mut(&log).unwrap().error = Some("invalid_record");
            }
        }
        s.reconcile_requests(&Panes::new()).unwrap();
        let pending = s.db.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1["id"], "bad");
    }

    #[test]
    fn missing_rollout_admission_requires_a_live_foreground_process() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("db")).unwrap();
        let log = s.db.register("codex", "r", &live_identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.load(&log, live_identity()).unwrap();
        let a = s.active.get_mut(&log).unwrap();
        assert_eq!(a.page_recovery("awaiting_records"), "next_turn");
        a.identity.start = JournalStart::Takeover;
        assert_eq!(a.page_recovery("awaiting_records"), "retry");
        a.identity.start = JournalStart::Process;
        a.suspended = true;
        assert_eq!(a.page_recovery("awaiting_records"), "retry");
        a.suspended = false;
        a.lane.closed = true;
        assert_eq!(a.page_recovery("awaiting_records"), "retry");
        a.lane.closed = false;
        a.lane.scan.contested = true;
        assert_eq!(a.page_recovery("awaiting_records"), "retry");
    }

    #[test]
    fn only_recoverable_ingest_retries() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("db")).unwrap();
        let rpc = |s: &mut Session, method: Method| {
            let (tx, rx) = mpsc::channel();
            respond(tx, "call".into(), s.api(method, &Panes::new()));
            serde_json::from_str::<Value>(&rx.recv().unwrap()).unwrap()["error"].clone()
        };
        for (case, reason) in [
            ("gone", "agent_exited"),
            ("closed", "stream_closed"),
            ("fault", "history_conflict"),
        ] {
            let mut identity = if case == "gone" {
                identity()
            } else {
                live_identity()
            };
            identity["session"] = json!("");
            let log = s.db.register(case, "r", &identity).unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_owned();
            if case == "fault" {
                s.db.mark_gap(&log, reason).unwrap();
            }
            if case == "closed" {
                s.api(
                    Method::AgentJournalClose(crate::api::schema::JournalClose {
                        log_id: log.clone(),
                        instance: case.into(),
                    }),
                    &Panes::new(),
                )
                .unwrap();
            }
            let method = Method::AgentIngest(Ingest {
                log_id: log,
                session_id: "main".into(),
                turn_id: "t".into(),
                id: "id".into(),
                version: 1,
                action: JournalAction::Completed,
                request_id: None,
            });
            assert_eq!(
                rpc(&mut s, method),
                json!({"code":reason,"message":"rejected"}),
                "{case}"
            );
        }
        let method = Method::AgentJournalOpen(crate::api::schema::JournalOpen {
            target: "missing".into(),
            reader: "r".into(),
            instance: "missing".into(),
            session_id: None,
            start: JournalStart::Process,
            features: Vec::new(),
        });
        assert_eq!(
            rpc(&mut s, method),
            json!({"code":"ownership_unverified","message":"rejected"})
        );
    }

    #[test]
    fn pending_ownership_retries_until_a_verified_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::open(&dir.path().join("db")).unwrap();
        let log = s.db.register("instance", "r", &live_identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_string();
        s.load(&log, live_identity()).unwrap();
        let fact = |session: &str| {
            Method::AgentIngest(Ingest {
                version: 1,
                log_id: log.clone(),
                session_id: session.into(),
                id: "id".into(),
                turn_id: "turn".into(),
                action: JournalAction::Completed,
                request_id: None,
            })
        };
        for (name, rev, error) in [
            ("", 0, None),
            ("main", 0, None),
            ("main", 1, None), // Restored revision before this worker's first scan.
            ("main", 1, Some("awaiting_records")),
            ("main", 1, Some("agent_suspended")),
        ] {
            let a = s.active.get_mut(&log).unwrap();
            a.identity.fresh = Some(Boundary {
                at: std::time::SystemTime::now(),
                prefix: None,
            });
            a.identity.session = name.into();
            a.lane.rev = rev;
            a.error = error;
            a.reported = error.or(Some("not_sampled"));
            let mut owner = a.identity.clone();
            owner.session = "main".into();
            assert_eq!(s.record_hook(55, &owner), Err(Failure("pending_ownership")));
            let (tx, rx) = mpsc::channel();
            respond(tx, "q".into(), s.api(fact("main"), &Panes::new()));
            let resp: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
            assert_eq!(
                resp["error"],
                json!({"code":"ownership_unverified","message":"retry"})
            );
            if !name.is_empty() {
                assert_eq!(
                    s.api(fact("foreign"), &Panes::new()),
                    Err(Failure("invalid_source"))
                );
            }
        }
        assert_eq!(s.db.read(&log, "r", None).unwrap()["last_seq"], 0);
        let a = s.active.get_mut(&log).unwrap();
        a.error = None;
        a.reported = None;
        for _ in 0..2 {
            assert_eq!(s.api(fact("main"), &Panes::new()).unwrap()["seq"], 1);
        }
        assert_eq!(s.db.read(&log, "r", None).unwrap()["last_seq"], 1);
        let owner = s.active[&log].identity.clone();
        for _ in 0..2 {
            s.record_hook(55, &owner).unwrap();
        }
        assert_eq!(s.db.read(&log, "r", None).unwrap()["last_seq"], 2);
    }

    #[test]
    fn python_sender_distinguishes_a_rejected_fact_from_a_busy_journal() {
        use std::{
            io::{BufRead, BufReader, Write},
            os::unix::net::UnixListener,
            process::Command,
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let mut session = Session::open(&root).unwrap();
        let log = session
            .db
            .register("instance", "reader", &live_identity())
            .unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let address = dir.path().join("contract.sock");
        let listener = UnixListener::bind(&address).unwrap();
        listener.set_nonblocking(true).unwrap();
        let lock = rusqlite::Connection::open(root.join("events.db")).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut client = Command::new("python3")
            .args([
                "-B",
                "-c",
                r#"
import sys
from scripts import agent_event_sender as sender
box=sender.Outbox(sys.argv[2],sys.argv[1])
fact=dict(log_id=sys.argv[3],session_id="main",turn_id="turn",id="fact",action="completed")
box.put(fact)
assert not box.flush(timeout=5)
assert len(list(box.root.glob("*.json")))==1
assert not list(box.root.glob("*.quarantine"))
assert not box.flush(timeout=5)
assert len(list(box.root.glob("*.json")))==1
assert not list(box.root.glob("*.quarantine"))
# A different hook version can omit the waiting connection.
rejected=sender.request(sys.argv[1],dict(fact,version=1,action="request_open"),5)
assert rejected["error"]=={"code":"invalid_fact","message":"rejected"},rejected
version=sender.request(sys.argv[1],dict(fact,version=2),5)
assert version["error"]=={"code":"unsupported_ingest_version","message":"unavailable"},version
assert box.flush(timeout=5)
assert not list(box.root.glob("*.json"))
"#,
            ])
            .arg(&address)
            .arg(dir.path().join("outbox"))
            .arg(&log)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut count = 0;
        while client.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let req: Request = serde_json::from_str(&line).unwrap();
            let (tx, rx) = mpsc::channel();
            if count == 1 {
                session
                    .active
                    .get_mut(&log)
                    .unwrap()
                    .identity
                    .session
                    .clear();
            }
            let result = session.api(req.method, &Panes::new());
            if count == 1 {
                assert_eq!(result, Err(Failure("pending_ownership")));
                session.active.get_mut(&log).unwrap().identity.session = "main".into();
            }
            if count == 0 {
                assert_eq!(result, Err(Failure("writer_busy")));
                lock.execute_batch("ROLLBACK").unwrap();
            }
            respond(tx, req.id, result);
            writeln!(stream, "{}", rx.recv().unwrap()).unwrap();
            count += 1;
        }
        assert!(client.wait().unwrap().success());
        assert_eq!(count, 5);
        assert_eq!(
            session.db.read(&log, "reader", None).unwrap()["last_seq"],
            1
        );
    }

    #[test]
    fn imported_epoch_requires_one_exact_live_binding() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Session::open(&root.path().join("db")).unwrap();
        // An ordinary epoch mismatch requires a still-live process.
        let pid = std::process::id();
        let born = platform::journal_birth(pid).unwrap();
        let mut v = identity();
        v["child"] = json!(pid);
        v["born"] = json!(born);
        v["pid"] = json!(pid);
        v["start_ticks"] = json!(born);
        v["boot"] = json!(boot().unwrap());
        let id: Identity = serde_json::from_value(v.clone()).unwrap();
        let log = s.db.register("first", "reader", &v).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(s.db.import_epoch(&id), Ok(Some(1)));
        for (key, value) in [
            ("child", json!(pid + 1)),
            ("born", json!(born + 1)),
            ("pid", json!(pid + 1)),
            ("start_ticks", json!(born + 1)),
            ("boot", json!("other")),
            ("cli", json!("agy")),
            ("session", json!("other")),
        ] {
            let mut wrong = v.clone();
            wrong[key] = value;
            assert_eq!(
                s.db.import_epoch(&serde_json::from_value(wrong).unwrap()),
                Ok(None),
                "{key}"
            );
        }
        let mut newer = v.clone();
        newer["epoch"] = json!(2);
        let second = s.db.register("second", "reader", &newer).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(s.db.import_epoch(&id), Err(Failure("binding_changed")));
        s.db.mark_gap(&second, "binding_changed").unwrap();
        assert_eq!(s.db.import_epoch(&id), Ok(Some(1)));
        s.db.save(&log, 0, &json!({"position":47}), &[]).unwrap();
        s.load(&log, v).unwrap();
        let mut pane = Pane {
            imported_without_epoch: true,
            child: pid,
            epoch: 7,
            cli: Some("codex".into()),
            session: None,
            held: false,
            status: Status::default(),
            exited: false,
            waiting: HashMap::new(),
        };
        let a = s.active.get_mut(&log).unwrap();
        pane.imported_without_epoch = false;
        assert_eq!(
            a.step(&mut s.db, &log, Some(&pane), &Sweep::new(Instant::now())),
            Err(Failure("binding_changed"))
        );
        pane.imported_without_epoch = true;
        s.poll(&Panes::from([("shell".into(), pane)]));
        let page = s.db.read(&log, "reader", None).unwrap();
        assert_eq!(page["gap_from_byte"], 47);
        assert_eq!(page["paused"], "binding_changed");
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        let exit = &page["events"][0]["event"];
        assert_eq!(exit["type"], "exited");
        assert_eq!(exit["reason"], "binding_changed");
        assert_eq!(exit["gap_from_byte"], 47);
        assert_eq!(s.db.import_epoch(&id), Ok(None));
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn boot_identity_comes_from_running_kernel() {
        assert_eq!(
            boot().unwrap(),
            fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap()
        );
    }
    #[test]
    fn successor_recovers_hot_rollback_before_identity_check() {
        let marker = "HERDR_TEST_UNFINISHED";
        if let Some(root) = std::env::var_os(marker) {
            let conn = rusqlite::Connection::open(PathBuf::from(root).join("events.db")).unwrap();
            conn.execute_batch("PRAGMA cache_size=2; BEGIN IMMEDIATE; UPDATE identity SET id='uncommitted'; CREATE TABLE spill(b BLOB); INSERT INTO spill VALUES(zeroblob(1000000));").unwrap();
            std::process::exit(23);
        }
        let root = std::env::temp_dir().join(generation());
        let mut db = Store::open(&root).unwrap();
        let id = db.id().unwrap();
        let log = db.register("stable", "first", &identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        db.append(&log, &Fact::new(json!(1), json!({"text":"stable"})))
            .unwrap();
        drop(db);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(marker, &root)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(23));
        assert!(fs::read(root.join("events.db-journal"))
            .unwrap()
            .starts_with(&[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]));
        // A foreign opener must not consume or alter even a hot journal.
        let original = fs::read(root.join("events.db")).unwrap();
        let rollback = fs::read(root.join("events.db-journal")).unwrap();
        assert!(matches!(
            Store::open_expected(&root, Some("wrong")),
            Err(Failure("journal_changed"))
        ));
        assert!(fs::read(root.join("events.db")).unwrap() == original);
        assert!(fs::read(root.join("events.db-journal")).unwrap() == rollback);
        let mut replacement = Journal {
            expected: Some(id.clone()),
            ..Default::default()
        };
        replacement.start(root.clone());
        assert_eq!(replacement.fence(Duration::from_secs(10)), Ok(Some(id)));
        replacement.close();
        assert!(!root.join("events.db-journal").exists());
        let mut db = Store::open(&root).unwrap();
        assert_eq!(
            db.read(&log, "first", None).unwrap()["events"][0]["event"]["text"],
            "stable"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn history_is_lazy_and_open_streams_resume_in_bounded_pages() {
        let root = std::env::temp_dir().join(generation());
        let mut db = Store::open(&root).unwrap();
        let mut ids = Vec::new();
        for i in 0..69 {
            let id = db
                .register(&format!("instance-{i}"), "first", &identity())
                .unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_owned();
            if i < 4 {
                db.save(
                    &id,
                    0,
                    &json!({"closed":true}),
                    &[Fact::new(json!(i), json!({"text":"closed"}))],
                )
                .unwrap();
            }
            if i == 3 {
                assert!(db.bindings("").unwrap().is_empty());
            }
            ids.push(id);
        }
        drop(db);
        let mut session = Session::open(&root).unwrap();
        assert_eq!(session.active.len(), 32);
        assert!(ids[..4].iter().all(|id| !session.active.contains_key(id)));
        for _ in 0..4 {
            session.poll(&Panes::new());
        }
        for id in &ids[4..] {
            let v = session.db.read(id, "first", None).unwrap();
            assert_eq!(v["events"][0]["event"]["type"], "exited");
            assert_eq!(v["gap_from_byte"], 0);
        }
        assert_eq!(
            session.db.read(&ids[0], "first", None).unwrap()["events"][0]["event"]["text"],
            "closed"
        );
        assert!(session.active.is_empty());
        let replay = || {
            Method::AgentIngest(Ingest {
                log_id: ids[0].clone(),
                session_id: "main".into(),
                turn_id: "closed".into(),
                id: "late".into(),
                version: 1,
                action: JournalAction::Completed,
                request_id: None,
            })
        };
        assert_eq!(
            session.api(replay(), &Panes::new()),
            Err(Failure("stream_closed"))
        );
        session.poll(&Panes::new());
        assert!(session.active.is_empty());
        assert_eq!(
            session.api(replay(), &Panes::new()),
            Err(Failure("stream_closed"))
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[tokio::test]
    async fn lost_successor_reports_interrupted_transfer_and_unread_tail() {
        let root = std::env::temp_dir().join(generation());
        let mut db = Store::open(&root).unwrap();
        let log = db.register("lost", "r", &identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        db.save(&log, 0, &json!({"position":42}), &[]).unwrap();
        drop(db);
        let (mut app, _, _) = crate::app::transcripts::tests::bound_app();
        app.transcripts.journal.start(root.clone());
        assert!(app
            .transcripts
            .journal
            .fence(Duration::from_secs(5))
            .unwrap()
            .is_some());
        app.release_journal();
        let mut j = Journal::default();
        j.start(root.clone());
        // The service intentionally detaches on a slow flush. Wait for
        // actual writer ownership before injecting the cold-start tick.
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            match j.fence(Duration::from_secs(10)) {
                Err(Failure("writer_busy")) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Ok(Some(_)) => break,
                result => panic!("cold writer could not reopen: {result:?}"),
            }
        }
        j.tx.as_ref().unwrap().send(Work::Tick).unwrap();
        j.fence(Duration::from_secs(10)).unwrap();
        assert_eq!(j.info()["transfer"], "handoff_interrupted");
        j.close();
        let mut db = Store::open(&root).unwrap();
        let page = db.read(&log, "r", None).unwrap();
        assert_eq!(page["gap_from_byte"], 42);
        assert_eq!(page["events"][0]["event"]["gap_from_byte"], 42);
        assert_eq!(page["events"][0]["event"]["drain_complete"], false);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn retire_only_the_named_reader_at_its_known_ack() {
        let root = std::env::temp_dir().join(generation());
        let mut s = Session::open(&root).unwrap();
        let log = s.db.register("log", "slow", &identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let other = s.db.register("other", "slow", &identity()).unwrap()["log_id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.db.register("log", "fast", &identity()).unwrap();
        let events = (0..256)
            .map(|i| Fact::new(json!(i), json!({"i":i})))
            .collect::<Vec<_>>();
        crate::wall_clock::set_for_test(1000);
        s.db.save(&log, 0, &json!({}), &events).unwrap();
        crate::wall_clock::set_for_test(2000);
        assert_eq!(s.db.blocked().unwrap().len(), 2);
        for i in [0, 64, 128, 192] {
            s.db.read(&log, "fast", Some(i)).unwrap();
        }
        assert_eq!(s.db.ack(&log, "fast", 256).unwrap()["floor"], 0);
        drop(s);
        let mut s = Session::open(&root).unwrap();
        let info = s.poll(&Panes::new());
        assert_eq!(info["blocked_readers"][0]["reader"], "slow");
        assert_eq!(info["blocked_readers"][0]["elapsed_ms"], 1000);
        assert_eq!(info["blocked_readers"].as_array().unwrap().len(), 1);
        let raw = json!({"id":"test","method":"agent.events.retire_reader","params":{"log_id":log,"reader":"slow","through":0}});
        assert!(serde_json::from_value::<Request>(raw.clone()).is_err());
        let mut refused = raw.clone();
        refused["params"]["confirm"] = json!(false);
        let mut req: Request = serde_json::from_value(refused).unwrap();
        if let Method::AgentJournalRetireReader(p) = &mut req.method {
            p.peer = Some((12, 34));
        }
        let result = s.api(req.method, &Panes::new());
        assert_eq!(s.db.read(&log, "fast", None).unwrap()["floor"], 0);
        assert_eq!(result, Err(Failure("confirmation_required")));
        assert_eq!(s.db.read(&log, "slow", None).unwrap()["floor"], 0);
        let mut untrusted = raw.clone();
        untrusted["params"]["confirm"] = json!(true);
        let req: Request = serde_json::from_value(untrusted.clone()).unwrap();
        assert_eq!(
            s.api(req.method, &Panes::new()),
            Err(Failure("peer_unavailable"))
        );
        untrusted["params"]["peer"] = json!([1, 2]);
        assert!(serde_json::from_value::<Request>(untrusted).is_err());
        let mut remove = |id: &str, reader: &str, through: u64| {
            let mut req:Request=serde_json::from_value(json!({"id":"test","method":"agent.events.retire_reader","params":{"log_id":id,"reader":reader,"through":through,"confirm":true}})).unwrap();
            if let Method::AgentJournalRetireReader(p) = &mut req.method {
                p.peer = Some((12, 34));
            }
            s.api(req.method, &Panes::new())
        };
        assert_eq!(remove(&log, "wrong", 0), Err(Failure("unknown_reader")));
        assert_eq!(remove(&log, "slow", 1), Err(Failure("cursor_changed")));
        assert_eq!(remove(&other, "slow", 0), Err(Failure("last_reader")));
        let retired = remove(&log, "slow", 0).unwrap();
        assert_eq!(retired["floor"], 256);
        assert_eq!(retired["reclaimed"], 256);
        drop(s);
        let mut s = Session::open(&root).unwrap();
        let info = s.poll(&Panes::new());
        let audit = &info["recent_retirements"][0];
        assert_eq!(audit["reader"], "slow");
        assert_eq!(audit["uid"], 12);
        assert_eq!(audit["pid"], 34);
        assert_eq!(audit["log_id"], log);
        assert_eq!(audit["at_ms"], 2000);
        assert_eq!(audit["reclaimed"], 256);
        assert_eq!(
            s.db.read(&log, "slow", None),
            Err(Failure("unknown_reader"))
        );
        assert!(s.db.read(&other, "slow", None).is_ok());
        assert_eq!(s.db.read(&log, "fast", None).unwrap()["floor"], 256);
        assert_eq!(s.poll(&Panes::new())["blocked_readers"], json!([]));
        fs::remove_dir_all(root).unwrap();
    }
}
