//! Volatile per-process transcript evidence. Never serialize input records or
//! include parser errors in diagnostics: even malformed lines may be private.
use crate::wall_clock::now_unix_ms;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, Read, Seek, SeekFrom};

mod candidates;
mod codex;
#[cfg(test)]
mod tests;

const MAX_LINE: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_EVENTS: usize = 128;
pub(crate) const VERSION: &str = "0.177.4";
pub(crate) const CLAUDE_VERSION: &str = "2.1.352";
pub(crate) const AGY_VERSION: &str = "1.6.1";
// The agy transcript has no CLI version. Only this tested Linux build is supported.
pub(crate) const AGY_SHA256: &str =
    "93a2c733b736b700109b4efe9455e553fd97727d69f3dd3974cda0229b899a57";
type Check = Result<(), &'static str>;

#[derive(Default)]
pub(crate) struct Reader {
    cli: String,
    session: String,
    since: u64,
    offset: u64,
    seq: u64,
    pub(crate) events: VecDeque<Value>,
    pub(crate) paused: Option<&'static str>,
    pub(crate) version: Option<String>,
    evidence: candidates::Evidence,
    turn: Option<String>,
    inputs: Vec<String>,
    seen: HashSet<String>,
    finished: HashSet<String>,
    pending: Option<Value>,
    end: Option<Value>,
    exited: bool,
    stuck: bool,
}

impl Reader {
    pub(crate) fn new(cli: &str, session: &str, since: u64) -> Self {
        Self {
            cli: cli.into(),
            session: session.into(),
            since,
            // Linux verifies the agy executable before constructing a reader.
            version: (cli == "agy").then(|| AGY_VERSION.into()),
            ..Self::default()
        }
    }

    pub(crate) fn poll(&mut self, mut file: impl BufRead + Seek, waiting: bool, background: bool) {
        if self.exited || self.paused.is_some() {
            return;
        }
        if let Err(reason) = self.scan(&mut file, waiting, background) {
            self.paused = Some(reason);
            self.pending = None;
            self.end = None;
        }
    }

    fn scan(&mut self, file: &mut (impl BufRead + Seek), waiting: bool, background: bool) -> Check {
        let len = file.seek(SeekFrom::End(0)).map_err(|_| "read_failed")?;
        if len < self.offset {
            return Err("file_truncated");
        }
        file.seek(SeekFrom::Start(self.offset))
            .map_err(|_| "read_failed")?;
        let mut buf = Vec::new();
        let begin = self.offset;
        while self.offset < len {
            if self.offset - begin >= MAX_LINE {
                return Ok(());
            }
            buf.clear();
            let n = file
                .by_ref()
                .take(MAX_LINE.min(len - self.offset))
                .read_until(b'\n', &mut buf)
                .map_err(|_| "read_failed")?;
            if n as u64 >= MAX_LINE {
                return Err("oversized_record");
            }
            if buf.last() != Some(&b'\n') {
                return Ok(());
            }
            let record: Value = serde_json::from_slice(&buf).map_err(|_| "invalid_record")?;
            if !record.is_object() {
                return Err("invalid_record");
            }
            match self.cli.as_str() {
                "codex" => self.codex(&record, waiting || background)?,
                "claude" => self.claude(&record)?,
                "agy" => self.agy(&record)?,
                _ => return Err("unsupported_format"),
            }
            self.offset += n as u64;
        }
        if !waiting
            && !background
            && file.seek(SeekFrom::End(0)).map_err(|_| "read_failed")? == self.offset
        {
            self.finish();
        }
        Ok(())
    }

    fn publish(&mut self, mut event: Value) {
        self.seq += 1;
        event["seq"] = json!(self.seq);
        event["session_id"] = json!(self.session);
        event["committed_at_ms"] = json!(now_unix_ms());
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn finish(&mut self) {
        let Some(end) = self.end.take() else { return };
        if let Some(reply) = self.pending.take() {
            self.publish(reply);
        }
        self.publish(end);
        if let Some(turn) = self.turn.take() {
            self.finished.insert(turn);
        }
        self.stuck = false;
        self.inputs.clear();
        self.seen.clear();
    }

    /// Called only after a fresh ownership check and a second look at the
    /// live terminal. A blocked screen never creates a remote request.
    pub(crate) fn confirm_blocked(&mut self, blocked: bool) {
        if !blocked {
            self.stuck = false;
            return;
        }
        if !self.stuck
            && !self.exited
            && self.paused.is_none()
            && self.turn.is_some()
            && !self.inputs.is_empty()
            && self.end.is_none()
        {
            self.publish(
                json!({"type":"stuck","turn_id":self.turn,"inputs":self.inputs,
                "source":"terminal","observed_at_ms":now_unix_ms()}),
            );
            self.stuck = true;
        }
    }

    pub(crate) fn exit(&mut self) {
        if !self.exited && self.turn.is_some() {
            self.publish(json!({"type":"exited","turn_id":self.turn,"code":null,"signal":null}));
        }
        self.exited = true;
    }
}

fn required(value: &Value) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing_identity")
}
