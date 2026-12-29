use super::*;
use crate::transcript::tests::{codex, message};

fn codex_error(text: &str, category: Value) -> Value {
    json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"one",
        "last_agent_message":null,"error":{"message":text,"codex_error_info":category}}})
}

fn claude_error() -> Value {
    json!({"type":"assistant","uuid":"failed","parentUuid":"input","isSidechain":false,"sessionId":"main",
        "entrypoint":"cli","madeBy":"model","isApiErrorMessage":true,"error":"rate_limit",
        "timestamp":"2026-01-01T00:00:02Z","message":{"type":"message","role":"assistant",
        "id":"m","model":"<synthetic>","stop_reason":"stop_sequence",
        "content":[{"type":"text","text":"Quota exhausted"}]}})
}

fn retry() -> Value {
    json!({"type":"system","subtype":"api_error","sessionId":"main","isSidechain":false,
        "retryInMs":500,"retryAttempt":1,"uuid":"retry","timestamp":"2026-01-01T00:00:02.500Z"})
}

fn agy_error() -> Value {
    json!({"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","step_index":5,
        "created_at":"2026-01-01T00:00:02Z","error":"Model unavailable","error_code":503})
}

fn check_replay(l: &mut Lab, expected: Value) {
    let events = l.events();
    let end = &events.last().unwrap()["event"];
    assert_eq!(end["type"], "turn.ended");
    assert_eq!(end["reason"], "completed");
    assert_eq!(end["final"], Value::Null);
    assert_eq!(end["error"], expected);
    // Close the SQLite writer, reopen the same journal and replay its reader checkpoint.
    l.db = Store::open(&l.root.join("other")).unwrap();
    l.db = Store::open(&l.root).unwrap();
    l.resume();
    l.twice(idle(8));
    assert_eq!(l.events(), events);
}

// The synthetic owner cannot own a file that the test process still has open for writing.
fn seal_rollout(l: &mut Lab) {
    l.file = fs::File::open(l.root.join("transcript")).unwrap();
}

#[test]
fn codex_refusal_after_progress_survives_a_held_completion_and_restart() {
    let mut l = Lab::new("codex");
    l.add(&codex());
    l.add(&[
        message("one", "part", "commentary", "Checking"),
        codex_error("Request refused", json!("cyber_policy")),
    ]);
    seal_rollout(&mut l);
    l.poll(Status::default(), true).unwrap();
    assert_eq!(l.events().len(), 1);
    l.resume();
    l.twice(idle(1));
    assert_eq!(l.events()[0]["event"]["phase"], "progress");
    check_replay(
        &mut l,
        json!({"message":"Request refused","category":"cyber_policy"}),
    );
}

#[test]
fn codex_redacts_and_bounds_the_error_before_persistence() {
    let mut l = Lab::new("codex");
    l.add(&codex());
    let prefix = "Authorization: Bearer private, token=private https://u:private@example.org\n";
    l.add(&[codex_error(
        &format!("{prefix}{}", "😀".repeat(600)),
        json!({"http_connection_failed":{"http_status_code":503}}),
    )]);
    seal_rollout(&mut l);
    l.poll(Status::default(), true).unwrap();
    let checkpoint = l.db.checkpoint(&l.log).unwrap().1;
    assert!(!checkpoint.to_string().contains("private"));
    l.twice(idle(1));
    let events = l.events();
    let error = &events[0]["event"]["error"];
    assert_eq!(error["category"], "http_connection_failed");
    assert!(!events[0].to_string().contains("private"));
    let text = error["message"].as_str().unwrap();
    assert!(text.chars().count() <= 500);
    assert!(text.ends_with("😀…"));
}

#[test]
fn codex_keeps_a_final_reply_after_a_network_retry() {
    let mut l = Lab::new("codex");
    l.add(&codex());
    l.add(&[
        json!({"type":"event_msg","payload":{"type":"error","message":"Network lost"}}),
        message("one", "answer", "final_answer", "Recovered"),
        codex_error("Network lost", json!("other")),
    ]);
    seal_rollout(&mut l);
    l.twice(idle(1));
    let events = l.events();
    assert_eq!(events[1]["event"]["final"], events[0]["source_id"]);
    assert!(events[1]["event"].get("error").is_none());
}

