//! Reads the recent conversation of a Claude Code, Codex or Antigravity CLI
//! agent from the transcript file the agent keeps for its session.
//!
//! Herdr only knows the session id of a pane. The transcript is found from
//! that id under the agent's default data directory in the home of the user
//! the server runs as, every time it is read, so that a session started by
//! `/clear` is read from its new file. Nothing here touches pane state.

mod agy;
mod claude;
mod codex;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::api::schema::{AgentHistoryEntry, AgentHistoryFrom, AgentHistoryInfo};

pub(crate) const DEFAULT_LIMIT: usize = 10;
pub(crate) const MAX_LIMIT: usize = 100;
const MAX_TEXT_CHARS: usize = 1000;
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
const FIRST_READ_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptKind {
    Claude,
    Codex,
    Agy,
}

impl TranscriptKind {
    /// The agent label herdr records with a session: `claude`, `codex`, `agy`.
    pub(crate) fn from_agent_label(label: &str) -> Option<Self> {
        match label {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "agy" => Some(Self::Agy),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }

    fn find_transcript(self, home: &Path, session_id: &str) -> Option<PathBuf> {
        match self {
            Self::Claude => claude::find_transcript(home, session_id),
            Self::Codex => codex::find_transcript(home, session_id),
            Self::Agy => agy::find_transcript(home, session_id),
        }
    }

    fn entry_from_record(self, record: &serde_json::Value) -> Option<RawEntry> {
        match self {
            Self::Claude => claude::entry_from_record(record),
            Self::Codex => codex::entry_from_record(record),
            Self::Agy => agy::entry_from_record(record),
        }
    }

    /// Which end of an over-long text is kept. An Antigravity input starts
    /// with a long fixed preamble and ends with the message itself.
    fn clip_keeps(self) -> ClipKeeps {
        match self {
            Self::Agy => ClipKeeps::End,
            Self::Claude | Self::Codex => ClipKeeps::Start,
        }
    }
}

/// An entry as a record parser found it, before the text is clipped.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawEntry {
    from: AgentHistoryFrom,
    at: Option<String>,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipKeeps {
    Start,
    End,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadOptions {
    pub(crate) limit: usize,
    pub(crate) max_read_bytes: u64,
    pub(crate) max_text_chars: usize,
}

impl ReadOptions {
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            max_read_bytes: MAX_READ_BYTES,
            max_text_chars: MAX_TEXT_CHARS,
        }
    }
}

#[derive(Debug)]
pub(crate) enum HistoryError {
    /// The session id cannot name a transcript file.
    InvalidSessionId,
    TranscriptNotFound,
    Io(std::io::Error),
}

/// Reads the last `options.limit` entries of the session's transcript,
/// looking at no more than `options.max_read_bytes` of its end.
pub(crate) fn read_history(
    home: &Path,
    kind: TranscriptKind,
    session_id: &str,
    options: &ReadOptions,
) -> Result<AgentHistoryInfo, HistoryError> {
    if !is_plain_session_id(session_id) {
        return Err(HistoryError::InvalidSessionId);
    }
    let path = kind
        .find_transcript(home, session_id)
        .ok_or(HistoryError::TranscriptNotFound)?;
    let mut file = File::open(&path).map_err(HistoryError::Io)?;
    let metadata = file.metadata().map_err(HistoryError::Io)?;

    let tail = read_entries_from_end(&mut file, metadata.len(), kind, options)
        .map_err(HistoryError::Io)?;
    let entries = tail
        .entries
        .into_iter()
        .map(|raw| clip_entry(raw, options.max_text_chars, kind.clip_keeps()))
        .collect();

    Ok(AgentHistoryInfo {
        kind: kind.label().to_string(),
        session_id: session_id.to_string(),
        last_activity_at: metadata.modified().ok().and_then(format_rfc3339),
        entries,
        incomplete: tail.incomplete,
    })
}

/// Session ids become path components, so only the characters of real ids
/// are accepted.
fn is_plain_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn format_rfc3339(time: std::time::SystemTime) -> Option<String> {
    time::OffsetDateTime::from(time)
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

struct TailEntries {
    /// Oldest first.
    entries: Vec<RawEntry>,
    /// The bound was reached before enough entries were found.
    incomplete: bool,
}

/// Reads a growing window at the end of the file until `options.limit`
/// entries are found, the whole file has been read, or the window reached
/// `options.max_read_bytes`.
fn read_entries_from_end(
    file: &mut File,
    file_len: u64,
    kind: TranscriptKind,
    options: &ReadOptions,
) -> std::io::Result<TailEntries> {
    let max_window = options.max_read_bytes.min(file_len);
    let mut window = FIRST_READ_BYTES.min(max_window);
    loop {
        let bytes = read_last_bytes(file, file_len, window)?;
        let starts_at_file_start = window >= file_len;
        let entries = entries_in_tail(&bytes, starts_at_file_start, kind, options.limit);
        if entries.len() >= options.limit || starts_at_file_start {
            return Ok(TailEntries {
                entries,
                incomplete: false,
            });
        }
        if window >= max_window {
            return Ok(TailEntries {
                entries,
                incomplete: true,
            });
        }
        window = (window * 2).min(max_window);
    }
}

fn read_last_bytes(file: &mut File, file_len: u64, count: u64) -> std::io::Result<Vec<u8>> {
    let count = count.min(file_len);
    file.seek(SeekFrom::Start(file_len - count))?;
    let mut bytes = Vec::with_capacity(count as usize);
    file.take(count).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The newest `limit` entries in `bytes`, oldest first. When the bytes do not
/// start at the beginning of the file, the first line may be cut and is
/// skipped.
fn entries_in_tail(
    bytes: &[u8],
    starts_at_file_start: bool,
    kind: TranscriptKind,
    limit: usize,
) -> Vec<RawEntry> {
    let mut lines = bytes.split(|byte| *byte == b'\n');
    if !starts_at_file_start {
        lines.next();
    }
    let lines: Vec<&[u8]> = lines.collect();

    let mut entries = Vec::new();
    for line in lines.into_iter().rev() {
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(entry) = kind.entry_from_record(&record) {
            entries.push(entry);
            if entries.len() == limit {
                break;
            }
        }
    }
    entries.reverse();
    entries
}

fn clip_entry(raw: RawEntry, max_chars: usize, keeps: ClipKeeps) -> AgentHistoryEntry {
    let (text, truncated) = clip_text(&raw.text, max_chars, keeps);
    AgentHistoryEntry {
        from: raw.from,
        at: raw.at,
        text,
        truncated,
    }
}

/// Cuts `text` to `max_chars` characters and says so in the text itself.
fn clip_text(text: &str, max_chars: usize, keeps: ClipKeeps) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_string(), false);
    }
    let cut = total - max_chars;
    let clipped = match keeps {
        ClipKeeps::Start => {
            let kept: String = text.chars().take(max_chars).collect();
            format!("{kept}... [cut {cut} more characters]")
        }
        ClipKeeps::End => {
            let kept: String = text.chars().skip(cut).collect();
            format!("[cut {cut} earlier characters] ...{kept}")
        }
    };
    (clipped, true)
}

#[cfg(test)]
mod tests;
