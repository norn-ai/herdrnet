//! Agents on other machines: starting an agent in a workspace of its own,
//! and requests that a server hands to its registered relay.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::agent_call::{error_json, success_json, CallServer};
use super::harness::*;

fn run_agent_start(server: &CallServer, args: &[&str]) -> std::process::Output {
    let mut all = vec!["agent", "start"];
    all.extend_from_slice(args);
    run_cli(&server.socket_path, &all)
}

fn workspace_ids(server: &CallServer) -> Vec<String> {
    run_cli_json(&server.socket_path, &["workspace", "list"])["result"]["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|workspace| workspace["workspace_id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn agent_start_cwd_opens_a_workspace_there_and_answers_once_the_agent_is_ready() {
    let server = CallServer::start();
    let project = server.base.join("project");
    fs::create_dir_all(&project).unwrap();
    let before = workspace_ids(&server);

    let started = success_json(&run_agent_start(
        &server,
        &[
            "helper",
            "--kind",
            "pi",
            "--cwd",
            project.to_str().unwrap(),
            "--timeout",
            "8000",
            "--",
            "--no-session",
        ],
    ));

    assert_eq!(started["result"]["type"], "agent_started", "{started}");
    let agent = &started["result"]["agent"];
    assert_eq!(agent["name"], "helper");
    assert_eq!(agent["agent"], "pi");
    assert_eq!(agent["interactive_ready"], true);
    let workspace_id = agent["workspace_id"].as_str().unwrap();
    assert!(!before.iter().any(|id| id == workspace_id), "{started}");
    let workspace = run_cli_json(&server.socket_path, &["workspace", "get", workspace_id]);
    assert_eq!(workspace["result"]["workspace"]["label"], "helper");
    assert_eq!(workspace["result"]["workspace"]["focused"], false);
    assert_eq!(
        fs::read_to_string(&server.pi_cwds).unwrap().trim(),
        project.to_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(&server.pi_args).unwrap().trim(),
        "--no-session"
    );

    server.stop();
}

#[test]
fn hidden_agent_start_show_and_hide_expose_the_workspace_consistently() {
    let server = CallServer::start();
    let project = server.base.join("project");
    fs::create_dir_all(&project).unwrap();
    let started = success_json(&run_agent_start(
        &server,
        &[
            "helper",
            "--kind",
            "pi",
            "--cwd",
            project.to_str().unwrap(),
            "--hidden",
            "--label",
            "scheduled job",
            "--timeout",
            "8000",
        ],
    ));
    let agent = &started["result"]["agent"];
    assert_eq!(agent["hidden"], true);
    let workspace_id = agent["workspace_id"].as_str().unwrap();
    let pane_id = agent["pane_id"].as_str().unwrap();

    for (args, collection) in [
        (["workspace", "list"], "workspaces"),
        (["agent", "list"], "agents"),
        (["pane", "list"], "panes"),
        (["tab", "list"], "tabs"),
    ] {
        let listed = run_cli_json(&server.socket_path, &args);
        let hidden = listed["result"][collection]
            .as_array()
            .unwrap()
            .iter()
            .find(|info| info["workspace_id"] == workspace_id)
            .unwrap();
        assert_eq!(hidden["hidden"], true, "{args:?}");
    }
    let workspace = run_cli_json(&server.socket_path, &["workspace", "get", workspace_id]);
    assert_eq!(workspace["result"]["workspace"]["label"], "scheduled job");
    assert_eq!(workspace["result"]["workspace"]["focused"], false);

    let shown = run_cli_json(
        &server.socket_path,
        &["agent", "show", "helper", "--no-focus"],
    );
    assert!(shown["result"]["agent"].get("hidden").is_none(), "{shown}");
    let workspace = run_cli_json(&server.socket_path, &["workspace", "get", workspace_id]);
    assert_eq!(workspace["result"]["workspace"]["focused"], false);
    let shown = run_cli_json(&server.socket_path, &["agent", "show", pane_id]);
    assert_eq!(shown["result"]["agent"]["pane_id"], pane_id);
    let workspace = run_cli_json(&server.socket_path, &["workspace", "get", workspace_id]);
    assert_eq!(workspace["result"]["workspace"]["focused"], true);
    let hidden = run_cli_json(&server.socket_path, &["agent", "hide", "helper"]);
    assert_eq!(hidden["result"]["agent"]["hidden"], true);
    let workspace = run_cli_json(&server.socket_path, &["workspace", "get", workspace_id]);
    assert_eq!(workspace["result"]["workspace"]["focused"], false);
    server.stop();
}

#[test]
fn agent_start_cwd_refuses_before_opening_a_workspace() {
    let server = CallServer::start();
    server.start_callee("taken");
    let project = server.base.join("project");
    fs::create_dir_all(&project).unwrap();
    let missing = server.base.join("missing");
    let before = workspace_ids(&server);

    let cases = [
        (
            vec!["helper", "--kind", "pi", "--cwd", missing.to_str().unwrap()],
            "agent_cwd_not_found",
        ),
        (
            vec!["helper", "--kind", "pi", "--cwd", "relative/dir"],
            "agent_cwd_not_found",
        ),
        (
            vec!["taken", "--kind", "pi", "--cwd", project.to_str().unwrap()],
            "agent_name_taken",
        ),
        (
            vec![
                "Not-Valid",
                "--kind",
                "pi",
                "--cwd",
                project.to_str().unwrap(),
            ],
            "invalid_agent_name",
        ),
        // Only agent.start checks the timeout, after the workspace exists;
        // the workspace is closed again.
        (
            vec![
                "helper",
                "--kind",
                "pi",
                "--cwd",
                project.to_str().unwrap(),
                "--timeout",
                "1000",
            ],
            "invalid_agent_timeout",
        ),
    ];
    for (args, code) in cases {
        let refused = error_json(&run_agent_start(&server, &args));
        assert_eq!(refused["error"]["code"], code, "{args:?}: {refused}");
    }
    assert_eq!(workspace_ids(&server), before);

    for args in [
        &["helper", "--kind", "pi"][..],
        &[
            "helper",
            "--kind",
            "pi",
            "--cwd",
            project.to_str().unwrap(),
            "--pane",
            &server.caller,
        ][..],
    ] {
        let output = run_agent_start(&server, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    }

    server.stop();
}

#[test]
fn agent_start_cwd_keeps_and_reports_the_workspace_when_the_agent_does_not_start() {
    let server = CallServer::start();
    fs::write(&server.block_startup, "").unwrap();
    let project = server.base.join("project");
    fs::create_dir_all(&project).unwrap();

    let failed = error_json(&run_agent_start(
        &server,
        &[
            "helper",
            "--kind",
            "pi",
            "--cwd",
            project.to_str().unwrap(),
            "--timeout",
            "8000",
        ],
    ));

    assert_eq!(failed["error"]["code"], "agent_not_ready", "{failed}");
    let workspace_id = failed["error"]["workspace_id"].as_str().unwrap();
    let pane_id = failed["error"]["pane_id"].as_str().unwrap();
    let message = failed["error"]["message"].as_str().unwrap();
    assert!(message.contains(workspace_id), "{message}");
    assert!(workspace_ids(&server).iter().any(|id| id == workspace_id));
    let pane = run_cli_json(&server.socket_path, &["pane", "get", pane_id]);
    assert_eq!(pane["result"]["pane"]["workspace_id"], workspace_id);

    server.stop();
}

/// A relay as the server sees it: it registers over the server's API socket,
/// and the test reads what the server hands it and writes the replies.
struct FakeRelay {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl FakeRelay {
    /// Registers as the relay of the server at `socket_path` for `machine`
    /// and returns the server's response.
    fn try_register(socket_path: &Path, machine: &str) -> (Self, serde_json::Value) {
        let stream = UnixStream::connect(socket_path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let writer = stream.try_clone().unwrap();
        let mut relay = Self {
            reader: BufReader::new(stream),
            writer,
        };
        relay.write(serde_json::json!({
            "id": "relay",
            "method": "server.relay.register",
            "params": { "machine": machine },
        }));
        let response = relay.next_message();
        (relay, response)
    }

    fn register(socket_path: &Path, machine: &str) -> Self {
        let (relay, response) = Self::try_register(socket_path, machine);
        assert_eq!(response["id"], "relay", "{response}");
        assert_eq!(response["result"]["type"], "ok", "{response}");
        relay
    }

    fn next_message(&mut self) -> serde_json::Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("{err}: {line:?}"))
    }

    /// Asserts that the server hands the relay nothing for a while.
    fn assert_quiet(&mut self) {
        self.reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut line = String::new();
        let read = self.reader.read_line(&mut line);
        assert!(read.is_err(), "the relay got {line:?}");
        self.reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
    }

    fn write(&mut self, message: serde_json::Value) {
        writeln!(self.writer, "{message}").unwrap();
        self.writer.flush().unwrap();
    }

    fn answer(&mut self, message: &serde_json::Value, response: serde_json::Value) {
        self.write(serde_json::json!({
            "type": "answer",
            "id": message["id"],
            "response": response,
        }));
    }

    fn refuse(&mut self, message: &serde_json::Value, reason: &str) {
        self.write(serde_json::json!({
            "type": "refused",
            "id": message["id"],
            "reason": reason,
        }));
    }
}

/// Runs `herdr ARGS` in the background with `HERDR_PANE_ID` set to
/// `pane_env`, or unset, so that the test can play the relay meanwhile.
fn spawn_cli(server: &CallServer, pane_env: Option<&str>, args: &[&str]) -> std::process::Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_herdr"));
    command
        .args(args)
        .env("HERDR_SOCKET_PATH", &server.socket_path)
        .env_remove("HERDR_CLIENT_SOCKET_PATH")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match pane_env {
        Some(pane) => command.env("HERDR_PANE_ID", pane),
        None => command.env_remove("HERDR_PANE_ID"),
    };
    command.spawn().unwrap()
}

fn forwarded(message: &serde_json::Value, machine: &str, method: &str) -> serde_json::Value {
    assert_eq!(message["type"], "forward", "{message}");
    assert!(message["id"].is_u64(), "{message}");
    assert_eq!(message["machine"], machine, "{message}");
    assert_eq!(message["request"]["method"], method, "{message}");
    message["request"]["params"].clone()
}

fn remote_agent(name: &str, pane_id: &str) -> serde_json::Value {
    serde_json::json!({
        "terminal_id": "term_9",
        "name": name,
        "agent": "pi",
        "agent_status": "idle",
        "workspace_id": "w5",
        "tab_id": "w5:t1",
        "pane_id": pane_id,
        "focused": false,
        "interactive_ready": true,
        "revision": 1,
    })
}

#[test]
fn agent_read_of_an_agent_on_another_machine_prints_the_relays_answer() {
    let server = CallServer::start();
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");

    let read = spawn_cli(
        &server,
        None,
        &["agent", "read", "reviewer@cpu1", "--lines", "5"],
    );
    let message = relay.next_message();
    let params = forwarded(&message, "cpu1", "agent.read");
    assert_eq!(params["target"], "reviewer");
    assert_eq!(params["lines"], 5);
    relay.answer(
        &message,
        serde_json::json!({
            "id": "cli:agent:read",
            "result": {
                "type": "pane_read",
                "read": {
                    "pane_id": "w5:p1",
                    "workspace_id": "w5",
                    "tab_id": "w5:t1",
                    "source": "recent",
                    "format": "text",
                    "text": "remote screen\n",
                    "revision": 0,
                    "truncated": false,
                },
            },
        }),
    );

    let output = read.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "remote screen\n");

    server.stop();
}

#[test]
fn agent_call_to_another_machine_names_the_caller_by_machine_pane_and_agent() {
    let server = CallServer::start();
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");

    let call = spawn_cli(
        &server,
        Some(&server.caller),
        &["agent", "call", "reviewer@cpu1", "Review this diff"],
    );
    let message = relay.next_message();
    let params = forwarded(&message, "cpu1", "agent.call");
    assert_eq!(params["target"], "reviewer");
    assert_eq!(params["text"], "Review this diff");
    assert_eq!(
        params["remote_caller"],
        serde_json::json!({ "machine": "cpu2", "pane_id": server.caller, "agent": "pi" })
    );
    assert!(params.get("caller_pane_id").is_none(), "{params}");
    relay.answer(
        &message,
        serde_json::json!({
            "id": "whatever",
            "result": {
                "type": "agent_called",
                "call_id": 7,
                "agent": remote_agent("reviewer", "w5:p1"),
            },
        }),
    );

    let called = success_json(&call.wait_with_output().unwrap());
    assert_eq!(called["id"], "cli:agent:call");
    assert_eq!(called["result"]["type"], "agent_called");
    assert_eq!(called["result"]["call_id"], 7);

    // The caller must be an agent on this machine before anything leaves it.
    let shell = server.shell_pane();
    let refused = error_json(
        &spawn_cli(
            &server,
            Some(&shell),
            &["agent", "call", "reviewer@cpu1", "Review this diff"],
        )
        .wait_with_output()
        .unwrap(),
    );
    assert_eq!(refused["error"]["code"], "caller_not_agent");
    relay.assert_quiet();

    server.stop();
}

#[test]
fn agent_start_on_another_machine_hands_the_relay_a_start_in_a_new_workspace() {
    let server = CallServer::start();
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");

    let start = spawn_cli(
        &server,
        None,
        &[
            "agent",
            "start",
            "helper@cpu1",
            "--kind",
            "pi",
            "--cwd",
            "/srv/project",
            "--hidden",
            "--label",
            "remote helper",
            "--",
            "--no-session",
        ],
    );
    let message = relay.next_message();
    let params = forwarded(&message, "cpu1", "agent.start_in_new_workspace");
    assert_eq!(
        params,
        serde_json::json!({
            "name": "helper",
            "kind": "pi",
            "cwd": "/srv/project",
            "hidden": true,
            "label": "remote helper",
            "args": ["--no-session"],
        })
    );
    relay.answer(
        &message,
        serde_json::json!({
            "id": "whatever",
            "result": {
                "type": "agent_started",
                "agent": remote_agent("helper", "w5:p1"),
                "argv": ["pi", "--no-session"],
            },
        }),
    );

    let started = success_json(&start.wait_with_output().unwrap());
    assert_eq!(started["id"], "cli:agent:start");
    assert_eq!(started["result"]["agent"]["name"], "helper");

    server.stop();
}

#[test]
fn agent_hide_and_show_route_machine_qualified_targets() {
    let server = CallServer::start();
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");

    for (args, method, expected) in [
        (
            &["agent", "hide", "reviewer@cpu1"][..],
            "agent.hide",
            serde_json::json!({"target": "reviewer"}),
        ),
        (
            &["agent", "show", "reviewer@cpu1", "--no-focus"][..],
            "agent.show",
            serde_json::json!({"target": "reviewer", "focus": false}),
        ),
    ] {
        let command = spawn_cli(&server, None, args);
        let message = relay.next_message();
        assert_eq!(forwarded(&message, "cpu1", method), expected);
        let mut agent = remote_agent("reviewer", "w5:p1");
        if method == "agent.hide" {
            agent["hidden"] = true.into();
        }
        relay.answer(
            &message,
            serde_json::json!({
                "id": "relay-result",
                "result": { "type": "agent_info", "agent": agent }
            }),
        );
        let response = success_json(&command.wait_with_output().unwrap());
        assert_eq!(response["result"]["agent"], agent);
    }
    server.stop();
}

#[test]
fn agent_call_kind_forwards_hidden_start_and_names_the_workspace_after_call_failure() {
    let server = CallServer::start();
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");
    let before = server.topology();

    let call = spawn_cli(
        &server,
        Some(&server.caller),
        &[
            "agent",
            "call",
            "--kind",
            "pi",
            "--name",
            "helper@cpu1",
            "--cwd",
            "/srv/project",
            "Write the tests",
        ],
    );
    let start = relay.next_message();
    let params = forwarded(&start, "cpu1", "agent.start_in_new_workspace");
    assert_eq!(params["name"], "helper");
    assert_eq!(params["cwd"], "/srv/project");
    assert_eq!(params["hidden"], true);
    assert_eq!(params["label"], "helper");
    relay.answer(
        &start,
        serde_json::json!({
            "id": "whatever",
            "result": {
                "type": "agent_started",
                "agent": remote_agent("helper", "w5:p1"),
                "argv": ["pi"],
            },
        }),
    );
    let message = relay.next_message();
    let params = forwarded(&message, "cpu1", "agent.call");
    assert_eq!(params["target"], "helper");
    assert_eq!(params["text"], "Write the tests");
    assert_eq!(params["remote_caller"]["machine"], "cpu2");
    relay.answer(
        &message,
        serde_json::json!({
            "id": "whatever",
            "error": { "code": "agent_not_ready", "message": "agent helper is not idle" },
        }),
    );

    let failed = error_json(&call.wait_with_output().unwrap());
    assert_eq!(failed["error"]["code"], "agent_not_ready");
    assert_eq!(failed["error"]["pane_id"], "w5:p1@cpu1");
    assert_eq!(failed["error"]["workspace_id"], "w5@cpu1");
    assert!(failed["error"]["message"]
        .as_str()
        .unwrap()
        .contains("workspace w5@cpu1"));
    assert_eq!(failed["error"]["agent_name"], "helper@cpu1");
    assert_eq!(server.topology(), before);

    // A remote start needs the directory on that machine.
    let output = run_cli(
        &server.socket_path,
        &[
            "agent",
            "call",
            "--kind",
            "pi",
            "--name",
            "helper@cpu1",
            "--to",
            &server.caller,
            "Write",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    relay.assert_quiet();

    server.stop();
}

#[test]
fn agent_list_network_prints_the_relays_listing_and_agent_list_stays_local() {
    let server = CallServer::start();
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");

    let list = spawn_cli(&server, None, &["agent", "list", "--network"]);
    let message = relay.next_message();
    assert_eq!(message["type"], "list_agents", "{message}");
    let mut agent = remote_agent("reviewer", "w5:p1");
    agent["machine"] = "cpu1".into();
    agent["hidden"] = true.into();
    relay.answer(
        &message,
        serde_json::json!({
            "id": "whatever",
            "result": { "type": "agent_list", "agents": [agent] },
        }),
    );
    let listed = success_json(&list.wait_with_output().unwrap());
    assert_eq!(listed["id"], "cli:agent:list");
    assert_eq!(listed["result"]["agents"][0]["machine"], "cpu1");
    assert_eq!(listed["result"]["agents"][0]["hidden"], true);

    let local = run_cli_json(&server.socket_path, &["agent", "list"]);
    assert_eq!(local["result"]["type"], "agent_list");
    relay.assert_quiet();

    server.stop();
}

#[test]
fn requests_for_another_machine_are_refused_with_the_reason() {
    let server = CallServer::start();

    for args in [
        &["agent", "read", "reviewer@cpu1"][..],
        &["agent", "get", "reviewer@cpu1"][..],
        &["agent", "list", "--network"][..],
    ] {
        let refused = error_json(&run_cli(&server.socket_path, args));
        assert_eq!(refused["error"]["code"], "relay_not_registered", "{args:?}");
    }
    let refused = error_json(&run_cli(
        &server.socket_path,
        &["agent", "get", "reviewer@cpu1"],
    ));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cpu1"),
        "{refused}"
    );

    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");
    for (machine, reason, code) in [
        ("cpu9", "unknown_machine", "machine_unknown"),
        ("cpu1", "offline", "machine_offline"),
    ] {
        let target = format!("reviewer@{machine}");
        let get = spawn_cli(&server, None, &["agent", "get", &target]);
        let message = relay.next_message();
        forwarded(&message, machine, "agent.get");
        relay.refuse(&message, reason);
        let refused = error_json(&get.wait_with_output().unwrap());
        assert_eq!(refused["id"], "cli:agent:get");
        assert_eq!(refused["error"]["code"], code, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains(machine),
            "{refused}"
        );
    }

    // A reply the server cannot read ends the request instead of leaving
    // it waiting.
    let get = spawn_cli(&server, None, &["agent", "get", "reviewer@cpu1"]);
    let message = relay.next_message();
    relay.write(serde_json::json!({ "type": "answer", "id": message["id"], "response": 5 }));
    let refused = error_json(&get.wait_with_output().unwrap());
    assert_eq!(
        refused["error"]["code"], "relay_invalid_answer",
        "{refused}"
    );

    // A relay that goes away while a request waits ends the request.
    let get = spawn_cli(&server, None, &["agent", "get", "reviewer@cpu1"]);
    relay.next_message();
    drop(relay);
    let refused = error_json(&get.wait_with_output().unwrap());
    assert_eq!(refused["error"]["code"], "relay_disconnected", "{refused}");

    server.stop();
}

#[test]
fn targets_that_name_this_machine_stay_on_this_server() {
    let server = CallServer::start();
    let reviewer = server.start_callee("reviewer");
    let mut relay = FakeRelay::register(&server.socket_path, "cpu2");

    let got = run_cli_json(&server.socket_path, &["agent", "get", "reviewer@cpu2"]);
    assert_eq!(got["result"]["agent"]["pane_id"], reviewer);
    let by_pane = format!("{reviewer}@cpu2");
    let got = run_cli_json(&server.socket_path, &["agent", "get", &by_pane]);
    assert_eq!(got["result"]["agent"]["name"], "reviewer");
    let read = run_cli(&server.socket_path, &["agent", "read", "reviewer@cpu2"]);
    assert!(read.status.success(), "{read:?}");

    let called =
        success_json(&server.call(Some(&server.caller), &["reviewer@cpu2", "Review this diff"]));
    assert_eq!(called["result"]["agent"]["pane_id"], reviewer);
    server.wait_for_prompt("Review this diff");

    let shell = server.shell_pane();
    let target = format!("{shell}@cpu2");
    let closed = run_cli(&server.socket_path, &["pane", "close", &target]);
    assert!(closed.status.success(), "{closed:?}");
    assert!(!server
        .topology()
        .iter()
        .any(|pane| pane["pane_id"] == shell.as_str()));
    relay.assert_quiet();

    server.stop();
}

#[test]
fn a_server_takes_one_relay_at_a_time() {
    let server = CallServer::start();

    let (_, invalid) = FakeRelay::try_register(&server.socket_path, "cpu 1");
    assert_eq!(
        invalid["error"]["code"], "invalid_machine_name",
        "{invalid}"
    );

    let relay = FakeRelay::register(&server.socket_path, "cpu2");
    let (_, second) = FakeRelay::try_register(&server.socket_path, "cpu2");
    assert_eq!(
        second["error"]["code"], "relay_already_registered",
        "{second}"
    );

    drop(relay);
    assert!(wait_until(
        Duration::from_secs(5),
        Duration::from_millis(50),
        || {
            let (_, response) = FakeRelay::try_register(&server.socket_path, "cpu2");
            response["result"]["type"] == "ok"
        }
    ));

    server.stop();
}

/// Plays the relay of one machine the way the protocol describes it, until
/// `stop` is set or its server closes the connection. A forwarded request
/// goes to the server of its machine as one request on an ordinary API
/// connection, whose single response line is the answer. A notice goes to
/// the server of its machine with `agent.deliver_call_notice` on an ordinary
/// connection, and the relay then accepts it.
fn carry(mut relay: FakeRelay, servers: HashMap<String, PathBuf>, stop: Arc<AtomicBool>) {
    relay
        .reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut line = String::new();
    loop {
        match relay.reader.read_line(&mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                continue;
            }
            Err(error) => panic!("relay connection failed: {error}"),
        }
        let message: serde_json::Value =
            serde_json::from_str(&line).unwrap_or_else(|err| panic!("{err}: {line:?}"));
        line.clear();
        let Some(server) = message["machine"].as_str().and_then(|m| servers.get(m)) else {
            relay.refuse(&message, "unknown_machine");
            continue;
        };
        match message["type"].as_str() {
            Some("forward") => {
                let response = send_request(server, &message["request"].to_string());
                relay.answer(&message, response);
            }
            Some("notice") => {
                let request = serde_json::json!({
                    "id": "relay:notice",
                    "method": "agent.deliver_call_notice",
                    "params": {
                        "pane_id": message["pane_id"],
                        "agent": message["agent"],
                        "call_id": message["call_id"],
                        "text": message["text"],
                    },
                });
                let response = send_request(server, &request.to_string());
                assert_eq!(response["result"]["type"], "ok", "{response}");
                relay.write(serde_json::json!({ "type": "accepted", "id": message["id"] }));
            }
            _ => panic!("unexpected message for the relay: {message}"),
        }
    }
}

/// The relays of two real servers, cpu1 and cpu2, which pass requests and
/// notices between them.
struct TwoMachines {
    cpu1: CallServer,
    cpu2: CallServer,
    stop: Arc<AtomicBool>,
    carriers: Vec<thread::JoinHandle<()>>,
}

impl TwoMachines {
    fn start() -> Self {
        let cpu1 = CallServer::start();
        let cpu2 = CallServer::start();
        let servers = HashMap::from([
            ("cpu1".to_string(), cpu1.socket_path.clone()),
            ("cpu2".to_string(), cpu2.socket_path.clone()),
        ]);
        let stop = Arc::new(AtomicBool::new(false));
        let carriers = ["cpu1", "cpu2"]
            .into_iter()
            .map(|machine| {
                let relay = FakeRelay::register(&servers[machine], machine);
                let servers = servers.clone();
                let stop = Arc::clone(&stop);
                thread::spawn(move || carry(relay, servers, stop))
            })
            .collect();
        Self {
            cpu1,
            cpu2,
            stop,
            carriers,
        }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for carrier in self.carriers {
            carrier.join().unwrap();
        }
        self.cpu2.stop();
        self.cpu1.stop();
    }
}

#[test]
fn a_relay_carries_hidden_helper_calls_notices_and_replies_between_two_servers() {
    let machines = TwoMachines::start();
    let (cpu1, cpu2) = (&machines.cpu1, &machines.cpu2);
    let project = cpu1.base.join("project");
    fs::create_dir_all(&project).unwrap();

    let started = run_cli_json(
        &cpu2.socket_path,
        &[
            "agent",
            "start",
            "helper@cpu1",
            "--kind",
            "pi",
            "--cwd",
            project.to_str().unwrap(),
            "--timeout",
            "8000",
        ],
    );
    assert_eq!(
        started["result"]["agent"]["interactive_ready"], true,
        "{started}"
    );
    let pane = started["result"]["agent"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let on_cpu1 = run_cli_json(&cpu1.socket_path, &["agent", "get", "helper"]);
    assert_eq!(on_cpu1["result"]["agent"]["pane_id"], pane.as_str());
    assert!(run_cli(&cpu2.socket_path, &["agent", "get", "helper"])
        .status
        .code()
        .is_some_and(|code| code != 0));

    let prompted = run_cli(
        &cpu2.socket_path,
        &["agent", "prompt", "helper@cpu1", "Hello from cpu2"],
    );
    assert!(prompted.status.success(), "{prompted:?}");
    cpu1.wait_for_prompt("Hello from cpu2");

    let read = run_cli(&cpu2.socket_path, &["agent", "read", "helper@cpu1"]);
    assert!(read.status.success(), "{read:?}");

    // The caller starts a helper on the other server and receives its notice here.
    let lead = cpu2.start_callee("lead");
    let before = cpu2.topology();
    let called = success_json(&run_cli_with_pane(
        cpu2,
        &lead,
        &[
            "agent",
            "call",
            "--kind",
            "pi",
            "--name",
            "reviewer@cpu1",
            "--cwd",
            project.to_str().unwrap(),
            "Write the tests",
        ],
    ));
    assert_eq!(called["result"]["agent"]["hidden"], true);
    assert_eq!(cpu2.topology(), before);
    let workspace_id = called["result"]["agent"]["workspace_id"].as_str().unwrap();
    let workspace = run_cli_json(&cpu1.socket_path, &["workspace", "get", workspace_id]);
    assert_eq!(workspace["result"]["workspace"]["hidden"], true);
    assert_eq!(workspace["result"]["workspace"]["label"], "reviewer");
    let pane = called["result"]["agent"]["pane_id"].as_str().unwrap();
    let call_id = called["result"]["call_id"].as_u64().unwrap();
    cpu1.wait_for_prompt("Write the tests");
    let reported = send_request(
        &cpu1.socket_path,
        &serde_json::json!({
            "id": "test:reply",
            "method": "pane.report_agent_reply",
            "params": {
                "pane_id": pane,
                "source": "herdr:pi",
                "agent": "pi",
                "text": "The tests are written.",
            },
        })
        .to_string(),
    );
    assert!(reported.get("result").is_some(), "{reported}");

    let finished = format!("[herdr] call {call_id} finished: ");
    let mut notice = None;
    assert!(
        wait_until(Duration::from_secs(20), Duration::from_millis(100), || {
            notice = fs::read_to_string(&cpu2.pi_prompts)
                .ok()
                .and_then(|prompts| {
                    prompts
                        .lines()
                        .find(|line| line.starts_with(&finished))
                        .map(str::to_owned)
                });
            notice.is_some()
        }),
        "the notice never reached the caller on cpu2; its prompts: {:?}",
        fs::read_to_string(&cpu2.pi_prompts)
    );
    let notice = notice.unwrap();
    // The notice points just before the reply that ended the call. Seqs
    // continue those of earlier servers, so the reply's seq is read.
    let reply_seq = run_cli_json(&cpu1.socket_path, &["agent", "get", pane])["result"]["agent"]
        ["reply_seq"]
        .as_u64()
        .unwrap();
    let command = format!(
        "herdr agent replies reviewer@cpu1 --after {}",
        reply_seq - 1
    );
    assert_eq!(
        notice,
        format!(
            "{finished}pi agent reviewer@cpu1 (pane {pane}@cpu1) ended its turn with a reply. Read it with: {command}"
        )
    );

    // The command in the notice works where the caller runs.
    let args = command.split(' ').skip(1).collect::<Vec<_>>();
    let replies = run_cli_json(&cpu2.socket_path, &args);
    assert_eq!(
        replies["result"]["replies"][0]["text"], "The tests are written.",
        "{replies}"
    );

    machines.stop();
}

fn run_cli_with_pane(server: &CallServer, pane: &str, args: &[&str]) -> std::process::Output {
    spawn_cli(server, Some(pane), args)
        .wait_with_output()
        .unwrap()
}
