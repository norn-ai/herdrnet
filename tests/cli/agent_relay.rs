//! Agents on other machines: starting an agent in a workspace of its own,
//! and requests that a server hands to its registered relay.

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