#[test]
fn claude_exhausted_retries_without_a_stop_survive_restart() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut partial = r[5].clone();
    partial["message"]["stop_reason"] = Value::Null;
    let mut failure = claude_error();
    failure["parentUuid"] = json!("r3");
    let mut attempt = retry();
    attempt["timestamp"] = json!("2026-01-01T00:00:01Z");
    l.add(&[r[0].clone(), partial, attempt, failure]);
    l.twice(idle(1));
    assert!(l.events().is_empty());
    l.resume();
    expect_quota(&mut l);
}

#[test]
fn claude_turn_duration_without_a_stop_keeps_the_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    l.add(&[candidate_rows("claude")[0].clone(), claude_error()]);
    l.poll(idle(4), false).unwrap();
    l.lane.observed.as_mut().unwrap().2 -= Duration::from_secs(2);
    let duration = json!({"type":"system","subtype":"turn_duration","durationMs":1879,"sessionId":"main",
        "isSidechain":false,"uuid":"duration","parentUuid":"failed","timestamp":"2026-01-01T00:00:02.005Z"});
    l.add(&[duration]);
    // The file grew. An idle observation at the previous end cannot confirm this one.
    l.twice(idle(4));
    assert!(l.events().is_empty());
    expect_quota(&mut l);
}

#[test]
fn claude_next_input_commits_the_error_before_the_new_turn() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for source in ["typed", "queued"] {
        let mut l = Lab::new("claude");
        request_turn_starts(&mut l);
        let mut next = candidate_rows("claude")[0].clone();
        next["uuid"] = json!("next");
        next["promptSource"] = json!(source);
        next["timestamp"] = json!("2026-01-01T00:00:04Z");
        l.add(&[candidate_rows("claude")[0].clone(), claude_error(), next]);
        l.poll(Status::default(), false).unwrap();
        let e = l.events();
        assert_eq!(e.len(), 3);
        assert_eq!(e[1]["event"]["reason"], "completed");
        assert_eq!(e[1]["event"]["error"]["message"], "Quota exhausted");
        assert_eq!(e[1]["event"]["inputs"], json!(["input"]));
        assert_eq!(e[2]["event"]["inputs"], json!(["next"]));
        l.resume();
        l.twice(idle(2));
        assert_eq!(e, l.events());
    }
}

fn recovered_answer() -> Value {
    let mut reply = candidate_rows("claude")[6].clone();
    reply["timestamp"] = json!("2026-01-01T00:00:05Z");
    reply
}

#[test]
fn claude_model_output_after_settled_error_starts_one_continuation() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for tool_first in [false, true] {
        let mut l = Lab::new("claude");
        let rows = candidate_rows("claude");
        l.add(&[rows[0].clone(), claude_error()]);
        expect_quota(&mut l);
        l.add(&[rows[5].clone(), summary("r3"), claude_error()]);
        l.twice(idle(6));
        assert_eq!(l.events().len(), 1);
        if tool_first {
            let mut tool = rows[2].clone();
            tool["timestamp"] = json!("2026-01-01T00:00:04Z");
            l.add(&[tool]);
            l.poll(Status::default(), false).unwrap();
            l.resume();
        }
        l.add(&[recovered_answer(), summary("r4")]);
        l.twice(idle(7));
        let e = l.events();
        assert_eq!(e.len(), 4);
        assert_eq!(e[1]["event"]["type"], "turn.started");
        assert_eq!(e[1]["event"]["continues_turn_id"], "input");
        assert_eq!(e[2]["event"]["text"], "Choose?");
        assert_eq!(e[3]["event"]["inputs"], json!([]));
        assert_eq!(e[3]["event"]["final"], e[2]["source_id"]);
        assert_eq!(e[3]["event"]["turn_id"], e[1]["event"]["turn_id"]);
        l.resume();
        l.add(&[recovered_answer(), summary("r4")]);
        l.twice(idle(8));
        assert_eq!(l.events(), e);
    }
}

