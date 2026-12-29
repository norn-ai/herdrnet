use super::*;
use serde_json::json;
use std::io::Cursor;

pub(super) fn event(payload: Value) -> Value {
    json!({"timestamp":"2026-01-01T00:00:00Z","type":"event_msg","payload":payload})
}
pub(super) fn item(turn: &str, body: Value) -> Value {
    event(
        json!({"type":"item_completed","thread_id":"main","turn_id":turn,"completed_at_ms":1100,"item":body}),
    )
}
pub(crate) fn message(turn: &str, id: &str, phase: &str, text: &str) -> Value {
    item(
        turn,
        json!({"type":"AgentMessage","id":id,"phase":phase,"content":[{"type":"Text","text":text}]}),
    )
}
pub(crate) fn start(turn: &str) -> Vec<Value> {
    vec![
        event(json!({"type":"task_started","turn_id":turn,"started_at":1})),
        item(
            turn,
            json!({"type":"UserMessage","id":format!("input-{turn}"),"content":[{"type":"text","text":"sample"}]}),
        ),
    ]
}
pub(crate) fn codex() -> Vec<Value> {
    let mut rows = vec![
        json!({"type":"session_meta","payload":{"id":"main","session_id":"main","source":"cli","thread_source":"user","originator":"codex-tui","cli_version":"0.177.4"}}),
    ];
    rows.extend(start("one"));
    rows
}
pub(crate) fn complete(turn: &str, text: &str) -> Value {
    event(json!({"type":"task_complete","turn_id":turn,"last_agent_message":text}))
}
pub(crate) fn lines(rows: &[Value]) -> String {
    rows.iter().map(|r| format!("{r}\n")).collect()
}
pub(super) fn replay(cli: &str, rows: &[Value]) -> Reader {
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
    assert_eq!(r.events.len(), 2);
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
            json!({"type":"CommandExecution","id":id,"status":if code==0{"completed"}else{"failed"},"exit_code":code,"command":"  cargo\n  test  ","aggregated_output":"private"}),
        );
        e["payload"]["started_at_ms"] = json!(start);
        e["payload"]["completed_at_ms"] = json!(end);
        rows.push(e);
    }
    let tools = of(&replay("codex", &rows), "tool");
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[1]["title"], "cargo test");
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
        r.exit(None);
        assert_eq!(of(&r, "turn.ended")[0]["reason"], "cancelled");
        assert_eq!(of(&r, "turn.ended")[0]["evidence"], "turn_aborted");
        assert_eq!(of(&r, "turn.ended")[0].get("final"), Some(&Value::Null));
        assert_eq!(of(&r, "reply").len(), usize::from(point != "screen"));
        assert_eq!(of(&r, "exited").len(), 1);
    }
}
#[test]
fn partial_line_wrong_thread_and_child_do_not_publish() {
    let mut rows = codex();
    rows.push(message("one", "a", "commentary", "waiting"));
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(lines(&rows).trim_end()), false, false);
    assert!(of(&r, "reply").is_empty());
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(of(&r, "reply").len(), 1);
    for key in ["thread_source", "source", "id"] {
        let mut bad = rows.clone();
        bad[0]["payload"][key] = json!("other");
        let r = replay("codex", &bad);
        assert!(r.paused.is_some() && of(&r, "reply").is_empty());
    }
}

