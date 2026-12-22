//! One in-flight file check per terminal. The server loop owns publication,
//! and validates the terminal binding again before accepting worker output.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod durable;
use super::App;
use crate::{
    agent_resume::{is_official_agent_source, AgentSessionRefKind},
    platform::{self, TranscriptOwner},
    terminal::{TerminalId, TerminalState},
    transcript::{recovery, Reader, TurnIssues, INVALID_SEQUENCE, MAX_EVENTS},
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

const CACHE_BYTES: usize = 1024 * 1024;
const CONFLICT_INTERVAL: Duration = Duration::from_secs(2);
const CLOSED_STREAMS: usize = 16;
// Forty nominal polling intervals, or two full checking/metadata cycles.
// These are reporting thresholds only. Never stop the worker or reset its cursor.
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_CHANGES: u32 = 4;

fn generation() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Default)]
pub(super) struct Feeds {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    journal: durable::Journal,
    registered: HashSet<TerminalId>,
    next: Option<Instant>,
    conflict_round: Option<(Instant, platform::WriterChecks)>,
    live: HashMap<TerminalId, Feed>,
    exited: VecDeque<Feed>,
    retiring: Vec<Feed>,
}

#[derive(PartialEq, Eq, Clone)]
struct Binding {
    child: u32,
    epoch: u64,
    cli: String,
    session: String,
}

impl Binding {
    fn current(t: &TerminalState, child: u32) -> Option<Self> {
        let s = t.persisted_agent_session.as_ref()?;
        if s.session_ref.kind != AgentSessionRefKind::Id
            || !is_official_agent_source(&s.source, &s.agent)
            || t.effective_agent_label() != Some(&s.agent)
            || !matches!(s.agent.as_str(), "claude" | "agy" | "codex")
        {
            return None;
        }
        Some(Self {
            child,
            epoch: t.conversation_epoch,
            cli: s.agent.clone(),
            session: s.session_ref.value.clone(),
        })
    }
}

// Workers share indexes only within one poll. The round identifies
// which feeds still need a sample, even if a worker missed a tick.
struct Sweep {
    round: Instant,
    writers: platform::WriterChecks,
}

impl Sweep {
    #[cfg(all(test, unix))]
    fn new(round: Instant) -> Self {
        Self {
            round,
            writers: Default::default(),
        }
    }
}

#[derive(Default)]
struct Scan {
    // Last prefix observed while the foreground process was alive and
    // confirmed uncontested after the read. Never advance on a local-only tick.
    verified_end: Option<u64>,
    checked_round: Option<Instant>,
    deferred: bool,
    file: Option<std::fs::File>,
    replaced: bool,
    contested: bool,
    owner: Option<TranscriptOwner>,
    reader: Option<Reader>,
    error: Option<&'static str>,
    blocked: bool,
    cache_full: bool,
}

impl Scan {
    fn drain(
        &mut self,
        binding: &Binding,
        writers: &platform::WriterChecks,
    ) -> Result<(), &'static str> {
        let owner = self.owner.ok_or("ownership_unverified")?;
        if self.replaced {
            return Err("source_changed");
        }
        // The descriptor was pinned while live. Its current length may
        // already include another writer's tail, so freeze it before checking.
        let mut issue = None;
        if self.contested {
            let reason = match self.error {
                Some("writer_check_failed") => "writer_check_failed",
                _ => "writer_conflict",
            };
            if self.verified_end.is_none() {
                return Err(reason);
            }
            issue = Some(reason);
        }
        let file = self.file.as_mut().ok_or("ownership_unverified")?;
        let end = file.metadata().map_err(|_| "read_failed")?.len();
        let reader = self.reader.as_mut().ok_or("ownership_unverified")?;
        if issue.is_none() {
            issue = writers.verify(&binding.cli, &binding.session, owner).err();
        }
        if issue.is_none() && self.verified_end != Some(end) {
            // Exit can race a writer absent from the shared pre-read index.
            let mut candidate = reader.clone();
            let result = candidate.drain_exit(file, end);
            match Self::recheck(binding, owner) {
                Ok(()) => {
                    *reader = candidate;
                    return result;
                }
                Err(reason) => issue = Some(reason),
            }
        }
        if let Some(reason) = issue {
            self.contested = true;
            let Some(limit) = self.verified_end else {
                reader.events.clear();
                return Err(reason);
            };
            let result = reader.drain_exit(file, limit);
            if let Some(exit) = reader.events.back_mut() {
                exit["writer_issue"] = json!(reason);
                exit["drain_limit_bytes"] = json!(limit);
                exit["tail_excluded"] = json!(end > limit);
            }
            return result;
        }
        reader.drain_exit(file, end)
    }

    fn recheck(b: &Binding, owner: TranscriptOwner) -> Result<(), &'static str> {
        // A fresh index is mandatory. A peer may have populated the
        // shared one before this pane even acquired its snapshot.
        platform::WriterChecks::default().verify(&b.cli, &b.session, owner)
    }

    fn live_recheck(b: &Binding, owner: TranscriptOwner) -> Result<(), &'static str> {
        if b.cli == "agy" {
            return Ok(());
        }
        Self::recheck(b, owner)
    }

    fn check_writer(
        &mut self,
        b: &Binding,
        owner: TranscriptOwner,
        writers: &platform::WriterChecks,
    ) -> Result<(), &'static str> {
        // Live agy ownership already requires the exclusive presence lock.
        // At exit it can be held by a different process, so drain still verifies.
        if b.cli == "agy" {
            return Ok(());
        }
        writers.verify(&b.cli, &b.session, owner).inspect_err(|_| {
            self.contested = true;
            if let Some(reader) = self.reader.as_mut().filter(|_| self.verified_end.is_none()) {
                reader.events.clear();
            }
        })
    }

    fn run(&mut self, b: &Binding, waiting: bool, background: bool, sweep: &Sweep) {
        match platform::owned_transcript(b.child, &b.cli, &b.session, &sweep.writers) {
            Ok((owner, file, end)) => {
                self.read_verified(b, owner, (file, end), waiting, background, sweep)
            }
            Err(reason) => self.source_error(reason),
        }
    }

    fn source_error(&mut self, reason: &'static str) {
        self.deferred = false;
        self.checked_round = None;
        self.error = Some(if reason == "awaiting_records" && self.owner.is_some() {
            "source_changed"
        } else {
            reason
        });
    }
    fn read_verified(
        &mut self,
        b: &Binding,
        owner: TranscriptOwner,
        (file, end): (std::fs::File, u64),
        waiting: bool,
        background: bool,
        sweep: &Sweep,
    ) {
        self.deferred = false;
        if let Some(previous) = self.owner {
            if (previous.pid, previous.born) != (owner.pid, owner.born) {
                // Retire the original generation before polling its replacement.
                self.replaced = true;
                return;
            } else if previous != owner {
                self.source_error("source_changed");
                return;
            }
        }
        // Keep validating process and inode every tick. Never consume new
        // bytes using the previous conflict result. agy has a local flock.
        if b.cli != "agy" && self.checked_round == Some(sweep.round) {
            self.deferred = true;
            return;
        }
        self.checked_round = Some(sweep.round);
        self.owner = Some(owner);
        if let Err(reason) = self.check_writer(b, owner, &sweep.writers) {
            self.error = Some(reason);
            self.file = Some(file);
            return;
        }
        if self.cache_full {
            // Keep verifying the file boundary while parsing is paused.
            // Otherwise a conflict quarantines every turn since the cache filled.
            self.file = Some(file);
            if self.verified_end != Some(end) || self.contested {
                if let Err(reason) = Self::live_recheck(b, owner) {
                    self.contested = true;
                    self.error = Some(reason);
                    return;
                }
                if self.contested {
                    if let Some(reader) = &mut self.reader {
                        reader.resume_after_conflict(self.verified_end.unwrap_or(0), end);
                    }
                    self.contested = false;
                }
                self.verified_end = Some(end);
            }
            self.error = self.reader.as_ref().and_then(Reader::readiness);
            return;
        }
        self.poll_file(b, owner, (file, end), waiting, background);
    }

    fn poll_file(
        &mut self,
        b: &Binding,
        owner: TranscriptOwner,
        (file, end): (std::fs::File, u64),
        waiting: bool,
        background: bool,
    ) {
        let changed = b.cli != "agy" && self.verified_end != Some(end) && end != 0;
        // Keep the previous parser, including held finals and sequence
        // numbers, untouched until the whole batch is safe to publish.
        let previous = if changed { self.reader.clone() } else { None };
        let reader = self
            .reader
            .get_or_insert_with(|| Reader::new(&b.cli, &b.session, owner.since));
        if self.contested {
            reader.resume_after_conflict(self.verified_end.unwrap_or(0), end);
            self.contested = false;
        }
        reader.poll_snapshot(&file, end, waiting, background);
        self.file = Some(file);
        let validation = if changed {
            Self::live_recheck(b, owner)
        } else {
            Ok(())
        };
        if let Err(reason) = validation {
            self.reader = previous;
            self.contested = true;
            self.error = Some(reason);
            return;
        }
        self.verified_end = Some(end);
        self.error = reader.readiness();
    }
}

// Keep the validated cursor and byte accounting with the payload. Only
// the payload crosses the socket boundary.
#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
struct CachedEvent {
    seq: u64,
    size: usize,
    value: Value,
}

impl std::ops::Deref for CachedEvent {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.value
    }
}

struct Feed {
    generation: String,
    unready_since: Instant,
    metadata_changes: u32,
    retry_at: Option<Instant>,
    draining: bool,
    consumed: u64,
    through: u64,
    backpressured: bool,
    bytes: usize,
    terminal: TerminalId,
    issues: TurnIssues,
    binding: Binding,
    scan: Option<Scan>,
    pending: Option<mpsc::Receiver<Scan>>,
    events: VecDeque<CachedEvent>,
    paused: Option<&'static str>,
    version: Option<String>,
    instance: Option<String>,
}

