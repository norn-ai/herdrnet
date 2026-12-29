//! Per-process transcript evidence. Never serialize input records or
//! include parser errors in diagnostics: even malformed lines may be private.
use crate::wall_clock::now_unix_ms;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, Read, Seek, SeekFrom};

mod candidates;
mod codex;
mod errors;
pub(crate) mod features;
mod settlement;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod takeover;
mod titles;

pub(crate) fn source_id(cli: &str, session: &str, event: &Value) -> Value {
    // Claude and agy publish a start and an end for the same call. A client
    // rejects one identity with two different bodies, so the phase is part
    // of it. Codex publishes only the end and keeps its original identity.
    let last = if cli != "codex" && event["type"] == "tool" {
        &event["phase"]
    } else {
        &event["apiBlockIndex"]
    };
    json!([
        "file",
        cli,
        session,
        event["type"],
        (cli == "codex" || matches!(event["type"].as_str(), Some("turn.started" | "turn.ended")))
            .then_some(&event["turn_id"]),
        event["id"],
        last
    ])
}
#[cfg(test)]
mod privacy_tests;
#[cfg(test)]
pub(crate) mod tests;

const MAX_LINE: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_EVENTS: usize = 32;
pub(crate) const INVALID_SEQUENCE: &str = "invalid_event_sequence";
type Check = Result<(), &'static str>;

// Only explicitly turn-local errors may advance past an unpublishable
// record. Identity, schema and byte-stream failures default to fail-closed.
pub(crate) fn recovery(reason: &str) -> &'static str {
    match reason {
        "checking"
        | "awaiting_records"
        | "awaiting_metadata"
        | "agy_help_unavailable"
        | "agy_launch_excluded"
        | "ownership_unverified"
        | "source_changed"
        | "writer_conflict"
        | "writer_check_failed"
        | "read_failed" => "retry",
        "invalid_assistant_format"
        | "invalid_input_format"
        | "invalid_planner_format"
        | "invalid_truncated_fields"
        | "waiting_for_clean_turn"
        | "missing_block"
        | "missing_block_index"
        | "missing_step"
        | "missing_identity"
        | "missing_start"
        | "missing_input"
        | "unknown_phase"
        | "unknown_content"
        | "missing_content"
        | "invalid_text"
        | "too_many_pending_blocks"
        | "unsettled_turn"
        | "turn_mismatch"
        | "final_mismatch"
        | "input_after_completion"
        | "unexpected_continuation" => "next_turn",
        _ => "new_binding",
    }
}

