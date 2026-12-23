//! Streams opened with `start=takeover`, through the journal API and the real
//! ownership checks. Every scenario runs for each CLI that it applies to.
use super::*;
use crate::api::schema::{JournalClose, JournalOpen};
use crate::transcript::tests::{complete, lines, message, start};
use std::{fs, io::Write};

const AT: &str = "2099-01-01T00:00:00.123Z";
const AT_SECONDS: u64 = 4_070_908_800;
const FEATURES: [&str; 2] = ["turn_started", "tool_calls"];

/// An agent that this test process plays: it owns the foreground of its
/// terminal and writes the transcript the way the CLI does.
struct Agent {
    cli: &'static str,
    session: &'static str,
    path: PathBuf,
    file: fs::File,
    panes: Panes,
    journal: PathBuf,
    s: Session,
    log: String,
    /// Native identifiers count up, as agy steps do.
    row: u64,
    turn: String,
    message: String,
    answer: Option<String>,
}

/// Runs a scenario in an isolated home, once for each of the named CLIs.
fn play(clis: &[&'static str], scenario: impl Fn(&mut Agent)) {
    platform::AgyHelp::with_foreground_agy(std::thread::current().name().unwrap(), || {
        // The helper requires one look at the agy commands in every home.
        if !clis.contains(&"agy") {
            let mut unused = Agent::new("agy");
            unused.prompt();
            unused.take_over(&[]);
            unused.poll();
        }
        for cli in clis {
            scenario(&mut Agent::new(cli));
        }
    });
}

impl Agent {
    fn new(cli: &'static str) -> Self {
        let home = std::env::home_dir().unwrap();
        let journal = home.join(generation());
        let path = home.join(match cli {
            "agy" => ".gemini/antigravity-cli/brain/main/.system_generated/logs/transcript.jsonl",
            "claude" => ".claude/projects/-fixture/main.jsonl",
            _ => ".codex/sessions/2099/01/01/rollout-fixture-main.jsonl",
        });
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&path);
        let pane = Pane {
            child: std::process::id(),
            epoch: 1,
            imported_without_epoch: false,
            cli: Some(cli.into()),
            session: Some("main".into()),
            held: false,
            status: Status::default(),
            exited: false,
            waiting: HashMap::new(),
        };
        let mut agent = Self {
            cli,
            session: "main",
            file: Self::append(&path),
            path,
            panes: Panes::from([("pane".into(), pane)]),
            s: Session::open(&journal).unwrap(),
            journal,
            log: String::new(),
            row: 0,
            turn: String::new(),
            message: String::new(),
            answer: None,
        };
        if cli == "claude" {
            agent.register("main");
        }
        if cli == "codex" {
            agent.write(&[
                json!({"type":"session_meta","payload":{"id":"main","session_id":"main",
                "source":"cli","thread_source":"user","cli_version":"0.177.4"}}),
            ]);
        }
        agent
    }

    fn append(path: &std::path::Path) -> fs::File {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
    }

    /// The registry entry in which a running Claude names its conversation.
    fn register(&self, session: &str) {
        let pid = std::process::id();
        let dir = std::env::home_dir().unwrap().join(".claude/sessions");
        fs::create_dir_all(&dir).unwrap();
        let born = platform::journal_birth(pid).unwrap().to_string();
        let entry = json!({"pid":pid,"procStart":born,"sessionId":session,
            "entrypoint":"cli","kind":"interactive","cwd":"/fixture"});
        fs::write(dir.join(format!("{pid}.json")), entry.to_string()).unwrap();
    }

    fn write(&mut self, rows: &[Value]) {
        self.file.write_all(lines(rows).as_bytes()).unwrap();
    }

    fn id(&mut self) -> String {
        self.row += 1;
        (self.row - 1).to_string()
    }

    fn claude(&self, mut row: Value) -> Value {
        row["sessionId"] = json!(self.session);
        row["isSidechain"] = json!(false);
        row["timestamp"] = json!(AT);
        row["version"] = json!("2.1.352");
        row["entrypoint"] = json!("cli");
        let user = row["type"] == "user";
        row["message"]["role"] = json!(if user { "user" } else { "assistant" });
        if !user {
            row["madeBy"] = json!("model");
            row["message"]["type"] = json!("message");
            row["message"]["model"] = json!("sample");
        }
        row
    }

    fn claude_block(&mut self, index: u64, stop: &str, block: Value) -> Value {
        let id = self.id();
        self.claude(json!({"type":"assistant","uuid":id,"apiBlockIndex":index,
            "message":{"id":self.message,"stop_reason":stop,"content":[block]}}))
    }

    fn agy(&mut self, mut row: Value) -> Value {
        row["step_index"] = json!(self.id().parse::<u64>().unwrap());
        row["created_at"] = json!(AT);
        row
    }

    fn working(&mut self) {
        let pane = self.panes.get_mut("pane").unwrap();
        pane.status = Status::default();
        pane.held = false;
    }

    /// The pane reads idle. For agy that includes the Stop of its last answer.
    fn idle(&mut self) {
        let seq = self.row;
        let pane = self.panes.get_mut("pane").unwrap();
        pane.held = false;
        pane.status = Status {
            idle: Some(seq),
            ..Default::default()
        };
        if let Some(text) = &self.answer {
            pane.status.agy.reply(u64::MAX - 1000 + seq, text);
        }
    }

    /// The own turn has stopped, but work it left in the background goes on.
    fn idle_with_background(&mut self) {
        self.idle();
        let seq = self.row;
        let pane = self.panes.get_mut("pane").unwrap();
        pane.status.background = self.cli == "claude";
        if self.cli == "agy" {
            // The Stop of agy reports background work instead of a reply.
            pane.status.agy = Default::default();
            pane.status.agy.background = Some(u64::MAX - 1000 + seq);
        }
    }

    fn prompt(&mut self) {
        self.working();
        self.answer = None;
        let id = self.id();
        let rows = match self.cli {
            "claude" => vec![
                self.claude(json!({"type":"user","uuid":id,"promptSource":"typed",
                "message":{"content":"private"}})),
            ],
            "agy" => vec![
                json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
                "content":"private","step_index":id.parse::<u64>().unwrap(),"created_at":AT}),
            ],
            _ => {
                let mut rows = start(&id);
                rows[0]["payload"]["started_at"] = json!(AT_SECONDS);
                rows
            }
        };
        self.turn = id;
        self.write(&rows);
    }

    /// Text in the middle of a turn, followed by a tool call.
    fn progress_rows(&mut self, text: &str) -> Vec<Value> {
        match self.cli {
            "claude" => {
                self.message = format!("m{}", self.row);
                let call = format!("call{}", self.row);
                vec![
                    self.claude_block(0, "tool_use", json!({"type":"text","text":text})),
                    self.claude_block(
                        1,
                        "tool_use",
                        json!({"type":"tool_use","id":call,"name":"Bash","input":{}}),
                    ),
                ]
            }
            "agy" => vec![self.agy(
                json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
                "content":text,"tool_calls":[{"name":"run_command","args":"private"}]}),
            )],
            _ => {
                let id = self.id();
                vec![message(&self.turn, &id, "commentary", text)]
            }
        }
    }
    fn progress(&mut self, text: &str) {
        let rows = self.progress_rows(text);
        self.write(&rows);
    }

    /// The result of the call that the last progress made.
    fn result(&mut self) {
        let id = self.id();
        let row = match self.cli {
            "claude" => {
                let call = format!("call{}", self.message.trim_start_matches('m'));
                self.claude(json!({"type":"user","uuid":id,"toolUseResult":{},
                    "message":{"content":[{"type":"tool_result","tool_use_id":call,"content":"private"}]}}))
            }
            "agy" => json!({"type":"GENERIC","source":"MODEL","status":"DONE","exit_code":0,
                "content":"private","step_index":id.parse::<u64>().unwrap(),"created_at":AT}),
            _ => {
                let mut row = message(&self.turn, &id, "commentary", "");
                row["payload"]["item"] = json!({"type":"CommandExecution","id":id,
                    "status":"completed","exit_code":0,"command":"private"});
                row
            }
        };
        self.write(&[row]);
    }

    /// The reply that concludes the turn, and what else each CLI writes then.
    fn answer_rows(&mut self, text: &str) -> Vec<Value> {
        self.answer = Some(text.into());
        match self.cli {
            "claude" => {
                self.message = format!("m{}", self.row);
                let row = self.claude_block(0, "end_turn", json!({"type":"text","text":text}));
                let stop = json!({"type":"system","subtype":"stop_hook_summary","isSidechain":false,
                    "sessionId":self.session,"parentUuid":row["uuid"],"preventedContinuation":false});
                vec![row, stop]
            }
            "agy" => vec![self.agy(
                json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
                    "content":text,"tool_calls":[]}),
            )],
            _ => {
                let id = self.id();
                vec![
                    message(&self.turn, &id, "final_answer", text),
                    complete(&self.turn, text),
                ]
            }
        }
    }
    fn answer(&mut self, text: &str) {
        let rows = self.answer_rows(text);
        self.write(&rows);
    }

    /// A tool call that leaves a task running in the background.
    fn start_background_task(&mut self) {
        self.progress("starting a task");
        if self.cli != "claude" {
            return self.result();
        }
        let id = self.id();
        let mut row = self.claude(json!({"type":"user","uuid":id,"message":{"content":[]}}));
        row["toolUseResult"] = json!({"backgroundTaskId":"task"});
        self.write(&[row]);
    }
    /// The task ends and wakes the agent, which only Claude records. Returns
    /// the turn in which the agent goes on.
    fn finish_background_task(&mut self) -> String {
        self.working();
        if self.cli != "claude" {
            return format!("continuation:{}", self.row);
        }
        let id = self.id();
        let row = self.claude(json!({"type":"user","uuid":id,"promptSource":"system",
            "message":{"content":"<task-notification>\n<task-id>task</task-id> private"}}));
        self.write(&[row]);
        format!("continuation:{id}")
    }

    /// Claude rows without a reply, more than one sample reads.
    fn fill_several_samples(&mut self) {
        for _ in 0..18 {
            let id = self.id();
            let row = self.claude(json!({"type":"user","uuid":id,"message":
                {"content":[{"type":"tool_result","content":"x".repeat(1 << 20)}]}}));
            self.write(&[row]);
        }
    }

    /// A record that would pause a stream.
    fn write_unusable(&mut self) {
        self.write(&[match self.cli {
            "claude" => json!({"type":"assistant","sessionId":"main"}),
            "agy" => json!({"type":"GENERIC","source":"MODEL","status":"DONE"}),
            _ => json!({"payload":"private"}),
        }]);
    }

    /// A reply in a form that makes a stream give up the turn.
    fn write_unknown_reply(&mut self) {
        let row = match self.cli {
            "claude" => self.claude_block(0, "unknown", json!({"type":"text","text":"unknown"})),
            "agy" => self.agy(
                json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
                "content":7,"tool_calls":[]}),
            ),
            _ => {
                let id = self.id();
                message(&self.turn, &id, "unknown", "unknown")
            }
        };
        self.write(&[row]);
    }

    fn interrupt(&mut self) {
        let id = self.id();
        let row = match self.cli {
            "claude" => self.claude(json!({"type":"user","uuid":id,
                "interruptedMessageId":self.message,
                "message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}})),
            "agy" => json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"CANCELED",
                "step_index":id.parse::<u64>().unwrap(),"created_at":AT}),
            _ => json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":self.turn}}),
        };
        self.write(&[row]);
    }

    fn open(&mut self, instance: &str, start: JournalStart, features: &[&str]) -> String {
        self.open_as("reader", instance, start, features)
    }
    fn open_as(
        &mut self,
        reader: &str,
        instance: &str,
        start: JournalStart,
        features: &[&str],
    ) -> String {
        let opened = self.s.api(
            Method::AgentJournalOpen(JournalOpen {
                target: "pane".into(),
                instance: instance.into(),
                reader: reader.into(),
                session_id: Some(self.session.into()),
                start,
                features: features.iter().map(|name| name.to_string()).collect(),
            }),
            &self.panes,
        );
        opened.unwrap()["log_id"].as_str().unwrap().to_owned()
    }
    fn take_over(&mut self, features: &[&str]) {
        self.log = self.open("take", JournalStart::Takeover, features);
    }

    fn poll(&mut self) {
        // Sample again at once instead of after the conflict interval.
        self.s.round = Instant::now() - CONFLICT_INTERVAL;
        for active in self.s.active.values_mut() {
            active.retry = None;
        }
        self.s.poll(&self.panes);
    }
    fn polls(&mut self) {
        for _ in 0..3 {
            self.poll();
        }
    }
    fn paused(&self) -> Option<&'static str> {
        self.s.active[&self.log].reported
    }
    fn restart(&mut self) {
        // The writer lock admits one session, so release the old one first.
        let next = self.journal.join("next");
        self.s = Session::open(&next).unwrap();
        self.s = Session::open(&self.journal).unwrap();
        fs::remove_dir_all(next).unwrap();
    }

    /// The process that the stream is bound to no longer exists.
    fn exit(&mut self) {
        let active = self.s.active.get_mut(&self.log).unwrap();
        active.identity.start_ticks += 1;
    }

    fn page(&mut self, log: &str) -> Vec<Value> {
        let page = self.s.db.read(log, "reader", None).unwrap();
        assert!(!page.to_string().contains("private"), "{page}");
        assert_eq!(
            page["events"].as_array().unwrap().len(),
            page["last_seq"].as_u64().unwrap() as usize
        );
        page["events"].as_array().unwrap().clone()
    }
    /// The published events, reduced to what a consumer acts on.
    fn events(&mut self) -> Vec<Value> {
        let log = self.log.clone();
        let page = self.page(&log);
        summarize(&page)
    }
    /// Drops the expectations about opt-in events that Codex does not have
    /// or this stream did not ask for.
    fn expect(&self, features: &[&str], expected: Vec<Value>) -> Vec<Value> {
        let started = features.contains(&"turn_started") && self.cli != "codex";
        let tools = features.contains(&"tool_calls") && self.cli != "codex";
        expected
            .into_iter()
            .filter(|e| match (e[0].as_str(), e[2].as_str()) {
                (Some("turn.started"), None) => started,
                (Some("tool"), Some("start")) => tools,
                (Some("tool"), _) => tools || self.cli == "codex",
                _ => true,
            })
            .collect()
    }
}

