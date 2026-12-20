use super::*;
use serde_json::json;
use std::io::Cursor;

fn event(payload: Value) -> Value {
    json!({"timestamp":"2026-01-01T00:00:00Z","type":"event_msg","payload":payload})
}
fn item(turn: &str, body: Value) -> Value {
    event(
        json!({"type":"item_completed","thread_id":"main","turn_id":turn,"completed_at_ms":1100,"item":body}),
    )
}
fn message(turn: &str, id: &str, phase: &str, text: &str) -> Value {
    item(
        turn,
        json!({"type":"AgentMessage","id":id,"phase":phase,"content":[{"type":"Text","text":text}]}),
    )
}
fn start(turn: &str) -> Vec<Value> {
    vec![
        event(json!({"type":"task_started","turn_id":turn,"started_at":1})),
        item(
            turn,
            json!({"type":"UserMessage","id":format!("input-{turn}"),"content":[{"type":"text","text":"sample"}]}),
        ),
    ]
}
fn codex() -> Vec<Value> {
    let mut rows = vec![
        json!({"type":"session_meta","payload":{"id":"main","session_id":"main","source":"cli","thread_source":"user","originator":"codex-tui","cli_version":"0.177.4"}}),
    ];
    rows.extend(start("one"));
    rows
}
fn complete(turn: &str, text: &str) -> Value {
    event(json!({"type":"task_complete","turn_id":turn,"last_agent_message":text}))
}
fn lines(rows: &[Value]) -> String {
    rows.iter().map(|r| format!("{r}\n")).collect()
}
fn replay(cli: &str, rows: &[Value]) -> Reader {
    let mut r = Reader::new(cli, "main", 0);
    for _ in 0..2 {
        r.poll(Cursor::new(lines(rows)), false, false)
    }
    assert!(!json!(r.events).to_string().contains("private"));
    r
}
fn of(r: &Reader, kind: &str) -> Vec<Value> {
    r.events
        .iter()
        .filter(|x| x["type"] == kind)
        .cloned()
        .collect()
}

