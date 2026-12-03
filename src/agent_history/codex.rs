//! Codex: `~/.codex/sessions/<year>/<month>/<day>/rollout-<time>-<session id>.jsonl`.
//!
//! Only the `event_msg` completions of user and agent messages are read. The
//! `response_item` user messages mix in AGENTS.md and environment text.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::RawEntry;
use crate::api::schema::AgentHistoryFrom;

pub(super) fn find_transcript(home: &Path, session_id: &str) -> Option<PathBuf> {
    let suffix = format!("-{session_id}.jsonl");
    let sessions = home.join(".codex").join("sessions");
    // Newest day first: the session being read is usually a recent one.
    for year in sorted_children(&sessions) {
        for month in sorted_children(&year) {
            for day in sorted_children(&month) {
                let found = sorted_children(&day).into_iter().find(|file| {
                    file.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
                });
                if found.is_some() {
                    return found;
                }
            }
        }
    }
    None
}

/// The entries of a directory, newest name first.
fn sorted_children(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    paths.reverse();
    paths
}

pub(super) fn entry_from_record(record: &Value) -> Option<RawEntry> {
    if record["type"].as_str()? != "event_msg" {
        return None;
    }
    let payload = &record["payload"];
    if payload["type"].as_str()? != "item_completed" {
        return None;
    }
    let item = &payload["item"];
    let from = match item["type"].as_str()? {
        "UserMessage" => AgentHistoryFrom::Owner,
        "AgentMessage" if item["phase"].as_str() == Some("final_answer") => AgentHistoryFrom::Agent,
        _ => return None,
    };
    let text = item["content"]
        .as_array()?
        .iter()
        .filter(|part| {
            part["type"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("text"))
        })
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return None;
    }
    Some(RawEntry {
        from,
        at: record["timestamp"].as_str().map(str::to_string),
        text,
    })
}
