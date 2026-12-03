use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{
    clip_text, read_history, ClipKeeps, HistoryError, ReadOptions, TranscriptKind, DEFAULT_LIMIT,
};
use crate::api::schema::{AgentHistoryEntry, AgentHistoryFrom, AgentHistoryInfo};

const SESSION: &str = "0c5e9b66-72a5-4c53-8d1a-52d129be308d";

/// A home directory in the system temp directory, removed on drop.
struct TempHome(PathBuf);

impl TempHome {
    fn new(name: &str) -> Self {
        let unique = format!(
            "herdr-agent-history-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Writes `lines` as a jsonl file at `relative` under the home.
    fn write_jsonl(&self, relative: &str, lines: &[Value]) -> PathBuf {
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        self.write_raw(relative, text.as_bytes())
    }

    fn write_raw(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn options(limit: usize) -> ReadOptions {
    ReadOptions {
        limit,
        max_read_bytes: 8 * 1024 * 1024,
        max_text_chars: 1000,
    }
}

fn read(
    home: &TempHome,
    kind: TranscriptKind,
    session: &str,
    options: &ReadOptions,
) -> AgentHistoryInfo {
    read_history(home.path(), kind, session, options).expect("history is read")
}

fn owner(text: &str, at: &str) -> AgentHistoryEntry {
    AgentHistoryEntry {
        from: AgentHistoryFrom::Owner,
        at: Some(at.into()),
        text: text.into(),
        truncated: false,
    }
}

fn agent(text: &str, at: &str) -> AgentHistoryEntry {
    AgentHistoryEntry {
        from: AgentHistoryFrom::Agent,
        at: Some(at.into()),
        text: text.into(),
        truncated: false,
    }
}

// ---- Claude Code ----

fn claude_path(session: &str) -> String {
    format!(".claude/projects/-work-project/{session}.jsonl")
}

fn claude_user(text: &str, source: &str, at: &str) -> Value {
    json!({"type": "user", "promptSource": source, "timestamp": at,
           "origin": {"kind": "human"}, "message": {"role": "user", "content": text}})
}

fn claude_reply(text: &str, stop_reason: &str, at: &str) -> Value {
    json!({"type": "assistant", "timestamp": at,
           "message": {"role": "assistant", "stop_reason": stop_reason,
                       "content": [{"type": "thinking", "thinking": ""},
                                   {"type": "text", "text": text}]}})
}

#[test]
fn claude_reads_typed_and_queued_inputs_and_final_replies_oldest_first() {
    let home = TempHome::new("claude-basic");
    home.write_jsonl(
        &claude_path(SESSION),
        &[
            claude_user("typed question", "typed", "2026-12-03T01:00:00Z"),
            claude_reply("first answer", "end_turn", "2026-12-03T01:00:05Z"),
            claude_user("queued follow-up", "queued", "2026-12-03T01:00:10Z"),
            claude_reply("second answer", "end_turn", "2026-12-03T01:00:15Z"),
        ],
    );

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    assert_eq!(history.kind, "claude");
    assert_eq!(history.session_id, SESSION);
    assert!(!history.incomplete);
    assert!(history.last_activity_at.is_some());
    assert_eq!(
        history.entries,
        vec![
            owner("typed question", "2026-12-03T01:00:00Z"),
            agent("first answer", "2026-12-03T01:00:05Z"),
            owner("queued follow-up", "2026-12-03T01:00:10Z"),
            agent("second answer", "2026-12-03T01:00:15Z"),
        ]
    );
}

#[test]
fn claude_leaves_out_records_that_are_not_conversation() {
    let home = TempHome::new("claude-excluded");
    let tool_result = json!({"type": "user", "promptSource": "typed",
        "message": {"role": "user", "content": [{"type": "tool_result", "content": "ok"}]}});
    let mut meta = claude_user("meta text", "typed", "2026-12-03T01:00:00Z");
    meta["isMeta"] = json!(true);
    let mut compact_summary = claude_user("summary of the past", "typed", "2026-12-03T01:00:00Z");
    compact_summary["isCompactSummary"] = json!(true);
    let mut task_notification =
        claude_user("<task-notification>done", "typed", "2026-12-03T01:00:00Z");
    task_notification["origin"] = json!({"kind": "task-notification"});
    let mut peer = claude_user("peer says hi", "typed", "2026-12-03T01:00:00Z");
    peer["origin"] = json!({"kind": "peer"});
    let mut sidechain = claude_reply("subagent answer", "end_turn", "2026-12-03T01:00:00Z");
    sidechain["isSidechain"] = json!(true);
    home.write_jsonl(
        &claude_path(SESSION),
        &[
            claude_user("real input", "typed", "2026-12-03T01:00:00Z"),
            tool_result,
            meta,
            compact_summary,
            task_notification,
            peer,
            claude_user("<system-reminder>hook</system-reminder>", "typed", "t"),
            claude_user("<command-name>/compact</command-name>", "typed", "t"),
            claude_user(
                "<local-command-stdout>x</local-command-stdout>",
                "typed",
                "t",
            ),
            claude_user("/compact", "", "t"),
            sidechain,
            claude_reply("calling a tool", "tool_use", "2026-12-03T01:00:01Z"),
            json!({"type": "assistant", "timestamp": "t", "message": {"stop_reason": "end_turn",
                "content": [{"type": "tool_use", "name": "Bash"}]}}),
            json!({"type": "attachment"}),
            claude_reply("real answer", "end_turn", "2026-12-03T01:00:02Z"),
        ],
    );

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    assert_eq!(
        history.entries,
        vec![
            owner("real input", "2026-12-03T01:00:00Z"),
            agent("real answer", "2026-12-03T01:00:02Z"),
        ]
    );
}

#[test]
fn claude_reads_a_typed_input_that_carries_a_pasted_image() {
    let home = TempHome::new("claude-image");
    let with_image = json!({"type": "user", "promptSource": "typed", "timestamp": "2026-12-03T01:00:00Z",
        "origin": {"kind": "human"},
        "message": {"role": "user", "content": [
            {"type": "text", "text": "[Image #3] 解答下疑问"},
            {"type": "image", "source": {"type": "base64", "data": "AAAA"}}]}});
    let with_tool_result = json!({"type": "user", "promptSource": "typed", "timestamp": "t",
        "message": {"role": "user", "content": [
            {"type": "text", "text": "not an input"},
            {"type": "tool_result", "content": "ok"}]}});
    let image_only = json!({"type": "user", "promptSource": "typed", "timestamp": "t",
        "message": {"role": "user", "content": [{"type": "image", "source": {}}]}});
    home.write_jsonl(
        &claude_path(SESSION),
        &[with_image, with_tool_result, image_only],
    );

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    assert_eq!(
        history.entries,
        vec![owner("[Image #3] 解答下疑问", "2026-12-03T01:00:00Z")]
    );
}

#[test]
fn claude_compaction_in_the_same_file_does_not_hide_later_conversation() {
    let home = TempHome::new("claude-compact");
    let mut summary = claude_user("long summary", "typed", "2026-12-03T02:00:02Z");
    summary["isCompactSummary"] = json!(true);
    home.write_jsonl(
        &claude_path(SESSION),
        &[
            claude_user("before compaction", "typed", "2026-12-03T02:00:00Z"),
            json!({"type": "system", "subtype": "compact_boundary"}),
            summary,
            claude_user("after compaction", "typed", "2026-12-03T02:00:03Z"),
            claude_reply("answer after", "end_turn", "2026-12-03T02:00:04Z"),
        ],
    );

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    let texts: Vec<_> = history.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(
        texts,
        ["before compaction", "after compaction", "answer after"]
    );
}

#[test]
fn claude_finds_the_file_in_any_project_directory_and_reads_the_new_file_after_clear() {
    let home = TempHome::new("claude-clear");
    let old_session = "11111111-1111-1111-1111-111111111111";
    let new_session = "22222222-2222-2222-2222-222222222222";
    home.write_jsonl(
        &format!(".claude/projects/-other-dir/{old_session}.jsonl"),
        &[claude_user(
            "old conversation",
            "typed",
            "2026-12-03T01:00:00Z",
        )],
    );
    home.write_jsonl(
        &claude_path(new_session),
        &[claude_user("fresh start", "typed", "2026-12-03T03:00:00Z")],
    );

    let old = read(&home, TranscriptKind::Claude, old_session, &options(10));
    let new = read(&home, TranscriptKind::Claude, new_session, &options(10));

    assert_eq!(
        old.entries,
        vec![owner("old conversation", "2026-12-03T01:00:00Z")]
    );
    assert_eq!(
        new.entries,
        vec![owner("fresh start", "2026-12-03T03:00:00Z")]
    );
    assert_eq!(new.session_id, new_session);
}

// ---- Codex ----

fn codex_path(session: &str) -> String {
    format!(".codex/sessions/2026/12/03/rollout-2026-12-03T09-00-00-{session}.jsonl")
}

fn codex_user(text: &str, at: &str) -> Value {
    json!({"timestamp": at, "type": "event_msg", "payload": {"type": "item_completed",
        "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}})
}

fn codex_agent(text: &str, phase: &str, at: &str) -> Value {
    json!({"timestamp": at, "type": "event_msg", "payload": {"type": "item_completed",
        "item": {"type": "AgentMessage", "phase": phase,
                 "content": [{"type": "Text", "text": text}]}}})
}

#[test]
fn codex_reads_user_messages_and_final_answers_only() {
    let home = TempHome::new("codex-basic");
    home.write_jsonl(
        &codex_path(SESSION),
        &[
            json!({"type": "session_meta", "payload": {"id": SESSION}}),
            json!({"timestamp": "t", "type": "response_item", "payload": {"type": "message",
                "role": "user", "content": [{"type": "input_text", "text": "# AGENTS.md instructions"}]}}),
            codex_user("please review", "2026-12-03T01:00:00Z"),
            codex_agent("looking at it", "commentary", "2026-12-03T01:00:01Z"),
            json!({"timestamp": "t", "type": "event_msg", "payload": {"type": "item_completed",
                "item": {"type": "CommandExecution"}}}),
            json!({"timestamp": "t", "type": "compacted", "payload": {"message": "summary"}}),
            codex_agent("review done", "final_answer", "2026-12-03T01:00:09Z"),
            codex_user("and the tests?", "2026-12-03T01:00:20Z"),
        ],
    );

    let history = read(&home, TranscriptKind::Codex, SESSION, &options(10));

    assert_eq!(history.kind, "codex");
    assert_eq!(
        history.entries,
        vec![
            owner("please review", "2026-12-03T01:00:00Z"),
            agent("review done", "2026-12-03T01:00:09Z"),
            owner("and the tests?", "2026-12-03T01:00:20Z"),
        ]
    );
}

#[test]
fn codex_finds_the_rollout_by_session_id_in_any_day_directory() {
    let home = TempHome::new("codex-find");
    let other = "99999999-9999-9999-9999-999999999999";
    home.write_jsonl(
        &format!(".codex/sessions/2026/11/30/rollout-2026-11-30T09-00-00-{other}.jsonl"),
        &[codex_user("other session", "t")],
    );
    home.write_jsonl(&codex_path(SESSION), &[codex_user("mine", "t")]);

    let history = read(&home, TranscriptKind::Codex, SESSION, &options(10));

    assert_eq!(history.entries, vec![owner("mine", "t")]);
}

// ---- Antigravity CLI ----

fn agy_path(session: &str) -> String {
    format!(".gemini/antigravity-cli/brain/{session}/.system_generated/logs/transcript.jsonl")
}

fn agy_input(message: &str, at: &str) -> Value {
    let content = format!(
        "<USER_REQUEST>\n# Collaboration\n\nA long preamble.\n\n{message}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: x\n</ADDITIONAL_METADATA>"
    );
    json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
           "created_at": at, "content": content})
}

fn agy_response(content: Value, tool_calls: Option<Value>, at: &str) -> Value {
    let mut record = json!({"source": "MODEL", "type": "PLANNER_RESPONSE", "created_at": at});
    if !content.is_null() {
        record["content"] = content;
    }
    if let Some(tool_calls) = tool_calls {
        record["tool_calls"] = tool_calls;
    }
    record
}

#[test]
fn agy_reads_user_requests_and_final_planner_responses_only() {
    let home = TempHome::new("agy-basic");
    home.write_jsonl(
        &agy_path(SESSION),
        &[
            agy_input("what is in this repo?", "2026-12-03T01:00:00Z"),
            agy_response(
                Value::Null,
                Some(json!([{"name": "list_dir"}])),
                "2026-12-03T01:00:01Z",
            ),
            json!({"source": "MODEL", "type": "GENERIC", "content": "dir listing"}),
            agy_response(json!("with tools"), Some(json!([{"name": "x"}])), "t"),
            agy_response(json!(""), None, "t"),
            json!({"source": "SYSTEM", "type": "SYSTEM_MESSAGE", "content": "notice"}),
            json!({"source": "SYSTEM", "type": "CHECKPOINT", "content": "summary"}),
            agy_response(
                json!("It is a Rust project."),
                Some(json!([])),
                "2026-12-03T01:00:09Z",
            ),
        ],
    );

    let history = read(&home, TranscriptKind::Agy, SESSION, &options(10));

    assert_eq!(history.kind, "agy");
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.entries[0].from, AgentHistoryFrom::Owner);
    assert_eq!(
        history.entries[0].at.as_deref(),
        Some("2026-12-03T01:00:00Z")
    );
    assert!(history.entries[0].text.ends_with("what is in this repo?"));
    assert!(!history.entries[0].text.contains("USER_REQUEST"));
    assert!(!history.entries[0].text.contains("ADDITIONAL_METADATA"));
    assert_eq!(
        history.entries[1],
        agent("It is a Rust project.", "2026-12-03T01:00:09Z")
    );
}

#[test]
fn agy_keeps_the_end_of_a_long_input_where_the_message_is() {
    let home = TempHome::new("agy-clip");
    home.write_jsonl(&agy_path(SESSION), &[agy_input("the real question", "t")]);

    let history = read(
        &home,
        TranscriptKind::Agy,
        SESSION,
        &ReadOptions {
            max_text_chars: 30,
            ..options(10)
        },
    );

    let entry = &history.entries[0];
    assert!(entry.truncated);
    assert!(entry.text.starts_with("[cut "), "{}", entry.text);
    assert!(entry.text.ends_with("the real question"), "{}", entry.text);
}

// ---- reading bound, limit, clipping, errors ----

#[test]
fn only_the_newest_limit_entries_are_returned() {
    let home = TempHome::new("limit");
    let lines: Vec<Value> = (0..30)
        .map(|n| claude_user(&format!("input {n}"), "typed", "t"))
        .collect();
    home.write_jsonl(&claude_path(SESSION), &lines);

    let default = read(
        &home,
        TranscriptKind::Claude,
        SESSION,
        &options(DEFAULT_LIMIT),
    );
    let three = read(&home, TranscriptKind::Claude, SESSION, &options(3));

    assert_eq!(default.entries.len(), 10);
    assert_eq!(default.entries[0].text, "input 20");
    assert_eq!(default.entries[9].text, "input 29");
    let texts: Vec<_> = three.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["input 27", "input 28", "input 29"]);
    assert!(!default.incomplete);
}

#[test]
fn long_text_is_clipped_with_a_visible_marker() {
    let home = TempHome::new("clip");
    home.write_jsonl(
        &claude_path(SESSION),
        &[
            claude_user(&"x".repeat(1500), "typed", "t"),
            claude_user("short", "typed", "t"),
        ],
    );

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    let long = &history.entries[0];
    assert!(long.truncated);
    assert!(long.text.starts_with(&"x".repeat(1000)));
    assert!(
        long.text.ends_with("... [cut 500 more characters]"),
        "{}",
        long.text
    );
    assert!(!history.entries[1].truncated);
    assert_eq!(history.entries[1].text, "short");
}

#[test]
fn clipping_counts_characters_not_bytes() {
    let (text, truncated) = clip_text("你好世界和平", 4, ClipKeeps::Start);
    assert!(truncated);
    assert!(text.starts_with("你好世界"));
    assert!(text.contains("cut 2 more"));

    let (text, truncated) = clip_text("你好世界", 4, ClipKeeps::Start);
    assert!(!truncated);
    assert_eq!(text, "你好世界");
}

#[test]
fn a_file_larger_than_the_read_bound_returns_what_the_end_holds_and_says_so() {
    let home = TempHome::new("bound");
    let mut lines = vec![claude_user("the very first input", "typed", "t")];
    for n in 0..200 {
        lines.push(json!({"type": "api-request-blob", "blob": "z".repeat(1000), "n": n}));
    }
    lines.push(claude_user("recent input", "typed", "t"));
    home.write_jsonl(&claude_path(SESSION), &lines);
    let small_bound = ReadOptions {
        max_read_bytes: 20 * 1024,
        ..options(10)
    };

    let bounded = read(&home, TranscriptKind::Claude, SESSION, &small_bound);
    let unbounded = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    let texts: Vec<_> = bounded.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["recent input"]);
    assert!(bounded.incomplete);
    let texts: Vec<_> = unbounded.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["the very first input", "recent input"]);
    assert!(!unbounded.incomplete);
}

#[test]
fn a_cut_first_line_in_the_window_is_ignored() {
    let home = TempHome::new("cut-line");
    let mut lines = Vec::new();
    for n in 0..400 {
        lines.push(claude_user(
            &format!("input {n} {}", "y".repeat(500)),
            "typed",
            "t",
        ));
    }
    home.write_jsonl(&claude_path(SESSION), &lines);

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(5));