#[test]
fn long_wait_and_async_notice_before_stop() {
    let mut rows = codex();
    let mut notice = message("one", "b", "final_answer", "Choose?");
    notice["payload"]["item"]["delivery"] = json!("async");
    rows.extend([
        item(
            "one",
            json!({"type":"Reasoning","id":"r","raw_content":"private"}),
        ),
        json!({"type":"response_item","payload":{"text":"private"}}),
        message("one", "a", "commentary", "waiting"),
        notice,
        message("one", "c", "final_answer", "later"),
    ]);
    let mut r = replay("codex", &rows);
    let progress = of(&r, "reply");
    assert_eq!(progress.len(), 2);
    assert!(progress.iter().all(|e| e["phase"] == "progress"));
    assert!(of(&r, "turn.ended").is_empty() && of(&r, "opened").is_empty());
    rows.push(complete("one", "later"));
    r.poll(Cursor::new(lines(&rows)), true, false);
    assert!(of(&r, "turn.ended").is_empty());
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(of(&r, "reply")[2]["phase"], "final");
    assert_eq!(of(&r, "turn.ended").len(), 1);
}
#[test]
fn four_equal_messages_keep_distinct_ids_across_resume_and_adjacent_turn() {
    let mut rows = codex();
    for id in ["a", "b", "c"] {
        rows.push(message(
            "one",
            id,
            if id == "c" {
                "final_answer"
            } else {
                "commentary"
            },
            "Why?",
        ));
    }
    rows.push(complete("one", "Why?"));
    rows.extend(start("two"));
    rows.extend([
        message("two", "d", "final_answer", "Why?"),
        complete("two", "Why?"),
    ]);
    let r = replay("codex", &rows);
    assert_eq!(
        of(&r, "reply")
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
    assert_eq!(of(&r, "turn.ended").len(), 2);
}
#[test]
fn parallel_commands_preserve_failure_and_missing_start() {
    let mut rows = codex();
    for (id, start, end, code) in [
        ("a", Some(1), 7, 0),
        ("b", Some(2), 8, 0),
        ("c", None, 9, 1),
    ] {
        let mut e = item(
            "one",
            json!({"type":"CommandExecution","id":id,"status":if code==0{"completed"}else{"failed"},"exit_code":code,"command":"private","aggregated_output":"private"}),
        );
        e["payload"]["started_at_ms"] = json!(start);
        e["payload"]["completed_at_ms"] = json!(end);
        rows.push(e);
    }
    let tools = of(&replay("codex", &rows), "tool");
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[1]["started_at_ms"], 2);
    assert!(tools[2]["started_at_ms"].is_null());
    assert_eq!(tools[2]["result"], "failed");
}
#[test]
fn cancellation_at_screen_tool_or_question_and_exit_are_distinct() {
    for point in ["screen", "tool", "question"] {
        let mut rows = codex();
        if point == "tool" {
            rows.push(message("one", "a", "commentary", "waiting"));
        }
        if point == "question" {
            let mut q = message("one", "q", "final_answer", "Which?");
            q["payload"]["item"]["delivery"] = json!("async");
            rows.push(q);
        }
        rows.push(event(
            json!({"type":"turn_aborted","turn_id":"one","reason":"interrupted"}),
        ));
        let mut r = replay("codex", &rows);
        r.exit();
        assert_eq!(of(&r, "turn.ended")[0]["reason"], "cancelled");
        assert_eq!(of(&r, "reply").len(), usize::from(point != "screen"));
        assert!(of(&r, "exited").is_empty());
    }
}
#[test]
fn partial_line_version_and_child_do_not_publish() {
    let mut rows = codex();
    rows.push(message("one", "a", "commentary", "waiting"));
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(lines(&rows).trim_end()), false, false);
    assert!(of(&r, "reply").is_empty());
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(of(&r, "reply").len(), 1);
    for key in ["cli_version", "source", "id"] {
        let mut bad = rows.clone();
        bad[0]["payload"][key] = json!("other");
        let r = replay("codex", &bad);
        assert!(r.paused.is_some() && of(&r, "reply").is_empty());
    }
}

fn candidate_rows(cli: &str) -> Vec<Value> {
    let mut rows = vec![if cli == "claude" {
        json!({"type":"user","sessionId":"main","uuid":"input","isSidechain":false,"promptSource":"typed","message":{"role":"user","content":"sample"}})
    } else {
        json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","step_index":0,"content":"sample"})
    }];
    for i in 1..=4 {
        let text = if i == 4 { "Choose?" } else { "waiting" };
        if cli == "claude" {
            rows.push(json!({"type":"assistant","sessionId":"main","uuid":format!("r{i}"),"isSidechain":false,"apiBlockIndex":0,"message":{"id":format!("m{i}"),"role":"assistant","model":"sample","stop_reason":if i<3{"tool_use"}else{"end_turn"},"content":[{"type":"text","text":text}]}}));
            if i < 3 {
                rows.push(json!({"type":"assistant","sessionId":"main","uuid":format!("t{i}"),"isSidechain":false,"apiBlockIndex":1,"message":{"id":format!("m{i}"),"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":format!("call{i}"),"name":"AskUserQuestion","input":{"question":"private"}}]}}));
            }
        } else {
            rows.push(json!({"type":"PLANNER_RESPONSE","step_index":i,"source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:00Z","content":text,"thinking":"private","tool_calls":if i<3{json!([{"name":"ask_question","arguments":"private"}])}else{json!([])}}));
        }
    }
    rows
}
#[test]
fn same_shape_hidden_mixed_and_background_candidates_stay_private() {
    for cli in ["claude", "agy"] {
        let mut rows = candidate_rows(cli);
        let mut r = Reader::new(cli, "main", 0);
        r.poll(Cursor::new(lines(&rows)), false, true);
        assert_eq!(r.candidates, 4, "{cli}");
        assert_eq!(r.paused, Some("visibility_unverified"));
        assert!(r.events.is_empty());
        if cli == "agy" {
            rows[0]["type"] = json!("SYSTEM_MESSAGE");
        } else {
            for row in &mut rows {
                row["isSidechain"] = json!(true);
            }
        }
        assert_eq!(replay(cli, &rows).candidates, 0);
    }
}
#[test]
fn capability_method_is_read_only_and_decodable() {
    serde_json::from_value::<crate::api::schema::Request>(
        json!({"id":"test","method":"agent.events.info","params":{}}),
    )
    .unwrap();
}