fn summarize(events: &[Value]) -> Vec<Value> {
    let text = |source: &Value| {
        events
            .iter()
            .find(|e| e["source_id"] == *source && e["event"]["type"] == "reply")
            .map_or(Value::Null, |e| e["event"]["text"].clone())
    };
    events
        .iter()
        .map(|e| {
            let event = &e["event"];
            let turn = &event["turn_id"];
            match event["type"].as_str().unwrap() {
                "turn.started" => json!(["turn.started", turn, event["continues_turn_id"]]),
                "tool" => json!(["tool", turn, event["phase"]]),
                "reply" => json!(["reply", turn, event["text"]]),
                "turn.ended" if event["continues_turn_id"].is_string() => json!([
                    "turn.ended",
                    turn,
                    event["reason"],
                    text(&event["final"]),
                    event["continues_turn_id"]
                ]),
                "turn.ended" => {
                    json!(["turn.ended", turn, event["reason"], text(&event["final"])])
                }
                kind => json!([kind, turn]),
            }
        })
        .collect()
}

const ALL: [&str; 3] = ["claude", "agy", "codex"];

#[test]
fn takeover_publishes_the_rest_of_the_running_turn_once() {
    play(&ALL, |agent| {
        for features in [&FEATURES[..], &[]] {
            for restarts in [false, true] {
                let mut a = Agent::new(agent.cli);
                a.prompt();
                a.answer("an earlier turn");
                a.idle();
                a.prompt();
                let turn = a.turn.clone();
                a.progress("before");
                a.take_over(features);
                let step = |a: &mut Agent| {
                    a.polls();
                    if restarts {
                        a.restart();
                        a.polls();
                    }
                };
                step(&mut a);
                assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);
                assert_eq!(a.s.takeovers()[&std::process::id()], None);
                a.result();
                step(&mut a);
                a.progress("after");
                step(&mut a);
                assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);
                a.result();
                a.answer("done");
                step(&mut a);
                a.idle();
                step(&mut a);
                assert_eq!(a.paused(), None, "{}", a.cli);
                assert!(a.s.takeovers().is_empty(), "{}", a.cli);
                let expected = a.expect(
                    features,
                    vec![
                        json!(["turn.started", turn, null]),
                        json!(["tool", turn, "end"]),
                        json!(["reply", turn, "after"]),
                        json!(["tool", turn, "start"]),
                        json!(["tool", turn, "end"]),
                        json!(["reply", turn, "done"]),
                        json!(["turn.ended", turn, "completed", "done"]),
                    ],
                );
                let published = a.events();
                assert_eq!(published, expected, "{} restarts={restarts}", a.cli);
            }
        }
    });
}