#[tokio::test]
async fn claude_retry_screen_breaks_the_idle_window_and_recovery_wins() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    use crate::detect::{Agent, AgentState};
    let (mut app, id, _) = crate::app::transcripts::tests::bound_app();
    let pane_id = app.state.workspaces[0].tabs[0].root_pane;
    *app.state.terminals.get_mut(&id).unwrap() =
        crate::terminal::TerminalState::new(id.clone(), "/tmp".into());
    let mut l = Lab::new("claude");
    l.add(&[candidate_rows("claude")[0].clone(), claude_error()]);
    // A busy title alone can leave the prompt open and count as idle.
    app.handle_internal_event(claude_working_screen(pane_id, true));
    let (background, held) = app.sample_status_for_test(&id);
    assert!(background.idle.is_some() && background.background);
    l.poll(background, held).unwrap();
    l.poll(background, held).unwrap();
    assert!(l.lane.observed.is_some());
    assert!(l.events().is_empty());
    let retrying = crate::detect::detect_agent_with_osc(
        Some(Agent::Claude),
        "✻ Retrying… (2s · 1 token)\n⏵ esc to interrupt",
        "⠋ Working",
        "",
    );
    assert_eq!(retrying.state, AgentState::Working);
    assert!(!retrying.input_open);
    app.handle_internal_event(claude_working_screen(pane_id, retrying.input_open));
    let (working, held) = app.sample_status_for_test(&id);
    assert!(working.idle.is_none());
    for _ in 0..3 {
        l.poll(working, held).unwrap();
    }
    assert!(l.lane.observed.is_none());
    l.twice(idle(2));
    assert!(l.events().is_empty());
    l.add(&[recovered_answer(), summary("r4")]);
    l.twice(idle(3));
    let e = l.events();
    assert_eq!(e.len(), 2);
    assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
    assert!(e[1]["event"].get("error").is_none());
}

#[test]
fn claude_newer_tool_or_result_invalidates_an_unsettled_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for result in [false, true] {
        let mut l = Lab::new("claude");
        let r = candidate_rows("claude");
        let mut tool = if result {
            json!({"type":"user","uuid":"result","sessionId":"main","entrypoint":"cli",
                "isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call1","content":"done"}]}})
        } else {
            r[2].clone()
        };
        tool["timestamp"] = json!("2026-01-01T00:00:04Z");
        l.add(&[r[0].clone(), claude_error(), tool]);
        l.twice(idle(1));
        assert!(l.lane.observed.is_none());
        assert!(l.events().is_empty());
        l.add(&[recovered_answer(), summary("r4")]);
        l.twice(idle(2));
        let e = l.events();
        assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
    }
}

#[test]
fn interruption_wins_in_both_orders_with_or_without_a_restart() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        for first in [true, false] {
            for split in [false, true] {
                let mut l = Lab::new(cli);
                let r = candidate_rows(cli);
                l.add(&r[..1]);
                let (cancel, error) = if cli == "claude" {
                    let mut partial = r[5].clone();
                    partial["message"]["stop_reason"] = Value::Null;
                    partial["parentUuid"] = json!("input");
                    l.add(&[partial]);
                    let mut cancel = r[0].clone();
                    cancel.as_object_mut().unwrap().remove("promptSource");
                    cancel["uuid"] = json!("interrupted");
                    cancel["interruptedMessageId"] = json!("m3");
                    cancel["message"]["content"] = json!("[Request interrupted by user]");
                    {
                        let mut failure = claude_error();
                        failure["parentUuid"] = json!("r3");
                        (cancel, failure)
                    }
                } else {
                    (
                        json!({"source":"MODEL","type":"GENERIC","status":"CANCELED","step_index":if first{4}else{6}}),
                        agy_error(),
                    )
                };
                let [a, b] = if first {
                    [cancel, error]
                } else {
                    [error, cancel]
                };
                l.add(&[a]);
                if split {
                    l.poll(Status::default(), false).unwrap();
                    l.resume();
                }
                l.add(&[b]);
                l.twice(idle(1));
                let events = l.events();
                assert_eq!(events.len(), 1, "{cli} {first} {split}");
                assert_eq!(
                    events[0]["event"]["reason"], "cancelled",
                    "{cli} {first} {split}"
                );
                assert!(events[0]["event"].get("error").is_none());
            }
        }
    }
}