impl Feed {
    fn new(terminal: TerminalId, binding: Binding) -> Self {
        Self {
            terminal,
            generation: generation(),
            unready_since: Instant::now(),
            metadata_changes: 0,
            retry_at: None,
            draining: false,
            consumed: 0,
            through: 0,
            backpressured: false,
            bytes: 0,
            issues: TurnIssues::default(),
            binding,
            scan: Some(Scan::default()),
            pending: None,
            events: VecDeque::new(),
            paused: Some("checking"),
            version: None,
            instance: None,
        }
    }
    fn transition(&mut self, reason: Option<&'static str>) {
        if self.paused == reason {
            return;
        }
        // A different pause reason is not evidence of a successful read.
        if self.paused.is_none() || self.paused == Some("awaiting_records") {
            self.unready_since = Instant::now();
            self.metadata_changes = 0;
        } else if matches!(
            (self.paused, reason),
            (Some("checking"), Some("awaiting_metadata"))
                | (Some("awaiting_metadata"), Some("checking"))
        ) {
            self.metadata_changes = self.metadata_changes.saturating_add(1);
        }
        if reason == Some("awaiting_records") {
            tracing::debug!(terminal = %self.terminal, cli = %self.binding.cli, "waiting for first transcript record");
        } else if let Some(reason) = reason {
            tracing::warn!(terminal = %self.terminal, cli = %self.binding.cli, reason, recovery = recovery(reason), "transcript paused");
        } else if self.paused.is_some_and(|r| r != "checking") {
            tracing::info!(terminal = %self.terminal, cli = %self.binding.cli, previous = self.paused, "transcript resumed");
        }
        self.retry_at = reason
            .filter(|r| recovery(r) == "new_binding")
            .map(|_| Instant::now() + Duration::from_secs(2));
        self.paused = reason;
    }

    fn failure(&self, now: Instant) -> Option<Value> {
        let paused = self.paused?;
        if paused == "awaiting_records" {
            return None;
        }
        if !matches!(paused, "checking" | "awaiting_metadata") {
            return Some(json!({
                "terminal_id":self.terminal, "reason":paused, "recovery":recovery(paused)
            }));
        }
        let elapsed = now.saturating_duration_since(self.unready_since);
        let reason = if self.metadata_changes >= METADATA_CHANGES {
            "metadata_wait_loop"
        } else if elapsed < METADATA_TIMEOUT {
            return None;
        } else if paused == "checking" {
            "checking_timeout"
        } else {
            "awaiting_metadata_timeout"
        };
        Some(json!({
            "terminal_id":self.terminal, "generation":self.generation,
            "reason":reason, "paused":paused, "recovery":recovery(paused),
            "elapsed_ms":elapsed.as_millis(), "state_changes":self.metadata_changes
        }))
    }

    fn accept(&mut self, mut scan: Scan, held: bool) {
        // A fresh owner check cannot repair a corrupt cursor. Continue
        // sampling for process replacement, but never reuse this generation.
        if self.paused == Some(INVALID_SEQUENCE) {
            self.scan = Some(scan);
            return;
        }
        self.transition(scan.error);
        if let Some(owner) = scan.owner {
            self.instance = Some(format!("{}-{}", owner.pid, owner.born));
        }
        if let Some(reader) = &mut scan.reader {
            if reader.issues.count != self.issues.count {
                self.issues = reader.issues;
                tracing::warn!(terminal = %self.terminal, cli = %self.binding.cli, reason = self.issues.last_reason,
                    offset = self.issues.offset, isolated_turns = self.issues.count, "transcript turn isolated");
            }
            self.version = reader.version.clone();
            // A byte-limited rejection cannot change until the consumer
            // releases the oldest event. Avoid serializing it on every tick.
            scan.cache_full &= self.prefix_pinned();
            loop {
                scan.cache_full |= (self.events.len() == MAX_EVENTS || self.bytes == CACHE_BYTES)
                    && self.prefix_pinned();
                if scan.cache_full {
                    break;
                }
                let Some(next) = reader.events.front() else {
                    break;
                };
                // A real waiting connection can arrive while the file read runs.
                if !self.draining
                    && (held
                        || scan
                            .error
                            .is_some_and(|reason| recovery(reason) != "next_turn"))
                    && (next["phase"] == "final" || next["type"] == "turn.ended")
                {
                    break;
                }
                let Some(event) = reader.events.pop_front() else {
                    break;
                };
                if let Some(pending) = self.cache(event) {
                    reader.events.push_front(pending);
                    scan.cache_full = true;
                    break;
                }
            }
            self.backpressured = !self.draining
                && self.paused != Some(INVALID_SEQUENCE)
                && (scan.cache_full || reader.backpressured);
        }
        self.scan = Some(scan);
    }
    fn prefix_pinned(&self) -> bool {
        !self.draining
            && self
                .events
                .front()
                .is_some_and(|first| first.seq > self.consumed)
    }

    // A cursor on a matching generation permits reclaiming only the
    // consumed prefix. Until then the worker must retain the next event.
    fn cache(&mut self, mut event: Value) -> Option<Value> {
        // Validate before indexing mutably (even a non-object must fail
        // locally). Only retirement can have discarded a numbered prefix.
        let Some(seq) = event["seq"].as_u64().filter(|&seq| {
            seq > self.through && (self.draining || Some(seq) == self.through.checked_add(1))
        }) else {
            self.transition(Some(INVALID_SEQUENCE));
            return Some(event);
        };
        event["instance"] = json!(self.instance);
        event["committed_at_ms"] = json!(crate::wall_clock::now_unix_ms());
        let size = event.to_string().len();
        // Leave room for the synthetic exit even if a corrupt event claims
        // the last possible sequence or an exit cannot fit in the cache.
        if seq == u64::MAX && (event["type"] != "exited" || size > CACHE_BYTES) {
            self.transition(Some(INVALID_SEQUENCE));
            return Some(event);
        }
        if size > CACHE_BYTES {
            self.through = seq;
            self.transition(Some("event_too_large"));
            return None;
        }
        while self.events.len() == MAX_EVENTS || self.bytes + size > CACHE_BYTES {
            if event["type"] != "exited" && self.prefix_pinned() {
                return Some(event);
            }
            let Some(old) = self.events.pop_front() else {
                self.bytes = 0;
                break;
            };
            self.bytes -= old.size;
        }
        self.through = seq;
        self.bytes += size;
        self.events.push_back(CachedEvent {
            seq,
            size,
            value: event,
        });
        None
    }

    // Detect missing prefixes, internal gaps and even a final oversized
    // event. The number of ranges is bounded by the cache length plus one.
    fn gaps(&self, after: u64) -> Vec<Value> {
        let mut gaps = Vec::new();
        let mut last = after;
        for seq in self.events.iter().map(|e| e.seq) {
            if seq > last.saturating_add(1) {
                gaps.push(json!({"first_seq":last+1,"last_seq":seq-1}));
            }
            last = last.max(seq);
        }
        if last < self.through {
            gaps.push(json!({"first_seq":last+1,"last_seq":self.through}));
        }
        gaps
    }

    fn advance_cursor(
        &mut self,
        generation: Option<&str>,
        after: Option<u64>,
    ) -> Option<&'static str> {
        // A stale generation has no readable stream. The API reports agent_events_reset.
        if generation.is_some_and(|g| g != self.generation) {
            return None;
        }
        let Some(cursor) = after else {
            return Some("after_seq_required");
        };
        generation?;
        if cursor > self.through {
            return Some("ahead_of_stream");
        }
        self.consumed = self.consumed.max(cursor);
        Some("accepted")
    }

    fn ensure_exit(&mut self) {
        if self.events.back().is_some_and(|e| e["type"] == "exited") {
            return;
        }
        let reason = self.paused.unwrap_or("reader_failed");
        let mut event = crate::transcript::exit_event(None, Some(reason));
        let Some(seq) = self.through.checked_add(1) else {
            self.transition(Some(INVALID_SEQUENCE));
            return;
        };
        event["seq"] = json!(seq);
        event["session_id"] = json!(self.binding.session);
        let _ = self.cache(event);
    }

    fn poll(&mut self, waiting: bool, background: bool, blocked: bool, sweep: Arc<Sweep>) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(mut scan) => {
                    if scan.replaced {
                        self.pending = None;
                        self.scan = Some(scan);
                        return;
                    }
                    if scan.deferred {
                        self.scan = Some(scan);
                    } else {
                        if scan.error.is_none() {
                            if let Some(reader) = &mut scan.reader {
                                reader.confirm_blocked(scan.blocked && blocked && !waiting);
                            }
                        }
                        self.accept(scan, waiting || background);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.transition(Some("reader_failed")),
            }
            self.pending = None;
        }
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.retry_at = None;
        if self.paused.is_some_and(|r| recovery(r) == "new_binding") {
            self.retry_at = Some(Instant::now() + Duration::from_secs(2));
        }
        // A blocked reader refuses more records, but keep checking for a
        // newly verified foreground process, including after a CLI update.
        let Some(mut scan) = self.scan.take() else {
            return;
        };
        let b = self.binding.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        tokio::task::spawn_blocking(move || {
            scan.blocked = blocked && !waiting;
            scan.run(&b, waiting, background, &sweep);
            let _ = tx.send(scan);
        });
    }
    // Wait for any outstanding ownership check without blocking the UI.
    // Only the worker touches the pinned file, never a newly resolved path.
    fn retire(&mut self, sweep: &Arc<Sweep>) -> bool {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(scan) => self.scan = Some(scan),
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => self.transition(Some("reader_failed")),
            }
            self.pending = None;
        }
        if self.paused == Some(INVALID_SEQUENCE) {
            // ensure_exit will number the failure from the accepted prefix.
            self.scan = None;
            return true;
        }
        let Some(mut scan) = self.scan.take() else {
            return true;
        };
        if self.draining {
            self.accept(scan, false);
            self.scan = None;
            return true;
        }
        self.draining = true;
        let binding = self.binding.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let sweep = Arc::clone(sweep);
        tokio::task::spawn_blocking(move || {
            scan.error = scan.drain(&binding, &sweep.writers).err();
            let _ = tx.send(scan);
        });
        false
    }
    fn status(&self, id: &TerminalId) -> Value {
        json!({
            "terminal_id":id,"generation":self.generation,"cached_bytes":self.bytes, "cli":self.binding.cli, "session_id":self.binding.session,
            "instance":self.instance, "cli_version":self.version, "paused":self.paused,
            "recovery":self.paused.map(recovery),
            "isolated_turns":self.issues.count, "last_turn_issue":self.issues.last_reason,
            "last_turn_issue_offset":self.issues.last_reason.map(|_| self.issues.offset),
            "first_seq":self.events.front().map(|e|e.seq),
            "last_seq":(self.through != 0).then_some(self.through),
            "backpressured":self.backpressured, "gaps":self.gaps(self.consumed)
        })
    }
}