#[test]
fn takeover_of_an_idle_agent_publishes_only_later_turns() {
    play(&ALL, |a| {
        a.prompt();
        a.progress("working");
        a.result();
        a.answer("an earlier turn");
        a.idle();
        a.take_over(&FEATURES);
        a.poll();
        assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);
        a.poll();
        assert_eq!(a.paused(), None, "{}", a.cli);
        let idle = a.s.takeovers()[&std::process::id()];
        assert_eq!(idle, Some(a.row), "{}", a.cli);
        a.polls();
        a.restart();
        a.polls();
        assert_eq!(a.events(), Vec::<Value>::new());
        // The journal records why the stream does not contain these bytes.
        let db = rusqlite::Connection::open(a.journal.join("events.db")).unwrap();
        let ranges: Vec<String> = db
            .prepare("SELECT decisions FROM ranges WHERE decisions LIKE '%before_takeover%'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let end = fs::metadata(&a.path).unwrap().len();
        assert_eq!(
            ranges,
            [json!([[0, end, "before_takeover"]]).to_string()],
            "{}",
            a.cli
        );

        a.prompt();
        let turn = a.turn.clone();
        a.polls();
        assert!(a.s.takeovers().is_empty(), "{}", a.cli);
        a.answer("a new turn");
        a.idle();
        a.polls();
        let expected = a.expect(
            &FEATURES,
            vec![
                json!(["turn.started", turn, null]),
                json!(["reply", turn, "a new turn"]),
                json!(["turn.ended", turn, "completed", "a new turn"]),
            ],
        );
        assert_eq!(a.events(), expected, "{}", a.cli);
    });
}