pub(crate) fn candidate_rows(cli: &str) -> Vec<Value> {
    let mut rows = vec![if cli == "claude" {
        json!({"type":"user","sessionId":"main","uuid":"input","isSidechain":false,"promptSource":"typed","message":{"role":"user","content":"sample"}})
    } else {
        json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","step_index":0,"content":"sample","created_at":"2026-01-01T00:00:00Z"})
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
    if cli == "claude" {
        for row in &mut rows {
            row["timestamp"] = json!("2026-01-01T00:00:00.123Z");
            row["version"] = json!("2.1.352");
            row["entrypoint"] = json!("cli");
            if row["type"] == "assistant" {
                row["madeBy"] = json!("model");
                row["message"]["type"] = json!("message");
                row["message"]["model"] = json!("sample");
            }
        }
    }
    rows
}
#[test]
fn mixed_and_background_replies_publish_only_public_text() {
    for cli in ["claude", "agy"] {
        let mut rows = candidate_rows(cli);
        let mut r = Reader::new(cli, "main", 0);
        r.poll(Cursor::new(lines(&rows)), false, true);
        assert_eq!(r.events.len(), 4, "{cli}");
        assert_eq!(r.paused, None);
        assert_eq!(r.events[3]["text"], "Choose?");
        assert!(r
            .events
            .iter()
            .all(|e| e["phase"] == "progress" && e["source_at_ms"].is_number()));
        assert!(!json!(r.events).to_string().contains("private"));
        if cli == "agy" {
            rows[0]["type"] = json!("SYSTEM_MESSAGE");
        } else {
            for row in &mut rows {
                row["isSidechain"] = json!(true);
            }
        }
        assert!(replay(cli, &rows).events.is_empty());
    }
}
#[test]
fn capability_method_is_read_only_and_decodable() {
    for (method, params) in [
        ("agent.events.info", json!({})),
        ("agent.events.read", json!({"target":"w1:p1"})),
    ] {
        let request = serde_json::from_value::<crate::api::schema::Request>(
            json!({"id":"test","method":method,"params":params}),
        )
        .unwrap();
        assert!(!crate::api::request_changes_ui(&request));
    }
}

// Reconstruct the recorded order with synthetic public messages and private
// tool/reasoning data. The observations themselves contain no message bodies.
#[test]
fn replay_observed_record_orders_through_each_reader() {
    let samples: Value = serde_json::from_str(include_str!("observations.json")).unwrap();
    for cli in ["claude", "agy", "codex"] {
        for (stage, sample) in samples[cli].as_object().unwrap() {
            if stage == "exits" {
                continue;
            }
            let mut rows = if cli == "codex" {
                codex()
            } else {
                vec![candidate_rows(cli)[0].clone()]
            };
            let mut replies = 0;
            let mut tools = 0;
            let mut ended = None;
            let records = sample["records"].as_array().unwrap();
            for (i, record) in records.iter().enumerate() {
                let id = format!("event-{i}");
                match record.as_str().unwrap() {
                    "AgentMessage" => {
                        let phase = if records.get(i + 1) == Some(&json!("task_complete")) {
                            "final_answer"
                        } else {
                            "commentary"
                        };
                        rows.push(message("one", &id, phase, stage));
                        replies += 1;
                    }
                    "Reasoning" => rows.push(item(
                        "one",
                        json!({"type":"Reasoning","id":id,"text":"private"}),
                    )),
                    "CommandExecution" => {
                        rows.push(item(
                            "one",
                            json!({"type":"CommandExecution","id":id,"command":"date","aggregated_output":"private"}),
                        ));
                        tools += 1;
                    }
                    "task_complete" => {
                        rows.push(complete("one", stage));
                        ended = Some("completed");
                    }
                    "turn_aborted" => {
                        rows.push(event(json!({"type":"turn_aborted","turn_id":"one"})));
                        ended = Some("cancelled");
                    }
                    "assistant" => {
                        let mut row = candidate_rows(cli).pop().unwrap();
                        row["uuid"] = json!(id);
                        row["message"]["id"] = json!(id);
                        row["message"]["content"][0]["text"] = json!(stage);
                        rows.push(row);
                        replies += 1;
                    }
                    "PLANNER_RESPONSE" => {
                        let mut row = candidate_rows(cli).pop().unwrap();
                        row["step_index"] = json!(i);
                        row["content"] = json!(stage);
                        rows.push(row);
                        replies += 1;
                    }
                    "task_started" | "UserMessage" | "USER_INPUT" | "user" => {}
                    kind => rows.push(json!({"type":kind,"text":"private"})),
                }
            }
            let mut r = replay(cli, &rows);
            assert_eq!(r.paused, None, "{cli} {stage}");
            assert_eq!(of(&r, "reply").len(), replies, "{cli} {stage}");
            assert!(of(&r, "reply").iter().all(|e| e["text"] == *stage));
            assert_eq!(of(&r, "tool").len(), tools);
            assert_eq!(of(&r, "turn.ended").len(), usize::from(ended.is_some()));
            if let Some(reason) = ended {
                assert_eq!(of(&r, "turn.ended")[0]["reason"], reason);
            }
            r.exit(None);
            r.exit(None);
            assert_eq!(of(&r, "exited").len(), 1);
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
                let mut quote = rows[0].clone();
                quote["uuid"] = json!("quote");
                quote["message"]["content"] = json!("[Request interrupted by user]");
                rows.push(quote);
            }
            let r = replay(cli, &rows);
            assert_eq!(
                of(&r, "reply").len(),
                if cli == "agy" && point == "question" {
                    5
                } else {
                    4
                }
            );
            assert!(of(&r, "turn.ended").is_empty());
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
        message("one", "a", "final_answer", "visible"),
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
    assert_eq!(r.events.len(), 4);
    assert_eq!(r.events[0]["phase"], "progress");
    assert_eq!(r.events[0]["text"], "visible");
    assert_eq!(r.events[1]["reason"], "cancelled");
    assert_eq!(r.events[2]["turn_id"], "one");
    assert_eq!(r.events[2]["result"], "unknown");
    assert_eq!(r.events[3]["reason"], "completed");
    assert_eq!(of(&r, "reply").len(), 1);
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
fn stop_and_background_evidence_never_settle_progress() {
    let mut rows = candidate_rows("claude");
    rows.push(json!({"type":"system","uuid":"stop","isSidechain":false,"sessionId":"main","subtype":"stop_hook_summary","preventedContinuation":false}));
    let claude = replay("claude", &rows);
    assert_eq!(claude.events.len(), 4);
    assert!(claude.events.iter().all(|e| e["phase"] == "progress"));
    let mut agy = Reader::new("agy", "main", 0);
    agy.poll(Cursor::new(lines(&candidate_rows("agy"))), false, true);
    assert_eq!(agy.events.len(), 4);
    assert!(agy.events.iter().all(|e| e["phase"] == "progress"));
}

#[test]
fn rechecked_block_without_a_waiter_is_stuck_once_and_never_answerable() {
    let mut r = replay("codex", &codex());
    r.confirm_blocked(true);
    r.confirm_blocked(true);
    assert_eq!(of(&r, "stuck").len(), 1);
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["source"], "terminal");
    r.confirm_blocked(false);
    r.confirm_blocked(true);
    assert_eq!(of(&r, "stuck").len(), 2);
}

// Interactive Claude Code 2.1.352 suppressed the standalone placeholder even
// before a tool call. A one-character change rendered at the same block index.
// Stop summaries had identical continuation and output flags in both cases.
#[test]
fn claude_only_suppresses_the_exact_placeholder() {
    for body in ["(no content)", "(go content)", "(no content)\n\nvisible"] {
        let mut rows = candidate_rows("claude");
        let mut last = rows.pop().unwrap();
        rows.truncate(3);
        rows[1]["message"]["content"][0]["text"] = json!(body);
        let mut reader = replay("claude", &rows);
        let expected = usize::from(body != "(no content)");
        assert_eq!(reader.events.len(), expected);
        last["message"]["content"][0]["text"] = json!(body);
        rows.push(last);
        rows.push(json!({
            "type":"system","sessionId":"main","isSidechain":false,"subtype":"stop_hook_summary",
            "hasOutput":false,"preventedContinuation":false
        }));
        reader.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(reader.events.len(), expected * 2);
        assert!(reader
            .events
            .iter()
            .all(|e| e["phase"] == "progress" && e["text"] == body));
    }
}

#[test]
fn claude_interrupted_stream_is_not_a_complete_block() {
    let mut rows = candidate_rows("claude");
    rows.truncate(2);
    rows[1]["isAbortedMidStream"] = json!(true);
    rows[1]["message"]["stop_reason"] = Value::Null;
    let reader = replay("claude", &rows);
    assert!(reader.events.is_empty());
}

// agy 1.6.1 rendered the plain line and omitted the entire reference
// definition, including with a tool call. Both survive in transcript.jsonl.
#[test]
fn agy_markdown_is_public_with_or_without_background_work() {
    for body in [
        "[ref]: https://example.invalid/sample",
        "ref: https://example.invalid/sample",
    ] {
        let mut rows = candidate_rows("agy");
        rows.truncate(2);
        rows[1]["content"] = json!(body);
        let mut reader = replay("agy", &rows);
        assert_eq!(reader.events.len(), 1);
        rows.extend([
            json!({"step_index":2,"type":"GENERIC","source":"MODEL","status":"RUNNING","content":"private"}),
            json!({"step_index":3,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":body}),
        ]);
        reader.poll(Cursor::new(lines(&rows)), false, true);
        assert_eq!(reader.events.len(), 2);
        rows.extend([
            json!({"step_index":4,"type":"SYSTEM_MESSAGE","source":"SYSTEM","status":"DONE","content":"private"}),
            json!({"step_index":5,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":body}),
            json!({"step_index":6,"type":"PLANNER_RESPONSE","source":"MODEL","status":"CANCELED","content":"partial"}),
        ]);
        reader.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(reader.events.len(), 3);
        assert_eq!(reader.paused, None);
        assert!(reader
            .events
            .iter()
            .all(|e| e["phase"] == "progress" && e["text"] == body));
        assert!(!json!(reader.events).to_string().contains("private"));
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
    assert_eq!(reader.paused, None);
    assert!(reader.events.is_empty());
}

#[test]
fn progress_excludes_old_turns_and_replays_but_retains_equal_bodies() {
    for cli in ["claude", "agy"] {
        let mut rows = candidate_rows(cli);
        let mut next = rows[0].clone();
        let mut reply = rows.last().unwrap().clone();
        let timestamp = if cli == "claude" {
            next["uuid"] = json!("new");
            reply["uuid"] = json!("answer");
            "timestamp"
        } else {
            next["step_index"] = json!(5);
            reply["step_index"] = json!(6);
            "created_at"
        };
        next[timestamp] = json!("2026-01-01T00:00:02Z");
        reply[timestamp] = json!("2026-01-01T00:00:03Z");
        let mut r = Reader::new(cli, "main", 1767225601);
        rows.extend([next, reply.clone(), reply.clone()]);
        r.poll(Cursor::new(lines(&rows)), true, true);
        assert_eq!(r.events.len(), 1);
        let e = &r.events[0];
        assert_eq!(e["inputs"], json!([e["turn_id"]]));
        assert_eq!(e["turn_id"], if cli == "claude" { "new" } else { "5" });
        assert_eq!(e["source_at_ms"], 1767225603000u64);
        assert_eq!(e["offset"], lines(&rows[..rows.len() - 2]).len());
        if cli == "claude" {
            reply["apiBlockIndex"] = json!(1);
        } else {
            reply["step_index"] = json!(7);
        }
        rows.push(reply);
        r.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(r.events.len(), 2);
        assert_eq!(r.events[0]["text"], r.events[1]["text"]);
    }
}

#[test]
fn claude_waits_for_matching_tool_and_rejects_unclassified_blocks() {
    let mut rows = candidate_rows("claude");
    rows.truncate(3);
    let mut r = replay("claude", &rows[..2]);
    assert!(r.events.is_empty());
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["id"], "r1");
    assert_eq!(r.events[0]["apiBlockIndex"], 0);
    assert_eq!(r.events[0]["message_id"], "m1");
    for (key, value) in [
        ("entrypoint", json!("sdk")),
        ("isAbortedMidStream", json!(true)),
        ("isMeta", json!(true)),
        ("isApiErrorMessage", json!(true)),
        ("madeBy", json!("other")),
        ("isSidechain", Value::Null),
        ("sessionId", json!("elsewhere")),
    ] {
        let mut bad = rows.clone();
        bad[1][key] = value;
        assert!(replay("claude", &bad).events.is_empty(), "{key}");
    }
    for (key, value) in [
        ("model", json!("<synthetic>")),
        ("stop_reason", Value::Null),
        ("content", json!([{"type":"thinking","text":"private"}])),
        (
            "content",
            json!([{"type":"text","text":"private"},{"type":"tool_use"}]),
        ),
    ] {
        let mut bad = rows.clone();
        bad[1]["message"][key] = value;
        assert!(replay("claude", &bad).events.is_empty(), "{key}");
    }
    let mut interrupted = rows.clone();
    interrupted.insert(
        2,
        json!({"type":"user","isSidechain":false,"sessionId":"main","message":{"role":"user"},"interruptedMessageId":"m1"}),
    );
    assert!(replay("claude", &interrupted).events.is_empty());
    rows[2]["message"]["id"] = json!("another");
    assert!(replay("claude", &rows).events.is_empty());
}

#[test]
fn agy_only_completed_model_content_survives() {
    let rows = candidate_rows("agy");
    for (key, value) in [
        ("status", json!("RUNNING")),
        ("status", json!("CANCELED")),
        ("source", json!("SYSTEM")),
        ("type", json!("ERROR_MESSAGE")),
        ("step_index", Value::Null),
        ("content", Value::Null),
    ] {
        let mut bad = rows[..2].to_vec();
        bad[1][key] = value;
        assert!(replay("agy", &bad).events.is_empty(), "{key}");
    }
}

#[test]
fn progress_waits_for_newline_and_truncates_only_on_character_boundaries() {
    for cli in ["claude", "agy"] {
        let mut rows = candidate_rows(cli);
        let text = "界".repeat(25_000);
        let mut last = rows.pop().unwrap();
        if cli == "claude" {
            last["message"]["content"][0]["text"] = json!(text);
        } else {
            last["content"] = json!(text);
        }
        let data = lines(&[rows.remove(0), last]);
        let mut r = Reader::new(cli, "main", 0);
        r.poll(Cursor::new(data.trim_end()), false, false);
        assert!(r.events.is_empty());
        r.poll(Cursor::new(data), false, false);
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.events[0]["truncated"], true);
        assert_eq!(r.events[0]["text"].as_str().unwrap().len(), 65535);
    }
}

#[test]
fn null_completion_summary_uses_only_the_same_turn_completed_item() {
    for text in ["", "answer"] {
        let mut rows = codex();
        rows.extend([
            message("one", "a", "final_answer", text),
            event(json!({"type":"task_complete","turn_id":"one","last_agent_message":null})),
        ]);
        let reader = replay("codex", &rows);
        assert_eq!(reader.paused, None);
        assert_eq!(reader.issues.count, 0);
        assert_eq!(of(&reader, "turn.ended").len(), 1);
        assert_eq!(of(&reader, "reply").len(), usize::from(!text.is_empty()));
        if !text.is_empty() {
            assert_eq!(reader.events[0]["text"], text);
            assert_eq!(reader.events[0]["phase"], "final");
        }
    }
}

#[test]
fn joined_input_after_final_keeps_original_audience_and_one_end() {
    let mut rows = codex();
    rows.push(message("one", "first", "final_answer", "earlier"));
    let mut r = replay("codex", &rows);
    assert!(r.events.is_empty());
    rows.push(item("one", json!({"type":"UserMessage","id":"joined"})));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["inputs"], json!(["input-one"]));
    assert_eq!(r.events[0]["phase"], "progress");
    assert_eq!(r.events[0]["text"], "earlier");
    rows.extend([
        message("one", "last", "final_answer", "later"),
        complete("one", "later"),
    ]);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 3);
    assert_eq!(r.events[1]["phase"], "final");
    assert_eq!(r.events[1]["text"], "later");
    assert_eq!(r.events[1]["inputs"], json!(["input-one", "joined"]));
    assert_eq!(r.events[2]["type"], "turn.ended");
    assert_eq!(r.events[2]["inputs"], r.events[1]["inputs"]);
    assert_eq!(r.issues.count, 0);
}

#[test]
fn held_end_defers_next_start_without_losing_it() {
    let mut rows = codex();
    rows.extend([
        message("one", "first", "final_answer", "done"),
        complete("one", "done"),
    ]);
    rows.extend(start("two"));
    rows.push(message("two", "second", "commentary", "running"));
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(lines(&rows)), true, false);
    assert!(r.events.is_empty());
    assert_eq!(r.paused, None);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 3);
    assert_eq!(r.events[1]["type"], "turn.ended");
    assert_eq!(r.events[2]["turn_id"], "two");
    assert_eq!(r.issues.count, 0);
}

#[test]
fn bad_turn_never_publishes_its_final_and_recovers_at_the_next_start() {
    let mut rows = codex();
    rows.extend([
        message("one", "first", "final_answer", "private"),
        complete("one", "conflict"),
    ]);
    let mut r = replay("codex", &rows);
    assert_eq!(r.paused, Some("final_mismatch"));
    assert_eq!(r.issues.count, 1);
    rows.push(message("one", "late", "commentary", "private"));
    rows.extend(start("two"));
    rows.extend([
        message("two", "last", "final_answer", "ok"),
        complete("two", "ok"),
    ]);
    for reader in [&mut r, &mut Reader::new("codex", "main", 0)] {
        reader.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(reader.paused, None);
        assert_eq!(reader.issues.count, 1);
        assert_eq!(reader.issues.last_reason, Some("final_mismatch"));
        assert_eq!(reader.events.len(), 2);
        assert_eq!(reader.events[0]["text"], "ok");
        assert_eq!(reader.events[1]["turn_id"], "two");
        assert!(!json!(reader.events).to_string().contains("private"));
    }
}

#[test]
fn source_failures_require_rebinding_even_if_followed_by_valid_rows() {
    let mut rows = codex();
    rows[0]["payload"]["thread_source"] = json!("subagent");
    let mut r = replay("codex", &rows);
    rows.extend(codex());
    rows.push(message("one", "a", "commentary", "private"));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.paused, Some("unverified_thread"));
    assert_eq!(r.issues.count, 0);
    assert!(r.events.is_empty());
}

#[test]
fn transient_io_retries_the_same_offset_with_pending_final_intact() {
    let mut rows = codex();
    rows.push(message("one", "a", "final_answer", "ok"));
    let mut r = replay("codex", &rows);
    let offset = r.offset;
    r.poll(Cursor::new(""), false, false);
    assert_eq!(r.paused, Some("file_truncated"));
    assert_eq!(r.offset, offset);
    let mut r = replay("codex", &rows);
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::Other.into())
        }
    }
    impl Seek for Broken {
        fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
            Err(std::io::ErrorKind::Other.into())
        }
    }
    r.poll(std::io::BufReader::new(Broken), false, false);
    assert_eq!(r.paused, Some("read_failed"));
    assert_eq!(r.offset, offset);
    rows.push(complete("one", "ok"));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.paused, None);
    assert_eq!(r.events.len(), 2);
    assert_eq!(r.events[0]["text"], "ok");
}