impl Feeds {
    fn sweep(&mut self, now: Instant) -> Arc<Sweep> {
        let (round, checks) = self
            .conflict_round
            .get_or_insert_with(|| (now, Default::default()));
        if now.saturating_duration_since(*round) >= CONFLICT_INTERVAL {
            *round = now;
            *checks = Default::default();
        }
        Arc::new(Sweep {
            round: *round,
            writers: checks.fresh_poll(),
        })
    }

    pub(super) fn register(&mut self, id: TerminalId) {
        self.registered.insert(id);
        self.wake();
    }

    pub(super) fn unregister(&mut self, id: &str) {
        self.registered.retain(|t| t.as_str() != id);
        self.live.retain(|t, _| t.as_str() != id);
        self.retiring.retain(|f| f.terminal.as_str() != id);
        self.exited.retain(|f| f.terminal.as_str() != id);
    }

    pub(super) fn closed_stream(&self, generation: &str, after: Option<u64>) -> Option<Value> {
        let feed = self.exited.iter().find(|f| f.generation == generation)?;
        let mut status = feed.status(&feed.terminal);
        status["gaps"] = json!(feed.gaps(after.unwrap_or_default()));
        status["events"] = json!(feed
            .events
            .iter()
            .filter(|e| Some(e.seq) > after)
            .map(|e| &e.value)
            .collect::<Vec<_>>());
        Some(status)
    }

    fn reap(&mut self, sweep: &Arc<Sweep>) {
        let mut i = 0;
        while i < self.retiring.len() {
            if !self.retiring[i].retire(sweep) {
                i += 1;
                continue;
            }
            let mut feed = self.retiring.remove(i);
            feed.ensure_exit();
            self.exited.retain(|old| old.terminal != feed.terminal);
            if self.exited.len() == CLOSED_STREAMS {
                self.exited.pop_front();
            }
            self.exited.push_back(feed);
        }
    }

