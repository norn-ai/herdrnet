// Change one fact at a time in an otherwise publishable record. Check both
// the emitted events and the reason for withholding a record.
use super::tests::{candidate_rows, codex, complete, event, item, lines, message, replay, start};
use super::*;
use std::io::Cursor;

fn check(cli: &str, rows: &[Value], reason: Option<&str>) {
    let r = replay(cli, rows);
    assert_eq!(r.paused, reason, "{rows:?}");
    assert!(r.events.is_empty(), "{rows:?}");
}

#[test]
fn claude_exclusions_are_independent_of_stop_and_shape() {
    let mut samples = candidate_rows("claude");
    let reply = samples.pop().unwrap();
    let input = samples.remove(0);
    let rows = [input, reply];
    assert_eq!(replay("claude", &rows).events[0]["text"], "Choose?");
    for key in [
        "isCompactSummary",
        "isAbortedMidStream",
        "isApiErrorMessage",
        "isMeta",
        "isSidechain",
    ] {
        let mut bad = rows.clone();
        bad[1][key] = json!(true);
        check("claude", &bad, None);
    }
    for kind in ["thinking", "redacted_thinking", "unknown", "tool_use"] {
        let mut bad = rows.clone();
        bad[1]["message"]["content"][0]["type"] = json!(kind);
        check(
            "claude",
            &bad,
            (kind == "unknown").then_some("unknown_content"),
        );
    }
    for (field, value, reason) in [
        ("/type", json!("attachment"), None),
        ("/sessionId", json!("other"), Some("session_mismatch")),
        ("/isSidechain", Value::Null, Some("missing_chain_identity")),
        ("/entrypoint", json!("sdk-cli"), Some("unsupported_mode")),
        ("/madeBy", json!("hook"), Some("invalid_assistant_format")),
        (
            "/message/role",
            json!("user"),
            Some("invalid_assistant_format"),
        ),
        (
            "/message/type",
            json!("summary"),
            Some("invalid_assistant_format"),
        ),
        (
            "/message/model",
            json!(""),
            Some("invalid_assistant_format"),
        ),
        ("/message/model", json!("<synthetic>"), None),
        (
            "/message/stop_reason",
            json!("interrupted"),
            Some("unknown_phase"),
        ),
        ("/message/content/0/text", Value::Null, Some("invalid_text")),
        ("/message/content/0/text", json!("  "), None),
        ("/message/id", Value::Null, Some("missing_identity")),
        ("/uuid", Value::Null, Some("missing_identity")),
        ("/apiBlockIndex", Value::Null, Some("missing_block_index")),
    ] {
        let mut bad = rows.clone();
        *bad[1].pointer_mut(field).unwrap() = value;
        check("claude", &bad, reason);
    }
    let mut multi = rows.clone();
    multi[1]["message"]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"text","text":"private"}));
    check("claude", &multi, Some("missing_block"));
    let mut other = rows.clone();
    other[1] = json!({"type":"attachment","text":"private"});
    check("claude", &other, None);
    for (field, value, reason) in [
        (
            "/message/role",
            json!("assistant"),
            Some("invalid_input_format"),
        ),
        ("/type", json!("assistant"), None),
        ("/promptSource", json!("hook"), None),
    ] {
        let mut bad = rows.clone();

        *bad[0].pointer_mut(field).unwrap() = value;
        check("claude", &bad, reason);
    }
    let mut compact = rows.clone();
    compact[0]["isCompactSummary"] = json!(true);
    check("claude", &compact, None);
    check("claude", &rows[1..], None);
}

#[test]
fn claude_interrupt_cancels_pending_text_only_with_interrupt_evidence() {
    let rows = candidate_rows("claude");
    let mut control = rows[..3].to_vec();
    let mut user = rows[0].clone();
    user["uuid"] = json!("notice");
    user["promptSource"] = Value::Null;
    user["message"]["content"] = json!("[Request interrupted by user]");
    control.insert(2, user);
    assert_eq!(replay("claude", &control).events[0]["id"], "r1");
    for (field, value) in [
        ("interruptedMessageId", json!("m1")),
        ("isMeta", json!(true)),
    ] {
        let mut bad = control.clone();
        if field == "isMeta" {
            bad[2] = rows[5].clone();
        }
        bad[2][field] = value;
        check("claude", &bad, None);
    }
    for (field, value) in [
        ("/message/id", json!("other")),
        ("/apiBlockIndex", json!(0)),
        ("/message/stop_reason", json!("end_turn")),
    ] {
        let mut bad = rows[..3].to_vec();
        *bad[2].pointer_mut(field).unwrap() = value;
        check("claude", &bad, None);
    }
    let mut crossed = rows[..3].to_vec();
    let mut next = rows[0].clone();
    next["uuid"] = json!("new");
    crossed.insert(2, next);
    check("claude", &crossed, None);
}