#[test]
fn local_block_errors_wait_for_fresh_main_input() {
    for cli in ["claude", "agy"] {
        let mut rows = candidate_rows(cli);
        if cli == "claude" {
            rows[1]["apiBlockIndex"] = Value::Null;
        } else {
            rows[1]["step_index"] = Value::Null;
        }
        let mut r = replay(cli, &rows);
        assert!(r.events.is_empty());
        assert_eq!(r.paused.map(recovery), Some("next_turn"));
        let mut input = rows[0].clone();
        let mut reply = rows.last().unwrap().clone();
        if cli == "claude" {
            input["uuid"] = json!("fresh");
            let mut queued = input.clone();
            queued["promptSource"] = json!("queued");
            rows.extend([queued, reply.clone()]);
            reply["uuid"] = json!("new");
        } else {
            input["step_index"] = json!(5);
            reply["step_index"] = json!(6);
        }
        rows.extend([input, reply]);
        r.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(r.paused, None);
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.issues.count, 1);
    }
}

#[test]
fn completion_evidence_does_not_release_a_turn_before_the_tail_is_read() {
    let mut rows = codex();
    rows.extend([
        message("one", "answer", "final_answer", "done"),
        complete("one", "done"),
        item(
            "one",
            json!({"type":"CommandExecution","id":"tool","status":"completed","exit_code":0}),
        ),
    ]);
    let data = lines(&rows);
    let mut reader = Reader::new("codex", "main", 0);
    reader.poll(Cursor::new(data.trim_end()), false, false);
    assert!(reader.events.is_empty());
    reader.poll(Cursor::new(data), false, false);
    assert_eq!(reader.events.len(), 3);
    assert_eq!(reader.events[0]["type"], "tool");
    assert_eq!(reader.events[1]["text"], "done");
    assert_eq!(reader.events[2]["type"], "turn.ended");
    assert_eq!(reader.events[2]["evidence"], "task_complete");
    assert_eq!(
        reader.events[2]["final"],
        json!(["file", "codex", "main", "reply", "one", "answer", null])
    );
    assert_eq!(reader.events[2]["reason"], "completed");
}

#[test]
fn record_shape_controls_publication_independently_of_version() {
    for version in [json!("0.172.0"), json!("99.50.7"), Value::Null] {
        let mut rows = codex();
        rows[0]["payload"]["cli_version"] = version.clone();
        rows.extend([
            message("one", "a", "final_answer", "done"),
            complete("one", "done"),
        ]);
        let mut claude = candidate_rows("claude");
        for row in &mut claude {
            row["version"] = version.clone();
        }
        for reader in [replay("codex", &rows), replay("claude", &claude)] {
            assert_eq!(reader.paused, None);
            assert!(reader.format_verified);
            assert_eq!(reader.version.as_deref(), version.as_str());
            assert!(!of(&reader, "reply").is_empty());
        }
    }
    let reader = replay("agy", &candidate_rows("agy"));
    assert!(reader.format_verified && reader.version.is_none());
    assert_eq!(reader.events.len(), 4);
}

#[test]
fn changed_public_formats_are_not_silently_accepted() {
    let mut claude = candidate_rows("claude");
    claude[1]["message"]["role"] = json!("other");
    let mut agy = candidate_rows("agy");
    agy[1]["source"] = Value::Null;
    let mut codex = codex();
    codex.push(message("one", "a", "commentary", "private"));
    codex[3]["payload"]["item"]["content"] = json!({"text":"private"});
    for (cli, rows, reason) in [
        ("claude", claude, "invalid_assistant_format"),
        ("agy", agy, "invalid_planner_format"),
        ("codex", codex, "missing_content"),
    ] {
        let reader = replay(cli, &rows);
        assert_eq!(reader.paused, Some(reason));
        assert!(reader.events.is_empty());
    }
}

#[test]
fn rejects_non_text_even_with_a_valid_text_field() {
    let mut rows = codex();
    let mut mixed = message("one", "a", "commentary", "prefix");
    mixed["payload"]["item"]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"Reasoning","text":"private"}));
    rows.push(mixed);
    let r = replay("codex", &rows);
    assert_eq!(r.paused, Some("unknown_content"));
    assert!(r.events.is_empty());
}

#[test]
fn rejects_other_thread_even_in_current_turn() {
    let mut rows = codex();
    let mut foreign = message("one", "a", "commentary", "private");
    foreign["payload"]["thread_id"] = json!("nested");
    rows.push(foreign);
    let r = replay("codex", &rows);
    assert_eq!(r.paused, Some("thread_mismatch"));
    assert!(r.events.is_empty());
}