fn hook_stop(l: &Lab) -> Status {
    use crate::{
        detect::{Agent, AgentState},
        terminal::TerminalState,
    };
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        process::{Command, Stdio},
    };
    let (mut app, id, target) = crate::app::transcripts::tests::bound_app();
    let t = app.state.terminals.get_mut(&id).unwrap();
    *t = TerminalState::new(id.clone(), "/tmp".into());
    t.set_detected_state(Some(Agent::Antigravity), AgentState::Idle);
    let socket = l.root.join("hook.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut child = Command::new("/bin/sh")
        .args([
            "src/integration/assets/antigravity_cli/herdr-agent-state.sh",
            "reply",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HERDR_ENV", "1")
        .env("HERDR_SOCKET_PATH", socket)
        .env("HERDR_PANE_ID", target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(),"{}",json!({"conversationId":"main","transcriptPath":l.root.join("transcript"),"fullyIdle":true,"terminationReason":"ERROR"})).unwrap();
    assert!(child.wait().unwrap().success());
    listener.set_nonblocking(true).unwrap();
    let (mut conn, _) = listener.accept().unwrap();
    let mut request = String::new();
    conn.read_to_string(&mut request).unwrap();
    assert!(listener.accept().is_err());
    assert!(!request.contains("Model unavailable"));
    assert!(request.contains("pane.report_agent_session"));
    let reply = app.handle_api_request(serde_json::from_str(&request).unwrap());
    assert!(!reply.contains("\"error\""), "{reply}");
    app.sample_status_for_test(&id).0
}

#[tokio::test]
async fn agy_unavailable_model_needs_a_matching_fresh_stop_after_restart() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("agy");
    l.add(&candidate_rows("agy")[..1]);
    l.add(&[agy_error()]);
    l.twice(idle(1));
    l.twice(stopped("unrelated"));
    assert!(l.events().is_empty());
    l.resume();
    let status = hook_stop(&l);
    let mut wrong_step = status;
    wrong_step.agy.error.as_mut().unwrap().1 += 1;
    l.twice(wrong_step);
    let mut stale = status;
    stale.agy.error.as_mut().unwrap().0 = 1;
    l.twice(stale);
    let mut legacy = status;
    legacy.agy.error = None;
    l.twice(legacy);
    assert!(l.events().is_empty());
    l.twice(status);
    check_replay(
        &mut l,
        json!({"message":"Model unavailable","category":"503"}),
    );
}

#[tokio::test]
async fn agy_model_error_requires_a_stop_even_after_progress() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for kind in ["GENERIC", "PLANNER_RESPONSE"] {
        let mut l = Lab::new("agy");
        l.add(&candidate_rows("agy")[..2]);
        l.add(&[
            json!({"type":kind,"source":"MODEL","status":"ERROR","step_index":2,
            "error":"Retries exhausted","created_at":"2026-01-01T00:00:01Z"}),
        ]);
        l.twice(idle(1));
        assert_eq!(l.events().len(), 1);
        l.twice(hook_stop(&l));
        check_replay(
            &mut l,
            json!({"message":"Retries exhausted","category":"unknown"}),
        );
    }
}

#[test]
fn agy_retry_success_and_unconfirmed_input_never_publish_an_error() {
    for recovered in [true, false] {
        let mut l = Lab::new("agy");
        let rows = candidate_rows("agy");
        l.add(&[rows[0].clone(), agy_error()]);
        l.twice(idle(1));
        assert!(l.events().is_empty());
        l.resume();
        let mut next = if recovered {
            rows[4].clone()
        } else {
            rows[0].clone()
        };
        next["step_index"] = json!(6);
        l.add(&[next]);
        l.twice(stopped("Choose?"));
        let events = l.events();
        let end = &events.last().unwrap()["event"];
        assert_eq!(end["type"], "turn.ended");
        assert!(end.get("error").is_none());
        if recovered {
            assert_eq!(end["final"], events[0]["source_id"]);
        } else {
            assert_eq!(end["reason"], "unconfirmed");
        }
    }
}