#[derive(Default, Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) struct TurnIssues {
    pub count: u64,
    pub last_reason: Option<&'static str>,
    pub offset: u64,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) struct Reader {
    cli: String,
    session: String,
    #[serde(default)]
    pub(crate) fresh: bool,
    since: u64,
    pub(crate) offset: u64,
    #[serde(skip)]
    pub(crate) decisions: Option<Vec<(u64, u64, &'static str)>>,
    seq: u64,
    #[serde(skip)]
    pub(crate) events: VecDeque<Value>,
    // One Claude tool record can release up to MAX_PENDING_BLOCKS at once.
    // Move the already verified blocks here and page them before reading on.
    ready: VecDeque<Value>,
    draining: bool,
    pub(crate) backpressured: bool,
    #[serde(skip)]
    pub(crate) paused: Option<&'static str>,
    pub(crate) version: Option<String>,
    pub(crate) format_verified: bool,
    #[serde(skip)]
    pub(crate) issues: TurnIssues,
    isolating: bool,
    evidence: candidates::Evidence,
    #[serde(default)]
    settlement: settlement::Settlement,
    #[serde(default)]
    last_stop: u64,
    #[serde(default)]
    continuation: settlement::Continuation,
    // Supplied by the journal open on every load, never checkpointed.
    #[serde(skip)]
    pub(crate) features: features::Features,
    #[serde(default, skip_serializing_if = "features::Calls::is_empty")]
    calls: features::Calls,
    turn: Option<String>,
    // A restored open turn predating error support keeps its original rules,
    // even if its last records are appended after the upgrade.
    #[serde(default)]
    turn_errors: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agy_step_index: Option<u64>,
    #[serde(skip)]
    pub(crate) turn_errors_from: u64,
    inputs: Vec<String>,
    seen: HashSet<String>,
    finished: HashSet<String>,
    pending: Option<Value>,
    end: Option<Value>,
    exit_limit: Option<u64>,
    gaps: VecDeque<(u64, u64)>,
    skip_before: u64,
    exited: bool,
    stuck: bool,
    /// Events of records before this offset are withheld (see `takeover`).
    #[serde(default, skip_serializing_if = "is_zero")]
    published_from: u64,
    /// The last withheld start of a turn. Taken before the first checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    withheld_start: Option<Value>,
    /// The turn that was running at the takeover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    taken_over: Option<String>,
    /// The current isolation waits for the first turn after a takeover.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    resting: bool,
    /// The cursor stands inside a line that is no record for this reader.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    discarding: bool,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn parse_record(line: &[u8]) -> Result<Value, &'static str> {
    let record: Value = serde_json::from_slice(line).map_err(|_| "invalid_record")?;
    if !record.is_object() {
        return Err("invalid_record");
    }
    if record["type"].as_str().is_none_or(str::is_empty) {
        return Err("missing_record_type");
    }
    Ok(record)
}

impl Reader {
    fn begin_turn(&mut self, id: String) {
        self.error_since = None;
        self.claude_parent = None;
        self.agy_step_index = None;
        self.turn = Some(id);
        self.turn_errors = self.offset >= self.turn_errors_from;
    }

    pub(crate) fn new(cli: &str, session: &str, since: u64) -> Self {
        Self {
            cli: cli.into(),
            session: session.into(),
            since,
            ..Self::default()
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn unresolved(&self) -> Option<u64> {
        self.evidence
            .before_tool
            .first()
            .or(self.pending.as_ref())
            .or(self.end.as_ref())
            .and_then(|v| v["offset"].as_u64())
    }
    fn advance_record(&mut self, n: u64, reason: &'static str) {
        if let Some(decisions) = self.decisions.as_mut() {
            decisions.push((self.offset, self.offset + n, reason));
        }
        self.offset += n;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn awaiting_clean_input(&self) -> bool {
        self.isolating || !self.gaps.is_empty()
    }

    /// A taken over agent read idle and nothing new has started since. Every
    /// other isolation forgets the earlier turns.
    fn idle_since_takeover(&self) -> bool {
        self.isolating && self.turn.is_none() && self.continuation.previous.is_some()
    }

    // The cursor advances only past complete records. An unchanged EOF
    // must not turn an unresolved record back into an idle stream.
    pub(crate) fn readiness(&self) -> Option<&'static str> {
        self.paused.or({
            if self.format_verified {
                None
            } else if self.offset == 0 || self.idle_claude_history() {
                Some("awaiting_records")
            } else {
                Some("awaiting_metadata")
            }
        })
    }

    pub(crate) fn poll_snapshot(
        &mut self,
        file: &std::fs::File,
        end: u64,
        waiting: bool,
        background: bool,
    ) {
        self.exit_limit = Some(end);
        self.poll(std::io::BufReader::new(file), waiting, background);
        self.exit_limit = None;
    }

    pub(crate) fn poll(&mut self, mut file: impl BufRead + Seek, waiting: bool, background: bool) {
        if self.exited
            || self
                .paused
                .is_some_and(|reason| recovery(reason) == "new_binding")
        {
            return;
        }
        self.paused = None;
        if let Err(reason) = self.scan(&mut file, waiting, background) {
            self.paused = Some(reason);
            if reason != "read_failed" {
                self.pending = None;
                self.end = None;
                self.evidence.before_tool.clear();
            }
        } else if self.isolating {
            self.paused = self.issues.last_reason.or(Some("waiting_for_clean_turn"));
        }
    }

    // A held task end or scan budget may leave the cursor behind the
    // verified length. Consume that prefix before isolating the disputed tail.
    pub(crate) fn resume_after_conflict(&mut self, verified_end: u64, end: u64) {
        // Keep a previous split-line exclusion in force even if another
        // writer arrives before the reader has caught up. Bound the backlog
        // like the event queue and quarantine excess intervals together.
        let full = self.gaps.len() == MAX_EVENTS;
        if let Some((_, until)) = self.gaps.back_mut() {
            if full || *until >= verified_end {
                *until = (*until).max(end);
                return;
            }
        }
        self.gaps.push_back((verified_end, end));
    }

    // Return false when the caller must keep the verified end on hold.
    fn enter_gap(&mut self, held: bool) -> bool {
        if held && self.end.is_some() {
            return false;
        }
        self.skip_before = self.gaps.pop_front().expect("known conflict interval").1;
        // Neither an untrusted completion nor a later clean turn can settle
        // an incomplete turn. Use the same progress rule as a bounded exit.
        self.release_verified_prefix();
        self.isolate_turn("waiting_for_clean_turn");
        true
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn silent_tail(&self, file: &std::fs::File, end: u64) -> bool {
        if self.paused.is_some() {
            return false;
        }
        let mut probe = self.clone();
        probe.events.clear();
        probe.release_verified_prefix();
        probe.events.clear();
        let turn = probe.turn.clone();
        let inputs = probe.inputs.clone();
        probe.poll_snapshot(file, end, false, false);
        probe.release_verified_prefix();
        probe.offset == end
            && probe.paused.is_none()
            && probe.events.is_empty()
            && probe.turn == turn
            && probe.inputs == inputs
            && !probe.backpressured
            && probe.unresolved().is_none()
    }

    pub(crate) fn release_verified_prefix(&mut self) {
        self.finish();
        self.publish_pending_progress();
    }

    fn isolate_turn(&mut self, reason: &'static str) {
        if !self.isolating {
            self.issues.count += 1;
            self.issues.last_reason = Some(reason);
            self.issues.offset = self.offset;
        }
        if self.status_journal() {
            self.close_status("isolated", true);
            self.continuation = Default::default();
        }
        self.continued();
        if self.cli == "codex" && self.decisions.is_some() && self.turn.is_some() {
            self.publish(
                json!({"type":"turn.ended","source":"codex","turn_id":self.turn,
                "inputs":self.inputs,"reason":"unconfirmed","evidence":"isolated",
                "offset":self.offset,"observed_at_ms":now_unix_ms()}),
            );
        }
        self.isolating = true;
        self.resting = false;
        self.pending = None;
        self.end = None;
        self.evidence.before_tool.clear();
        self.stuck = false;
        self.inputs.clear();
        if self.cli == "codex" {
            self.seen.clear();
            if let Some(turn) = self.turn.take() {
                self.finished.insert(turn);
            }
        } else {
            self.turn = None;
        }
    }

    fn consume(&mut self, record: &Value, held: bool) -> Check {
        match self.cli.as_str() {
            "codex" => self.codex(record, held)?,
            "claude" => {
                if self.isolating
                    && !self.idle_since_takeover()
                    && record["promptSource"] != "typed"
                    && !(self.status_journal() && record["promptSource"] == "queued")
                {
                    return Ok(());
                }
                self.claude(record)?;
            }
            "agy" => self.agy(record)?,
            _ => return Err("unsupported_format"),
        }
        // Only a verified task start or explicit main-session input can
        // establish a new turn. A background continuation cannot recover it,
        // except after a takeover, which knows the turn that it continues.
        if self.turn.is_some() {
            self.isolating = false;
        }
        Ok(())
    }

    /// Goes past a record that would end a stream, because a reply could be
    /// hidden in it. Before a takeover nothing is published, so there it only
    /// gives up the turn that contains it. The first line of a rollout has to
    /// be accepted all the same: it tells whose thread this is.
    fn pass_over(&mut self, n: u64, reason: &'static str) -> Check {
        let identified = self.cli != "codex" || self.format_verified;
        if !self.reads_before_takeover() || !identified {
            return Err(reason);
        }
        self.isolate_turn("waiting_for_clean_turn");
        self.advance_record(n, reason);
        Ok(())
    }

    fn scan(&mut self, file: &mut (impl BufRead + Seek), waiting: bool, background: bool) -> Check {
        let len = file.seek(SeekFrom::End(0)).map_err(|_| "read_failed")?;
        let len = len.min(self.exit_limit.unwrap_or(len));
        if len < self.offset {
            return Err("file_truncated");
        }
        file.seek(SeekFrom::Start(self.offset))
            .map_err(|_| "read_failed")?;
        let mut buf = Vec::new();
        let begin = self.offset;
        self.backpressured = false;
        loop {
            // Finishing a turn may emit a final and its end together. Leave
            // the next complete record in the file until both slots exist.
            let slots = if self.end.is_some()
                || (self.status_journal()
                    && self.cli == "agy"
                    && self.turn.is_none()
                    && self.continuation.previous.is_some())
                || (self.decisions.is_some()
                    && self.cli == "codex"
                    && self.pending.is_some()
                    && !self.gaps.is_empty())
            {
                2
            } else {
                1
            };
            if !self.draining && self.events.len() + slots > MAX_EVENTS {
                self.backpressured = true;
                return Ok(());
            }
            if let Some(event) = self.ready.pop_front() {
                self.publish(event);
                continue;
            }
            if self
                .gaps
                .front()
                .is_some_and(|&(limit, _)| self.offset >= limit)
            {
                if !self.enter_gap(waiting || background) {
                    return Ok(());
                }
                continue;
            }
            if self.offset == len {
                break;
            }
            if self.offset - begin >= MAX_LINE {
                return Ok(());
            }
            buf.clear();
            let n = file
                .by_ref()
                .take(MAX_LINE.min(len - self.offset))
                .read_until(b'\n', &mut buf)
                .map_err(|_| "read_failed")?;
            if self.discarding {
                if n == 0 {
                    return Err("file_truncated");
                }
                self.discarding = buf.last() != Some(&b'\n');
                self.advance_record(n as u64, "oversized_record");
                continue;
            }
            // A line straddling the boundary belongs to the gap in full.
            while self.gaps.front().is_some_and(|&(limit, _)| {
                self.offset + n as u64 > limit || buf.last() != Some(&b'\n')
            }) {
                if !self.enter_gap(waiting || background) {
                    return Ok(());
                }
            }
            if n as u64 >= MAX_LINE {
                self.pass_over(n as u64, "oversized_record")?;
                self.discarding = buf.last() != Some(&b'\n');
                continue;
            }
            if buf.last() != Some(&b'\n') {
                return Ok(());
            }
            if self.offset < self.skip_before && (self.cli != "codex" || self.format_verified) {
                self.advance_record(n as u64, "disputed");
                continue;
            }
            let record = match parse_record(&buf) {
                Ok(record) => record,
                Err(reason) => {
                    self.pass_over(n as u64, reason)?;
                    continue;
                }
            };
            // Leave the new start unread until a held, verified end can
            // be published. Waiting is not a malformed turn.
            if self.end.is_some()
                && (waiting || background)
                && record["type"] == "event_msg"
                && record["payload"]["type"] == "task_started"
            {
                return Ok(());
            }
            let seq = self.seq;
            let mut classification = "control_or_excluded";
            if let Err(reason) = self.consume(&record, waiting || background) {
                if recovery(reason) != "next_turn" {
                    self.pass_over(n as u64, reason)?;
                    continue;
                }
                self.isolate_turn(reason);
                classification = reason;
            } else if self.seq != seq {
                classification = "published";
            } else if self.pending.is_some()
                || self.end.is_some()
                || !self.evidence.before_tool.is_empty()
            {
                classification = "pending";
            }
            self.advance_record(n as u64, classification);
        }
        if !waiting
            && !background
            && (self.exit_limit == Some(self.offset)
                || file.seek(SeekFrom::End(0)).map_err(|_| "read_failed")? == self.offset)
        {
            self.finish();
        }
        Ok(())
    }

    fn publish(&mut self, event: Value) {
        if event["offset"]
            .as_u64()
            .is_some_and(|at| at < self.published_from)
        {
            if event["type"] == "turn.started" {
                self.withheld_start = Some(event);
            }
            return;
        }
        self.append(event);
    }

    fn append(&mut self, mut event: Value) {
        let Some(seq) = self.seq.checked_add(1) else {
            self.paused = Some(INVALID_SEQUENCE);
            return;
        };
        self.seq = seq;
        event["seq"] = json!(self.seq);
        event["session_id"] = json!(self.session);
        event["committed_at_ms"] = json!(now_unix_ms());
        if self.events.len() == MAX_EVENTS {
            // Retirement cannot wait on an absent client. Keep the terminal
            // suffix including exited. Feed reports holes by sequence number.
            debug_assert!(self.draining || self.exited);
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
        if self.events.len() < MAX_EVENTS
            && !self.stuck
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

    // The descriptor was opened while ownership was verifiable. Read the
    // exit snapshot only, even if a replacement later appends to this inode.
    pub(crate) fn drain_exit(&mut self, file: &mut std::fs::File, end: u64) -> Check {
        self.draining = true;
        self.backpressured = false;
        let result = self.drain(file, end);
        self.exit(result.err());
        result
    }

    fn drain(&mut self, file: &mut std::fs::File, end: u64) -> Check {
        self.exit_limit = Some(end);
        let mut buf = std::io::BufReader::new(file);
        loop {
            let before = self.offset;
            self.poll(&mut buf, false, false);
            if let Some(reason) = self.paused {
                if recovery(reason) == "next_turn" && self.offset > before && self.offset < end {
                    continue;
                }
                return Err(reason);
            }
            if self.offset == end {
                if !self.format_verified && !self.idle_claude_history() {
                    return Err("missing_metadata");
                }
                // Without completion evidence this public item can only be progress.
                self.release_verified_prefix();
                return Ok(());
            }
            if self.offset > end || self.offset == before {
                // The partial record cannot settle the turn. Only events
                // from complete records before the boundary are eligible.
                self.release_verified_prefix();
                return Err("incomplete_exit");
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn flush_verified(&mut self, mut drain: impl FnMut(&mut Self)) {
        // At most one already-authorized Claude tool group remains.
        while let Some(event) = self.ready.pop_front() {
            self.publish(event);
            if self.events.len() == MAX_EVENTS {
                drain(self);
            }
        }
        self.release_verified_prefix();
    }

    pub(crate) fn exit(&mut self, error: Option<&str>) {
        self.publish_exit(exit_event(self.turn.as_deref(), error));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn open_inputs(&self) -> Value {
        json!({"turn_id":self.turn,"inputs":self.inputs})
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn exit_journal(&mut self, error: Option<&str>) {
        if self.can_settle() {
            self.close_status("exit", false);
        }
        let mut event = exit_event(self.turn.as_deref(), error);
        // An open turn may contain queued input IDs absent from every reply.
        // Process exit terminates them without inventing completion evidence.
        if self.turn.is_some() {
            event["inputs"] = json!(self.inputs);
        }
        self.publish_exit(event);
    }

    fn publish_exit(&mut self, event: Value) {
        if !self.exited {
            self.exited = true;
            self.publish(event);
        }
    }
}

pub(crate) fn exit_event(turn: Option<&str>, error: Option<&str>) -> Value {
    json!({"type":"exited","turn_id":turn,"code":null,"signal":null,
           "drain_complete":error.is_none(),"drain_error":error})
}

// Version strings are diagnostics only. Never echo arbitrary record data.
fn reported_version(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|v| {
            !v.is_empty() && v.len() <= 64 && v.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        })
        .map(str::to_owned)
}

fn required(value: &Value) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing_identity")
}