#[test]
fn exit_requires_an_intact_tail_and_never_invents_completion() {
    use std::io::Write;
    let mut rows = codex();
    rows.push(message("one", "a", "final_answer", "ready"));
    for partial in [true, false] {
        let path = std::env::temp_dir().join(crate::terminal::TerminalId::alloc().as_str());
        let mut file = std::fs::File::create_new(&path).unwrap();
        file.write_all(lines(&rows).as_bytes()).unwrap();
        if partial {
            file.write_all(b"{").unwrap();
        }
        let mut reader = Reader::new("codex", "main", 0);
        let end = file.metadata().unwrap().len();
        let result = reader.drain_exit(&mut file, end);
        drop(file);
        std::fs::remove_file(path).unwrap();
        if partial {
            assert_eq!(result, Err("incomplete_exit"));
            assert_eq!(reader.events.len(), 2);
            assert_eq!(reader.events[0]["phase"], "progress");
            assert_eq!(reader.events[0]["text"], "ready");
            assert_eq!(reader.events[1]["type"], "exited");
            assert_eq!(reader.events[1]["drain_complete"], false);
            assert_eq!(reader.events[1]["drain_error"], "incomplete_exit");
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!(reader.events.len(), 2);
            assert_eq!(reader.events[0]["phase"], "progress");
            assert_eq!(reader.events[0]["text"], "ready");
            assert_eq!(reader.events[1]["type"], "exited");
            assert_eq!(reader.events[1]["drain_complete"], true);
            assert!(reader.events[1]["drain_error"].is_null());
        }
    }
}

#[test]
fn agy_distinguishes_source_and_display_truncation() {
    for fields in [
        None,
        Some(json!(["thinking", "tool_calls"])),
        Some(json!(["thinking", "content"])),
    ] {
        for size in [4096, 65537] {
            let mut rows = candidate_rows("agy");
            rows.truncate(2);
            rows[1]["content"] = json!("a".repeat(size));
            if let Some(names) = &fields {
                rows[1]["truncated_fields"] = names.clone();
            }
            let r = replay("agy", &rows);
            let source = fields == Some(json!(["thinking", "content"]));
            assert_eq!(r.events.len(), 1);
            let e = &r.events[0];
            assert_eq!(e["text"].as_str().unwrap().len(), size.min(65536));
            assert_eq!(e["source_truncated"], source);
            assert_eq!(e["display_truncated"], size > 65536);
            assert_eq!(e["truncated"], source || size > 65536);
        }
    }
    let mut rows = candidate_rows("agy");
    for invalid in [json!("content"), json!(["content", false])] {
        rows[1]["truncated_fields"] = invalid;
        let r = replay("agy", &rows);
        assert_eq!(r.paused, Some("invalid_truncated_fields"));
        assert!(r.events.is_empty());
    }
}

#[test]
fn pending_progress_obeys_display_limit_on_every_release_path() {
    for trigger in ["cancel", "join", "exit"] {
        let mut rows = codex();
        rows.push(message("one", "a", "final_answer", &"界".repeat(22000)));
        match trigger {
            "cancel" => rows.push(event(json!({"type":"turn_aborted","turn_id":"one"}))),
            "join" => rows.push(item("one", json!({"type":"UserMessage","id":"second"}))),
            _ => {}
        }
        let mut r = replay("codex", &rows);
        if trigger == "exit" {
            let path = std::env::temp_dir().join(crate::terminal::TerminalId::alloc().as_str());
            std::fs::write(&path, lines(&rows)).unwrap();
            r.drain_exit(
                &mut std::fs::File::open(&path).unwrap(),
                std::fs::metadata(&path).unwrap().len(),
            )
            .unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(r.events[1]["type"], "exited");
        }
        let e = &r.events[0];
        assert_eq!(e["phase"], "progress");
        assert_eq!(e["text"].as_str().unwrap().len(), 65535);
        assert_eq!(e["truncated"], true);
        assert_eq!(e["display_truncated"], true);
        assert_eq!(e["source_truncated"], false);
    }
}

#[test]
fn claude_skips_native_thinking_and_recovers_from_unclassified_assistant() {
    let mut rows = candidate_rows("claude");
    let reply = rows.pop().unwrap();
    rows.truncate(2);
    rows[1].as_object_mut().unwrap().remove("madeBy");
    rows[1]["message"]["content"] = json!([{"type":"thinking","thinking":"private"}]);
    rows.push(reply.clone());
    let good = replay("claude", &rows);
    assert_eq!(good.paused, None);
    assert_eq!(good.issues.count, 0);
    assert_eq!(good.events[0]["text"], "Choose?");
    let mut unclassified = reply.clone();
    unclassified.as_object_mut().unwrap().remove("madeBy");
    unclassified["message"]["content"][0]["text"] = json!("private");
    rows.insert(2, unclassified);
    let mut r = replay("claude", &rows);
    assert!(r.events.is_empty());
    assert_eq!(r.paused, Some("invalid_assistant_format"));
    assert_eq!(r.paused.map(recovery), Some("next_turn"));
    let mut input = rows[0].clone();
    input["uuid"] = json!("new");
    rows.extend([input, reply]);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.paused, None);
    assert_eq!(r.issues.last_reason, Some("invalid_assistant_format"));
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["turn_id"], "new");
}

#[test]
fn failed_drain_emits_exactly_one_exit_without_claiming_a_turn_end() {
    use std::io::Write;
    let mut isolated = codex();
    isolated.push(message("one", "x", "hidden", "private"));
    for (data, reason) in [
        (String::new(), "missing_metadata"),
        (lines(&isolated), "unknown_phase"),
        ("bad\n".to_owned(), "invalid_record"),
    ] {
        let path = std::env::temp_dir().join(crate::terminal::TerminalId::alloc().as_str());
        let mut file = std::fs::File::create_new(&path).unwrap();
        file.write_all(data.as_bytes()).unwrap();
        let mut r = Reader::new("codex", "main", 0);
        assert_eq!(r.drain_exit(&mut file, data.len() as u64), Err(reason));
        assert_eq!(r.events.len(), 1);
        r.exit(Some(reason));
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.events[0]["type"], "exited");
        assert_eq!(r.events[0]["drain_complete"], false);
        assert_eq!(r.events[0]["drain_error"], reason);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn overlapping_writes_are_not_replayed_when_ownership_recovers() {
    for cli in ["claude", "codex"] {
        let (mut rows, fresh) = if cli == "codex" {
            let mut old = codex();
            old.push(message("one", "a", "commentary", "private"));
            let mut new = start("next");
            new.push(message("next", "b", "commentary", "clean"));
            (old, new)
        } else {
            let mut old = candidate_rows(cli);
            let mut input = old[0].clone();
            let mut answer = old.pop().unwrap();
            input["uuid"] = json!("next");
            answer["message"]["content"][0]["text"] = json!("clean");
            (old, vec![input, answer])
        };
        let mut r = Reader::new(cli, "main", 0);
        r.resume_after_conflict(0, lines(&rows).len() as u64 - 1);
        r.poll(Cursor::new(lines(&rows)), false, false);
        assert!(r.events.is_empty());
        assert_eq!(r.paused, Some("waiting_for_clean_turn"));
        rows.extend(fresh);
        r.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(r.paused, None);
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.events[0]["text"], "clean");
    }
}

#[test]
fn conflict_does_not_bypass_codex_metadata_or_preserve_an_open_turn() {
    let mut rows = codex();
    rows[0]["payload"]["session_id"] = json!("other");
    let mut r = Reader::new("codex", "main", 0);
    r.resume_after_conflict(0, lines(&rows).len() as u64);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.paused, Some("unverified_thread"));

    let mut rows = codex();
    rows.push(message("one", "a", "final_answer", "trusted"));
    let mut r = replay("codex", &rows);
    assert!(r.pending.is_some());
    r.resume_after_conflict(r.offset, lines(&rows).len() as u64);
    rows.push(event(
        json!({"type":"task_complete","turn_id":"one","last_agent_message":"trusted"}),
    ));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["phase"], "progress");
    assert_eq!(r.events[0]["text"], "trusted");
    assert!(r.pending.is_none());
    assert_eq!(r.paused, Some("waiting_for_clean_turn"));
}

#[test]
fn only_absence_of_complete_records_is_idle() {
    for cli in ["claude", "agy", "codex"] {
        let mut r = Reader::new(cli, "main", 0);
        for data in ["", "{"] {
            r.poll(Cursor::new(data), false, false);
            assert_eq!(r.readiness(), Some("awaiting_records"));
        }
        r.poll(Cursor::new("bad\n"), false, false);
        assert_eq!(r.readiness(), Some("invalid_record"));
        let rows = if cli == "codex" {
            codex()
        } else {
            candidate_rows(cli)
        };
        let r = replay(cli, &rows);
        assert_eq!(r.readiness(), None);
    }
}