// First observations per marker within each experiment in UTC (screen, complete
// line, reply hook, legacy read). Screens may still show the prior turn.
// Tool tuples are hook call id, phase, explicit failure, receive time.
// Exit tuples are log time, code and signal, never inferred from pane.exited.
#[test]
fn seven_experiments_per_cli() {
    let samples: Value = serde_json::from_str(include_str!("observations.json")).unwrap();
    for cli in ["claude", "agy", "codex"] {
        let sample = &samples[cli];
        for stage in [
            "first",
            "wait",
            "repeat",
            "adjacent",
            "parallel",
            "plain",
            "structured",
            "cancel_progress",
            "cancel_tool",
            if cli == "codex" {
                "enabled_question"
            } else {
                "cancel_question"
            },
        ] {
            assert!(
                !sample[stage]["records"].as_array().unwrap().is_empty(),
                "{cli} {stage}"
            );
        }
        let waiting = &sample["wait"]["LABWAITING"];
        assert!(
            waiting[0].as_str() < waiting[1].as_str()
                && waiting[1].as_str() < sample["wait"]["LABFINISHED"][2].as_str()
        );
        assert!(waiting[2].is_null() && waiting[3].is_null());
        let tools = sample["parallel"]["tools"].as_array().unwrap();
        assert_eq!(
            tools.iter().filter(|t| t[1] == "start").count(),
            if cli == "agy" { 0 } else { 3 }
        );
        assert_eq!(tools.iter().any(|t| t[2] == true), cli == "claude");
        let exits = sample["exits"].as_array().unwrap();
        assert!(exits.iter().any(|e| e[1] == 0) && exits.iter().any(|e| e[2] == "Killed"));
        for _ in exits {
            let mut r = if cli == "codex" {
                replay(cli, &codex())
            } else {
                replay(cli, &candidate_rows(cli))
            };
            r.exit();
            r.exit();
            assert_eq!(of(&r, "exited").len(), 1, "{cli}");
            assert!(of(&r, "turn.ended").is_empty());
        }
    }
}
#[test]
fn cancelled_step_or_quoted_interrupt_cannot_end_a_turn() {
    for cli in ["claude", "agy"] {
        for point in ["progress", "tool", "question"] {
            let mut rows = candidate_rows(cli);
            if cli == "agy" {
                rows.push(json!({"type":if point=="progress"{"PLANNER_RESPONSE"}else{"GENERIC"},"step_index":5,"status":"CANCELED","source":"MODEL","content":"private"}));
                if point == "question" {
                    rows.push(json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":6,"status":"DONE","content":"continuing"}));
                }
            } else {
                rows.push(json!({"type":"user","isSidechain":false,"sessionId":"main","uuid":"quote","promptSource":"typed","message":{"role":"user","content":"[Request interrupted by user]"}}));
            }
            let r = replay(cli, &rows);
            assert_eq!(
                r.candidates,
                if cli == "agy" && point == "question" {
                    5
                } else {
                    4
                }
            );
            assert!(r.events.is_empty());
        }
    }
}

#[test]
fn resume_skips_old_turn_and_tracks_joined_input_positions() {
    let mut rows = codex();
    rows.extend([
        message("one", "a", "final_answer", "private"),
        complete("one", "private"),
    ]);
    let mut second = start("two");
    second[0]["payload"]["started_at"] = json!(2);
    rows.extend(second);
    rows.extend([
        message("two", "a", "commentary", "waiting"),
        item("two", json!({"type":"UserMessage","id":"joined"})),
        message("two", "b", "final_answer", "done"),
        complete("two", "done"),
    ]);
    let mut r = Reader::new("codex", "main", 2);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 3);
    assert_eq!(r.events[0]["inputs"], json!(["input-two"]));
    assert_eq!(r.events[1]["inputs"], json!(["input-two", "joined"]));
    assert_eq!(r.events[2]["inputs"], r.events[1]["inputs"]);
    assert!(r.events[0]["offset"].as_u64() < r.events[1]["offset"].as_u64());
    assert!(!json!(r.events).to_string().contains("private"));
}

