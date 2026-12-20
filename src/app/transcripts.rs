//! One in-flight file check per terminal. The server loop owns publication,
//! and validates the terminal binding again before accepting worker output.
use super::App;
use crate::{
    agent_resume::{is_official_agent_source, AgentSessionRefKind},
    platform::{self, TranscriptOwner},
    terminal::{TerminalId, TerminalState},
    transcript::{Reader, AGY_SHA256, AGY_VERSION, CLAUDE_VERSION, MAX_EVENTS, VERSION},
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    io::BufReader,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Feeds {
    next: Option<Instant>,
    live: HashMap<TerminalId, Feed>,
    exited: VecDeque<Value>,
    retiring: Vec<(TerminalId, mpsc::Receiver<Scan>)>,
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

#[derive(Default)]
struct Scan {
    owner: Option<TranscriptOwner>,
    reader: Option<Reader>,
    error: Option<&'static str>,
    blocked: bool,
}

impl Scan {
    fn run(&mut self, b: &Binding, waiting: bool, background: bool) {
        let Some((owner, file)) = platform::owned_transcript(b.child, &b.cli, &b.session) else {
            self.error = Some("ownership_unverified");
            return;
        };
        if self.owner.is_some_and(|previous| previous != owner) {
            self.error = Some("source_changed");
            return;
        }
        self.owner = Some(owner);
        let reader = self
            .reader
            .get_or_insert_with(|| Reader::new(&b.cli, &b.session, owner.since));
        reader.poll(BufReader::new(file), waiting, background);
        self.error = reader
            .paused
            .or_else(|| reader.version.is_none().then_some("awaiting_metadata"));
    }
}

struct Feed {
    binding: Binding,
    scan: Option<Scan>,
    pending: Option<mpsc::Receiver<Scan>>,
    events: VecDeque<Value>,
    paused: Option<&'static str>,
    version: Option<String>,
    instance: Option<String>,
}

impl Feed {
    fn new(binding: Binding) -> Self {
        Self {
            binding,
            scan: Some(Scan::default()),
            pending: None,
            events: VecDeque::new(),
            paused: Some("checking"),
            version: None,
            instance: None,
        }
    }
    fn accept(&mut self, mut scan: Scan, held: bool) {
        self.paused = scan.error;
        if let Some(owner) = scan.owner {
            self.instance = Some(format!("{}-{}", owner.pid, owner.born));
        }
        if let Some(reader) = &mut scan.reader {
            self.version = reader.version.clone();
            // A real waiting connection can arrive while the file read runs.
            while let Some(next) = reader.events.front() {
                if held && (next["phase"] == "final" || next["type"] == "turn.ended") {
                    break;
                }
                let Some(mut event) = reader.events.pop_front() else {
                    break;
                };
                event["instance"] = json!(self.instance);
                event["committed_at_ms"] = json!(crate::wall_clock::now_unix_ms());
                if self.events.len() == MAX_EVENTS {
                    self.events.pop_front();
                }
                self.events.push_back(event);
            }
        }
        self.scan = Some(scan);
    }
    fn poll(&mut self, waiting: bool, background: bool, blocked: bool) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(mut scan) => {
                    if scan.error.is_none() {
                        if let Some(reader) = &mut scan.reader {
                            reader.confirm_blocked(scan.blocked && blocked && !waiting);
                        }
                    }
                    self.accept(scan, waiting || background);
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.paused = Some("reader_failed"),
            }
            self.pending = None;
        }
        let Some(mut scan) = self.scan.take() else {
            return;
        };
        let b = self.binding.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        tokio::task::spawn_blocking(move || {
            scan.blocked = blocked && !waiting;
            scan.run(&b, waiting, background);
            let _ = tx.send(scan);
        });
    }
    fn status(&self, id: &TerminalId) -> Value {
        json!({
            "terminal_id":id, "cli":self.binding.cli, "session_id":self.binding.session,
            "instance":self.instance, "cli_version":self.version, "paused":self.paused,
            "first_seq":self.events.front().map(|e|&e["seq"]),
            "last_seq":self.events.back().map(|e|&e["seq"])
        })
    }
}

impl Feeds {
    pub(super) fn wake(&mut self) {
        self.next = None;
    }
    pub(super) fn info(&self) -> Value {
        static SERVER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let server = SERVER.get_or_init(|| {
            format!(
                "{}-{}",
                std::process::id(),
                crate::wall_clock::now_unix_ms()
            )
        });
        let linux = platform::TRANSCRIPT_OWNERSHIP;
        let active: Vec<_> = self.live.iter().map(|(id, f)| f.status(id)).collect();
        json!({
            "server_instance":server, "generation":1, "log_id":null, "replay_range":null,
            "durable_accept":false, "continuous_replay":false, "ack":false,
            "handoff":false, "ready":false, "active":active, "exited":self.exited,
            "integrations":{
                "codex":{
                    "format":"event_msg.item_completed", "cli_version":VERSION,
                    "ownership":linux, "public_messages":linux,
                    "identity":["thread_id","turn_id","item.id"],
                    "progress":["commentary","delivery=async"],
                    "final":"final_answer + task_complete", "complete":"task_complete",
                    "cancel":"turn_aborted", "tools":"CommandExecution", "answerable":[]
                },
                "claude":{
                    "format":"assistant.text", "cli_version":CLAUDE_VERSION, "ownership":linux,
                    "mode":"interactive","owner_evidence":"interactive_session_registry",
                    "public_messages":linux, "complete_paused":"continuation_unverified", "install":"native",
                    "identity":["sessionId","uuid","apiBlockIndex"],
                    "progress":linux, "final":false, "complete":false, "cancel":false,
                    "tools":false, "answerable":[]
                },
                "agy":{
                    "format":"PLANNER_RESPONSE.content", "cli_version":AGY_VERSION, "ownership":linux,
                    "mode":"interactive","owner_evidence":"presence_write_lock",
                    "launch_options":["--model","--settings","--conversation"],
                    "public_messages":linux, "complete_paused":"background_completion_unverified", "build_sha256":AGY_SHA256,
                    "identity":["session","step_index"], "progress":linux, "final":false,
                    "complete":false, "cancel":false, "tools":false, "tool_start":false,
                    "answerable":[]
                }
            }
        })
    }
}

