use super::*;
use crate::transcript::tests::{codex, message};

fn codex_error(text: &str, category: Value) -> Value {
    json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"one",
        "last_agent_message":null,"error":{"message":text,"codex_error_info":category}}})
}

fn claude_error() -> Value {
    json!({"type":"assistant","uuid":"failed","isSidechain":false,"sessionId":"main",
        "entrypoint":"cli","madeBy":"model","isApiErrorMessage":true,"error":"rate_limit",
        "timestamp":"2026-01-01T00:00:02Z","message":{"type":"message","role":"assistant",
        "id":"m","model":"<synthetic>","stop_reason":"stop_sequence",
        "content":[{"type":"text","text":"Quota exhausted"}]}})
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
    let prefix = "Authorization: Bearer private, token=private https://u:private@example.org ";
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
    assert_eq!(text.chars().count(), 500);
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
fn claude_exhausted_retries_need_a_linked_stop_and_survive_restart() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut partial = r[5].clone();
    partial["message"]["stop_reason"] = Value::Null;
    l.add(&[
        r[0].clone(),
        partial,
        json!({"type":"system","subtype":"api_error","retryAttempt":3,"retryInMs":500}),
        claude_error(),
        summary("wrong"),
    ]);
    l.twice(idle(1));
    assert!(l.events().is_empty());
    l.resume();
    l.add(&[summary("failed")]);
    l.twice(idle(2));
    check_replay(
        &mut l,
        json!({"message":"Quota exhausted","category":"rate_limit"}),
    );
}

#[test]
fn agy_unavailable_model_needs_a_matching_fresh_stop_after_restart() {
    let mut l = Lab::new("agy");
    l.add(&candidate_rows("agy")[..1]);
    l.add(&[agy_error()]);
    l.twice(idle(1));
    l.twice(stopped("unrelated"));
    assert!(l.events().is_empty());
    l.resume();
    l.twice(stopped("Model unavailable"));
    check_replay(
        &mut l,
        json!({"message":"Model unavailable","category":"503"}),
    );
}

#[test]
fn agy_model_error_requires_a_stop_even_after_progress() {
    for kind in ["GENERIC", "PLANNER_RESPONSE"] {
        let mut l = Lab::new("agy");
        l.add(&candidate_rows("agy")[..2]);
        l.add(&[
            json!({"type":kind,"source":"MODEL","status":"ERROR","step_index":2,
            "error":"Retries exhausted","created_at":"2026-01-01T00:00:01Z"}),
        ]);
        l.twice(idle(1));
        assert_eq!(l.events().len(), 1);
        l.twice(stopped("Retries exhausted"));
        check_replay(
            &mut l,
            json!({"message":"Retries exhausted","category":"unknown"}),
        );
    }
}

#[test]
fn retry_success_and_unconfirmed_input_never_publish_an_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        for recovered in [true, false] {
            let mut l = Lab::new(cli);
            let rows = candidate_rows(cli);
            let error = if cli == "claude" {
                claude_error()
            } else {
                agy_error()
            };
            l.add(&[rows[0].clone(), error]);
            l.twice(idle(1));
            assert!(l.events().is_empty());
            l.resume();
            if recovered {
                let mut reply = rows.last().unwrap().clone();
                if cli == "agy" {
                    reply["step_index"] = json!(6);
                }
                l.add(&[reply]);
                if cli == "claude" {
                    l.add(&[summary("r4")]);
                }
            } else {
                let mut next = rows[0].clone();
                next["uuid"] = json!("next");
                next["step_index"] = json!(6);
                l.add(&[next]);
            }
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
}

#[test]
fn a_reparsed_codex_completion_keeps_its_pre_upgrade_receipt() {
    let mut l = Lab::new("codex");
    let mut end = json!({"type":"turn.ended","reason":"completed","evidence":"task_complete","inputs":["one"],"turn_id":"one","final":null});
    let key = crate::transcript::source_id("codex", "main", &end);
    let mut append = |event: &Value| l.db.append(&l.log, &Fact::new(key.clone(), event.clone()));
    assert_eq!(append(&end), Ok(1));
    end["error"] = json!({"message":"Request refused","category":"denied"});
    assert_eq!(append(&end), Ok(1));
    end["inputs"] = json!(["other"]);
    assert_eq!(append(&end), Err(Failure("source_conflict")));
    assert!(l.events()[0]["event"].get("error").is_none());
}

#[test]
fn claude_does_not_publish_metadata_or_a_prevented_or_retried_error() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for mode in [
        "retry",
        "prevented",
        "isMeta",
        "isAbortedMidStream",
        "isCompactSummary",
        "isSidechain",
    ] {
        let mut l = Lab::new("claude");
        let mut error = claude_error();
        let mut stop = summary("failed");
        match mode {
            "prevented" => stop["preventedContinuation"] = json!(true),
            "retry" => (),
            flag => error[flag] = json!(true),
        }
        l.add(&[candidate_rows("claude")[0].clone(), error]);
        if mode == "retry" {
            l.add(&[
                json!({"type":"system","subtype":"api_error","sessionId":"main","isSidechain":false,
                "retryInMs":500,"retryAttempt":1}),
            ]);
        }
        l.add(&[stop]);
        l.twice(idle(1));
        assert!(l.events().is_empty(), "{mode}");
    }
}

#[test]
fn agy_never_settles_an_error_on_a_stale_or_background_stop() {
    let mut l = Lab::new("agy");
    l.add(&[candidate_rows("agy")[0].clone(), agy_error()]);
    let mut stale = stopped("Model unavailable");
    stale.agy.stop.as_mut().unwrap().0 = 1;
    l.twice(stale);
    let mut background = idle(2);
    background.agy.background = Some(1_800_000_000_000_000_000);
    l.twice(background);
    assert!(l.events().is_empty());
}

#[test]
fn a_rewound_claude_error_preserves_a_pre_upgrade_unconfirmed_end() {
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
    assert_eq!(append(&end), Ok(1));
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
    l.add(&[summary("failed")]);
    l.twice(idle(2));
    let events = l.events();
    assert!(!events[0].to_string().contains("private"));
    assert!(events[0]["event"]["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Denied"));
}