    assert_eq!(history.entries.len(), 5);
    assert!(history.entries[4].text.starts_with("input 399 "));
    assert!(!history.incomplete);
}

#[test]
fn unparseable_lines_are_skipped() {
    let home = TempHome::new("garbage");
    let mut bytes = b"not json at all\n".to_vec();
    bytes.extend_from_slice(claude_user("kept", "typed", "t").to_string().as_bytes());
    bytes.extend_from_slice(b"\n{\"truncated\": \n");
    home.write_raw(&claude_path(SESSION), &bytes);

    let history = read(&home, TranscriptKind::Claude, SESSION, &options(10));

    assert_eq!(history.entries, vec![owner("kept", "t")]);
}

#[test]
fn a_missing_transcript_is_reported() {
    let home = TempHome::new("missing");
    fs::create_dir_all(home.path().join(".claude/projects/-work-project")).unwrap();

    for kind in [
        TranscriptKind::Claude,
        TranscriptKind::Codex,
        TranscriptKind::Agy,
    ] {
        let result = read_history(home.path(), kind, SESSION, &options(10));
        assert!(
            matches!(result, Err(HistoryError::TranscriptNotFound)),
            "{kind:?}: {result:?}"
        );
    }
}

#[test]
fn a_session_id_that_is_not_a_plain_id_is_refused() {
    let home = TempHome::new("bad-id");

    for bad in ["", "../etc/passwd", "a/b", "id with space", "x\0y"] {
        let result = read_history(home.path(), TranscriptKind::Claude, bad, &options(10));
        assert!(
            matches!(result, Err(HistoryError::InvalidSessionId)),
            "{bad:?}"
        );
    }
}

#[test]
fn only_claude_codex_and_agy_have_a_transcript_kind() {
    assert_eq!(
        TranscriptKind::from_agent_label("claude"),
        Some(TranscriptKind::Claude)
    );
    assert_eq!(
        TranscriptKind::from_agent_label("codex"),
        Some(TranscriptKind::Codex)
    );
    assert_eq!(
        TranscriptKind::from_agent_label("agy"),
        Some(TranscriptKind::Agy)
    );
    assert_eq!(TranscriptKind::from_agent_label("pi"), None);
}