// Neither CLI writes a prompt of its own user when background work ends. The
// agent goes on by itself, in a turn that continues the one it had finished.
#[test]
fn takeover_with_only_background_work_left_publishes_its_report() {
    play(&["claude", "agy"], |agent| {
        for restarts in [false, true] {
            let mut a = Agent::new(agent.cli);
            a.prompt();
            let turn = a.turn.clone();
            a.start_background_task();
            a.answer("started");
            a.idle_with_background();
            a.take_over(&[]);
            a.polls();
            assert_eq!(a.paused(), None, "{}", a.cli);
            assert_eq!(a.events(), Vec::<Value>::new(), "{}", a.cli);
            if restarts {
                a.restart();
                a.polls();
            }

            let next = a.finish_background_task();
            a.answer("report");
            a.polls();
            if restarts {
                a.restart();
                a.polls();
            }
            a.idle();
            a.polls();
            assert_eq!(
                a.events(),
                [
                    json!(["turn.started", next, turn]),
                    json!(["reply", next, "report"]),
                    json!(["turn.ended", next, "completed", "report", turn]),
                ],
                "{}",
                a.cli
            );
            assert_eq!(a.paused(), None, "{}", a.cli);
        }
    });
}

// The pane can read idle a moment before or after the transcript says so.
#[test]
fn takeover_of_an_idle_agent_that_goes_on_publishes_what_it_writes() {
    play(&["claude", "agy"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.idle();
        a.take_over(&[]);
        a.working();
        a.result();
        a.progress("after");
        a.result();
        a.answer("done");
        a.polls();
        a.idle();
        a.polls();
        let events = a.events();
        let next = events[0][1].as_str().unwrap().to_owned();
        assert!(next.starts_with("continuation:"), "{}", a.cli);
        assert_eq!(
            events,
            [
                json!(["turn.started", next, turn]),
                json!(["reply", next, "after"]),
                json!(["reply", next, "done"]),
                json!(["turn.ended", next, "completed", "done", turn]),
            ],
            "{}",
            a.cli
        );
    });
}