#[test]
fn a_late_command_after_cancel_never_reopens_the_turn() {
    let mut rows = codex();
    rows.extend([
        message("one", "a", "final_answer", "private"),
        event(json!({"type":"turn_aborted","turn_id":"one"})),
    ]);
    let mut r = replay("codex", &rows);
    rows.extend(start("two"));
    rows.push(item(
        "one",
        json!({"type":"CommandExecution","id":"cmd","status":"unknown"}),
    ));
    rows.push(event(
        json!({"type":"task_complete","turn_id":"two","last_agent_message":null}),
    ));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 3);
    assert_eq!(r.events[0]["reason"], "cancelled");
    assert_eq!(r.events[1]["turn_id"], "one");
    assert_eq!(r.events[1]["result"], "unknown");
    assert_eq!(r.events[2]["reason"], "completed");
    assert!(of(&r, "reply").is_empty());
}

#[test]
fn mismatch_truncation_and_missing_location_pause_without_inventing_a_final() {
    let mut rows = codex();
    rows.push(message("one", "a", "final_answer", "private"));
    rows.push(complete("one", "other"));
    assert_eq!(replay("codex", &rows).paused, Some("final_mismatch"));
    let mut r = replay("codex", &codex());
    r.poll(Cursor::new(""), false, false);
    assert_eq!(r.paused, Some("file_truncated"));
    let mut rows = candidate_rows("claude");
    rows[1]["apiBlockIndex"] = Value::Null;
    assert_eq!(replay("claude", &rows).paused, Some("missing_block_index"));
}

#[test]
fn check_full_text_before_truncating_unicode_and_wait_for_newline() {
    let text = "界".repeat(25_000);
    let mut rows = codex();
    rows.extend([
        message("one", "a", "final_answer", &text),
        complete("one", &text),
    ]);
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(lines(&rows).trim_end()), false, false);
    assert!(r.events.is_empty());
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events[0]["truncated"], true);
    assert_eq!(r.events[0]["text"].as_str().unwrap().len(), 65535);
    assert_eq!(r.events[1]["type"], "turn.ended");
}

#[test]
fn paused_formats_track_phase_evidence_without_disclosing_text() {
    let mut rows = candidate_rows("claude");
    rows.push(json!({"type":"system","uuid":"stop","isSidechain":false,"sessionId":"main","subtype":"stop_hook_summary","preventedContinuation":false}));
    let claude = replay("claude", &rows);
    assert_eq!(claude.evidence.progress, 2);
    assert!(claude.evidence.stop_seen);
    assert!(claude.events.is_empty());
    let mut agy = Reader::new("agy", "main", 0);
    agy.poll(Cursor::new(lines(&candidate_rows("agy"))), false, true);
    assert_eq!(agy.evidence.progress, 4);
    assert!(agy.events.is_empty());
}

#[test]
fn rechecked_block_without_a_waiter_is_stuck_once_and_never_answerable() {
    let mut r = replay("codex", &codex());
    r.confirm_blocked(true);
    r.confirm_blocked(true);
    assert_eq!(of(&r, "stuck").len(), 1);
    assert!(of(&r, "opened").is_empty());
    r.confirm_blocked(false);
    r.confirm_blocked(true);
    assert_eq!(of(&r, "stuck").len(), 2);
}