fn record_exit(exited: &mut VecDeque<Value>, id: &TerminalId, scan: Scan) {
    let (Some(mut reader), Some(owner)) = (scan.reader, scan.owner) else {
        return;
    };
    reader.exit();
    if let Some(mut event) = reader.events.pop_back().filter(|e| e["type"] == "exited") {
        event["instance"] = json!(format!("{}-{}", owner.pid, owner.born));
        if exited.len() == MAX_EVENTS {
            exited.pop_front();
        }
        exited.push_back(json!({"terminal_id":id,"event":event}));
    }
}

impl App {
    pub(crate) fn poll_transcripts(&mut self, now: Instant) {
        if self.transcripts.next.is_some_and(|at| at > now) {
            return;
        }
        self.transcripts.next = Some(now + Duration::from_millis(250));
        let feeds = &mut self.transcripts;
        let exited = &mut feeds.exited;
        // Never wait on file I/O in the server loop. Let the last in-flight
        // scan settle under its old identity, even if the pane is reused.
        let retiring = &mut feeds.retiring;
        retiring.retain(|(id, rx)| match rx.try_recv() {
            Ok(scan) => {
                record_exit(exited, id, scan);
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        feeds.live.retain(|id, f| {
            if self
                .state
                .terminals
                .get(id)
                .is_some_and(|t| Binding::current(t, f.binding.child).as_ref() == Some(&f.binding))
                && self.terminal_runtimes.get(id).and_then(|rt| rt.child_pid())
                    == Some(f.binding.child)
            {
                return true;
            }
            // A new native session can replace the old binding in the
            // same process. Only a real process/terminal exit is an exit.
            if self
                .state
                .terminals
                .get(id)
                .is_some_and(|t| !t.agent_process_exited_within(now, Duration::MAX))
                && self.terminal_runtimes.get(id).and_then(|rt| rt.child_pid())
                    == Some(f.binding.child)
            {
                return false;
            }
            if let Some(scan) = f.scan.take() {
                record_exit(exited, id, scan);
            } else if let Some(rx) = f.pending.take() {
                retiring.push((id.clone(), rx));
            }
            false
        });
        for (id, t) in &self.state.terminals {
            let Some(child) = self.terminal_runtimes.get(id).and_then(|rt| rt.child_pid()) else {
                continue;
            };
            let Some(binding) = Binding::current(t, child) else {
                continue;
            };
            let feed = feeds
                .live
                .entry(id.clone())
                .or_insert_with(|| Feed::new(binding));
            feed.poll(
                !t.agent_requests().is_empty(),
                t.pending_background_work_active(),
                t.state == crate::detect::AgentState::Blocked,
            );
        }
    }
    pub(super) fn read_transcript(&self, id: &TerminalId, after: Option<u64>) -> Option<Value> {
        let feed = self.transcripts.live.get(id)?;
        let child = self.terminal_runtimes.get(id)?.child_pid()?;
        if Binding::current(self.state.terminals.get(id)?, child)? != feed.binding {
            return None;
        }
        let mut status = feed.status(id);
        let tools = self.state.terminals.get(id)?.agent_tool_calls();
        status["events"] = json!(feed
            .events
            .iter()
            .filter(|e| e["seq"].as_u64() > after)
            .cloned()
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
    use super::*;
    use crate::{
        agent_resume::AgentSessionRef,
        detect::{Agent, AgentState},
        terminal::TerminalRuntime,
        workspace::Workspace,
    };

    #[tokio::test]
    async fn read_checks_the_current_binding_before_the_next_scan() {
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
        let mut feed = Feed::new(Binding::current(t, 40000).unwrap());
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
        app.transcripts.live.insert(id.clone(), feed);
        let target = app.public_pane_id(0, pane).unwrap();
        let request=serde_json::from_value(json!({"id":"sample","method":"agent.events.read","params":{"target":target,"after_seq":1}})).unwrap();
        let response: Value = serde_json::from_str(&app.handle_api_request(request)).unwrap();
        let events = response["result"]["stream"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["phase"], "final");
        let t = app.state.terminals.get_mut(&id).unwrap();
        assert!(t.agent_replies().latest_seq().is_none());
        t.clear_agent_conversation();
        assert!(app.read_transcript(&id, None).is_none());
    }
}