#[test]
fn takeover_at_a_permission_request_publishes_the_turn_after_the_answer() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("may I");
        a.panes.get_mut("pane").unwrap().held = true;
        a.take_over(&FEATURES);
        a.polls();
        assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);
        // Another request of the same turn is recorded while the stream waits.
        let answered = Arc::new(AtomicBool::new(true));
        let pane = a.panes.get_mut("pane").unwrap();
        pane.waiting.insert(7, answered.clone());
        let owner = a.s.active[&a.log].identity.clone();
        a.s.record_hook(7, &owner).unwrap();
        a.poll();
        answered.store(false, Ordering::Release);
        a.panes.get_mut("pane").unwrap().waiting.clear();
        a.working();
        a.polls();
        a.result();
        a.answer("allowed");
        a.polls();
        a.idle();
        a.polls();
        let expected = a.expect(
            &FEATURES,
            vec![
                json!(["turn.started", turn, null]),
                json!(["integration", "request-7"]),
                json!(["integration", "request-7"]),
                json!(["tool", turn, "end"]),
                json!(["reply", turn, "allowed"]),
                json!(["turn.ended", turn, "completed", "allowed"]),
            ],
        );
        assert_eq!(a.events(), expected, "{}", a.cli);
        assert_eq!(a.paused(), None, "{}", a.cli);
    });
}

#[test]
fn takeover_publishes_the_cancellation_of_the_running_turn() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.take_over(&[]);
        a.polls();
        a.interrupt();
        a.idle();
        a.polls();
        assert_eq!(
            a.events(),
            [json!(["turn.ended", turn, "cancelled", null])],
            "{}",
            a.cli
        );
        assert_eq!(a.paused(), None, "{}", a.cli);
    });
}

#[test]
fn a_prompt_after_takeover_ends_the_running_turn_and_starts_its_own() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.take_over(&FEATURES);
        a.polls();
        a.result();
        a.prompt();
        let next = a.turn.clone();
        a.polls();
        assert!(a.s.takeovers().is_empty(), "{}", a.cli);
        a.answer("next");
        a.idle();
        a.polls();
        let expected = a.expect(
            &FEATURES,
            vec![
                json!(["turn.started", turn, null]),
                json!(["tool", turn, "end"]),
                json!(["turn.ended", turn, "unconfirmed", null]),
                json!(["turn.started", next, null]),
                json!(["reply", next, "next"]),
                json!(["turn.ended", next, "completed", "next"]),
            ],
        );
        assert_eq!(a.events(), expected, "{}", a.cli);
    });
}

// The last text precedes the takeover, so the stream does not repeat it. The
// end follows the takeover and names no final reply.
#[test]
fn takeover_between_the_final_reply_and_the_end_publishes_only_the_end() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        let rows = a.answer_rows("already shown");
        a.write(&rows[..1]);
        a.take_over(&[]);
        a.write(&rows[1..]);
        a.polls();
        a.idle();
        a.polls();
        assert_eq!(
            a.events(),
            [json!(["turn.ended", turn, "completed", null])],
            "{}",
            a.cli
        );
        let log = a.log.clone();
        assert_eq!(a.page(&log)[0]["event"]["final"], Value::Null);
    });
}

// A record is one line. Half a line is not yet a record at the takeover.
#[test]
fn a_record_completed_after_takeover_is_published() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        let rows = lines(&a.progress_rows("half written"));
        a.file.write_all(&rows.as_bytes()[..60]).unwrap();
        a.take_over(&[]);
        a.polls();
        a.file.write_all(&rows.as_bytes()[60..]).unwrap();
        a.polls();
        assert_eq!(
            a.events(),
            [json!(["reply", turn, "half written"])],
            "{}",
            a.cli
        );
    });
}

