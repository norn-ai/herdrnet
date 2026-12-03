//! Antigravity CLI: `~/.gemini/antigravity-cli/brain/<session id>/.system_generated/logs/transcript.jsonl`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::RawEntry;
use crate::api::schema::AgentHistoryFrom;

const REQUEST_OPEN: &str = "<USER_REQUEST>";
const REQUEST_CLOSE: &str = "</USER_REQUEST>";

pub(super) fn find_transcript(home: &Path, session_id: &str) -> Option<PathBuf> {
    let path = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("brain")
        .join(session_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    path.is_file().then_some(path)
}

pub(super) fn entry_from_record(record: &Value) -> Option<RawEntry> {
    let content = record["content"].as_str()?;
    let (from, text) = match record["type"].as_str()? {
        "USER_INPUT" => (AgentHistoryFrom::Owner, user_request(content)),
        "PLANNER_RESPONSE" if is_final_model_response(record) => {
            (AgentHistoryFrom::Agent, content.trim().to_string())
        }
        _ => return None,
    };
    if text.is_empty() {
        return None;
    }
    Some(RawEntry {
        from,
        at: record["created_at"].as_str().map(str::to_string),
        text,
    })
}

/// A model response that calls no tool ends the turn.
fn is_final_model_response(record: &Value) -> bool {
    record["source"].as_str() == Some("MODEL")
        && record["tool_calls"]
            .as_array()
            .is_none_or(|calls| calls.is_empty())
}

/// The text between the request tags; the metadata after them is dropped.
fn user_request(content: &str) -> String {
    let after_open = content
        .split_once(REQUEST_OPEN)
        .map_or(content, |(_, rest)| rest);
    let inside = after_open
        .split_once(REQUEST_CLOSE)
        .map_or(after_open, |(request, _)| request);
    inside.trim().to_string()
}