#[test]
fn agy_requires_explicit_input_and_completed_model_text() {
    let rows = candidate_rows("agy");
    let pair = &rows[..2];
    assert_eq!(replay("agy", pair).events[0]["text"], "waiting");
    for (index, key, value, reason) in [
        (
            0,
            "type",
            json!("SYSTEM_MESSAGE"),
            Some("unverified_conversation"),
        ),
        (0, "source", json!("MODEL"), Some("unverified_conversation")),
        (
            0,
            "status",
            json!("RUNNING"),
            Some("unverified_conversation"),
        ),
        (0, "step_index", Value::Null, Some("missing_step")),
        (1, "type", json!("GENERIC"), None),
        (1, "status", json!("CANCELED"), None),
        (1, "source", json!("SYSTEM"), None),
        (1, "status", Value::Null, Some("invalid_planner_format")),
        (1, "source", Value::Null, Some("invalid_planner_format")),
        (1, "step_index", Value::Null, Some("missing_step")),
        (1, "content", Value::Null, Some("invalid_text")),
        (1, "content", json!(" "), None),
    ] {
        let mut bad = pair.to_vec();
        bad[index][key] = value;
        check("agy", &bad, reason);
    }
    let mut hidden = pair.to_vec();
    hidden[1].as_object_mut().unwrap().remove("content");
    check("agy", &hidden, None);
    let mut next = pair.to_vec();
    next.insert(1, rows[0].clone());
    next[1]["source"] = json!("MODEL");
    check("agy", &next, Some("invalid_input_format"));
}

#[test]
fn process_cutoff_rejects_old_input_and_old_reply_separately() {
    for (cli, key) in [("claude", "timestamp"), ("agy", "created_at")] {
        let mut rows = candidate_rows(cli);
        let pair = [rows.remove(0), rows.pop().unwrap()];
        for i in [0, 1] {
            let mut bad = pair.clone();
            bad[i][key] = json!("2025-12-31T23:59:58Z");
            let mut r = Reader::new(cli, "main", 1767225600);
            r.poll(Cursor::new(lines(&bad)), false, false);
            assert!(r.events.is_empty(), "{cli} {i}");
            assert_eq!(r.paused, None);
        }
    }
}

#[test]
fn codex_requires_main_thread_completed_public_items() {
    let mut rows = codex();
    rows.push(message("one", "a", "commentary", "public"));
    assert_eq!(replay("codex", &rows).events[0]["text"], "public");
    for key in ["id", "session_id", "source", "thread_source"] {
        let mut bad = rows.clone();
        bad[0]["payload"][key] = json!("other");
        check("codex", &bad, Some("unverified_thread"));
    }
    check("codex", &rows[1..], Some("missing_metadata"));
    for (field, value, reason) in [
        ("/type", json!("response_item"), None),
        ("/payload/type", json!("item_started"), None),
        ("/payload/turn_id", json!("other"), Some("turn_mismatch")),
        (
            "/payload/thread_id",
            json!("child"),
            Some("thread_mismatch"),
        ),
        ("/payload/item/type", json!("Reasoning"), None),
        ("/payload/item/type", json!("UserMessage"), None),
        ("/payload/item/id", json!(""), Some("missing_identity")),
        (
            "/payload/item/phase",
            json!("internal"),
            Some("unknown_phase"),
        ),
        (
            "/payload/item/content/0/type",
            json!("Reasoning"),
            Some("unknown_content"),
        ),
        ("/payload/item/content/0/text", json!(" "), None),
        (
            "/payload/item/content/0/text",
            Value::Null,
            Some("invalid_text"),
        ),
    ] {
        let mut bad = rows.clone();
        *bad[3].pointer_mut(field).unwrap() = value;
        check("codex", &bad, reason);
    }
    let mut hidden = rows.clone();
    hidden[3]["payload"]["item"]["delivery"] = json!("hidden");
    check("codex", &hidden, Some("unknown_phase"));
    let mut no_input = rows.clone();
    no_input.remove(2);
    check("codex", &no_input, Some("missing_input"));
    let mut no_start = rows.clone();
    no_start.remove(1);
    check("codex", &no_start, None);
    let mut r = Reader::new("codex", "main", 2);
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert!(r.events.is_empty());
    let mut late = codex();
    late.push(complete("one", ""));
    late.extend(start("two"));
    late.push(message("one", "b", "commentary", "private"));
    assert_eq!(replay("codex", &late).events.len(), 1);
    let mut tool = codex();
    tool.push(item("one",json!({"type":"CommandExecution","id":"tool","phase":"commentary","content":[{"type":"Text","text":"private"}]})));
    assert_eq!(replay("codex", &tool).events[0]["type"], "tool");
    let mut mismatch = codex();
    mismatch.push(message("one", "a", "final_answer", "visible"));
    mismatch.push(complete("one", "other"));
    check("codex", &mismatch, Some("final_mismatch"));
    let mut unbound = codex();
    unbound.pop();
    unbound.push(event(json!({"type":"turn_aborted","turn_id":"one"})));
    check("codex", &unbound, Some("missing_input"));
}