#[test]
fn a_reparsed_codex_completion_cannot_change_its_receipt() {
    let mut l = Lab::new("codex");
    let mut end = json!({"type":"turn.ended","reason":"completed","evidence":"task_complete","inputs":["one"],"turn_id":"one","final":null});
    let key = crate::transcript::source_id("codex", "main", &end);
    let mut append = |event: &Value| l.db.append(&l.log, &Fact::new(key.clone(), event.clone()));
    assert_eq!(append(&end), Ok(1));
    end["error"] = json!({"message":"Request refused","category":"denied"});
    assert_eq!(append(&end), Err(Failure("source_conflict")));
    end["inputs"] = json!(["other"]);
    assert_eq!(append(&end), Err(Failure("source_conflict")));
    assert!(l.events()[0]["event"].get("error").is_none());
}

#[test]
fn claude_does_not_publish_metadata_or_a_retried_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for mode in [
        "retry",
        "isMeta",
        "isAbortedMidStream",
        "isCompactSummary",
        "isSidechain",
    ] {
        let mut l = Lab::new("claude");
        let mut error = claude_error();
        match mode {
            "retry" => (),
            flag => error[flag] = json!(true),
        }
        l.add(&[candidate_rows("claude")[0].clone(), error]);
        if mode == "retry" {
            l.add(&[retry()]);
        }
        l.twice(idle(1));
        assert!(l.lane.observed.is_none());
        assert!(l.events().is_empty(), "{mode}");
    }
}

#[test]
fn agy_never_settles_an_error_on_a_stale_or_background_stop() {
    let mut l = Lab::new("agy");
    l.add(&[candidate_rows("agy")[0].clone(), agy_error()]);
    l.twice(stopped("Model unavailable"));
    let mut stale = stopped("Model unavailable");
    stale.agy.stop.as_mut().unwrap().0 = 1;
    l.twice(stale);
    let mut background = idle(2);
    background.agy.background = Some(1_800_000_000_000_000_000);
    l.twice(background);
    assert!(l.events().is_empty());
}

#[test]
fn a_rewound_claude_error_cannot_replace_an_unconfirmed_end() {
    let mut l = Lab::new("claude");
    // Earlier readers skipped the synthetic message. They settled this input
    // as unconfirmed when the next prompt arrived before a safe checkpoint.
    let mut end = json!({"source":"claude","type":"turn.ended","reason":"unconfirmed",
        "evidence":"next_input","inputs":["one"],"turn_id":"one","final":null});
    let key = crate::transcript::source_id("claude", "main", &end);
    let mut append = |event: &Value| l.db.append(&l.log, &Fact::new(key.clone(), event.clone()));
    assert_eq!(append(&end), Ok(1));
    end["error"] = json!({"message":"Quota exhausted","category":"rate_limit"});
    end["reason"] = json!("completed");
    assert_eq!(append(&end), Err(Failure("source_conflict")));
    let events = l.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"]["reason"], "unconfirmed");
}

#[test]
fn redaction_covers_quoted_values_in_the_claude_checkpoint() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let mut error = claude_error();
    error["message"]["content"][0]["text"] =
        json!(r#"Denied {"password":"a private phrase","api_key":"private"}"#);
    l.add(&[candidate_rows("claude")[0].clone(), error]);
    l.twice(idle(1));
    let checkpoint = l.db.checkpoint(&l.log).unwrap().1;
    assert!(!checkpoint.to_string().contains("private"));
    l.resume();
    settle_failure(&mut l);
    let events = l.events();
    assert!(!events[0].to_string().contains("private"));
    assert!(events[0]["event"]["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Denied"));
}