#[test]
fn exit_continues_past_isolated_scan_budget_to_a_clean_turn() {
    use std::io::Write;
    let path = std::env::temp_dir().join(crate::terminal::TerminalId::alloc().as_str());
    let mut file = std::fs::File::create_new(&path).unwrap();
    let mut rows = codex();
    rows.push(message("one", "bad", "hidden", "private"));
    file.write_all(lines(&rows).as_bytes()).unwrap();
    // Two valid lines span one 16 MiB scan without either being oversized.
    let padding = "x".repeat(MAX_LINE as usize / 2);
    for _ in 0..2 {
        writeln!(file, r#"{{"type":"response_item","padding":"{padding}"}}"#).unwrap();
    }
    let mut tail = vec![message("one", "late", "commentary", "private")];
    tail.extend(start("two"));
    tail.extend([
        message("two", "ok", "final_answer", "visible"),
        complete("two", "visible"),
    ]);
    file.write_all(lines(&tail).as_bytes()).unwrap();
    let end = file.metadata().unwrap().len();
    let mut reader = Reader::new("codex", "main", 0);
    let result = reader.drain_exit(&mut file, end);
    drop(file);
    std::fs::remove_file(path).unwrap();
    assert_eq!(result, Ok(()));
    assert_eq!(reader.offset, end);
    assert_eq!(reader.issues.last_reason, Some("unknown_phase"));
    assert_eq!(reader.events.len(), 3);
    assert_eq!(reader.events[0]["text"], "visible");
    assert_eq!(reader.events[1]["type"], "turn.ended");
    assert_eq!(reader.events[2]["type"], "exited");
    assert_eq!(reader.events[2]["drain_complete"], true);
    assert!(!json!(reader.events).to_string().contains("private"));
}

#[test]
fn live_and_exit_reads_cannot_cross_the_supplied_length() {
    let mut rows = codex();
    rows.extend([
        message("one", "safe", "final_answer", "visible"),
        complete("one", "visible"),
    ]);
    let end = lines(&rows).len() as u64;
    rows.extend(start("two"));
    rows.push(message("two", "late", "commentary", "private"));
    let path = std::env::temp_dir().join(format!(
        "snapshot-{}-{}",
        std::process::id(),
        crate::terminal::TerminalId::alloc()
    ));
    std::fs::write(&path, lines(&rows)).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let mut live = Reader::new("codex", "main", 0);
    live.poll_snapshot(&file, end, false, false);
    assert_eq!(live.offset, end);
    assert_eq!(live.events.len(), 2);
    let mut exit = Reader::new("codex", "main", 0);
    exit.drain_exit(&mut file, end).unwrap();
    assert_eq!(exit.offset, end);
    assert_eq!(exit.events[0]["text"], "visible");
    assert_eq!(exit.events[2]["type"], "exited");
    assert_eq!(exit.events.len(), 3);
}

#[test]
fn resumed_claude_verifies_history_without_starting_or_replaying_a_turn() {
    let rows = candidate_rows("claude");
    let data = lines(&rows);
    let path = std::env::temp_dir().join(format!(
        "resume-{}-{}",
        std::process::id(),
        crate::terminal::TerminalId::alloc()
    ));
    std::fs::write(&path, &data).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let mut r = Reader::new("claude", "main", 1767225601);
    for _ in 0..2 {
        r.poll_snapshot(&file, data.len() as u64, false, false);
        assert_eq!(r.readiness(), None);
        assert!(
            r.events.is_empty() && r.turn.is_none() && r.inputs.is_empty() && r.seen.is_empty()
        );
    }
    r.drain_exit(&mut file, data.len() as u64).unwrap();
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["type"], "exited");
    assert_eq!(r.events[0]["drain_complete"], true);
    for (key, value) in [
        ("entrypoint", json!("sdk-cli")),
        ("uuid", json!("")),
        ("isSidechain", json!(true)),
        ("isMeta", json!(true)),
        ("promptSource", json!("hook")),
        ("timestamp", json!("invalid")),
        ("sessionId", json!("other")),
        ("message", json!({"role":"assistant"})),
    ] {
        let mut bad = rows[0].clone();
        bad[key] = value;
        let mut reader = Reader::new("claude", "main", 1767225601);
        reader.poll(Cursor::new(lines(&[bad])), false, false);
        assert!(!reader.format_verified, "{key}");
        assert!(reader.readiness().is_some(), "{key}");
    }
}

#[test]
fn split_row_at_the_verified_boundary_cannot_hide_a_complete_final() {
    let mut rows = codex();
    rows.extend([
        message("one", "trusted", "final_answer", "verified"),
        complete("one", "verified"),
    ]);
    let first = lines(&rows);
    let mut other = start("other");
    other.push(message("other", "bad", "commentary", "private"));
    for tail in [lines(&other), "malformed split row\n".to_owned()] {
        for growth in [0, tail.len() - 3] {
            let mut r = Reader::new("codex", "main", 0);
            let prefix = format!("{first}{}", &tail[..3]);
            r.poll(Cursor::new(&prefix), true, false);
            let bound = prefix.len() as u64;
            r.resume_after_conflict(bound, bound + growth as u64);
            r.poll(
                Cursor::new(format!("{first}{}", &tail[..3 + growth])),
                false,
                false,
            );
            assert_eq!(r.events.len(), 2);
            assert_eq!(r.events[0]["text"], "verified");
            assert_eq!(r.events[1]["type"], "turn.ended");
            let mut next = start("fresh");
            next.push(message("fresh", "new", "commentary", "clean"));
            r.poll(
                Cursor::new(format!("{first}{tail}{}", lines(&next))),
                false,
                false,
            );
            assert_eq!(r.events.len(), 3);
            assert_eq!(r.events[2]["text"], "clean");
        }
    }
}

#[test]
fn repeated_conflicts_keep_disjoint_verified_turns_and_skip_split_records() {
    let mut r = Reader::new("codex", "main", 0);
    let mut rows = codex();
    rows.push(message("one", "a", "final_answer", "first"));
    rows.push(complete("one", "first"));
    r.poll(Cursor::new(lines(&rows)), true, false);
    for (bad, good) in [("other1", "second"), ("other2", "third")] {
        let bound = lines(&rows).len() as u64;
        rows.extend(start(bad));
        rows.push(message(bad, "bad", "commentary", "private"));
        r.resume_after_conflict(bound, lines(&rows).len() as u64);
        rows.extend(start(good));
        rows.push(message(good, "ok", "final_answer", good));
        rows.push(complete(good, good));
        r.poll(Cursor::new(lines(&rows)), true, false);
        assert!(r.events.is_empty());
    }
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 6);
    assert_eq!(r.events[0]["text"], "first");
    assert_eq!(r.events[2]["text"], "second");
    assert_eq!(r.events[4]["text"], "third");

    let mut r = Reader::new("codex", "main", 0);
    let mut rows = codex();
    let prefix = lines(&rows);
    r.poll(Cursor::new(&prefix), false, false);
    let bound = prefix.len() as u64;
    r.resume_after_conflict(bound, bound + 2);
    r.poll(Cursor::new(format!("{prefix}{{\"")), false, false);
    rows.extend(start("shared"));
    rows.push(message("shared", "bad", "commentary", "private"));
    let clean = lines(&rows).len() as u64;
    r.resume_after_conflict(clean, clean);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert!(r.events.is_empty());
    // Overflow with a syntactically valid reply in the oldest interval.
    // A length and tail check alone also passes if that interval is evicted.
    let mut data = lines(&rows);
    let mut disputed = start("earliest");
    disputed.push(message("earliest", "bad", "commentary", "disputed"));
    data += &lines(&disputed);
    let oldest = (clean, data.len() as u64);
    r.resume_after_conflict(oldest.0, oldest.1);
    for _ in 0..100 {
        data += "{\"type\":\"ignored\"}\n";
        let from = data.len() as u64;
        data += "{\"type\":\"ignored\"}\n";
        r.resume_after_conflict(from, data.len() as u64);
    }
    assert_eq!(r.gaps.len(), MAX_EVENTS);
    assert_eq!(r.gaps.front(), Some(&oldest));
    assert_eq!(r.gaps.back().unwrap().1, data.len() as u64);
    let mut next = start("after");
    next.push(message("after", "ok", "commentary", "safe"));
    data += &lines(&next);
    r.poll(Cursor::new(data), false, false);
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["text"], "safe");
}

#[test]
fn markerless_claude_history_is_idle_but_cannot_open_a_turn() {
    let mut rows = candidate_rows("claude");
    rows[0].as_object_mut().unwrap().remove("promptSource");
    let data = lines(&rows);
    let mut r = Reader::new("claude", "main", 1767225601);
    for _ in 0..2 {
        r.poll(Cursor::new(&data), false, false);
        assert_eq!(r.readiness(), Some("awaiting_records"));
        assert!(r.events.is_empty() && r.turn.is_none() && !r.format_verified);
    }
    let path = std::env::temp_dir().join(format!(
        "old-{}-{}",
        std::process::id(),
        crate::terminal::TerminalId::alloc()
    ));
    std::fs::write(&path, &data).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let mut exit = r.clone();
    exit.drain_exit(&mut file, data.len() as u64).unwrap();
    assert_eq!(exit.events.len(), 1);
    assert_eq!(exit.events[0]["drain_complete"], true);
    let mut current = rows[0].clone();
    current["timestamp"] = json!("2026-01-01T00:00:02Z");
    rows.push(current.clone());
    let mut answer = rows[1].clone();
    answer["timestamp"] = json!("2026-01-01T00:00:03Z");
    answer["message"]["stop_reason"] = json!("end_turn");
    rows.push(answer.clone());
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.readiness(), Some("awaiting_metadata"));
    assert!(r.events.is_empty() && r.turn.is_none());
    current["promptSource"] = json!("typed");
    current["uuid"] = json!("new");
    rows.extend([current, answer]);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.readiness(), None);
    assert_eq!(r.events.len(), 1);
    assert_eq!(r.events[0]["turn_id"], "new");
}