// Claude writes a text and the tool call that proves it public as two records.
// The text belongs to where it was written.
#[test]
fn a_text_before_takeover_stays_out_when_its_tool_call_follows() {
    play(&["claude"], |agent| {
        for restarts in [false, true] {
            let mut a = Agent::new(agent.cli);
            let step = |a: &mut Agent| {
                a.polls();
                if restarts {
                    a.restart();
                    a.polls();
                }
            };
            a.prompt();
            let turn = a.turn.clone();
            let rows = a.progress_rows("before");
            a.write(&rows[..1]);
            a.take_over(&FEATURES);
            step(&mut a);
            a.write(&rows[1..]);
            step(&mut a);
            a.result();
            let rows = a.progress_rows("after");
            a.write(&rows[..1]);
            step(&mut a);
            a.write(&rows[1..]);
            step(&mut a);
            assert_eq!(
                a.events(),
                [
                    json!(["turn.started", turn, null]),
                    json!(["tool", turn, "start"]),
                    json!(["tool", turn, "end"]),
                    json!(["reply", turn, "after"]),
                    json!(["tool", turn, "start"]),
                ],
                "restarts={restarts}"
            );
        }
    });
}

// The records before a takeover are read for the state of the running turn
// only. One that the reader cannot use must not stop the stream.
#[test]
fn unusable_records_before_takeover_do_not_stop_the_stream() {
    play(&ALL, |a| {
        a.write_unusable();
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.take_over(&[]);
        a.polls();
        a.progress("after");
        a.polls();
        assert_eq!(a.events(), [json!(["reply", turn, "after"])], "{}", a.cli);
        assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);

        // An idle agent must become ready for a prompt all the same.
        let a = &mut Agent::new(a.cli);
        a.prompt();
        a.write_unusable();
        a.prompt();
        a.write_unknown_reply();
        a.idle();
        a.take_over(&[]);
        a.polls();
        assert_eq!(a.events(), Vec::<Value>::new(), "{}", a.cli);
        assert_eq!(a.paused(), None, "{}", a.cli);
    });
}

// One sample reads at most 16 MiB. The records before the takeover can need
// several, and a restart in between begins them again.
#[test]
fn takeover_of_a_long_transcript_reads_it_in_pages() {
    play(&["claude"], |agent| {
        for restarts in [false, true] {
            let mut a = Agent::new(agent.cli);
            a.prompt();
            let turn = a.turn.clone();
            a.progress("before");
            a.fill_several_samples();
            a.take_over(&[]);
            a.progress("after");
            a.poll();
            assert_eq!(a.events(), Vec::<Value>::new());
            assert_eq!(a.paused(), Some("waiting_for_idle"));
            if restarts {
                a.restart();
            }
            a.polls();
            assert_eq!(a.events(), [json!(["reply", turn, "after"])]);
        }
    });
}

impl Agent {
    fn close(&mut self) {
        let close = Method::AgentJournalClose(JournalClose {
            log_id: self.log.clone(),
            instance: "take".into(),
        });
        self.s.api(close, &self.panes).unwrap();
    }
    /// What a consumer does when a stream fails: it closes the stream and
    /// opens another one on the same process.
    fn replace(&mut self) -> String {
        self.close();
        self.open("again", JournalStart::Process, &[])
    }
}

#[test]
fn a_stream_that_replaces_a_takeover_does_not_reach_behind_it() {
    play(&ALL, |agent| {
        for restarts in [false, true] {
            let mut a = Agent::new(agent.cli);
            a.prompt();
            a.answer("an earlier turn");
            a.prompt();
            let turn = a.turn.clone();
            a.progress("before");
            a.take_over(&[]);
            a.polls();
            a.progress("published by the first stream");
            a.polls();
            if restarts {
                a.restart();
                a.polls();
            }
            let first = a.log.clone();
            let second = a.replace();
            a.log = second.clone();
            a.polls();
            a.progress("after");
            a.answer("done");
            a.polls();
            if restarts {
                a.restart();
                a.polls();
            }
            a.idle();
            a.polls();
            assert_eq!(
                summarize(&a.page(&first)),
                [
                    json!(["reply", turn, "published by the first stream"]),
                    json!(["exited", turn]),
                ],
                "{}",
                a.cli
            );
            assert_eq!(
                summarize(&a.page(&second)),
                [
                    json!(["reply", turn, "after"]),
                    json!(["reply", turn, "done"]),
                    json!(["turn.ended", turn, "completed", "done"]),
                ],
                "{}",
                a.cli
            );
        }
    });
}

// The owner can continue another conversation in the same process. What that
// conversation held before the takeover is as old as the rest.
#[test]
fn a_stream_that_replaces_a_takeover_skips_older_records_of_another_session() {
    play(&["claude"], |a| {
        a.prompt();
        a.take_over(&[]);
        a.polls();
        a.replace();

        a.session = "other";
        a.path.set_file_name("other.jsonl");
        a.file = Agent::append(&a.path);
        a.register("other");
        a.panes.get_mut("pane").unwrap().session = Some("other".into());
        // The first second in which this process could have written a record.
        let seconds =
            platform::owned_transcript(std::process::id(), "claude", "other", &Default::default())
                .unwrap()
                .0
                .since;
        let old = time::OffsetDateTime::from_unix_timestamp(seconds as i64)
            .unwrap()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let mut rows = Vec::new();
        for id in ["old prompt", "old reply"] {
            let mut row = if id == "old prompt" {
                a.claude(json!({"type":"user","uuid":id,"promptSource":"typed",
                    "message":{"content":"private"}}))
            } else {
                a.message = "old".into();
                a.claude_block(0, "end_turn", json!({"type":"text","text":id}))
            };
            row["timestamp"] = json!(old);
            rows.push(row);
        }
        a.write(&rows);
        a.log = a.open("other", JournalStart::Process, &[]);
        a.polls();
        a.prompt();
        let turn = a.turn.clone();
        a.answer("new reply");
        a.polls();
        assert_eq!(a.events(), [json!(["reply", turn, "new reply"])]);
    });
}