// Interactive Claude Code 2.1.352 suppressed the standalone placeholder even
// before a tool call. A one-character change rendered at the same block index.
// Stop summaries had identical continuation and output flags in both cases.
#[test]
fn claude_stop_and_tool_order_do_not_prove_display() {
    for body in ["(no content)", "(go content)"] {
        let mut rows = candidate_rows("claude");
        rows.truncate(3);
        rows[1]["message"]["content"][0]["text"] = json!(body);
        let mut reader = replay("claude", &rows);
        assert_eq!(reader.evidence.progress, 1);
        assert!(reader.events.is_empty());

        rows.push(json!({
            "type":"assistant", "sessionId":"main", "uuid":"final",
            "isSidechain":false, "apiBlockIndex":0,
            "message":{"id":"last","role":"assistant","model":"sample","stop_reason":"end_turn",
                       "content":[{"type":"text","text":body}]}
        }));
        rows.push(json!({
            "type":"system","sessionId":"main","isSidechain":false,"subtype":"stop_hook_summary",
            "hasOutput":false,"preventedContinuation":false
        }));
        reader.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(reader.candidates, 2);
        assert!(reader.evidence.stop_seen);
        assert_eq!(reader.paused, Some("visibility_unverified"));
        assert!(reader.events.is_empty());
    }
}

#[test]
fn claude_interrupted_stream_is_not_a_complete_block() {
    let mut rows = candidate_rows("claude");
    rows.truncate(2);
    rows[1]["isAbortedMidStream"] = json!(true);
    rows[1]["message"]["stop_reason"] = Value::Null;
    let reader = replay("claude", &rows);
    assert_eq!(reader.candidates, 0);
    assert!(reader.events.is_empty());
}

// agy 1.6.1 rendered the plain line and omitted the entire reference
// definition, including with a tool call. Both survive in transcript.jsonl.
#[test]
fn agy_done_does_not_prove_display_with_or_without_background_work() {
    for body in [
        "[ref]: https://example.invalid/sample",
        "ref: https://example.invalid/sample",
    ] {
        let mut rows = candidate_rows("agy");
        rows.truncate(2);
        rows[1]["content"] = json!(body);
        let mut reader = replay("agy", &rows);
        assert_eq!(reader.evidence.progress, 1);
        assert!(reader.events.is_empty());
        rows.extend([
            json!({"step_index":2,"type":"GENERIC","source":"MODEL","status":"RUNNING","content":"private"}),
            json!({"step_index":3,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":body}),
        ]);
        reader.poll(Cursor::new(lines(&rows)), false, true);
        assert_eq!(reader.evidence.progress, 2);
        rows.extend([
            json!({"step_index":4,"type":"SYSTEM_MESSAGE","source":"SYSTEM","status":"DONE","content":"private"}),
            json!({"step_index":5,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":body}),
            json!({"step_index":6,"type":"PLANNER_RESPONSE","source":"MODEL","status":"CANCELED","content":"partial"}),
        ]);
        reader.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(reader.candidates, 3);
        assert_eq!(reader.paused, Some("visibility_unverified"));
        assert!(reader.events.is_empty());
    }
}

#[test]
fn claude_background_text_hook_and_compaction_are_not_main_replies() {
    let mut rows = candidate_rows("claude");
    rows.truncate(2);
    rows[1]["isSidechain"] = json!(true);
    rows.extend([
        json!({"type":"attachment","sessionId":"main","isSidechain":false,
               "attachment":{"type":"hook_success","hookEvent":"UserPromptSubmit","content":"private"}}),
        json!({"type":"system","sessionId":"main","isSidechain":false,"subtype":"compact_boundary"}),
        json!({"type":"user","sessionId":"main","isSidechain":false,"isCompactSummary":true,
               "message":{"role":"user","content":"private"}}),
    ]);
    let reader = replay("claude", &rows);
    assert_eq!(reader.candidates, 0);
    assert_eq!(reader.paused, Some("visibility_unverified"));
    assert!(reader.events.is_empty());
}
