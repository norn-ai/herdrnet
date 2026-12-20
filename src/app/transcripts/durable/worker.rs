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
type Reply = mpsc::Sender<String>;
#[derive(Clone)]
struct Pane {
    child: u32,
    epoch: u64,
    cli: Option<String>,
    session: Option<String>,
    held: bool,
    exited: bool,
    waiting: HashMap<u64, Arc<AtomicBool>>,
}
type Panes = HashMap<String, Pane>;
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug)]
struct Identity {
    child: u32,
    born: u64,
    boot: String,
    pid: u32,
    start_ticks: u64,
    epoch: u64,
    cli: String,
    session: String,
    start: JournalStart,
}
impl Identity {
    fn capture(p: &Pane, session: &str, start: JournalStart) -> Result<Self> {
        let cli = p.cli.as_deref().ok_or(Failure("ownership_unverified"))?;
        if p.exited
            || !matches!(cli, "agy" | "claude" | "codex")
            || session.is_empty()
            || !session
                .bytes()
                .all(|x| x.is_ascii_alphanumeric() || x == b'-')
            || p.session.as_ref().is_some_and(|s| s != session)
        {
            return Err(Failure("binding_mismatch"));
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
}
impl Active {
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
        if let Some(p) = pane {
            if p.epoch != i.epoch || p.session.as_ref().is_some_and(|s| s != &i.session) {
                return Err(Failure("binding_changed"));
            }
        }
        if self.lane.retiring.is_some()
            || pane.is_some_and(|p| p.exited)
            || boot()? != i.boot
            || platform::journal_birth(i.child) != Some(i.born)
            || platform::journal_birth(i.pid) != Some(i.start_ticks)
        {
            return self.lane.retire(db, log, &b, sweep);
        }
        if i.start == JournalStart::Takeover && self.lane.rev == 0 {
            return Err(Failure("takeover_pending"));
        }
        let p = pane
            .filter(|p| i.matches(p))
            .ok_or(Failure("ownership_unverified"))?;
        let snapshot = platform::owned_transcript(b.child, &b.cli, &b.session, &sweep.writers)
            .map_err(Failure)?;
        if (snapshot.0.pid, snapshot.0.born) != (i.pid, i.start_ticks) {
            return Err(Failure("ownership_unverified"));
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
                self.lane.page(
                    db,
                    log,
                    &b,
                    (old, file, end),
                    p.session.is_some(),
                    false,
                    sweep,
                )?;
                if self.lane.scan.deferred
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
        self.lane
            .page(db, log, &b, snapshot, p.session.is_some(), p.held, sweep)
    }
}
struct Session {
    db: Store,
    active: HashMap<String, Active>,
    round: Instant,
}
impl Session {
    fn open(root: &std::path::Path) -> Result<Self> {
        let db = Store::open(root)?;
        let mut active = HashMap::new();
        for (log, value) in db.bindings()? {
            let identity = serde_json::from_value(value).map_err(|_| Failure("journal_invalid"))?;
            let lane = Lane::load(&db, &log)?;
            let error = db.fault(&log)?;
            active.insert(
                log,
                Active {
                    identity,
                    lane,
                    error,
                    retry: None,
                    waiting_since: None,
                },
            );
        }
        Ok(Self {
            db,
            active,
            round: Instant::now(),
        })
    }
    fn api(&mut self, method: Method, panes: &Panes) -> Result<Value> {
        match method {
            Method::AgentJournalOpen(p) => {
                let pane = panes
                    .get(&p.target)
                    .ok_or(Failure("ownership_unverified"))?;
                let identity = Identity::capture(pane, &p.session_id, p.start)?;
                let binding =
                    serde_json::to_value(&identity).map_err(|_| Failure("journal_invalid"))?;
                let mut result = self.db.register(&p.instance, &p.reader, &binding)?;
                let log = result["log_id"]
                    .as_str()
                    .ok_or(Failure("journal_invalid"))?
                    .to_string();
                let active = self.active.entry(log.clone()).or_insert(Active {
                    identity: identity.clone(),
                    lane: Lane::load(&self.db, &log)?,
                    error: None,
                    retry: None,
                    waiting_since: None,
                });
                if identity.start == JournalStart::Takeover && active.lane.rev == 0 {
                    active.lane.takeover(
                        &mut self.db,
                        &log,
                        &identity.binding(),
                        identity.pid,
                        identity.start_ticks,
                    )?;
                }
                result["version"] = json!(1);
                Ok(result)
            }
            Method::AgentJournalRead(p) => self.db.read(&p.log_id, &p.reader, p.after_seq),
            Method::AgentJournalAck(p) => self.db.ack(&p.log_id, &p.reader, p.through),
            Method::AgentIngest(p) => {
                let active = self.active.get(&p.log_id).ok_or(Failure("unknown_log"))?;
                let i = &active.identity;
                let waiting = panes
                    .values()
                    .filter(|v| i.matches(v) && !v.exited && v.session.is_some())
                    .any(|v| {
                        p.request_id
                            .and_then(|id| v.waiting.get(&id))
                            .is_some_and(|w| w.load(Ordering::Acquire))
                    })
                    && !active.lane.closed;
                ingest(&mut self.db, p, &i.session, waiting)
            }
            _ => Err(Failure("invalid_request")),
        }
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
            self.api(Method::AgentIngest(request), panes)?;
        }
        Ok(())
    }
    fn poll(&mut self, panes: &Panes) -> Value {
        if let Err(failure) = self.db.check_file() {
            return json!({"error":failure.0});
        }
        let error = self.reconcile_requests(panes).err().map(|e| e.0);
        let now = Instant::now();
        if now.duration_since(self.round) >= CONFLICT_INTERVAL {
            self.round = now
        }
        let sweep = Sweep {
            round: self.round,
            writers: Default::default(),
        };
        let mut states = Vec::new();
        for (log, a) in &mut self.active {
            if a.lane.closed && a.error.is_none() {
                continue;
            }
            let permanent = matches!(
                a.error,
                Some(
                    "source_conflict"
                        | "binding_changed"
                        | "source_changed"
                        | "file_truncated"
                        | "journal_invalid"
                        | "journal_changed"
                        | "journal_missing"
                        | "unsafe_journal"
                )
            );
            if !permanent && a.retry.is_none_or(|at| at <= now) {
                let pane = panes.values().find(|p| p.child == a.identity.child);
                let result = (|| {
                    if matches!(
                        a.error,
                        Some("retry_storage" | "checkpoint_changed" | "read_failed")
                    ) {
                        let mut loaded = Lane::load(&self.db, log)?;
                        if loaded.scan.owner == a.lane.scan.owner {
                            loaded.scan.file = a.lane.scan.file.take();
                            loaded.retiring = loaded.retiring.or(a.lane.retiring);
                            loaded.rotation = a.lane.rotation;
                        }
                        a.lane = loaded;
                    }
                    a.step(&mut self.db, log, pane, &sweep)
                })();
                a.error = result.err().map(|e| e.0);
                a.retry = None;
                if let Some(reason) = a.error {
                    if !matches!(
                        reason,
                        "awaiting_records" | "awaiting_metadata" | "waiting_for_clean_turn"
                    ) {
                        a.retry = Some(now + CONFLICT_INTERVAL);
                    }
                    if matches!(
                        reason,
                        "source_changed" | "file_truncated" | "binding_changed"
                    ) {
                        if let Err(e) = self.db.mark_gap(log, reason) {
                            a.error = Some(e.0);
                        }
                    }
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
            let gap = matches!(
                paused,
                Some("source_changed" | "binding_changed" | "file_truncated")
            )
            .then(|| a.lane.saved["position"].as_u64().unwrap_or(0));
            states.push(json!({"log_id":log,"cli":a.identity.cli,"paused":paused,"elapsed_ms":elapsed.map(|d|d.as_millis()),"gap_from_byte":gap,"position":a.lane.saved["position"],"pending":a.lane.saved["pending"]}));
        }
        json!({"version":1,"streams":states,"error":error,"journal_id":self.db.id().ok()})
    }
}

enum Work {
    Fence(mpsc::Sender<Result<Option<String>>>),
    Tick,
    Call(Box<Request>, Reply),
}
#[derive(Default)]
pub(in crate::app::transcripts) struct Journal {
    tx: Option<mpsc::SyncSender<Work>>,
    handle: Option<std::thread::JoinHandle<()>>,
    expected: Option<String>,
    panes: Arc<Mutex<Panes>>,
    status: Arc<Mutex<Value>>,
    scheduled: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
}
fn respond(tx: Reply, id: String, result: Result<Value>) {
    let response = match result {
        Ok(stream) => encode_success(id, ResponseResult::AgentEvents { stream }),
        Err(Failure(reason)) => encode_error(
            id,
            reason,
            if matches!(reason, "writer_busy" | "retry_storage" | "journal_busy") {
                "retry"
            } else {
                "rejected"
            },
        ),
    };
    let _ = tx.send(response);
}
impl Journal {
    pub(in crate::app::transcripts) fn info(&self) -> Value {
        self.status
            .lock()
            .map(|v| v.clone())
            .unwrap_or_else(|_| json!({"error":"journal_failed"}))
    }
    pub(in crate::app::transcripts) fn supported(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished()) && self.info()["error"].is_null()
    }
    fn check_transfer(root: &std::path::Path, id: &str) -> Result<()> {
        if Store::inspect(root)? != id {
            return Err(Failure("journal_changed"));
        }
        Ok(())
    }
    fn fence(&self) -> Result<Option<String>> {
        let Some(queue) = &self.tx else {
            return Err(Failure("journal_failed"));
        };
        let (tx, rx) = mpsc::channel();
        queue
            .try_send(Work::Fence(tx))
            .map_err(|_| Failure("journal_busy"))?;
        rx.recv_timeout(Duration::from_secs(4))
            .map_err(|_| Failure("journal_busy"))?
    }
    fn close(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
    fn start(&mut self, root: PathBuf) {
        let expected = self.expected.clone();
        let (tx, rx) = mpsc::sync_channel(64);
        let panes = self.panes.clone();
        let status = self.status.clone();
        let scheduled = self.scheduled.clone();
        let active = self.active.clone();
        let run = move || {
            let mut session = None;
            active.store(
                expected.is_some() || root.symlink_metadata().is_ok(),
                Ordering::Release,
            );
            while let Ok(job) = rx.recv() {
                if matches!(job, Work::Tick) {
                    scheduled.store(false, Ordering::Release)
                }
                let Ok(snapshot) = panes.lock().map(|v| v.clone()) else {
                    break;
                };
                if session.is_none() {
                    let creating = matches!(&job,Work::Call(req,_) if matches!(req.method,Method::AgentJournalOpen(_)));
                    let absent = root
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                    if absent && expected.is_none() && !creating {
                        match job {
                            Work::Call(req, reply) => {
                                respond(reply, req.id, Err(Failure("journal_missing")))
                            }
                            Work::Fence(tx) => {
                                let _ = tx.send(Ok(None));
                            }
                            Work::Tick => {}
                        }
                        continue;
                    }
                    let opened = if absent && expected.is_some() {
                        Err(Failure("journal_missing"))
                    } else {
                        Session::open(&root).and_then(|s| {
                            if let Some(id) = &expected {
                                if s.db.id()? != *id {
                                    return Err(Failure("journal_changed"));
                                }
                            }
                            Ok(s)
                        })
                    };
                    match opened {
                        Ok(s) => {
                            session = Some(s);
                            active.store(true, Ordering::Release);
                        }
                        Err(e) => {
                            if let Ok(mut state) = status.lock() {
                                *state = json!({"error":e.0})
                            }
                            match job {
                                Work::Call(req, reply) => respond(reply, req.id, Err(e)),
                                Work::Fence(tx) => {
                                    let _ = tx.send(Err(e));
                                }
                                Work::Tick => {}
                            }
                            continue;
                        }
                    }
                }
                let Some(s) = session.as_mut() else { continue };
                match job {
                    Work::Fence(tx) => {
                        let _ = tx.send(s.db.id().map(Some));
                    }
                    Work::Tick => {
                        let info = s.poll(&snapshot);
                        if let Ok(mut state) = status.lock() {
                            *state = info
                        }
                    }
                    Work::Call(req, reply) => {
                        let result = s.api(req.method, &snapshot);
                        if let Ok(mut status) = status.lock() {
                            if status.is_null() || status["error"] == "writer_busy" {
                                *status = json!({"version":1,"journal_id":s.db.id().ok()});
                            }
                            if let Err(Failure(reason)) = &result {
                                if matches!(
                                    *reason,
                                    "journal_invalid"
                                        | "journal_gap"
                                        | "journal_changed"
                                        | "journal_missing"
                                        | "source_conflict"
                                        | "retry_storage"
                                ) {
                                    status["error"] = json!(reason);
                                }
                            }
                        }
                        respond(reply, req.id, result)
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
        }
    }
}
impl App {
    pub(crate) fn journal_fence(&self) -> std::io::Result<Option<String>> {
        self.transcripts
            .journal
            .fence()
            .map_err(|e| std::io::Error::other(e.0))
    }
    pub(crate) fn release_journal(&mut self) {
        self.transcripts.journal.close();
    }
    pub(crate) fn expect_journal(mut self, id: Option<String>) -> std::io::Result<Self> {
        if let Some(ref id) = id {
            Journal::check_transfer(&crate::session::data_dir().join("agent-events"), id)
                .map_err(|e| std::io::Error::other(e.0))?;
        }
        self.transcripts.journal.expected = id;
        Ok(self)
    }
    pub(crate) fn start_journal(&mut self) {
        self.transcripts
            .journal
            .start(crate::session::data_dir().join("agent-events"));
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
                        cli: t.effective_agent_label().map(str::to_owned),
                        session: Binding::current(t, child).map(|b| b.session),
                        held: !t.agent_requests().is_empty() || t.pending_background_work_active(),
                        exited: t.agent_process_exited_within(Instant::now(), Duration::MAX),
                        waiting,
                    },
                ))
            })
            .collect()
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
        if let Ok(mut panes) = j.panes.lock() {
            *panes = self.sample_panes();
        }
        let id = request.id.clone();
        if j.tx.as_ref().is_none_or(|tx| {
            tx.try_send(Work::Call(Box::new(request), response.clone()))
                .is_err()
        }) {
            respond(response, id, Err(Failure("journal_busy")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::tests::{candidate_rows, lines};
    use std::fs;

    #[test]
    fn managed_pty_recovers_offline_and_reopens_exclusively() {
        platform::AgyHelp::with_foreground_agy("app::transcripts::durable::worker::tests::managed_pty_recovers_offline_and_reopens_exclusively", exercise_offline);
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
            cli: Some("agy".into()),
            session: None,
            held: false,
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
                session_id: "main".into(),
                start: JournalStart::Process,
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
        assert_eq!(s.db.read(&id, "adapter", None).unwrap()["last_seq"], 0);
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
            };
            active
                .step(&mut s.db, &log, Some(pane), &Sweep::new(Instant::now()))
                .unwrap();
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
        let mut takeover = Lane::default();
        let b = original.binding();
        assert_eq!(
            takeover.takeover(&mut s.db, &id, &b, 0, original.start_ticks),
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
            .takeover(&mut s.db, &new_log, &b, original.pid, original.start_ticks)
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
    }
}

#[cfg(test)]
mod measurement {
    use super::*;
    use crate::api::schema::JournalOpen;
    use crate::transcript::tests::{codex, lines, message};
    use std::{
        fs,
        io::{BufRead, BufReader},
        process::Command,
    };

    #[test]
    fn journal_cost_with_one_and_fifteen_owned_rollouts() {
        let Some(path) = std::env::var_os("HERDR_JOURNAL_FIXTURE") else {
            let root = std::env::temp_dir().join(generation());
            fs::create_dir(&root).unwrap();
            let out=Command::new(std::env::current_exe().unwrap()).args(["--exact","app::transcripts::durable::worker::measurement::journal_cost_with_one_and_fifteen_owned_rollouts","--nocapture"])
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
                        cli: Some("codex".into()),
                        session: Some(name.clone()),
                        held: false,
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
                            session_id: name.clone(),
                            start: JournalStart::Process,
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
        assert!(old.supported());
        assert_eq!(old.fence().unwrap(), Some(id.clone()));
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
        assert!(Journal::check_transfer(&root, "wrong").is_err());
        Journal::check_transfer(&root, &id).unwrap();
        let mut new = Journal {
            expected: Some(id.clone()),
            ..Default::default()
        };
        new.start(root.clone());
        assert_eq!(rpc(&new, read.clone())["error"]["code"], "writer_busy");
        old.close();
        assert_eq!(new.fence().unwrap(), Some(id));
        let r = rpc(&new, read.clone());
        assert_eq!(r["result"]["stream"]["events"][0]["event"]["text"], "once");
        let ack =
            json!({"method":"agent.ack","id":"q","params":{"log_id":log,"reader":"a","through":1}});
        assert_eq!(rpc(&new, ack.clone())["result"]["stream"]["ack"], 1);
        new.close();
        assert!(!new.supported());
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
        wrong.start(root.clone());
        assert_eq!(wrong.fence(), Err(Failure("journal_changed")));
        wrong.close();
        std::fs::remove_dir_all(root).unwrap();
    }
}