#[test]
fn markerless_idle_requires_valid_history_and_no_current_evidence() {
    let mut old = candidate_rows("claude").remove(0);
    old.as_object_mut().unwrap().remove("promptSource");
    for (key, value) in [
        ("entrypoint", json!("sdk-cli")),
        ("uuid", json!("")),
        ("isSidechain", json!(true)),
        ("isMeta", json!(true)),
        ("interruptedMessageId", json!("other")),
        ("promptSource", json!("hook")),
        ("timestamp", json!("invalid")),
        ("sessionId", json!("other")),
        ("message", json!({"role":"assistant"})),
        ("type", json!("assistant")),
    ] {
        let mut bad = old.clone();
        bad[key] = value;
        let mut reader = Reader::new("claude", "main", 1767225601);
        reader.poll(Cursor::new(lines(&[bad])), false, false);
        assert_ne!(reader.readiness(), Some("awaiting_records"), "{key}");
        assert!(!reader.format_verified && reader.turn.is_none(), "{key}");
    }
    for time in [json!(null), json!("2026-01-01T00:00:01Z")] {
        let mut current = candidate_rows("claude").remove(1);
        current["timestamp"] = time;
        for rows in [[current.clone(), old.clone()], [old.clone(), current]] {
            let mut reader = Reader::new("claude", "main", 1767225601);
            reader.poll(Cursor::new(lines(&rows)), false, false);
            assert_eq!(reader.readiness(), Some("awaiting_metadata"));
        }
    }
}

#[test]
fn historical_claude_rows_require_uuid_and_all_exclusions() {
    for source in [Some("typed"), Some("queued"), None] {
        let mut row = candidate_rows("claude").remove(0);
        if let Some(source) = source {
            row["promptSource"] = json!(source);
        } else {
            row.as_object_mut().unwrap().remove("promptSource");
        }
        let read = |row: Value| {
            let mut reader = Reader::new("claude", "main", 1767225601);
            reader.poll(Cursor::new(lines(&[row])), false, false);
            assert_eq!(
                reader.version, None,
                "history entered the live path: {source:?}"
            );
            assert!(reader.turn.is_none() && reader.events.is_empty() && reader.seen.is_empty());
            reader
        };
        let valid = read(row.clone());
        assert_eq!(valid.format_verified, source.is_some());
        assert_eq!(valid.idle_claude_history(), source.is_none());
        for key in [
            "uuid",
            "isMeta",
            "isCompactSummary",
            "isAbortedMidStream",
            "isApiErrorMessage",
            "interruptedMessageId",
        ] {
            let mut excluded = row.clone();
            match key {
                "uuid" => {
                    excluded.as_object_mut().unwrap().remove(key);
                }
                "interruptedMessageId" => excluded[key] = json!("other"),
                _ => excluded[key] = json!(true),
            }
            let reader = read(excluded);
            assert!(!reader.format_verified, "{source:?} {key}");
            assert_eq!(
                reader.readiness(),
                Some("awaiting_metadata"),
                "{source:?} {key}"
            );
        }
    }
}

#[test]
fn held_turn_burst_stops_at_record_boundary_and_resumes_in_order() {
    let mut rows = codex();
    for n in 0..17 {
        let name = if n == 0 {
            "one".to_owned()
        } else {
            format!("t{n}")
        };
        if n > 0 {
            rows.extend(start(&name));
        }
        rows.push(message(&name, &name, "final_answer", "sample"));
        rows.push(complete(&name, "sample"));
    }
    let data = lines(&rows);
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(&data), true, false);
    assert!(r.events.is_empty() && r.end.is_some());
    r.poll(Cursor::new(&data), false, false);
    assert!(r.offset < data.len() as u64);
    assert_eq!(data.as_bytes()[r.offset as usize - 1], b'\n');
    let at = r.offset;
    r.poll(Cursor::new(&data), false, false);
    assert_eq!(r.offset, at);
    let mut events = std::mem::take(&mut r.events);
    r.poll(Cursor::new(&data), false, false);
    events.append(&mut r.events);
    assert_eq!(r.offset, data.len() as u64);
    assert_eq!(events.len(), 34);
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e["seq"], i + 1);
        assert_eq!(e["type"], if i % 2 == 0 { "reply" } else { "turn.ended" });
    }
    assert_eq!(events[0]["turn_id"], "one");
}

#[test]
fn claude_single_tool_record_can_release_more_than_one_page() {
    let sample = candidate_rows("claude");
    let mut rows = vec![sample[0].clone()];
    for n in 0..40 {
        let mut text = sample[1].clone();
        text["apiBlockIndex"] = json!(n);
        text["uuid"] = json!(format!("r{n}"));
        rows.push(text);
    }
    let mut tool = sample[2].clone();
    tool["apiBlockIndex"] = json!(40);
    rows.push(tool);
    let data = lines(&rows);
    let mut r = Reader::new("claude", "main", 0);
    let mut indices = vec![];
    for _ in 0..3 {
        r.poll(Cursor::new(&data), false, false);
        assert!(r.events.len() <= MAX_EVENTS);
        indices.extend(
            r.events
                .drain(..)
                .map(|e| e["apiBlockIndex"].as_u64().unwrap()),
        );
    }
    assert_eq!(indices, (0..40).collect::<Vec<_>>());
}

#[test]
fn split_exit_and_live_conflict_release_the_same_verified_content() {
    for completed in [false, true] {
        let mut rows = codex();
        rows.push(message("one", "verified", "final_answer", "sample"));
        if completed {
            rows.push(complete("one", "sample"));
        }
        let mut data = lines(&rows);
        let limit = data.len() as u64 + 1;
        data += &lines(&[complete("one", "sample")]);
        let mut live = Reader::new("codex", "main", 0);
        live.poll(Cursor::new(&data.as_bytes()[..limit as usize]), true, false);
        let mut exiting = live.clone();
        live.resume_after_conflict(limit, data.len() as u64);
        live.poll(Cursor::new(&data), false, false);
        let path = std::env::temp_dir().join(format!(
            "split-{}-{}",
            std::process::id(),
            crate::terminal::TerminalId::alloc()
        ));
        std::fs::write(&path, &data).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(exiting.drain_exit(&mut file, limit), Err("incomplete_exit"));
        let exit = exiting.events.pop_back().unwrap();
        assert_eq!(exit["type"], "exited");
        assert_eq!(exit["drain_complete"], false);
        assert_eq!(exit["drain_error"], "incomplete_exit");
        assert_eq!(exiting.events.len(), if completed { 2 } else { 1 });
        assert_eq!(exiting.events.len(), live.events.len());
        for (a, b) in exiting.events.iter().zip(&live.events) {
            for key in [
                "type", "phase", "text", "id", "turn_id", "seq", "reason", "evidence",
            ] {
                assert_eq!(a[key], b[key], "{key}");
            }
        }
        assert_eq!(
            exiting.events[0]["phase"],
            if completed { "final" } else { "progress" }
        );
    }
}

#[test]
fn page_reserves_final_pair_and_defers_stuck_until_space_returns() {
    for count in [31, 32] {
        let mut rows = codex();
        for n in 0..count {
            rows.push(message("one", &format!("r{n}"), "commentary", "sample"));
        }
        if count == 31 {
            rows.push(message("one", "last", "final_answer", "sample"));
            rows.push(complete("one", "sample"));
        }
        let data = lines(&rows);
        let mut r = Reader::new("codex", "main", 0);
        r.poll(Cursor::new(&data), false, false);
        r.confirm_blocked(true);
        assert_eq!(r.events.len(), count);
        assert_eq!(r.events[0]["seq"], 1);
        assert!(r.backpressured);
        r.events.clear();
        r.poll(Cursor::new(&data), false, false);
        if count == 31 {
            assert_eq!(r.events[0]["phase"], "final");
            assert_eq!(r.events[1]["type"], "turn.ended");
        } else {
            r.confirm_blocked(true);
            assert_eq!(r.events[0]["type"], "stuck");
        }
        assert_eq!(r.events.back().unwrap()["seq"], 33);
    }
}

#[test]
fn full_page_at_split_conflicts_settles_only_once_before_clean_input() {
    for count in [30, 31] {
        let mut rows = codex();
        for n in 0..count {
            rows.push(message("one", &format!("p{n}"), "commentary", "progress"));
        }
        rows.push(message("one", "final", "final_answer", "verified"));
        rows.push(complete("one", "verified"));
        let mut data = lines(&rows);
        let mut r = Reader::new("codex", "main", 0);
        r.poll(Cursor::new(&data), true, false);
        let boundary = data.len() as u64;
        let split = lines(&[message("one", "bad", "commentary", "disputed")]);
        for n in [1, 4, 7] {
            r.resume_after_conflict(boundary + n, boundary + n + 1);
        }
        data += &split;
        let mut next = start("fresh");
        next.push(message("fresh", "ok", "commentary", "clean"));
        data += &lines(&next);
        r.poll(Cursor::new(&data), false, false);
        assert_eq!(r.events.len(), if count == 30 { 32 } else { 31 });
        assert_eq!(r.events[0]["seq"], 1);
        assert!(r.backpressured);
        let mut all = std::mem::take(&mut r.events);
        r.poll(Cursor::new(&data), false, false);
        all.append(&mut r.events);
        assert_eq!(all.len(), count + 3);
        assert_eq!(all[count]["text"], "verified");
        assert_eq!(all[count + 1]["type"], "turn.ended");
        assert_eq!(all[count + 2]["text"], "clean");
        for (i, event) in all.iter().enumerate() {
            assert_eq!(event["seq"], i + 1);
        }
    }
}