#[test]
fn claude_requires_a_current_time_for_errors_and_retries() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for stamp in [Value::Null, json!("invalid"), json!("2026-01-01T00:00:00Z")] {
        for kind in ["error", "retry"] {
            let mut l = Lab::new("claude");
            let mut rows = [claude_error(), retry()];
            rows[usize::from(kind == "retry")]["timestamp"] = stamp.clone();
            l.add(&candidate_rows("claude")[..1]);
            if kind == "retry" {
                l.add(&rows);
                expect_quota(&mut l);
            } else {
                l.add(&rows[..1]);
                l.twice(idle(1));
                assert!(l.lane.observed.is_none());
                assert!(l.events().is_empty());
            }
        }
    }
}

fn settle_failure(l: &mut Lab) {
    l.poll(idle(4), false).unwrap();
    // Advance only the writer's monotonic idle observation.
    l.lane.observed.as_mut().unwrap().2 -= Duration::from_secs(2);
    l.poll(idle(4), false).unwrap();
}

fn expect_quota(l: &mut Lab) {
    settle_failure(l);
    check_replay(
        l,
        json!({"message":"Quota exhausted","category":"rate_limit"}),
    );
}

#[test]
fn claude_prompt_attachment_does_not_change_error_ownership() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    l.add(&candidate_rows("claude")[..1]);
    l.add(&[
        json!({"type":"attachment","isSidechain":false,"sessionId":"main","uuid":"hook",
        "parentUuid":"input","timestamp":"2026-01-01T00:00:01Z",
        "attachment":{"type":"hook_success","hookEvent":"UserPromptSubmit"}}),
    ]);
    l.twice(idle(1));
    l.resume();
    l.add(&[claude_error()]);
    expect_quota(&mut l);
}

#[test]
fn claude_compaction_with_only_a_logical_parent_preserves_the_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let mut error = claude_error();
    error["parentUuid"] = Value::Null;
    error["logicalParentUuid"] = json!("input");
    l.add(&candidate_rows("claude")[..1]);
    l.add(&[
        json!({"type":"system","subtype":"compact_boundary","sessionId":"main",
        "isSidechain":false,"uuid":"compact","parentUuid":null,"logicalParentUuid":"input",
        "timestamp":"2026-01-01T00:00:01Z"}),
        error,
    ]);
    expect_quota(&mut l);
}

#[test]
fn claude_previous_retry_cannot_clear_a_confirmed_second_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for duplicate in [false, true] {
        let mut l = Lab::new("claude");
        let r = candidate_rows("claude");
        let mut old = retry();
        old["timestamp"] = json!("2026-01-01T00:00:00.500Z");
        let mut first = r[5].clone();
        first["timestamp"] = json!("2026-01-01T00:00:00.600Z");
        l.add(&[r[0].clone(), old.clone(), first, summary("r3")]);
        l.twice(idle(1));
        let mut next = r[0].clone();
        next["uuid"] = json!("next");
        next["timestamp"] = json!("2026-01-01T00:00:01Z");
        let mut error = claude_error();
        error["parentUuid"] = json!("next");
        l.add(&[next, error]);
        l.poll(Status::default(), false).unwrap();
        l.resume();
        if duplicate {
            old["timestamp"] = json!("2026-01-01T00:00:04Z");
        }
        l.add(&[old]);
        expect_quota(&mut l);
    }
}

#[test]
fn claude_confirmed_error_rejects_older_and_simultaneous_output() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for time in ["2026-01-01T00:00:01Z", "2026-01-01T00:00:02Z"] {
        let mut l = Lab::new("claude");
        let r = candidate_rows("claude");
        let mut late = r[5].clone();
        late["timestamp"] = json!(time);
        l.add(&[r[0].clone(), claude_error(), late, summary("r3")]);
        expect_quota(&mut l);
    }
}