// A shared app server creates threads with another source and originator than
// the TUI. The user can fork or resume such a thread in the terminal.
#[test]
fn codex_reads_user_threads_first_created_by_an_app_server() {
    let mut rows = codex();
    rows.push(message("one", "a", "final_answer", "public"));
    rows.push(complete("one", "public"));
    let thread = |source: &str| {
        let mut rows = rows.clone();
        rows[0]["payload"]["source"] = json!(source);
        rows[0]["payload"]["originator"] = json!("Codex Desktop");
        rows
    };
    for (case, source) in [("fork", "cli"), ("resume", "vscode")] {
        let rows = thread(source);
        let r = replay("codex", &rows);
        assert_eq!(r.paused, None, "{case}");
        assert_eq!(r.offset, lines(&rows).len() as u64, "{case}");
        assert_eq!(r.events.len(), 2, "{case}");
        assert_eq!(r.events[0]["phase"], "final", "{case}");
        assert_eq!(r.events[0]["text"], "public", "{case}");
        assert_eq!(r.events[1]["type"], "turn.ended", "{case}");
        assert_eq!(r.events[1]["reason"], "completed", "{case}");

        for (key, value) in [
            ("source", json!("exec")),
            ("source", json!("mcp")),
            ("source", json!({"custom":"vscode"})),
            ("source", json!({"subagent":"review"})),
            ("source", Value::Null),
            ("thread_source", json!("subagent")),
            ("thread_source", Value::Null),
            ("id", json!("child")),
            ("session_id", json!("parent")),
        ] {
            let mut bad = rows.clone();
            bad[0]["payload"][key] = value;
            check("codex", &bad, Some("unverified_thread"));
        }
    }
}

#[test]
fn records_and_exit_snapshot_have_explicit_boundaries() {
    for (row, reason) in [
        (json!([]), "invalid_record"),
        (json!({}), "missing_record_type"),
        (json!({"type":""}), "missing_record_type"),
    ] {
        check("codex", &[row], Some(reason));
    }
    let mut rows = codex();
    let mut r = Reader::new("codex", "main", 0);
    r.exit_limit = Some(lines(&rows).len() as u64);
    rows.push(message("one", "later", "commentary", "private"));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert!(r.events.is_empty());
}

#[test]
fn claude_input_identity_and_isolation_clear_unpublished_blocks() {
    let rows = candidate_rows("claude");
    let mut bad = rows[..3].to_vec();
    bad[0]["uuid"] = Value::Null;
    check("claude", &bad, Some("missing_identity"));
    let mut duplicate = rows[..3].to_vec();
    duplicate.insert(2, rows[0].clone());
    assert_eq!(replay("claude", &duplicate).events.len(), 1);
    bad = rows[..3].to_vec();
    bad[2]["apiBlockIndex"] = Value::Null;
    let reader = replay("claude", &bad);
    assert_eq!(reader.paused, Some("missing_block_index"));
    assert!(reader.evidence.before_tool.is_empty());
}

