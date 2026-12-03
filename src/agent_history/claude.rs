//! Claude Code: `~/.claude/projects/<launch dir>/<session id>.jsonl`.
//!
//! The launch directory is not necessarily the pane's directory, so the file
//! is looked for by session id in every project directory.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::RawEntry;
use crate::api::schema::AgentHistoryFrom;

/// Inputs that the user did not write: hook output and slash command echoes.
const INJECTED_TEXT_PREFIXES: [&str; 3] = ["<system-reminder", "<command-", "<local-command"];
/// Records of these origins are not the owner's input.
const NON_OWNER_ORIGINS: [&str; 2] = ["task-notification", "peer"];

pub(super) fn find_transcript(home: &Path, session_id: &str) -> Option<PathBuf> {
    let file_name = format!("{session_id}.jsonl");
    std::fs::read_dir(home.join(".claude").join("projects"))
        .ok()?
        .filter_map(Result::ok)
        .map(|project| project.path().join(&file_name))
        .find(|path| path.is_file())
}

pub(super) fn entry_from_record(record: &Value) -> Option<RawEntry> {
    if record["isSidechain"].as_bool() == Some(true) {
        return None;
    }
    match record["type"].as_str()? {
        "user" => owner_entry(record),
        "assistant" => agent_entry(record),
        _ => None,
    }
}

/// A typed or queued input; the content of a tool result is a list.
fn owner_entry(record: &Value) -> Option<RawEntry> {
    if !matches!(record["promptSource"].as_str(), Some("typed" | "queued")) {
        return None;
    }
    if record["isMeta"].as_bool() == Some(true)
        || record["isCompactSummary"].as_bool() == Some(true)
    {
        return None;
    }
    if let Some(origin) = record["origin"]["kind"].as_str() {
        if NON_OWNER_ORIGINS.contains(&origin) {
            return None;
        }
    }
    let text = owner_text(&record["message"]["content"])?;
    if text.trim().is_empty() || starts_with_injected_prefix(&text) {
        return None;
    }
    Some(RawEntry {
        from: AgentHistoryFrom::Owner,
        at: timestamp(record),
        text,
    })
}

/// The content is a string, or a list of blocks when the input carries an
/// image. A list with a tool result is not an input.
fn owner_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let blocks = content.as_array()?;
    if blocks
        .iter()
        .any(|block| block["type"].as_str() == Some("tool_result"))
    {
        return None;
    }
    Some(text_of_blocks(blocks))
}

fn text_of_blocks(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|block| block["type"].as_str() == Some("text"))
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn starts_with_injected_prefix(text: &str) -> bool {
    let text = text.trim_start();
    INJECTED_TEXT_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// The text of a record that ended the turn.
fn agent_entry(record: &Value) -> Option<RawEntry> {
    let message = &record["message"];
    if message["stop_reason"].as_str() != Some("end_turn") {
        return None;
    }
    let text = text_of_blocks(message["content"].as_array()?);
    if text.trim().is_empty() {
        return None;
    }
    Some(RawEntry {
        from: AgentHistoryFrom::Agent,
        at: timestamp(record),
        text,
    })
}

fn timestamp(record: &Value) -> Option<String> {
    record["timestamp"].as_str().map(str::to_string)
}