#[tokio::test]
async fn agy_background_continuation_reports_quota_after_restart() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    let mut busy = idle(1);
    busy.agy.background = Some(1_780_000_000_000_000_000);
    l.add(&[r[0].clone(), r[3].clone()]);
    l.twice(busy);
    let mut resume = r[4].clone();
    resume["created_at"] = json!("2026-01-01T00:00:01Z");
    l.add(&[resume]);
    l.twice(idle(2));
    l.resume();
    let mut quota = agy_error();
    quota["error"] = json!("Quota exhausted");
    quota["error_code"] = json!(429);
    l.add(&[quota]);
    l.twice(hook_stop(&l));
    let events = l.events();
    assert_eq!(events[2]["event"]["continues_turn_id"], "0");
    assert_eq!(events.last().unwrap()["event"]["inputs"], json!([]));
    check_replay(
        &mut l,
        json!({"message":"Quota exhausted","category":"429"}),
    );
}

#[tokio::test]
async fn agy_error_step_is_sufficient_without_a_timestamp() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("agy");
    let mut error = agy_error();
    error.as_object_mut().unwrap().remove("created_at");
    l.add(&[candidate_rows("agy")[0].clone(), error]);
    l.twice(hook_stop(&l));
    check_replay(
        &mut l,
        json!({"message":"Model unavailable","category":"503"}),
    );
}

#[test]
fn claude_confirmed_answer_survives_older_error_and_simultaneous_tool() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut answer = r[5].clone();
    answer["parentUuid"] = json!("input");
    answer["timestamp"] = json!("2026-01-01T00:00:04Z");
    let mut error = claude_error();
    error["parentUuid"] = json!("r3");
    l.add(&[r[0].clone(), answer, summary("r3")]);
    l.poll(Status::default(), false).unwrap();
    l.resume();
    let mut tool = r[2].clone();
    tool["timestamp"] = json!("2026-01-01T00:00:04Z");
    l.add(&[error, tool]);
    l.twice(idle(3));
    let events = l.events();
    assert_eq!(events[1]["event"]["final"], events[0]["source_id"]);
    assert!(events[1]["event"].get("error").is_none());
}

#[tokio::test]
async fn agy_error_stop_requires_a_step_after_the_input_and_a_current_timestamp() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for old_step in [false, true] {
        let mut l = Lab::new("agy");
        let mut input = candidate_rows("agy")[0].clone();
        input["step_index"] = json!(if old_step { 6 } else { 1 });
        if !old_step {
            input["created_at"] = json!("2026-01-01T00:00:03Z");
        }
        l.add(&[input]);
        l.twice(idle(1));
        l.resume();
        l.add(&[agy_error()]);
        l.twice(hook_stop(&l));
        assert!(l.events().is_empty());
    }
}

#[test]
fn agy_replayed_error_cannot_displace_a_later_planner_answer() {
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    let mut reply = r[4].clone();
    reply["step_index"] = json!(6);
    reply["created_at"] = json!("2026-01-01T00:00:04Z");
    l.add(&[r[0].clone(), reply, agy_error()]);
    l.twice(stopped("Choose?"));
    let events = l.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["event"]["final"], events[0]["source_id"]);
}

#[test]
fn codex_requires_matching_turn_and_rejects_a_backdated_diagnostic() {
    let mut l = Lab::new("codex");
    l.add(&codex());
    let mut first = codex_error("Stale", json!("network"));
    first["payload"]["completed_at"] = json!(0);
    l.add(&[first.clone()]);
    l.add(&crate::transcript::tests::start("two"));
    l.add(&[
        first,
        message("two", "second", "final_answer", "Done"),
        crate::transcript::tests::complete("two", "Done"),
    ]);
    seal_rollout(&mut l);
    l.twice(idle(1));
    let events = l.events();
    assert!(events[0]["event"].get("error").is_none());
    assert_eq!(events[2]["event"]["final"], events[1]["source_id"]);
}