    pub(super) fn wake(&mut self) {
        self.next = None;
    }
    pub(super) fn info(&self) -> Value {
        let info = self.info_with_help(&platform::AGY_HELP);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let info = {
            let mut v = info;
            v["journal"] = self.journal.info();
            if self.journal.supported(&v["journal"]) {
                v["generation"] = json!(2);
                for cli in ["claude", "agy"] {
                    if !platform::transcript_ownership(cli) {
                        continue;
                    }
                    let caps = &mut v["integrations"][cli];
                    if let Some(map) = caps.as_object_mut() {
                        map.remove("complete_paused");
                    }
                    caps["complete"] = json!("status");
                    caps["continuation"] = json!("turn.started.continues_turn_id");
                    caps["background"] = json!("turn.ended.background_pending");
                    caps["end_reasons"] = json!(["completed", "cancelled", "unconfirmed"]);
                    caps["final"] = json!("turn.ended.final");
                    // Opt-in events for agent.events.open. Without the
                    // durable journal there is nothing to request them on.
                    caps["features"] = json!(crate::transcript::features::supported(cli));
                    caps["cancel"] = json!(if cli == "agy" {
                        "canceled_step_and_idle"
                    } else {
                        "interrupted_message_and_idle"
                    });
                }
                for flag in ["durable_accept", "continuous_replay", "ack", "handoff"] {
                    v[flag] = json!(true);
                }
                v["log_id"] = v["journal"]["journal_id"].clone();
                v["ingest"] =
                    json!({"version":1,"requires_sender_outbox":true,"legacy_reports":false});
            }
            if let Some(streams) = v["journal"]["streams"].as_array().cloned() {
                for stream in streams {
                    if let (Some(cli), Some(reason)) =
                        (stream["cli"].as_str(), stream["paused"].as_str())
                    {
                        if !matches!(reason, "awaiting_records" | "awaiting_metadata") {
                            if let Some(failures) =
                                v["integrations"][cli]["failures"].as_array_mut()
                            {
                                failures.push(json!({"log_id":stream["log_id"],"reason":reason}));
                            }
                        }
                    }
                }
            }
            v["control"] = json!("agent.control");
            v["max_wait_ms"] = json!(25000);
            v["wait_while_paused"] = json!(true);
            let journal = &v["journal"];
            let available = v["generation"] == 2
                && journal["error"].is_null()
                && journal["loading"] == false
                && matches!(
                    journal["transfer"].as_str(),
                    None | Some("verified" | "recovered")
                );
            let mut all = true;
            for cli in ["claude", "codex", "agy"] {
                let ready = available
                    && platform::transcript_ownership(cli)
                    && v["journal"]["verified"]
                        .as_array()
                        .is_some_and(|set| set.iter().any(|name| name == cli))
                    && v["integrations"][cli]["failures"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
                    && v["journal"]["streams"].as_array().is_some_and(|streams| {
                        streams
                            .iter()
                            .all(|s| s["cli"] != cli || s["paused"].is_null())
                    });
                v["integrations"][cli]["ready"] = json!(ready);
                all &= ready;
            }
            v["ready"] = json!(all);
            v
        };
        info
    }

    fn info_with_help(&self, help: &platform::AgyHelp) -> Value {
        static SERVER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let server = SERVER.get_or_init(|| {
            format!(
                "{}-{}",
                std::process::id(),
                crate::wall_clock::now_unix_ms()
            )
        });
        let codex = platform::transcript_ownership("codex");
        let claude = platform::transcript_ownership("claude");
        let agy = platform::transcript_ownership("agy");
        let active: Vec<_> = self.live.iter().map(|(id, f)| f.status(id)).collect();
        let now = Instant::now();
        let failures = |cli: &str| {
            self.live
                .values()
                .filter(|feed| feed.binding.cli == cli)
                .filter_map(|feed| feed.failure(now))
                .collect::<Vec<_>>()
        };
        json!({
            "server_instance":server, "generation":1, "log_id":null, "replay_range":null,
            "durable_accept":false, "continuous_replay":false, "ack":false,
            "handoff":false, "ready":false, "active":active, "registered":self.registered,
            "max_events":MAX_EVENTS,"max_cached_bytes":CACHE_BYTES,
            "retiring":self.retiring.iter().map(|f|f.status(&f.terminal)).collect::<Vec<_>>(),
            "exited":self.exited.iter().map(|f|f.status(&f.terminal)).collect::<Vec<_>>(),
            "integrations":{
                "codex":{
                    "ready":false,"format":"event_msg.item_completed", "owner_evidence":"writable_transcript",
                    "failures":failures("codex"),
                    "ownership":codex, "public_messages":codex,
                    "identity":["thread_id","turn_id","item.id"],
                    "progress":["commentary","delivery=async","final_answer before joined input"],
                    "final":"final_answer + task_complete", "complete":"task_complete",
                    "cancel":"turn_aborted", "tools":"CommandExecution", "answerable":[],
                    "features":[]
                },
                "claude":{
                    "ready":false,"format":"assistant.text", "failures":failures("claude"), "ownership":claude,
                    "mode":"interactive","owner_evidence":"interactive_session_registry",
                    "public_messages":claude, "complete_paused":"status_evidence_and_transcript_drain_pending",
                    "identity":["sessionId","uuid","apiBlockIndex"],
                    "progress":claude, "final":false, "complete":false, "cancel":false,
                    "tools":false, "answerable":[], "features":[]
                },
                "agy":{
                    "ready":false,"format":"PLANNER_RESPONSE.content", "failures":failures("agy"), "ownership":agy,
                    "mode":"interactive","owner_evidence":"writable_presence_lock",
                    "excluded_launch_modes":help.excluded_launch_modes(),
                    "public_messages":agy, "complete_paused":"status_evidence_and_transcript_drain_pending",
                    "identity":["session","step_index"], "progress":agy, "final":false,
                    "complete":false, "cancel":false, "tools":false, "tool_start":false,
                    "answerable":[], "features":[]
                }
            }
        })
    }
}

impl App {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(super) fn takeover_blocks_prompt(&self, _: Option<u32>, _: &TerminalState) -> bool {
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn dispatch_journal(
        &mut self,
        request: crate::api::schema::Request,
        tx: mpsc::Sender<String>,
    ) {
        let _ = tx.send(self.handle_api_request(request));
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn acknowledge_reply_hook(
        &self,
        _pane: &str,
        tx: mpsc::Sender<String>,
        response: String,
    ) {
        let _ = tx.send(response);
    }
    pub(crate) fn poll_transcripts(&mut self, now: Instant) {
        if self.transcripts.next.is_some_and(|at| at > now) {
            return;
        }
        self.transcripts.next = Some(now + Duration::from_millis(250));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.poll_journal();
        let feeds = &mut self.transcripts;
        let sweep = feeds.sweep(now);
        feeds.reap(&sweep);
        feeds
            .registered
            .retain(|id| self.state.terminals.contains_key(id));
        let mut removed = Vec::new();
        for (id, feed) in &feeds.live {
            let t = self.state.terminals.get(id);
            let child = self.terminal_runtimes.get(id).and_then(|rt| rt.child_pid());
            let exited = child != Some(feed.binding.child)
                || t.is_none_or(|t| t.agent_process_exited_within(now, Duration::MAX))
                || feed.scan.as_ref().is_some_and(|s| s.replaced);
            if exited
                || t.and_then(|t| Binding::current(t, feed.binding.child))
                    .as_ref()
                    != Some(&feed.binding)
            {
                removed.push((id.clone(), exited));
            }
        }
        for (id, exited) in removed {
            if let Some(feed) = feeds.live.remove(&id) {
                if exited {
                    feeds.retiring.push(feed);
                }
            }
        }
        for id in &feeds.registered {
            let Some(t) = self.state.terminals.get(id) else {
                continue;
            };
            if t.agent_process_exited_within(now, Duration::MAX)
                || feeds.retiring.iter().any(|f| &f.terminal == id)
            {
                continue;
            }
            let Some(child) = self.terminal_runtimes.get(id).and_then(|rt| rt.child_pid()) else {
                continue;
            };
            let Some(binding) = Binding::current(t, child) else {
                continue;
            };
            let feed = feeds
                .live
                .entry(id.clone())
                .or_insert_with(|| Feed::new(id.clone(), binding));
            feed.poll(
                !t.agent_requests().is_empty(),
                t.pending_background_work_active(),
                t.state == crate::detect::AgentState::Blocked,
                Arc::clone(&sweep),
            );
        }
    }
    pub(super) fn read_transcript(
        &mut self,
        id: &TerminalId,
        after: Option<u64>,
        generation: Option<&str>,
    ) -> Option<Value> {
        let feed = self.transcripts.live.get_mut(id)?;
        let child = self.terminal_runtimes.get(id)?.child_pid()?;
        if Binding::current(self.state.terminals.get(id)?, child)? != feed.binding {
            return None;
        }
        let cursor = feed.advance_cursor(generation, after)?;
        let mut status = feed.status(id);
        status["cursor_status"] = json!(cursor);
        status["gaps"] = json!(feed.gaps(after.unwrap_or_default()));
        let tools = self.state.terminals.get(id)?.agent_tool_calls();
        status["events"] = json!(feed
            .events
            .iter()
            .filter(|e| Some(e.seq) > after)
            .map(|e| e.value.clone())
            .map(|mut event| {
                if event["type"] == "tool" {
                    if let Some(call) = event["id"].as_str() {
                        event["hook"] = tools.evidence(&feed.binding.session, call);
                    }
                }
                event
            })
            .collect::<Vec<_>>());
        Some(status)
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[cfg(target_os = "linux")]
    mod conflict;
    // The registry is process-global. Give only this child a synthetic HOME.
    pub(super) fn isolated_home() -> Option<std::path::PathBuf> {
        const CHILD: &str = "HERDR_CONFLICT_TEST_HOME";
        if let Some(path) = std::env::var_os(CHILD) {
            return Some(path.into());
        }
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(generation());
        std::fs::create_dir_all(root.join(".claude/sessions")).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, &root)
            .env("HOME", &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && out.contains("1 passed"),
            "{out}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        None
    }

    use super::*;
    use crate::{
        agent_resume::AgentSessionRef,
        detect::{Agent, AgentState},
        terminal::TerminalRuntime,
        workspace::Workspace,
    };
    use std::io::BufReader;

    #[test]
    fn active_info_preserves_isolated_turn_diagnostics_after_recovery() {
        let mut feeds = Feeds::default();
        let id = TerminalId::alloc();
        let mut feed = Feed::new(
            id.clone(),
            Binding {
                child: 1,
                epoch: 1,
                cli: "codex".into(),
                session: "main".into(),
            },
        );
        let mut reader = Reader::new("codex", "main", 0);
        reader.issues = TurnIssues {
            count: 1,
            last_reason: Some("final_mismatch"),
            offset: 42,
        };
        feed.accept(
            Scan {
                reader: Some(reader),
                error: Some("final_mismatch"),
                ..Default::default()
            },
            false,
        );
        assert_eq!(feed.status(&id)["recovery"], "next_turn");
        feed.transition(Some("read_failed"));
        assert_eq!(feed.status(&id)["recovery"], "retry");
        feed.transition(None);
        feeds.live.insert(id, feed);
        let info = feeds.info();
        let active = &info["active"][0];
        assert!(active["paused"].is_null() && active["recovery"].is_null());
        assert_eq!(active["isolated_turns"], 1);
        assert_eq!(active["last_turn_issue"], "final_mismatch");
        assert_eq!(active["last_turn_issue_offset"], 42);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn capability_query_observes_worker_refresh_only_in_its_own_registry() {
        let feeds = Feeds::default();
        let help = platform::AgyHelp::default();
        let contains = |info: Value| {
            info["integrations"]["agy"]["excluded_launch_modes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "info-fixture")
        };
        assert!(!contains(feeds.info_with_help(&help)));
        std::thread::scope(|scope| {
            scope.spawn(|| help.load_fixture_commands()).join().unwrap();
        });
        assert!(contains(feeds.info_with_help(&help)));
        assert!(!contains(feeds.info()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_agy_refresh_reaches_production_info() {
        // Only the child touches the process-wide registry.
        platform::AgyHelp::with_foreground_agy(
            "app::transcripts::tests::owned_agy_refresh_reaches_production_info",
            || {
                let feeds = Feeds::default();
                let lists_command = || {
                    feeds.info()["integrations"]["agy"]["excluded_launch_modes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|mode| mode == "global-fixture")
                };
                assert!(!lists_command());
                for _ in 0..2 {
                    std::thread::spawn(|| {
                        let pid = std::process::id();
                        let (owner, _, _) = platform::owned_transcript(
                            pid,
                            "agy",
                            "main",
                            &platform::WriterChecks::default(),
                        )
                        .unwrap();
                        assert_eq!(owner.pid, pid);
                    })
                    .join()
                    .unwrap();
                    assert!(lists_command());
                }
            },
        );
    }

    fn checking_feed(cli: &str) -> Feed {
        Feed::new(
            TerminalId::alloc(),
            Binding {
                child: 1,
                epoch: 1,
                cli: cli.into(),
                session: "main".into(),
            },
        )
    }

    #[test]
    fn transcript_tracing_exposes_only_fixed_diagnostics() {
        use tracing_subscriber::{layer::SubscriberExt, Layer};
        // Tracing caches callsite interest process-wide. Other tests can
        // register these same callsites while a local subscriber is installed.
        const CHILD: &str = "HERDR_TEST_TRANSCRIPT_TRACE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let test = "app::transcripts::tests::transcript_tracing_exposes_only_fixed_diagnostics";
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        type Fields = Vec<(String, String)>;
        #[derive(Clone, Default)]
        struct Capture(Arc<std::sync::Mutex<Vec<Fields>>>);
        impl<S: tracing::Subscriber> Layer<S> for Capture {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                let mut fields = Vec::new();
                event.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        fields.push((field.name().to_owned(), format!("{value:?}")));
                    },
                );
                self.0.lock().unwrap().push(fields);
            }
        }
        let capture = Capture::default();
        let mut feed = checking_feed("codex");
        feed.binding.session = "private-session".into();
        let mut reader = Reader::new("codex", &feed.binding.session, 0);
        reader
            .events
            .push_back(json!({"seq":1,"text":"private-body","turn_id":"private-turn"}));
        reader.issues = TurnIssues {
            count: 1,
            last_reason: Some("unknown_phase"),
            offset: 37,
        };
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(capture.clone()),
            || {
                feed.transition(Some("awaiting_records"));
                feed.accept(
                    Scan {
                        reader: Some(reader),
                        error: Some("unknown_phase"),
                        ..Default::default()
                    },
                    false,
                );
                feed.transition(None);
            },
        );
        let records = capture.0.lock().unwrap();
        let id = feed.terminal.to_string();
        let common = [("terminal", id.as_str()), ("cli", "codex")];
        let expected: [&[(&str, &str)]; 4] = [
            &[("message", "waiting for first transcript record")],
            &[
                ("message", "transcript paused"),
                ("reason", r#""unknown_phase""#),
                ("recovery", r#""next_turn""#),
            ],
            &[
                ("message", "transcript turn isolated"),
                ("reason", r#""unknown_phase""#),
                ("offset", "37"),
                ("isolated_turns", "1"),
            ],
            &[
                ("message", "transcript resumed"),
                ("previous", r#""unknown_phase""#),
            ],
        ];
        assert_eq!(records.len(), expected.len());
        for (fields, specific) in records.iter().zip(expected) {
            assert_eq!(fields.len(), common.len() + specific.len());
            for (key, value) in common.iter().chain(specific) {
                assert!(
                    fields.iter().any(|(k, v)| k == key && v == value),
                    "{key} in {fields:?}"
                );
            }
        }
    }

    #[test]
    fn idle_stream_is_visible_without_a_failure_and_starts_grace_on_first_record() {
        let mut feed = checking_feed("claude");
        let id = feed.terminal.clone();
        let mut scan = Scan::default();
        scan.source_error("awaiting_records");
        feed.accept(scan, false);
        feed.unready_since -= Duration::from_secs(3600);
        let mut feeds = Feeds::default();
        feeds.live.insert(id.clone(), feed);
        let info = feeds.info();
        assert_eq!(info["active"][0]["paused"], "awaiting_records");
        assert_eq!(info["active"][0]["recovery"], "retry");
        assert_eq!(info["integrations"]["claude"]["failures"], json!([]));
        let feed = feeds.live.get_mut(&id).unwrap();
        let mut scan = feed.scan.take().unwrap();
        let owner = TranscriptOwner {
            pid: 1,
            born: 1,
            since: 0,
            device: 1,
            inode: 1,
        };
        scan.owner = Some(owner);
        scan.source_error("awaiting_records");
        assert_eq!(scan.error, Some("source_changed"));
        scan.source_error("ownership_unverified");
        assert_eq!(scan.error, Some("ownership_unverified"));
        feed.transition(Some("awaiting_metadata"));
        assert!(feed.failure(Instant::now()).is_none());
        let start = feed.unready_since;
        feed.transition(Some("awaiting_metadata"));
        let failure = feed.failure(start + Duration::from_secs(10)).unwrap();
        assert_eq!(failure["reason"], "awaiting_metadata_timeout");
        assert_eq!(failure["elapsed_ms"], 10000);
    }

    #[test]
    fn empty_file_then_unverified_record_then_valid_input_keeps_one_reader() {
        if isolated_home().is_none() {
            return;
        }
        use std::io::Write;
        let mut feed = checking_feed("claude");
        let path = std::env::temp_dir().join(generation());
        let mut writer = std::fs::File::create_new(&path).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let input = json!({"type":"user","sessionId":"main","uuid":"one","isSidechain":false,
            "promptSource":"typed","entrypoint":"cli","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"sample"}});
        for (append, expected) in [
            (String::new(), Some("awaiting_records")),
            ("{".into(), Some("awaiting_records")),
            (
                "\"type\":\"unrecognized\"}\n".into(),
                Some("awaiting_metadata"),
            ),
            (String::new(), Some("awaiting_metadata")),
            (format!("{input}\n"), None),
        ] {
            writer.write_all(append.as_bytes()).unwrap();
            let mut scan = feed.scan.take().unwrap();
            scan.poll_file(
                &feed.binding,
                TranscriptOwner {
                    pid: 0,
                    born: 0,
                    since: 0,
                    device: 0,
                    inode: 0,
                },
                (file.try_clone().unwrap(), file.metadata().unwrap().len()),
                false,
                false,
            );
            feed.accept(scan, false);
            assert_eq!(feed.paused, expected);
            assert_eq!(
                feed.failure(feed.unready_since + Duration::from_secs(3600))
                    .is_some(),
                expected == Some("awaiting_metadata")
            );
        }
    }

    #[test]
    fn metadata_deadline_is_shared_and_visible_without_another_worker_result() {
        for cli in ["claude", "agy", "codex"] {
            for (state, reason) in [
                ("checking", "checking_timeout"),
                ("awaiting_metadata", "awaiting_metadata_timeout"),
            ] {
                let mut feed = checking_feed(cli);
                let start = feed.unready_since;
                feed.transition(Some(state));
                assert!(feed.failure(start + Duration::from_millis(9999)).is_none());
                let failure = feed.failure(start + Duration::from_secs(10)).unwrap();
                assert_eq!(failure["elapsed_ms"], 10000);
                assert_eq!(failure["reason"], reason);
                assert_eq!(failure["paused"], state);
                assert_eq!(failure["recovery"], "retry");
                assert_eq!(failure["generation"], feed.generation);
                assert_eq!(failure["terminal_id"], json!(feed.terminal));

                // A stuck worker may never produce a transition. Polling info
                // alone must still reveal the failure and must not reset it.
                feed.unready_since -= Duration::from_secs(12);
                let mut feeds = Feeds::default();
                let id = feed.terminal.clone();
                feeds.live.insert(id.clone(), feed);
                for _ in 0..2 {
                    let info = feeds.info();
                    let failures = &info["integrations"][cli]["failures"];
                    assert_eq!(failures.as_array().unwrap().len(), 1);
                    assert_eq!(failures[0]["reason"], reason);
                    assert!(failures[0]["elapsed_ms"].as_u64().unwrap() >= 12000);
                    assert_eq!(info["active"][0]["paused"], state);
                }
                feeds.live.get_mut(&id).unwrap().transition(None);
                assert_eq!(feeds.info()["integrations"][cli]["failures"], json!([]));
            }
        }
    }

    #[test]
    fn metadata_loop_counts_only_changes_and_resets_after_success() {
        let mut feed = checking_feed("claude");
        let now = feed.unready_since + Duration::from_secs(1);
        for state in ["awaiting_metadata", "checking", "awaiting_metadata"] {
            for _ in 0..10 {
                feed.transition(Some(state));
                assert!(feed.failure(now).is_none());
            }
        }
        feed.transition(Some("checking"));
        let failure = feed.failure(now).unwrap();
        assert_eq!(failure["reason"], "metadata_wait_loop");
        assert_eq!(failure["elapsed_ms"], 1000);
        assert_eq!(failure["state_changes"], 4);
        feed.transition(Some("awaiting_metadata"));
        assert_eq!(feed.failure(now).unwrap()["state_changes"], 5);
        feed.unready_since -= Duration::from_secs(15);
        feed.transition(None);
        assert!(feed.failure(now).is_none());
        feed.transition(Some("checking"));
        assert!(feed.failure(Instant::now()).is_none());
    }

    #[test]
    fn retry_errors_are_immediate_and_do_not_renew_metadata_grace() {
        let mut feed = checking_feed("claude");
        let start = feed.unready_since;
        feed.transition(Some("awaiting_metadata"));
        feed.transition(Some("read_failed"));
        assert_eq!(feed.failure(start).unwrap()["reason"], "read_failed");
        feed.transition(Some("awaiting_metadata"));
        let failure = feed.failure(start + Duration::from_secs(11)).unwrap();
        assert_eq!(failure["elapsed_ms"], 11000);
        assert_eq!(failure["state_changes"], 1);
        assert_eq!(failure["reason"], "awaiting_metadata_timeout");
    }

    #[test]
    fn incompatible_records_are_reported_only_for_the_affected_cli() {
        let id = TerminalId::alloc();
        let mut feed = Feed::new(
            id.clone(),
            Binding {
                child: 1,
                epoch: 1,
                cli: "agy".into(),
                session: "main".into(),
            },
        );
        feed.transition(Some("invalid_planner_format"));
        let mut feeds = Feeds::default();
        feeds.live.insert(id.clone(), feed);
        let info = feeds.info();
        let integrations = &info["integrations"];
        assert_eq!(
            integrations["agy"]["failures"][0]["reason"],
            "invalid_planner_format"
        );
        assert_eq!(integrations["agy"]["failures"][0]["terminal_id"], json!(id));
        assert_eq!(integrations["codex"]["failures"], json!([]));
        assert_eq!(integrations["claude"]["failures"], json!([]));
    }

    pub(super) fn bound_app() -> (App, TerminalId, String) {
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &crate::config::Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = vec![Workspace::test_new("agent")];
        app.state.ensure_test_terminals();
        app.state.active = Some(0);
        let pane = app.state.workspaces[0].tabs[0].root_pane;
        let id = app.state.terminal_id_for_pane(0, pane).unwrap();
        let t = app.state.terminals.get_mut(&id).unwrap();
        t.set_detected_state(Some(Agent::Codex), AgentState::Working);
        t.set_agent_session_ref(
            "herdr:codex".into(),
            "codex".into(),
            AgentSessionRef::id("main"),
            Some(1),
        )
        .unwrap();
        let (runtime, _rx) = TerminalRuntime::test_with_channel(80, 24);
        runtime.test_set_child_pid(40000);
        app.terminal_runtimes.insert(id.clone(), runtime);
        let target = app.public_pane_id(0, pane).unwrap();
        (app, id, target)
    }
    fn read(app: &mut App, params: Value) -> Value {
        let request = serde_json::from_value(
            json!({"id":"sample","method":"agent.events.read","params":params}),
        )
        .unwrap();
        serde_json::from_str(&app.handle_api_request(request)).unwrap()
    }
    #[tokio::test]
    async fn read_checks_the_current_binding_before_the_next_scan() {
        let (mut app, id, target) = bound_app();
        app.transcripts.register(id.clone());
        let mut feed = Feed::new(
            id.clone(),
            Binding::current(&app.state.terminals[&id], 40000).unwrap(),
        );
        let mut reader = Reader::new("codex", "main", 0);
        reader.events.extend([
            json!({"seq":1,"type":"reply","phase":"progress","text":"waiting"}),
            json!({"seq":2,"type":"reply","phase":"final","text":"done"}),
            json!({"seq":3,"type":"turn.ended"}),
        ]);
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            true,
        );
        assert_eq!(feed.events.len(), 1);
        let scan = feed.scan.take().unwrap();
        feed.accept(scan, false);
        let generation = feed.generation.clone();
        app.transcripts.live.insert(id.clone(), feed);
        let response = read(
            &mut app,
            json!({"target":target,"generation":generation,"after_seq":1}),
        );
        let events = response["result"]["stream"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["phase"], "final");
        let t = app.state.terminals.get_mut(&id).unwrap();
        assert!(t.agent_replies().latest_seq().is_none());
        t.clear_agent_conversation();
        assert!(app.read_transcript(&id, None, None).is_none());
    }

    #[tokio::test]
    async fn registration_rebuild_and_revocation_fence_old_cursors_and_workers() {
        let (mut app, id, target) = bound_app();
        let now = Instant::now();
        app.poll_transcripts(now);
        assert!(app.transcripts.live.is_empty());
        app.transcripts.register(id.clone());
        app.poll_transcripts(now);
        let first = read(&mut app, json!({"target":target}))["result"]["stream"]["generation"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            read(&mut app, json!({"target":target,"after_seq":1}))["error"]["code"],
            "invalid_request"
        );
        let (tx, rx) = mpsc::channel();
        app.transcripts.live.get_mut(&id).unwrap().pending = Some(rx);
        app.state
            .terminals
            .get_mut(&id)
            .unwrap()
            .clear_agent_conversation();
        app.poll_transcripts(now + Duration::from_secs(1));
        assert!(tx.send(Scan::default()).is_err());
        assert_ne!(app.transcripts.live[&id].generation, first);
        assert_eq!(
            read(
                &mut app,
                json!({"target":target,"after_seq":1,"generation":first})
            )["error"]["code"],
            "agent_events_reset"
        );
        let (tx, rx) = mpsc::channel();
        app.transcripts.live.get_mut(&id).unwrap().pending = Some(rx);
        app.transcripts.unregister(id.as_str());
        assert!(tx.send(Scan::default()).is_err());
        app.poll_transcripts(now + Duration::from_secs(2));
        assert!(app.transcripts.live.is_empty() && app.transcripts.retiring.is_empty());
        assert_eq!(
            read(&mut app, json!({"target":target}))["error"]["code"],
            "agent_events_unavailable"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exit_uses_the_pinned_inode_and_releases_held_final_even_on_error() {
        use std::os::unix::fs::MetadataExt;
        for fail in [false, true] {
            let mut feed = checking_feed("codex");
            let session = generation();
            feed.binding.session = session.clone();
            let path = std::env::temp_dir().join(&session);
            let meta = json!({"type":"session_meta","payload":{"id":session,"session_id":session,"source":"cli","thread_source":"user","originator":"codex-tui"}});
            let mut file = std::fs::File::create_new(&path).unwrap();
            use std::io::Write;
            writeln!(file, "{meta}").unwrap();
            drop(file);
            let file = std::fs::File::open(&path).unwrap();
            let stat = file.metadata().unwrap();
            let mut reader = Reader::new("codex", &session, 0);
            let mut scan = Scan {
                owner: Some(TranscriptOwner {
                    pid: 0,
                    born: 0,
                    since: 0,
                    device: stat.dev(),
                    inode: stat.ino(),
                }),
                file: Some(file),
                ..Default::default()
            };
            if fail {
                let event = |p: Value| json!({"type":"event_msg","payload":p});
                let mut writer = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                for row in [
                    event(json!({"type":"task_started","turn_id":"t","started_at":1})),
                    event(
                        json!({"type":"item_completed","thread_id":session,"turn_id":"t","item":{"type":"UserMessage","id":"u"}}),
                    ),
                    event(
                        json!({"type":"item_completed","thread_id":session,"turn_id":"t","item":{"type":"AgentMessage","id":"a","phase":"final_answer","content":[{"type":"Text","text":"verified"}]}}),
                    ),
                    event(
                        json!({"type":"task_complete","turn_id":"t","last_agent_message":"verified"}),
                    ),
                ] {
                    writeln!(writer, "{row}").unwrap();
                }
                reader.poll(BufReader::new(scan.file.as_ref().unwrap()), false, false);
                assert_eq!(reader.events.len(), 2);
                writeln!(writer, "invalid tail").unwrap();
            }
            scan.reader = Some(reader);
            feed.accept(scan, true);
            assert!(feed.events.is_empty());
            let mut scan = feed.scan.take().unwrap();
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, b"replacement\n").unwrap();
            scan.error = scan
                .drain(&feed.binding, &platform::WriterChecks::default())
                .err();
            std::fs::remove_file(path).unwrap();
            feed.draining = true;
            feed.accept(scan, false);
            if fail {
                assert_eq!(feed.events.len(), 3);
                assert_eq!(feed.events[0]["text"], "verified");
                assert_eq!(feed.events[1]["type"], "turn.ended");
            } else {
                assert_eq!(feed.events.len(), 1);
            }
            let exit = feed.events.back().unwrap();
            assert_eq!(exit["type"], "exited");
            assert_eq!(exit["drain_complete"], !fail);
            assert_eq!(exit["drain_error"], json!(fail.then_some("invalid_record")));
        }
    }

    #[tokio::test]
    async fn exit_drains_pinned_file_after_in_flight_scan_before_reporting_exit() {
        use std::io::Write;
        for held in [false, true] {
            let (mut app, id, _) = bound_app();
            let binding = Binding::current(&app.state.terminals[&id], 40000).unwrap();
            let mut feed = Feed::new(id.clone(), binding);
            let generation = feed.generation.clone();
            let path = std::env::temp_dir().join(format!("exit-{generation}"));
            let mut writer = std::fs::File::create_new(&path).unwrap();
            let mut file = std::fs::File::open(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            let event = |payload: Value| json!({"type":"event_msg","payload":payload});
            for row in [
                json!({"type":"session_meta","payload":{"id":"main","session_id":"main","source":"cli","thread_source":"user","originator":"codex-tui"}}),
                event(json!({"type":"task_started","turn_id":"t","started_at":1})),
                event(
                    json!({"type":"item_completed","turn_id":"t","thread_id":"main","item":{"type":"UserMessage","id":"u"}}),
                ),
                event(
                    json!({"type":"item_completed","turn_id":"t","thread_id":"main","item":{"type":"AgentMessage","id":"a","phase":"final_answer","content":[{"type":"Text","text":"done"}]}}),
                ),
            ] {
                writeln!(writer, "{row}").unwrap();
            }
            let end =
                event(json!({"type":"task_complete","turn_id":"t","last_agent_message":"done"}));
            if held {
                writeln!(writer, "{end}").unwrap();
            }
            let mut reader = Reader::new("codex", "main", 0);
            reader.poll(BufReader::new(&mut file), true, false);
            assert!(reader.events.is_empty());
            let (tx, rx) = mpsc::channel();
            feed.scan = None;
            feed.pending = Some(rx);
            app.transcripts.register(id.clone());
            app.transcripts.live.insert(id.clone(), feed);
            app.terminal_runtimes.remove(&id);
            app.poll_transcripts(Instant::now());
            app.transcripts.reap(&Arc::new(Sweep::new(Instant::now())));
            assert_eq!(app.transcripts.retiring.len(), 1);
            assert!(app.transcripts.exited.is_empty());
            if !held {
                writeln!(writer, "{end}").unwrap();
            }
            // Keep a real pinned vnode for the exit writer check. No writer
            // is live at this point.
            drop(writer);
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata().unwrap();
            assert!(tx
                .send(Scan {
                    file: Some(file),
                    reader: Some(reader),
                    owner: Some(TranscriptOwner {
                        pid: 42,
                        born: 1,
                        since: 0,
                        device: meta.dev(),
                        inode: meta.ino()
                    }),
                    ..Default::default()
                })
                .is_ok());
            tokio::time::timeout(Duration::from_secs(5), async {
                while app.transcripts.exited.is_empty() {
                    app.transcripts.reap(&Arc::new(Sweep::new(Instant::now())));
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let response = read(&mut app, json!({"generation":generation,"after_seq":0}));
            let events = &response["result"]["stream"]["events"];
            if platform::transcript_ownership("codex") {
                assert_eq!(events[0]["phase"], "final", "{response}");
                assert_eq!(events[0]["text"], "done");
                assert_eq!(events[1]["type"], "turn.ended");
                assert_eq!(events[2]["type"], "exited");
                assert_eq!(events[2]["seq"], 3);
                assert_eq!(events.as_array().unwrap().len(), 3);
                assert_eq!(events[2]["drain_complete"], true);
            } else {
                // A synthetic descriptor cannot authorize a drain on an
                // unsupported platform. Exit is still observable.
                assert_eq!(events.as_array().unwrap().len(), 1);
                assert_eq!(events[0]["type"], "exited");
                assert_eq!(events[0]["drain_error"], "ownership_unverified");
                assert_eq!(events[0]["drain_complete"], false);
            }
            app.transcripts.unregister(id.as_str());
            assert!(app.transcripts.exited.is_empty());
        }
    }

    #[tokio::test]
    async fn foreground_replacement_retires_before_rebinding_the_same_session() {
        let (mut app, id, _) = bound_app();
        let binding = Binding::current(&app.state.terminals[&id], 40000).unwrap();
        let mut feed = Feed::new(id.clone(), binding);
        let old = feed.generation.clone();
        assert!(feed
            .cache(json!({"type":"reply","text":"old","seq":1}))
            .is_none());
        feed.scan.as_mut().unwrap().replaced = true;
        app.transcripts.register(id.clone());
        app.transcripts.live.insert(id.clone(), feed);
        let now = Instant::now();
        app.poll_transcripts(now);
        assert!(!app.transcripts.live.contains_key(&id));
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.transcripts.exited.is_empty() {
                app.transcripts.reap(&Arc::new(Sweep::new(Instant::now())));
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let stream = app.transcripts.closed_stream(&old, Some(1)).unwrap();
        let last = &stream["events"][0];
        assert_eq!(last["type"], "exited");
        assert_eq!(last["seq"], 2);
        assert_eq!(last["drain_complete"], false);
        assert_eq!(last["drain_error"], "ownership_unverified");
        app.poll_transcripts(now + Duration::from_secs(1));
        let new = &app.transcripts.live[&id];
        assert_ne!(old, new.generation);
        assert!(new.events.is_empty());
    }

    #[tokio::test]
    async fn failed_worker_still_reports_exit_once() {
        let (mut app, id, _) = bound_app();
        let binding = Binding::current(&app.state.terminals[&id], 40000).unwrap();
        let mut feed = Feed::new(id, binding);
        feed.scan = None;
        feed.pending = Some(mpsc::channel().1);
        app.transcripts.retiring.push(feed);
        app.transcripts.reap(&Arc::new(Sweep::new(Instant::now())));
        app.transcripts.reap(&Arc::new(Sweep::new(Instant::now())));
        let events = &app.transcripts.exited[0].events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "exited");
        assert_eq!(events[0]["drain_error"], "reader_failed");
        assert_eq!(events[0]["drain_complete"], false);
    }

    #[test]
    fn conflict_rounds_share_deadline_and_rollout_names_only() {
        let mut feeds = Feeds::default();
        let start = Instant::now();
        let first = feeds.sweep(start);
        for tick in 1..8 {
            let next = feeds.sweep(start + Duration::from_millis(250 * tick));
            assert_eq!(first.round, next.round);
            assert!(!Arc::ptr_eq(&first, &next));
            #[cfg(target_os = "linux")]
            assert!(first.writers.shares_inventory(&next.writers));
        }
        let next = feeds.sweep(start + Duration::from_secs(2));
        assert_ne!(first.round, next.round);
        #[cfg(target_os = "linux")]
        assert!(!first.writers.shares_inventory(&next.writers));
    }

    #[tokio::test]
    async fn ownership_only_tick_keeps_final_staged() {
        let (app, id, _) = bound_app();
        let b = Binding::current(&app.state.terminals[&id], 40000).unwrap();
        let mut feed = Feed::new(id, b);
        let mut reader = Reader::new("codex", "main", 0);
        reader
            .events
            .push_back(json!({"phase":"final","text":"held"}));
        let (tx, rx) = mpsc::channel();
        tx.send(Scan {
            deferred: true,
            reader: Some(reader),
            ..Default::default()
        })
        .unwrap();
        feed.pending = Some(rx);
        feed.retry_at = Some(Instant::now() + Duration::from_secs(60));
        feed.poll(false, false, false, Arc::new(Sweep::new(Instant::now())));
        assert!(feed.events.is_empty());
        assert_eq!(feed.scan.unwrap().reader.unwrap().events.len(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked() {
        if isolated_home().is_none() {
            return;
        }
        let start = Instant::now();
        let owner = TranscriptOwner {
            pid: std::process::id(),
            born: 0,
            since: 0,
            device: 1,
            inode: 1,
        };
        for cli in ["claude", "codex", "agy"] {
            let b = Binding {
                child: owner.pid,
                epoch: 1,
                cli: cli.into(),
                session: generation(),
            };
            let mut scan = Scan::default();
            let read = |scan: &mut Scan, identity, round| {
                let file = std::fs::File::open("/dev/null").unwrap();
                scan.read_verified(&b, identity, (file, 0), false, false, &Sweep::new(round));
            };
            read(&mut scan, owner, start);
            assert!(scan.file.take().is_some());
            read(&mut scan, owner, start);
            assert_eq!(scan.file.take().is_some(), cli == "agy");
            assert_eq!(scan.deferred, cli != "agy");
            scan.source_error("ownership_unverified");
            read(&mut scan, owner, start);
            assert!(scan.file.take().is_some());
            assert!(!scan.deferred);
            read(&mut scan, TranscriptOwner { inode: 2, ..owner }, start);
            assert_eq!(scan.error, Some("source_changed"));
            read(&mut scan, owner, start);
            assert!(scan.file.take().is_some());
            read(&mut scan, owner, start + CONFLICT_INTERVAL);
            assert!(scan.file.is_some());
        }
    }

    #[cfg(target_os = "linux")]
    fn codex_snapshot() -> (
        Feed,
        TranscriptOwner,
        std::fs::File,
        std::path::PathBuf,
        u64,
    ) {
        use std::os::unix::fs::MetadataExt;
        let feed = checking_feed("codex");
        let path = std::env::temp_dir().join(generation());
        let event = |p: Value| json!({"type":"event_msg","payload":p});
        let rows = [
            json!({"type":"session_meta","payload":{"id":"main","session_id":"main","source":"cli","thread_source":"user","originator":"codex-tui"}}),
            event(json!({"type":"task_started","turn_id":"t","started_at":1})),
            event(
                json!({"type":"item_completed","thread_id":"main","turn_id":"t","item":{"type":"UserMessage","id":"u"}}),
            ),
            event(
                json!({"type":"item_completed","thread_id":"main","turn_id":"t","item":{"type":"AgentMessage","id":"a","phase":"final_answer","content":[{"type":"Text","text":"verified"}]}}),
            ),
            event(json!({"type":"task_complete","turn_id":"t","last_agent_message":"verified"})),
        ];
        let data: String = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(&path, data).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let meta = file.metadata().unwrap();
        let owner = TranscriptOwner {
            pid: 0,
            born: 0,
            since: 0,
            device: meta.dev(),
            inode: meta.ino(),
        };
        (feed, owner, file, path, meta.len())
    }

    #[cfg(target_os = "linux")]
    fn append_competing_turn(path: &std::path::Path) -> std::fs::File {
        use std::io::Write;
        let mut writer = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        std::fs::remove_file(path).unwrap();
        for payload in [
            json!({"type":"task_started","turn_id":"foreign","started_at":2}),
            json!({"type":"item_completed","thread_id":"main","turn_id":"foreign","item":{"type":"UserMessage","id":"u2"}}),
            json!({"type":"item_completed","thread_id":"main","turn_id":"foreign","item":{"type":"AgentMessage","id":"a2","phase":"commentary","content":[{"type":"Text","text":"other pane"}]}}),
        ] {
            writeln!(writer, "{}", json!({"type":"event_msg","payload":payload})).unwrap();
        }
        writer
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn new_writer_after_index_cannot_reach_cache_or_advance_the_safe_limit() {
        let (mut feed, owner, file, path, end) = codex_snapshot();
        let start = Instant::now();
        let mut scan = Scan::default();
        scan.read_verified(
            &feed.binding,
            owner,
            (file.try_clone().unwrap(), end),
            false,
            false,
            &Sweep::new(start),
        );
        feed.accept(scan, false);
        assert_eq!(feed.events.len(), 2);
        let original = feed.events.clone();
        let mut scan = feed.scan.take().unwrap();
        let sweep = Sweep::new(start + CONFLICT_INTERVAL);
        assert_eq!(sweep.writers.verify("codex", "main", owner), Ok(()));
        let writer = append_competing_turn(&path);
        let grown = writer.metadata().unwrap().len();
        assert!(grown > end);
        // This sweep's index remains clean. Only a new scan can find the writer.
        assert_eq!(sweep.writers.verify("codex", "main", owner), Ok(()));
        scan.read_verified(&feed.binding, owner, (file, grown), false, false, &sweep);
        feed.accept(scan, false);
        assert_eq!(feed.events, original);
        assert_eq!(feed.paused, Some("writer_conflict"));
        let mut scan = feed.scan.take().unwrap();
        assert_eq!(scan.verified_end, Some(end));
        assert!(scan.contested);
        drop(writer);
        scan.drain(&feed.binding, &Default::default()).unwrap();
        let reader = scan.reader.unwrap();
        assert_eq!(reader.events.len(), 1);
        assert_eq!(reader.events[0]["seq"], 3);
        assert_eq!(reader.events[0]["writer_issue"], "writer_conflict");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exit_conflict_keeps_verified_final_and_excludes_later_tail() {
        for (stale, grow) in [(false, false), (false, true), (true, true)] {
            let (mut feed, owner, file, path, end) = codex_snapshot();
            let mut scan = Scan::default();
            scan.read_verified(
                &feed.binding,
                owner,
                (file, end),
                true,
                false,
                &Sweep::new(Instant::now()),
            );
            assert_eq!(scan.verified_end, Some(end));
            assert!(scan.reader.as_ref().unwrap().events.is_empty());
            let checks = platform::WriterChecks::default();
            if stale {
                assert_eq!(checks.verify("codex", "main", owner), Ok(()));
            }
            let _writer = if grow {
                append_competing_turn(&path)
            } else {
                let writer = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                std::fs::remove_file(path).unwrap();
                writer
            };
            scan.drain(&feed.binding, &checks).unwrap();
            feed.draining = true;
            feed.accept(scan, false);
            assert_eq!(feed.events.len(), 3);
            assert_eq!(feed.events[0]["text"], "verified");
            assert_eq!(feed.events[0]["phase"], "final");
            assert_eq!(feed.events[1]["type"], "turn.ended");
            let exit = &feed.events[2];
            assert_eq!(exit["type"], "exited");
            assert_eq!(exit["drain_complete"], true);
            assert!(exit["drain_error"].is_null());
            assert_eq!(exit["writer_issue"], "writer_conflict");
            assert_eq!(exit["drain_limit_bytes"], end);
            assert_eq!(exit["tail_excluded"], grow);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn conflict_after_held_publication_preserves_verified_events_at_exit() {
        let (mut feed, owner, file, path, end) = codex_snapshot();
        let mut scan = Scan::default();
        let now = Instant::now();
        scan.read_verified(
            &feed.binding,
            owner,
            (file.try_clone().unwrap(), end),
            false,
            false,
            &Sweep::new(now),
        );
        feed.accept(scan, true);
        assert!(feed.events.is_empty());
        let mut scan = feed.scan.take().unwrap();
        let _writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        scan.read_verified(
            &feed.binding,
            owner,
            (file, end),
            false,
            false,
            &Sweep::new(now + CONFLICT_INTERVAL),
        );
        assert_eq!(scan.error, Some("writer_conflict"));
        scan.error = scan.drain(&feed.binding, &Default::default()).err();
        feed.draining = true;
        feed.accept(scan, false);
        assert_eq!(feed.events.len(), 3);
        assert_eq!(feed.events[0]["text"], "verified");
        assert_eq!(feed.events[2]["writer_issue"], "writer_conflict");
        assert_eq!(feed.events[2]["tail_excluded"], false);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events() {
        use std::os::unix::fs::MetadataExt;
        let (app, id, _) = bound_app();
        let b = Binding::current(&app.state.terminals[&id], 40000).unwrap();
        let path = std::env::temp_dir().join(generation());
        let writer = std::fs::File::create_new(&path).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let meta = writer.metadata().unwrap();
        let owner = TranscriptOwner {
            pid: 0,
            born: 0,
            since: 0,
            device: meta.dev(),
            inode: meta.ino(),
        };
        for live in [false, true] {
            let mut reader = Reader::new("codex", "main", 0);
            reader.events.push_back(json!({"text":"unverified"}));
            let mut scan = Scan {
                owner: Some(owner),
                file: Some(file.try_clone().unwrap()),
                reader: Some(reader),
                ..Default::default()
            };
            if live {
                scan.read_verified(
                    &b,
                    owner,
                    (file.try_clone().unwrap(), 0),
                    false,
                    false,
                    &Sweep::new(Instant::now()),
                );
                assert_eq!(scan.error, Some("writer_conflict"));
            } else {
                assert_eq!(
                    scan.drain(&b, &platform::WriterChecks::default()),
                    Err("writer_conflict")
                );
            }
            assert!(scan.contested);
            assert!(scan.reader.as_ref().unwrap().events.is_empty());
        }
        drop(writer);
        let mut scan = Scan {
            owner: Some(owner),
            contested: true,
            ..Default::default()
        };
        assert_eq!(
            scan.drain(&b, &platform::WriterChecks::default()),
            Err("writer_conflict")
        );
        scan.read_verified(
            &b,
            owner,
            (file, 0),
            false,
            false,
            &Sweep::new(Instant::now()),
        );
        assert_eq!(scan.error, Some("waiting_for_clean_turn"));
        assert!(!scan.contested);
        scan.replaced = true;
        assert_eq!(
            scan.drain(&b, &platform::WriterChecks::default()),
            Err("source_changed")
        );
    }

    #[tokio::test]
    async fn feed_waits_for_matching_cursor_at_count_and_byte_limits() {
        for (size, cap) in [(1, 32), (65536, 15)] {
            let (mut app, id, target) = bound_app();
            let mut feed = Feed::new(
                id.clone(),
                Binding::current(&app.state.terminals[&id], 40000).unwrap(),
            );
            let generation = feed.generation.clone();
            let mut reader = Reader::new("codex", "main", 0);
            for seq in 1..=cap {
                reader
                    .events
                    .push_back(json!({"seq":seq,"text":"a".repeat(size)}));
            }
            feed.accept(
                Scan {
                    reader: Some(reader),
                    ..Default::default()
                },
                false,
            );
            app.transcripts.live.insert(id.clone(), feed);
            let first = read(&mut app, json!({"target":target}));
            assert_eq!(first["result"]["stream"]["events"][0]["seq"], 1);
            assert_eq!(
                first["result"]["stream"]["cursor_status"],
                "after_seq_required"
            );
            for after in [Some(cap), None] {
                assert!(app.read_transcript(&id, after, Some("wrong")).is_none());
                let mut params = json!({"target":target,"generation":"wrong"});
                if let Some(seq) = after {
                    params["after_seq"] = json!(seq);
                }
                let stale = read(&mut app, params);
                assert_eq!(stale["error"]["code"], "agent_events_reset");
                assert!(stale.get("result").is_none());
                assert_eq!(app.transcripts.live[&id].consumed, 0);
            }
            let ahead = read(
                &mut app,
                json!({"target":target,"generation":generation,"after_seq":cap+10}),
            );
            assert_eq!(
                ahead["result"]["stream"]["cursor_status"],
                "ahead_of_stream"
            );
            let feed = app.transcripts.live.get_mut(&id).unwrap();
            let mut scan = feed.scan.take().unwrap();
            scan.reader
                .as_mut()
                .unwrap()
                .events
                .push_back(json!({"seq":cap+1,"text":"b".repeat(size)}));
            feed.accept(scan, false);
            assert_eq!(feed.events[0]["seq"], 1);
            assert_eq!(
                feed.scan
                    .as_ref()
                    .unwrap()
                    .reader
                    .as_ref()
                    .unwrap()
                    .events
                    .len(),
                1
            );
            assert_eq!(feed.status(&id)["backpressured"], true);
            read(
                &mut app,
                json!({"target":target,"generation":generation,"after_seq":1}),
            );
            let feed = app.transcripts.live.get_mut(&id).unwrap();
            let scan = feed.scan.take().unwrap();
            feed.accept(scan, false);
            assert_eq!(feed.events[0]["seq"], 2);
            assert_eq!(feed.events.back().unwrap()["seq"], cap + 1);
            assert!(feed.bytes <= CACHE_BYTES);
            let stale = read(&mut app, json!({"target":target}));
            assert_eq!(
                stale["result"]["stream"]["gaps"],
                json!([{"first_seq":1,"last_seq":1}])
            );
            let resumed = read(
                &mut app,
                json!({"target":target,"generation":generation,"after_seq":1}),
            );
            assert_eq!(resumed["result"]["stream"]["gaps"], json!([]));
            assert_eq!(resumed["result"]["stream"]["cursor_status"], "accepted");
        }
    }

    #[test]
    fn exit_overflow_and_oversized_events_report_exact_gaps() {
        let mut feed = checking_feed("codex");
        feed.draining = true;
        let mut reader = Reader::new("codex", "main", 0);
        for seq in 1..=34 {
            let size = if seq == 4 { CACHE_BYTES } else { 1 };
            reader
                .events
                .push_back(json!({"seq":seq,"text":"a".repeat(size)}));
        }
        reader.events.push_back(json!({"seq":35,"type":"exited"}));
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            false,
        );
        let generation = feed.generation.clone();
        let mut feeds = Feeds::default();
        feeds.exited.push_back(feed);
        let status = feeds.closed_stream(&generation, None).unwrap();
        assert_eq!(
            status["gaps"],
            json!([{"first_seq":1,"last_seq":2},{"first_seq":4,"last_seq":4}])
        );
        assert_eq!(status["events"][31]["type"], "exited");
        assert_eq!(
            feeds.closed_stream(&generation, Some(3)).unwrap()["gaps"],
            json!([{"first_seq":4,"last_seq":4}])
        );
    }

    #[tokio::test]
    async fn transcript_binding_requires_official_id_matching_supported_pane() {
        let (mut app, id, _) = bound_app();
        let t = app.state.terminals.get_mut(&id).unwrap();
        let original = t.persisted_agent_session.clone().unwrap();
        assert!(Binding::current(t, 7).is_some());
        let mut path = original.clone();
        path.session_ref.kind = AgentSessionRefKind::Path;
        t.persisted_agent_session = Some(path);
        assert!(Binding::current(t, 7).is_none());
        let mut unofficial = original.clone();
        unofficial.source = "custom".into();
        t.persisted_agent_session = Some(unofficial);
        assert!(Binding::current(t, 7).is_none());
        t.set_detected_state(Some(Agent::Pi), AgentState::Working);
        t.persisted_agent_session = Some(original.clone());
        assert!(Binding::current(t, 7).is_none());
        let mut unsupported = original;
        unsupported.source = "herdr:pi".into();
        unsupported.agent = "pi".into();
        t.persisted_agent_session = Some(unsupported);
        assert_eq!(t.effective_agent_label(), Some("pi"));
        assert!(Binding::current(t, 7).is_none());
    }

    #[test]
    fn transcript_scan_rechecks_process_and_file_before_consuming_any_bytes() {
        let binding = Binding {
            child: 0,
            epoch: 0,
            cli: "codex".into(),
            session: "main".into(),
        };
        let prior = TranscriptOwner {
            pid: 12,
            born: 34,
            since: 0,
            device: 56,
            inode: 78,
        };
        let mut unavailable = Scan::default();
        unavailable.run(&binding, false, false, &Sweep::new(Instant::now()));
        assert_eq!(unavailable.error, Some("ownership_unverified"));
        assert!(unavailable.reader.is_none());
        for (owner, replaced) in [
            (TranscriptOwner { pid: 13, ..prior }, true),
            (TranscriptOwner { born: 35, ..prior }, true),
            (
                TranscriptOwner {
                    device: 57,
                    ..prior
                },
                false,
            ),
            (TranscriptOwner { inode: 79, ..prior }, false),
        ] {
            let mut scan = Scan {
                owner: Some(prior),
                ..Default::default()
            };
            let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
            scan.read_verified(
                &binding,
                owner,
                (file, 0),
                false,
                false,
                &Sweep::new(Instant::now()),
            );
            assert_eq!(scan.replaced, replaced);
            assert_eq!(scan.error, (!replaced).then_some("source_changed"));
            assert!(scan.reader.is_none() && scan.file.is_none());
        }
    }

    #[tokio::test]
    async fn transcript_revocation_discards_retiring_streams_and_previous_generations() {
        let (mut app, id, _) = bound_app();
        let binding = Binding::current(&app.state.terminals[&id], 40000).unwrap();
        let closed = Feed::new(id.clone(), binding.clone());
        let generation = closed.generation.clone();
        app.transcripts.exited.push_back(closed);
        assert!(app.transcripts.closed_stream("wrong", None).is_none());
        assert!(app.transcripts.closed_stream(&generation, None).is_some());
        let mut retiring = Feed::new(id.clone(), binding);
        let (tx, rx) = mpsc::channel();
        retiring.pending = Some(rx);
        app.transcripts.retiring.push(retiring);
        app.transcripts.unregister(id.as_str());
        assert!(tx.send(Scan::default()).is_err());
        assert!(app.transcripts.closed_stream(&generation, None).is_none());
    }
}