#[test]
fn codex_never_attributes_replays_or_continuations_to_a_different_turn() {
    let mut rows = codex();
    for idx in [1, 2] {
        let mut bad = rows.clone();
        bad[idx]["payload"]["turn_id"] = Value::Null;
        check("codex", &bad, Some("missing_identity"));
    }
    let mut duplicate = rows.clone();
    duplicate.push(start("one").remove(0));
    duplicate.push(message("one", "input-one", "commentary", "private"));
    check("codex", &duplicate, None);
    assert_eq!(replay("codex", &duplicate).issues.count, 0);

    let mut next = rows.clone();
    next.extend(start("two"));
    assert_eq!(
        replay("codex", &next).issues.last_reason,
        Some("unsettled_turn")
    );

    rows.push(message("one", "a", "final_answer", "done"));
    let mut extra = rows.clone();
    extra.push(message("one", "b", "commentary", "private"));
    check("codex", &extra, Some("unexpected_continuation"));
    rows.push(complete("one", "done"));
    let mut after = rows.clone();
    after.push(item("one", json!({"type":"UserMessage","id":"late"})));
    check("codex", &after, Some("input_after_completion"));
    let mut cancelled = rows.clone();
    cancelled.push(event(json!({"type":"turn_aborted","turn_id":"one"})));
    assert_eq!(replay("codex", &cancelled).events[1]["reason"], "completed");
    rows.extend(start("two"));
    let mut late = rows.clone();
    late.push(event(json!({"type":"turn_aborted","turn_id":"one"})));
    assert_eq!(replay("codex", &late).events.len(), 2);
    rows.extend(start("one"));
    let r = replay("codex", &rows);
    assert_eq!(r.turn.as_deref(), Some("two"));
    assert_eq!(r.issues.count, 0);

    let mut malformed = codex();
    malformed.push(message("one", "bad", "internal", "private"));
    malformed.push(item(
        "one",
        json!({"type":"CommandExecution","id":"late","command":"private"}),
    ));
    check("codex", &malformed, Some("unknown_phase"));
}

#[test]
fn rejected_source_stays_closed_after_rewrite_and_after_exit() {
    let mut rows = codex();
    rows.push(message("one", "x", "commentary", "private"));
    let mut r = Reader::new("codex", "main", 0);
    r.poll(Cursor::new(b"not json\n"), false, false);
    assert_eq!(r.paused, Some("invalid_record"));
    r.poll(Cursor::new(lines(&rows)), false, false);
    assert!(r.events.is_empty());
    assert_eq!(r.paused, Some("invalid_record"));

    let mut ended = replay("codex", &rows[..3]);
    ended.exit(None);
    ended.poll(Cursor::new(lines(&rows)), false, false);
    assert_eq!(ended.events.len(), 1);
    assert_eq!(ended.events[0]["type"], "exited");
}

#[test]
fn diagnostics_and_public_events_never_copy_untrusted_sibling_fields() {
    for version in [json!("private"), json!(""), json!("0".repeat(65)), json!(1)] {
        assert_eq!(reported_version(&version), None);
    }
    assert_eq!(reported_version(&json!("1.2.3")).as_deref(), Some("1.2.3"));
    let mut rows = codex();
    rows[2]["payload"]["item"]["content"][0]["text"] = json!("private");
    let mut msg = message("one", "a", "commentary", "visible");
    msg["payload"]["item"]["reasoning"] = json!("private");
    rows.push(msg);
    rows.push(item("one",json!({"type":"CommandExecution","id":"call","command":"private","aggregated_output":"private","args":["private"]})));
    let r = replay("codex", &rows);
    assert_eq!(r.events[0]["text"], "visible");
    assert_eq!(r.events[1]["type"], "tool");
    for cli in ["claude", "agy"] {
        let mut samples = candidate_rows(cli);
        if cli == "claude" {
            samples[0]["message"]["content"] = json!("private");
            samples[1]["message"]["content"][0]["thinking"] = json!("private");
            samples[2]["message"]["content"][0]["text"] = json!("private");
        } else {
            samples[0]["content"] = json!("private");
            samples[1]["tool_calls"][0]["arguments"] = json!("private");
        }
        assert_eq!(replay(cli, &samples).events[0]["text"], "waiting");
    }
}

#[test]
fn invalid_record_and_missing_identity_never_cross_a_boundary() {
    let mut r = Reader::new("codex", "main", 0);
    let mut data = vec![b' '; MAX_LINE as usize];
    *data.last_mut().unwrap() = b'\n';
    r.poll(Cursor::new(data), false, false);
    assert_eq!(r.paused, Some("oversized_record"));
    for cli in ["claude", "agy"] {
        let mut rows = candidate_rows(cli);
        rows[0][if cli == "claude" {
            "timestamp"
        } else {
            "created_at"
        }] = Value::Null;
        check(cli, &rows, Some("missing_start"));
    }
    for (index, key, reason) in [
        (1, "started_at", "missing_start"),
        (2, "type", "missing_identity"),
    ] {
        let mut rows = codex();
        rows[index]["payload"][key] = Value::Null;
        check("codex", &rows, Some(reason));
    }
    let mut rows = codex();
    rows[2]["payload"]["item"]["type"] = Value::Null;
    check("codex", &rows, Some("missing_identity"));
}