#[test]
fn url_secrets_never_reach_the_checkpoint_or_committed_journal() {
    let mut l = Lab::new("codex");
    l.add(&codex());
    let text = r#"https://demo.invalid/api?access_token='DEMO' http://demo.invalid/api?filter=O'Neil&sig=EXAMPLE https://u:p'ass@demo.invalid/api?sig=EXAMPLE https://example.org:443/"PRIVATE" https://demo.invalid/(HIDDEN) https://demo.invalid/`SECRET` https://demo.invalid/%41BC，紧接文字"#;
    l.add(&[codex_error(text, json!("network"))]);
    seal_rollout(&mut l);
    l.poll(Status::default(), true).unwrap();
    let checkpoint = l.db.checkpoint(&l.log).unwrap().1;
    l.resume();
    l.twice(idle(1));
    let events = l.events();
    let expected="https://demo.invalid… http://demo.invalid… https://demo.invalid… https://example.org:443… https://demo.invalid… https://demo.invalid… https://demo.invalid…";
    for stored in [checkpoint.to_string(), json!(events).to_string()] {
        for secret in [
            "DEMO",
            "Neil",
            "EXAMPLE",
            "p'ass",
            "PRIVATE",
            "HIDDEN",
            "SECRET",
            "%41BC",
            "紧接文字",
        ] {
            assert!(!stored.contains(secret), "{secret}");
        }
    }
    assert_eq!(events[0]["event"]["error"]["message"], expected);
}

#[test]
fn claude_stop_cannot_revoke_confirmation_or_confirm_an_older_turn() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut old_stop = summary("r3");
    old_stop["timestamp"] = json!("2025-12-31T23:59:00Z");
    l.add(&[r[0].clone(), r[5].clone(), old_stop]);
    l.twice(idle(1));
    assert_eq!(l.events().len(), 1);
    let mut duplicate = summary("r3");
    duplicate["preventedContinuation"] = json!(true);
    l.add(&[summary("r3"), duplicate]);
    l.twice(idle(2));
    assert_eq!(l.events().len(), 2);
}

#[test]
fn codex_ignores_a_completion_logged_before_its_input() {
    let mut l = Lab::new("codex");
    l.add(&codex());
    let mut error = codex_error("stale", json!("network"));
    error["timestamp"] = json!("2025-12-31T23:59:59Z");
    l.add(&[error]);
    seal_rollout(&mut l);
    l.twice(idle(1));
    assert!(l.events()[0]["event"].get("error").is_none());
}

#[test]
fn a_late_error_cannot_erase_newer_text_waiting_for_stop() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        let mut l = Lab::new(cli);
        let rows = candidate_rows(cli);
        let mut reply = rows.last().unwrap().clone();
        let mut err = if cli == "claude" {
            claude_error()
        } else {
            agy_error()
        };
        if cli == "claude" {
            reply["parentUuid"] = json!("input");
            reply["timestamp"] = json!("2026-01-01T00:00:03Z");
            err["parentUuid"] = json!("r4");
        } else {
            reply["created_at"] = json!("2026-01-01T00:00:03Z");
        }
        l.add(&[rows[0].clone(), reply]);
        l.twice(idle(1));
        l.resume();
        l.add(&[err]);
        if cli == "claude" {
            l.add(&[summary("r4")]);
        }
        l.twice(stopped("Choose?"));
        let events = l.events();
        assert_eq!(events.len(), 2, "{cli}");
        assert_eq!(events[1]["event"]["final"], events[0]["source_id"], "{cli}");
    }
}

#[tokio::test]
async fn agy_confirmed_error_rejects_a_backdated_planner_response() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    l.add(&[r[0].clone(), agy_error()]);
    let proof = hook_stop(&l);
    l.poll(proof, false).unwrap();
    l.resume();
    let mut answer = r[4].clone();
    answer["step_index"] = json!(6);
    answer["created_at"] = json!("2026-01-01T00:00:01Z");
    l.add(&[answer]);
    l.twice(idle(3));
    check_replay(
        &mut l,
        json!({"message":"Model unavailable","category":"503"}),
    );
}

#[test]
fn claude_replayed_error_id_cannot_change_a_later_turn() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    l.add(&[r[0].clone(), claude_error()]);
    expect_quota(&mut l);
    let mut input = r[0].clone();
    input["uuid"] = json!("next");
    input["timestamp"] = json!("2026-01-01T00:00:04Z");
    let mut err = claude_error();
    err["timestamp"] = json!("2026-01-01T00:00:05Z");
    l.add(&[input, err]);
    l.twice(idle(2));
    assert!(l.lane.observed.is_none());
    assert_eq!(l.events().len(), 1);
}