#[test]
fn blocked_notification_cannot_wrap_the_reader_sequence() {
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(lines(&codex())), false, false);
    r.seq = u64::MAX;
    r.confirm_blocked(true);
    assert_eq!(r.paused, Some("invalid_event_sequence"));
    assert!(r.events.is_empty());
}

#[test]
fn fresh_sessions_reject_copied_history_for_every_cli() {
    for cli in ["agy", "codex", "claude"] {
        let mut reader = Reader::new(cli, "main", 1_800_000_000);
        reader.fresh = true;
        let rows = if cli == "codex" {
            codex()
        } else {
            candidate_rows(cli)
        };
        reader.poll(Cursor::new(lines(&rows)), false, false);
        assert_eq!(reader.readiness(), Some("history_conflict"), "{cli}");
        assert!(reader.events.is_empty());
    }
}

// A durable journal reader. Only an open that names the opt-in events
// receives them; without them the reader must behave exactly as before.
fn journal(cli: &str, requested: bool) -> Reader {
    let mut r = Reader::new(cli, "main", 0);
    r.decisions = Some(Vec::new());
    if requested {
        r.features = features::Features {
            turn_started: true,
            tool_calls: true,
            since: 0,
        };
    }
    r
}
fn claude_row(mut row: Value) -> Value {
    row["sessionId"] = json!("main");
    row["isSidechain"] = json!(false);
    row["timestamp"] = json!("2026-01-01T00:00:00.123Z");
    row["version"] = json!("2.1.352");
    row["entrypoint"] = json!("cli");
    if row["type"] == "assistant" {
        row["madeBy"] = json!("model");
        row["message"]["type"] = json!("message");
        row["message"]["model"] = json!("sample");
        row["message"]["role"] = json!("assistant");
    } else {
        row["message"]["role"] = json!("user");
    }
    row
}
fn claude_prompt(uuid: &str, source: &str) -> Value {
    claude_row(
        json!({"type":"user","uuid":uuid,"promptSource":source,"message":{"content":"private"}}),
    )
}
fn claude_tool_use(uuid: &str, call: &str) -> Value {
    claude_row(
        json!({"type":"assistant","uuid":uuid,"apiBlockIndex":0,"message":{"id":format!("m-{uuid}"),"stop_reason":"tool_use","content":[{"type":"tool_use","id":call,"name":"Bash","input":{"description":"Run  tests","command":"private"}}]}}),
    )
}
fn claude_tool_result(uuid: &str, call: &str, is_error: Option<bool>) -> Value {
    let mut block = json!({"type":"tool_result","tool_use_id":call,"content":"private"});
    if let Some(is_error) = is_error {
        block["is_error"] = json!(is_error);
    }
    claude_row(json!({"type":"user","uuid":uuid,"message":{"content":[block]},"toolUseResult":{}}))
}
fn claude_tool_turn() -> Vec<Value> {
    vec![
        claude_prompt("input", "typed"),
        claude_tool_use("t1", "call1"),
        claude_tool_result("r1", "call1", Some(false)),
    ]
}
fn source_ids(r: &Reader) -> Vec<Value> {
    r.events
        .iter()
        .map(|e| source_id(&r.cli, &r.session, e))
        .collect()
}

#[test]
fn requested_features_publish_the_root_turn_and_tool_calls_before_any_text() {
    let rows = claude_tool_turn();
    let mut r = journal("claude", true);
    for _ in 0..2 {
        r.poll(Cursor::new(lines(&rows)), false, false);
    }
    assert_eq!(r.paused, None);
    assert!(!json!(r.events).to_string().contains("private"));
    let e: Vec<_> = r.events.iter().cloned().collect();
    assert_eq!(e.len(), 3, "{e:?}");
    assert_eq!(e[0]["type"], "turn.started");
    assert_eq!(e[0]["source"], "claude");
    assert_eq!(e[0]["turn_id"], "input");
    assert_eq!(e[0]["inputs"], json!(["input"]));
    assert_eq!(e[0]["source_at_ms"], 1_767_225_600_123u64);
    assert!(e[0].get("continues_turn_id").is_none());
    for (event, phase) in [(&e[1], "start"), (&e[2], "end")] {
        assert_eq!(event["type"], "tool");
        assert_eq!(event["source"], "claude");
        assert_eq!(event["turn_id"], "input");
        assert_eq!(event["inputs"], json!(["input"]));
        assert_eq!(event["id"], "call1");
        assert_eq!(event["name"], "Bash");
        assert_eq!(event["title"], "Run tests");
        assert_eq!(event["phase"], phase);
    }
    assert_eq!(e[1]["started_at_ms"], 1_767_225_600_123u64);
    assert_eq!(e[2]["result"], "success");
    assert_eq!(e[2]["ended_at_ms"], 1_767_225_600_123u64);
    assert_eq!(
        source_ids(&r),
        [
            json!([
                "file",
                "claude",
                "main",
                "turn.started",
                "input",
                null,
                null
            ]),
            json!(["file", "claude", "main", "tool", null, "call1", "start"]),
            json!(["file", "claude", "main", "tool", null, "call1", "end"]),
        ]
    );

    // Without the features the same transcript publishes nothing, and the
    // checkpoint carries no state for them.
    let mut plain = journal("claude", false);
    for _ in 0..2 {
        plain.poll(Cursor::new(lines(&rows)), false, false);
    }
    assert!(plain.events.is_empty());
    assert!(json!(plain).get("calls").is_none());
}

#[test]
fn claude_tool_titles_follow_the_hook_and_exclude_other_inputs() {
    for (name, input, title) in [
        (
            "Read",
            json!({"file_path":"/project/src/auth.rs"}),
            Some("src/auth.rs"),
        ),
        (
            "Edit",
            json!({"path":"/project2/lib.rs"}),
            Some("/project2/lib.rs"),
        ),
        (
            "Bash",
            json!({"description":"  ", "command":"echo\n  hello"}),
            Some("echo hello"),
        ),
        (
            "AskUserQuestion",
            json!({"questions":[{"question":"Which one?"},{"question":"private"}]}),
            Some("Which one?"),
        ),
        (
            "mcp__db__get__row",
            json!({"query":"private"}),
            Some("db/get__row"),
        ),
        ("Other", json!({"message":42, "content":"private"}), None),
    ] {
        let mut rows = claude_tool_turn();
        rows[1]["cwd"] = json!("/project/");
        let block = &mut rows[1]["message"]["content"][0];
        block["name"] = json!(name);
        block["input"] = input;
        let calls = of(&replay_journal("claude", &rows), "tool");
        assert_eq!(calls.len(), 2);
        for event in calls {
            assert_eq!(
                event.get("title"),
                title.map(Value::from).as_ref(),
                "{name}"
            );
            assert!(!event.to_string().contains("private"));
        }
    }
}

#[test]
fn command_titles_are_bounded_by_characters() {
    let mut rows = codex();
    rows.push(item(
        "one",
        json!({
            "type":"CommandExecution", "id":"cmd",
            "command":format!("{} private", "测".repeat(118)),
            "aggregated_output":"private"
        }),
    ));
    let tools = of(&replay("codex", &rows), "tool");
    assert_eq!(tools[0]["title"], format!("{}…", "测".repeat(118)));
}

#[test]
fn claude_tool_errors_and_missing_flags_map_to_results() {
    let mut rows = vec![claude_prompt("input", "typed")];
    for (n, is_error) in [Some(true), None].into_iter().enumerate() {
        rows.push(claude_tool_use(&format!("t{n}"), &format!("call{n}")));
        rows.push(claude_tool_result(
            &format!("r{n}"),
            &format!("call{n}"),
            is_error,
        ));
    }
    // A result for a call this reader never started stays unpublished.
    rows.push(claude_tool_result("stray", "unknown", Some(false)));
    let r = replay_journal("claude", &rows);
    let ends: Vec<_> = of(&r, "tool")
        .into_iter()
        .filter(|e| e["phase"] == "end")
        .collect();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0]["result"], "failed");
    assert_eq!(ends[1]["result"], "success");
}

fn replay_journal(cli: &str, rows: &[Value]) -> Reader {
    let mut r = journal(cli, true);
    for _ in 0..2 {
        r.poll(Cursor::new(lines(rows)), false, false);
    }
    assert_eq!(r.paused, None);
    r
}