// The takeover comes first here, then the turn ends with background work.
#[test]
fn background_work_of_the_running_turn_continues_it_after_takeover() {
    play(&["claude", "agy"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.take_over(&[]);
        a.polls();
        a.start_background_task();
        a.answer("started");
        a.idle_with_background();
        a.polls();
        assert_eq!(a.paused(), None, "{}", a.cli);
        let next = a.finish_background_task();
        a.answer("report");
        a.polls();
        a.idle();
        a.polls();
        assert_eq!(
            a.events(),
            [
                json!(["reply", turn, "starting a task"]),
                json!(["reply", turn, "started"]),
                json!(["turn.ended", turn, "completed", "started"]),
                json!(["turn.started", next, turn]),
                json!(["reply", next, "report"]),
                json!(["turn.ended", next, "completed", "report", turn]),
            ],
            "{}",
            a.cli
        );
    });
}

// The report belongs to the turn that started the task, also when the user has
// asked something else in between.
#[test]
fn a_background_report_after_another_prompt_continues_the_turn_before_takeover() {
    play(&["claude", "agy"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.start_background_task();
        a.answer("started");
        a.idle_with_background();
        a.take_over(&[]);
        a.polls();
        a.prompt();
        let other = a.turn.clone();
        a.answer("another answer");
        a.polls();
        a.idle();
        a.polls();
        let next = a.finish_background_task();
        a.answer("report");
        a.polls();
        a.idle();
        a.polls();
        assert_eq!(
            a.events(),
            [
                json!(["reply", other, "another answer"]),
                json!(["turn.ended", other, "completed", "another answer"]),
                json!(["turn.started", next, turn]),
                json!(["reply", next, "report"]),
                json!(["turn.ended", next, "completed", "report", turn]),
            ],
            "{}",
            a.cli
        );
    });
}

// Claude records that a background task woke it. For agy the transcript does
// not show where the first turn stopped, so the takeover sees one turn.
#[test]
fn takeover_during_a_background_report_publishes_the_rest_of_it() {
    play(&["claude", "agy"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.start_background_task();
        a.answer("started");
        let next = a.finish_background_task();
        a.progress("before");
        a.take_over(&[]);
        a.polls();
        assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);
        a.result();
        a.answer("report");
        a.polls();
        a.idle();
        a.polls();
        let expected = if a.cli == "claude" {
            vec![
                json!(["turn.started", next, turn]),
                json!(["reply", next, "report"]),
                json!(["turn.ended", next, "completed", "report", turn]),
            ]
        } else {
            vec![
                json!(["reply", turn, "report"]),
                json!(["turn.ended", turn, "completed", "report"]),
            ]
        };
        assert_eq!(a.events(), expected, "{}", a.cli);
    });
}

// The first stream published the start of the continuation. The second one
// does not repeat it, so its end cannot refer to it either: a consumer reads
// such an end only behind the start.
#[test]
fn a_stream_replaced_during_a_background_report_ends_it_as_its_own_turn() {
    play(&["claude"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.start_background_task();
        a.answer("started");
        a.idle_with_background();
        a.take_over(&[]);
        a.polls();
        let next = a.finish_background_task();
        a.progress("first part");
        a.polls();
        let first = a.log.clone();
        a.log = a.replace();
        a.answer("report");
        a.polls();
        a.idle();
        a.polls();
        assert_eq!(
            summarize(&a.page(&first)),
            [
                json!(["turn.started", next, turn]),
                json!(["reply", next, "first part"]),
                json!(["exited", next]),
            ]
        );
        assert_eq!(
            a.events(),
            [
                json!(["reply", next, "report"]),
                json!(["turn.ended", next, "completed", "report"]),
            ]
        );
    });
}

// Claude can show an open prompt while its turn still runs. Only the Stop in
// the transcript tells that nothing but background work is left.
#[test]
fn takeover_of_claude_with_an_open_prompt_needs_the_stop_to_end_its_turn() {
    play(&["claude"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.idle_with_background();
        a.take_over(&[]);
        a.polls();
        a.result();
        a.answer("done");
        a.polls();
        a.idle();
        a.polls();
        assert_eq!(
            a.events(),
            [
                json!(["reply", turn, "done"]),
                json!(["turn.ended", turn, "completed", "done"]),
            ]
        );
    });
}

