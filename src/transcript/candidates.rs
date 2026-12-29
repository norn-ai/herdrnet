//! Completed public text is progress. Neither a Claude Stop nor an idle
//! planner step proves that the user's turn has finished.
use super::*;
use crate::terminal::agent_replies::MAX_AGENT_REPLY_BYTES;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

const MAX_PENDING_BLOCKS: usize = 128;

#[derive(serde::Serialize, serde::Deserialize, Clone, Default, PartialEq)]
enum ClaudeHistory {
    #[default]
    Unknown,
    OldInput,
    CurrentOrUndated,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Evidence {
    history: ClaudeHistory,
    blocks: HashSet<(String, u64)>,
    #[serde(skip)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) new_ids: Vec<(String, Option<u64>)>,
    #[serde(skip)]
    pub(super) before_tool: Vec<Value>,
}

pub(super) fn timestamp(value: &Value) -> Option<u64> {
    let at = OffsetDateTime::parse(value.as_str()?, &Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

impl Reader {
    pub(crate) fn idle_claude_history(&self) -> bool {
        self.evidence.history == ClaudeHistory::OldInput
    }

    fn input(&mut self, id: String, at: Option<u64>, queued: bool) -> Check {
        if at.ok_or("missing_start")? / 1000 < self.since {
            if self.fresh {
                return Err("history_conflict");
            }
            return Ok(());
        }
        if !self.seen.insert(id.clone()) {
            return Ok(());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if self.cli == "claude" && self.decisions.is_some() {
            self.evidence.new_ids.push((id.clone(), None));
        }
        self.before_input(queued);
        self.continued();
        let root = !queued || self.turn.is_none();
        if root {
            self.begin_turn(id.clone());
            self.inputs.clear();
            self.evidence.before_tool.clear();
            self.stuck = false;
        }
        self.error_since = self.error_since.max(at);
        if self.cli == "claude" {
            self.claude_parent = Some(id.clone());
        } else {
            self.agy_step_index = id.parse().ok();
        }
        self.inputs.push(id);
        if root {
            self.root_turn_started(at);
        }
        Ok(())
    }

    fn progress(&self, id: &str, text: &str, at: Option<u64>, source_truncated: bool) -> Value {
        let end = text.floor_char_boundary(MAX_AGENT_REPLY_BYTES);
        json!({
            "type":"reply","phase":"progress","source":self.cli,"id":id,
            "turn_id":self.turn,"inputs":self.inputs,"offset":self.offset,
            "observed_at_ms":now_unix_ms(),"source_at_ms":at,
            "text":&text[..end],"truncated":source_truncated || end < text.len(),
            "source_truncated":source_truncated,"display_truncated":end < text.len()
        })
    }

    // Carry only the proven tip of the main chain across checkpoints. A
    // synthetic UUID absent from a legacy checkpoint proves no membership.
    fn claude_linked(&self, row: &Value) -> bool {
        self.claude_parent.is_some() && row["parentUuid"].as_str() == self.claude_parent.as_deref()
    }

    pub(super) fn claude(&mut self, row: &Value) -> Check {
        if self.turn_errors
            && self.turn.is_some()
            && row["sessionId"] == self.session
            && row["isSidechain"] == false
            && row["isApiErrorMessage"] != true
            && row["subtype"] != "stop_hook_summary"
            && self.claude_linked(row)
        {
            if let Ok(id) = required(&row["uuid"]) {
                self.claude_parent = Some(id.into());
            }
        }
        if matches!(row["type"].as_str(), Some("system" | "attachment")) {
            self.claude_stop(row, timestamp(&row["timestamp"]));
        }
        if !matches!(row["type"].as_str(), Some("user" | "assistant")) || row["isSidechain"] == true
        {
            return Ok(());
        }
        if row["isSidechain"] != false {
            return Err("missing_chain_identity");
        }
        if row["sessionId"] != self.session {
            return Err("session_mismatch");
        }
        let msg = &row["message"];
        if row["type"] == "user" && msg["role"] != "user" {
            return Err("invalid_input_format");
        }
        let at = timestamp(&row["timestamp"]);
        let historical = at.is_some_and(|t| t / 1000 < self.since);
        if historical && self.fresh {
            return Err("history_conflict");
        }
        // Even an unverified interruption breaks the pending text/tool pair.
        // Settling as cancelled separately requires a verified marker.
        if row["type"] == "user" && row["interruptedMessageId"].is_string() {
            self.evidence.before_tool.clear();
            if !historical {
                self.claude_interrupted(row);
            }
            return Ok(());
        }
        if !historical && row["type"] == "user" && row["entrypoint"] == "cli" {
            if row["promptSource"] == "system" {
                self.system_prompt(row, at)?;
            } else if row.get("promptSource").is_none() {
                if self.status_journal() {
                    self.background_task(row);
                }
                self.claude_interrupted(row);
                self.claude_tool_results(&msg["content"], at);
            }
        }
        // Historical user-role rows include tool results and local commands.
        // Without promptSource they can establish idleness only.
        if !historical {
            self.evidence.history = ClaudeHistory::CurrentOrUndated;
        }
        let old_input = historical && row["type"] == "user" && row.get("promptSource").is_none();
        let input = row["type"] == "user"
            && matches!(row["promptSource"].as_str(), Some("typed" | "queued"));
        // The pane of a taken over agent can read idle too early. What the
        // model writes next continues the turn that seemed to be over.
        let resumes = self.idle_since_takeover();
        if !input && !old_input && ((self.turn.is_none() && !resumes) || row["type"] != "assistant")
        {
            return Ok(());
        }
        let api_error = row.get("isApiErrorMessage").is_some_and(|v| v != false);
        let excluded = ["isMeta", "isCompactSummary", "isAbortedMidStream"]
            .iter()
            .any(|key| row.get(key).is_some_and(|v| v != false));
        // An old open turn still uses the old rules for error publication.
        // A duplicate appended beyond its verified prefix is not new output.
        if api_error && self.offset >= self.turn_errors_from && self.settlement.concluded() {
            return Ok(());
        }
        if api_error && self.turn_errors {
            if excluded
                || historical
                || !self.status_journal()
                || self.turn.is_none()
                || self.offset < self.published_from
                || !self.claude_linked(row)
                || at.zip(self.error_since).is_none_or(|(t, input)| t < input)
            {
                return Ok(());
            }
            if let (Ok(uuid), Some(error)) = (required(&row["uuid"]), errors::claude(row)) {
                if self.seen.insert(uuid.into()) {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    self.evidence.new_ids.push((uuid.into(), None));
                    self.claude_parent = Some(uuid.into());
                    self.claude_error(row, uuid, error);
                    self.evidence.before_tool.clear();
                }
            }
            return Ok(());
        }
        if excluded || api_error {
            self.claude_output(row);
            self.evidence.before_tool.clear();
            return Ok(());
        }
        if historical {
            // A resumed TUI may stay idle indefinitely. Historical main-chain
            // inputs establish the format, never a live turn or a reply.
            if row["entrypoint"] == "cli" && required(&row["uuid"]).is_ok() {
                if input {
                    self.format_verified = true;
                } else if old_input && self.evidence.history == ClaudeHistory::Unknown {
                    self.evidence.history = ClaudeHistory::OldInput;
                }
            }
            return Ok(());
        }
        if row["entrypoint"] != "cli" {
            return Err("unsupported_mode");
        }
        self.version = reported_version(&row["version"]);
        if input {
            self.input(
                required(&row["uuid"])?.into(),
                at,
                row["promptSource"] == "queued",
            )?;
            self.format_verified = true;
            return Ok(());
        }
        if msg["model"] == "<synthetic>" {
            return Ok(());
        }
        let Some([block]) = msg["content"].as_array().map(Vec::as_slice) else {
            return Err("missing_block");
        };
        match block["type"].as_str() {
            Some("thinking" | "redacted_thinking") => {
                self.claude_output(row);
                return Ok(());
            }
            Some("text" | "tool_use") => {}
            _ => return Err("unknown_content"),
        }
        if row["madeBy"] != "model"
            || msg["type"] != "message"
            || msg["role"] != "assistant"
            || msg["model"].as_str().is_none_or(str::is_empty)
        {
            return Err("invalid_assistant_format");
        }
        let index = row["apiBlockIndex"].as_u64().ok_or("missing_block_index")?;
        let model = required(&msg["id"])?;
        let uuid = required(&row["uuid"])?;
        if !self.evidence.blocks.insert((uuid.into(), index)) {
            return Ok(());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if self.decisions.is_some() {
            self.evidence.new_ids.push((uuid.into(), Some(index)));
        }
        if resumes {
            self.begin_continuation(uuid, None);
        }
        self.claude_output(row);
        if block["type"] == "tool_use" {
            if self.status_journal() {
                self.background_tool(block)
            }
            if msg["stop_reason"] == "tool_use" {
                for event in std::mem::take(&mut self.evidence.before_tool) {
                    if event["message_id"] == model
                        && event["apiBlockIndex"].as_u64().is_some_and(|i| i < index)
                    {
                        self.ready.push_back(event);
                    }
                }
            }
            self.claude_tool_use(block, row["cwd"].as_str(), at);
            return Ok(());
        }
        let text = block["text"].as_str().ok_or("invalid_text")?;
        if text.trim().is_empty() || text == "(no content)" {
            if msg["stop_reason"] == "end_turn" {
                self.claude_end(uuid, None);
            }
            return Ok(());
        }
        let mut event = self.progress(uuid, text, at, false);
        event["uuid"] = json!(uuid);
        event["message_id"] = json!(model);
        event["apiBlockIndex"] = json!(index);
        match msg["stop_reason"].as_str() {
            Some("tool_use") => {
                if self.evidence.before_tool.len() >= MAX_PENDING_BLOCKS {
                    return Err("too_many_pending_blocks");
                }
                self.evidence.before_tool.push(event);
            }
            Some("end_turn") => {
                self.claude_end(uuid, Some(&event));
                self.publish(event)
            }
            // A streamed partial can be followed by a linked interrupt.
            // Keep its message identity, never treat the fragment as final.
            None if self.status_journal() && msg.get("stop_reason") == Some(&Value::Null) => {}
            _ => return Err("unknown_phase"),
        }
        Ok(())
    }

    pub(super) fn agy(&mut self, row: &Value) -> Check {
        let input = row["type"] == "USER_INPUT"
            && row["source"] == "USER_EXPLICIT"
            && row["status"] == "DONE";
        if self.offset == 0 && !input {
            return Err("unverified_conversation");
        }
        let at = timestamp(&row["created_at"]);
        if row["type"] == "USER_INPUT" && !input {
            return Err("invalid_input_format");
        }
        if input {
            let id = row["step_index"].as_u64().ok_or("missing_step")?;
            self.format_verified = true;
            // Only the journal can distinguish an active tool from a stopped turn.
            return self.input(id.to_string(), at, self.decisions.is_some());
        }
        if row["type"] == "PLANNER_RESPONSE"
            && (!row["status"].is_string() || !row["source"].is_string())
        {
            return Err("invalid_planner_format");
        }
        if at.is_some_and(|t| t / 1000 < self.since) || row["type"] == "SYSTEM_MESSAGE" {
            return Ok(());
        }
        if row["type"] == "PLANNER_RESPONSE" && row["source"] == "MODEL" {
            if let Some(step) = row["step_index"].as_u64() {
                if self.evidence.blocks.contains(&(self.session.clone(), step)) {
                    return Ok(());
                }
                if row["status"] == "DONE" {
                    self.agy_resume(step);
                }
            }
        }
        if self.turn.is_none() {
            return Ok(());
        }
        if self.offset >= self.turn_errors_from {
            let step = row["step_index"].as_u64();
            if row["status"] == "ERROR" || row["type"] == "ERROR_MESSAGE" {
                // The hook identifies a step, not its turn. Reject stale
                // steps before they can reset a newer answer or cancellation.
                if self.settlement.concluded()
                    || step
                        .zip(self.agy_step_index)
                        .is_none_or(|(n, last)| n <= last)
                    || at.zip(self.error_since).is_none_or(|(t, input)| t < input)
                {
                    return Ok(());
                }
            }
            self.agy_step_index = self.agy_step_index.max(step);
        }
        self.agy_step(row, at);
        self.agy_tools(row, at);
        if row["type"] != "PLANNER_RESPONSE" || row["status"] != "DONE" || row["source"] != "MODEL"
        {
            return Ok(());
        }
        let text = match row.get("content") {
            Some(Value::String(text)) if text.trim().is_empty() => return Ok(()),
            Some(Value::String(text)) => text,
            None if row.get("thinking").is_some() || row["tool_calls"].is_array() => return Ok(()),
            _ => return Err("invalid_text"),
        };
        let step = row["step_index"].as_u64().ok_or("missing_step")?;
        let source_truncated = match row.get("truncated_fields") {
            None => false,
            Some(Value::Array(fields)) if fields.iter().all(Value::is_string) => {
                fields.iter().any(|field| field == "content")
            }
            _ => return Err("invalid_truncated_fields"),
        };
        if self.evidence.blocks.insert((self.session.clone(), step)) {
            let mut event = self.progress(&step.to_string(), text, at, source_truncated);
            event["step_index"] = json!(step);
            if row
                .get("tool_calls")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
            {
                self.agy_answer(&event);
            }
            self.publish(event);
        }
        Ok(())
    }
}

// The durable reader needs every past ID to reject late duplicates. Keep
// them in memory, but serialize only additions since the last safe cursor.
#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Reader {
    pub(crate) fn claude_checkpoint(
        &mut self,
        inline: bool,
    ) -> (Value, Vec<(String, Option<u64>)>) {
        let inputs = std::mem::take(&mut self.seen);
        let blocks = std::mem::take(&mut self.evidence.blocks);
        let mut value = json!(self);
        value["seen"] = json!(inputs.len());
        value["evidence"]["blocks"] = json!(blocks.len());
        self.seen = inputs;
        self.evidence.blocks = blocks;
        let mut delta = std::mem::take(&mut self.evidence.new_ids);
        if inline {
            // The first safe checkpoint also imports any version-2 IDs.
            delta.clear();
            delta.extend(self.seen.iter().cloned().map(|id| (id, None)));
            delta.extend(
                self.evidence
                    .blocks
                    .iter()
                    .map(|(id, i)| (id.clone(), Some(*i))),
            );
        }
        (value, delta)
    }
}