#[test]
fn queued_prompt_joins_the_running_turn_and_the_next_root_follows_its_end() {
    let mut rows = vec![
        claude_prompt("input", "typed"),
        claude_tool_use("t1", "call1"),
        claude_prompt("joined", "queued"),
        claude_tool_result("r1", "call1", Some(false)),
    ];
    let r = replay_journal("claude", &rows);
    let starts = of(&r, "turn.started");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["turn_id"], "input");
    let end = of(&r, "tool").pop().unwrap();
    assert_eq!(end["inputs"], json!(["input", "joined"]));

    rows.push(claude_prompt("next", "typed"));
    let r = replay_journal("claude", &rows);
    let types: Vec<_> = r.events.iter().map(|e| e["type"].clone()).collect();
    assert_eq!(
        types,
        ["turn.started", "tool", "tool", "turn.ended", "turn.started"]
    );
    let ended = &r.events[3];
    assert_eq!(ended["turn_id"], "input");
    assert_eq!(ended["evidence"], "next_input");
    assert_eq!(ended["inputs"], json!(["input", "joined"]));
    let next = &r.events[4];
    assert_eq!(next["turn_id"], "next");
    assert_eq!(next["inputs"], json!(["next"]));
}

#[test]
fn opt_in_events_are_published_once_across_rescans_and_restarts() {
    let rows = claude_tool_turn();
    let mut r = journal("claude", true);
    r.poll(Cursor::new(lines(&rows[..2])), false, false);
    assert_eq!(r.events.len(), 2);
    r.events.clear();
    // A restart restores the checkpoint. The open supplies the features again.
    let mut restored: Reader = serde_json::from_value(json!(r)).unwrap();
    restored.decisions = Some(Vec::new());
    restored.features = r.features.clone();
    for _ in 0..2 {
        restored.poll(Cursor::new(lines(&rows)), false, false);
    }
    assert_eq!(restored.events.len(), 1);
    assert_eq!(restored.events[0]["phase"], "end");
    assert_eq!(restored.events[0]["name"], "Bash");
    assert_eq!(restored.events[0]["title"], "Run tests");
    assert!(json!(restored).get("calls").is_none());
}

#[test]
fn features_requested_later_skip_records_read_before_the_request() {
    let mut rows = claude_tool_turn();
    rows.truncate(2);
    let mut r = journal("claude", false);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert!(r.events.is_empty());
    r.features = features::Features {
        turn_started: true,
        tool_calls: true,
        since: r.offset,
    };
    rows.push(claude_tool_result("r1", "call1", Some(false)));
    rows.push(claude_prompt("next", "typed"));
    rows.push(claude_tool_use("t2", "call2"));
    r.poll(Cursor::new(lines(&rows)), false, false);
    let types: Vec<_> = r.events.iter().map(|e| e["type"].clone()).collect();
    assert_eq!(types, ["turn.ended", "turn.started", "tool"]);
    assert_eq!(r.events[1]["turn_id"], "next");
    assert_eq!(r.events[2]["id"], "call2");
}

fn agy_row(step: u64, mut row: Value) -> Value {
    row["step_index"] = json!(step);
    row["created_at"] = json!("2026-01-01T00:00:01Z");
    row
}

#[test]
fn agy_titles_decode_one_json_string_before_selecting_a_field() {
    let cases = [
        (
            json!({"toolSummary": r#""Check \"alpha\"\n\u03b2""#, "CommandLine": "private"}),
            r#"Check "alpha" β"#,
        ),
        (
            json!({"toolSummary": r#""\t ""#, "CommandLine": r#""echo \\path""#}),
            r"echo \path",
        ),
        (json!({"Query": r#""\"literal\"""#}), r#""literal""#),
        (json!({"Query": r#""bad\q""#}), r#""bad\q""#),
        (json!({"Query": "null"}), "null"),
        (json!({"Url": "https://example.org"}), "https://example.org"),
    ];
    for (args, expected) in cases {
        assert_eq!(titles::agy(&args).as_deref(), Some(expected), "{args}");
    }
}

#[test]
fn agy_titles_decode_paths_and_cwd_before_relativizing() {
    for field in ["TargetFile", "File", "AbsolutePath"] {
        let args = json!({
            "Cwd": r#""\/work\u0020tree\/""#,
            field: r#""/work tree/src/\u03b2.rs""#
        });
        assert_eq!(titles::agy(&args).as_deref(), Some("src/β.rs"), "{field}");
    }
}

#[test]
fn agy_root_turn_and_positional_tool_results() {
    let rows = vec![
        agy_row(
            0,
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":"private"}),
        ),
        agy_row(
            1,
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"checking","thinking":"private",
            "tool_calls":[
                {"name":"run_command","args":{"toolSummary":r#""List\n files""#,"CommandLine":"private"}},
                {"name":"read_file","args":{"Cwd":"/project","File":"/project/a.rs"}},
                {"name":"view_file","args":"private"}
            ]}),
        ),
        agy_row(
            2,
            json!({"type":"GENERIC","source":"MODEL","status":"DONE","exit_code":1,"content":"private"}),
        ),
        agy_row(
            3,
            json!({"type":"GENERIC","source":"MODEL","status":"RUNNING","content":"private"}),
        ),
        agy_row(
            4,
            json!({"type":"GENERIC","source":"MODEL","status":"DONE","content":"private"}),
        ),
        // A repeated step must not start or end the same calls again.
        agy_row(
            1,
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"","tool_calls":[{"name":"run_command","args":"private"}]}),
        ),
        agy_row(
            4,
            json!({"type":"GENERIC","source":"MODEL","status":"DONE","content":"private"}),
        ),
    ];
    let r = replay_journal("agy", &rows);
    assert!(!json!(r.events).to_string().contains("private"));
    let e: Vec<_> = r.events.iter().cloned().collect();
    let shape: Vec<_> = e
        .iter()
        .map(|e| (e["type"].clone(), e["id"].clone(), e["phase"].clone()))
        .collect();
    assert_eq!(
        shape,
        [
            (json!("turn.started"), Value::Null, Value::Null),
            (json!("reply"), json!("1"), json!("progress")),
            (json!("tool"), json!("1.0"), json!("start")),
            (json!("tool"), json!("1.1"), json!("start")),
            (json!("tool"), json!("1.2"), json!("start")),
            (json!("tool"), json!("1.0"), json!("end")),
            (json!("tool"), json!("1.1"), json!("end")),
            (json!("tool"), json!("1.2"), json!("end")),
        ]
    );
    assert_eq!(e[0]["turn_id"], "0");
    assert_eq!(e[0]["source"], "agy");
    assert_eq!(e[0]["inputs"], json!(["0"]));
    assert_eq!(e[0]["source_at_ms"], 1_767_225_601_000u64);
    assert_eq!(e[2]["name"], "run_command");
    for calls in [&e[2..5], &e[5..8]] {
        assert_eq!(calls[0]["title"], "List files");
        assert_eq!(calls[1]["title"], "a.rs");
        assert!(calls[2].get("title").is_none());
    }
    assert_eq!(e[3]["name"], "read_file");
    assert_eq!(
        [&e[5]["result"], &e[6]["result"], &e[7]["result"]],
        [&json!("failed"), &json!("unknown"), &json!("success")]
    );
    assert!(e[2..]
        .iter()
        .all(|e| e["turn_id"] == "0" && e["source"] == "agy"));
    assert_eq!(
        source_id("agy", "main", &e[5]),
        json!(["file", "agy", "main", "tool", null, "1.0", "end"])
    );
    assert!(replay("agy", &rows)
        .events
        .iter()
        .all(|e| e["type"] == "reply"));
    let mut plain = journal("agy", false);
    plain.poll(Cursor::new(lines(&rows)), false, false);
    assert!(plain.events.iter().all(|e| e["type"] == "reply"));
}

// One thread reads all streams. Reading older records must advance or fail.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn older_records_of_a_shortened_file_are_an_error() {
    use std::io::Write;
    for cli in ["claude", "agy", "codex"] {
        let row = match cli {
            "claude" => json!({"type":"system"}),
            "agy" => json!({"type":"SYSTEM_MESSAGE"}),
            _ => json!({"type":"session_meta","payload":{"id":"main","session_id":"main",
                "source":"cli","thread_source":"user"}}),
        };
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(lines(&[row]).as_bytes()).unwrap();
        let end = file.metadata().unwrap().len();
        let mut reader = Reader::before_takeover(cli, "main", 0);
        assert_eq!(reader.read_before_takeover(&file, end), Ok(true), "{cli}");
        // To the scan alone the rest looks like a line that is being written.
        let longer = reader.read_before_takeover(&file, end + 1);
        assert_eq!(longer, Err("file_truncated"), "{cli}");
        file.set_len(0).unwrap();
        let mut reader = reader.clone();
        reader.paused = None;
        let cut = reader.read_before_takeover(&file, end);
        assert_eq!(cut, Err("file_truncated"), "{cli}");
    }
}

/// A file that gets shorter after its length was taken.
struct Shortened(Cursor<Vec<u8>>);
impl std::io::Read for Shortened {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}
impl std::io::BufRead for Shortened {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.0.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.0.consume(n)
    }
}
impl std::io::Seek for Shortened {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        let at = self.0.seek(to)?;
        Ok(match to {
            std::io::SeekFrom::End(0) => at + 100,
            _ => at,
        })
    }
}

#[test]
fn a_file_shortened_inside_an_oversized_line_is_an_error() {
    let mut reader = Reader::new("claude", "main", 0);
    reader.discarding = true;
    reader.poll(Shortened(Cursor::new(b"rest".to_vec())), false, false);
    assert_eq!(reader.paused, Some("file_truncated"));
    assert_eq!(reader.offset, 4);
}