// A consumer reads nothing from a stream whose continuity is unknown. The
// running turn must not have to end before a new server can confirm it.
#[test]
fn an_interrupted_handoff_confirms_the_stream_while_the_taken_over_turn_runs() {
    play(&ALL, |a| {
        a.prompt();
        a.take_over(&[]);
        a.polls();
        a.restart();
        a.s.transfer = Some("handoff_interrupted");
        a.poll();
        assert_eq!(a.paused(), Some("waiting_for_idle"), "{}", a.cli);
        let read = Method::AgentJournalRead(crate::api::schema::JournalRead {
            log_id: a.log.clone(),
            reader: "reader".into(),
            after_seq: None,
            wait_ms: None,
            wait_while_paused: None,
        });
        let page = a.s.api(read, &a.panes).unwrap();
        assert_eq!(page["continuity_verified"], true, "{} {page}", a.cli);
    });
}

impl Agent {
    /// Leaves what an older server had stored after its first samples, and
    /// loads it.
    fn take_over_by_an_older_server(&mut self) {
        self.take_over(&[]);
        self.s.active.get_mut(&self.log).unwrap().lane.takeover = None;
        self.polls();
        self.s.active.clear();
        let db = rusqlite::Connection::open(self.journal.join("events.db")).unwrap();
        db.execute("DELETE FROM stream_takeovers", []).unwrap();
        drop(db);
        self.restart();
    }
}

// Servers before this one stored no boundary next to the log. They excluded
// the running turn, and their open streams go on that way.
#[test]
fn a_takeover_by_an_older_server_stays_as_it_was_and_still_bounds_its_successor() {
    play(&ALL, |a| {
        a.prompt();
        a.answer("an earlier turn");
        a.prompt();
        a.progress("before");
        a.take_over_by_an_older_server();
        a.progress("excluded by the older server");
        a.answer("excluded by the older server too");
        a.idle();
        a.polls();
        let published = a.events();
        assert!(
            published
                .iter()
                .all(|e| e[2] != "before" && e[2] != "an earlier turn"),
            "{} {published:?}",
            a.cli
        );
        let second = a.replace();
        a.log = second;
        a.polls();
        a.prompt();
        let turn = a.turn.clone();
        a.answer("new");
        a.polls();
        a.idle();
        a.polls();
        let events = a.events();
        assert!(
            events
                .iter()
                .all(|e| e[2] != "before" && e[2] != "an earlier turn"),
            "{} {events:?}",
            a.cli
        );
        assert_eq!(
            events[events.len() - 2..],
            [
                json!(["reply", turn, "new"]),
                json!(["turn.ended", turn, "completed", "new"]),
            ],
            "{}",
            a.cli
        );
    });
}

#[test]
fn an_exit_after_takeover_ends_the_running_turn() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.take_over(&[]);
        a.polls();
        a.result();
        a.progress("after");
        a.polls();
        a.exit();
        a.polls();
        let expected = a.expect(
            &[],
            vec![
                json!(["tool", turn, "end"]),
                json!(["reply", turn, "after"]),
                json!(["exited", turn]),
            ],
        );
        assert_eq!(a.events(), expected, "{}", a.cli);
    });
}

// What the agent wrote after the last sample cannot be attributed to it once
// it is gone. The exit still names the turn, which only the older records do.
#[test]
fn an_exit_before_the_older_records_are_read_still_names_the_running_turn() {
    play(&["claude"], |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.progress("before");
        a.fill_several_samples();
        a.take_over(&[]);
        a.poll();
        a.progress("after");
        a.exit();
        a.polls();
        assert_eq!(a.events(), [json!(["exited", turn])]);
        let log = a.log.clone();
        let exited = &a.page(&log)[0]["event"];
        assert_eq!(exited["drain_complete"], false, "{exited}");
        assert_eq!(exited["tail_excluded"], true, "{exited}");
    });
}

// The boundary belongs to the reader that took over. Another reader asks for
// the whole process and gets it, as it did before.
#[test]
fn another_reader_still_reads_the_whole_process() {
    play(&ALL, |a| {
        a.prompt();
        let turn = a.turn.clone();
        a.answer("an earlier turn");
        a.take_over(&[]);
        a.polls();
        a.close();
        a.log = a.open_as("other", "again", JournalStart::Process, &[]);
        a.polls();
        let log = a.log.clone();
        let page = a.s.db.read(&log, "other", None).unwrap();
        let events = summarize(page["events"].as_array().unwrap());
        assert_eq!(
            events[0],
            json!(["reply", turn, "an earlier turn"]),
            "{}",
            a.cli
        );
    });
}

// Such a boundary does not tell whether the agent was idle. Its last turn may
// have stopped without a record, so a replacement does not continue it.
#[test]
fn a_successor_of_an_older_takeover_does_not_reopen_an_unfinished_turn() {
    play(&["claude", "agy"], |a| {
        a.prompt();
        a.progress("before");
        a.idle();
        a.take_over_by_an_older_server();
        a.polls();
        a.log = a.replace();
        a.polls();
        a.prompt();
        let turn = a.turn.clone();
        a.answer("new");
        a.polls();
        a.idle();
        a.polls();
        assert_eq!(
            a.events(),
            [
                json!(["reply", turn, "new"]),
                json!(["turn.ended", turn, "completed", "new"]),
            ],
            "{}",
            a.cli
        );
    });
}
