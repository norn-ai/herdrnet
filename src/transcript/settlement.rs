//! A Stop can corroborate a transcript candidate, never supply its body.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Continuation {
    pub(super) previous: Option<String>,
    parent: Option<String>,
    tasks: std::collections::BTreeMap<String, String>,
    background: bool,
    #[serde(default)]
    pub(super) agy_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) claude_error_at: Option<u64>,
}

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Settlement {
    candidate: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
    claude_message: Option<String>,
    claude_record: Option<String>,
    agy_digest: Option<[u8; 32]>,
    agy_created: Option<u64>,
    confirmed: bool,
    clipped: bool,
    background: bool,
    tool: bool,
    pub(super) cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    claude_error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_step: Option<u64>,
}

impl Settlement {
    /// The transcript proves that the turn stopped or was cancelled.
    pub(super) fn concluded(&self) -> bool {
        self.confirmed || self.cancelled
    }
}

impl Reader {
    pub(super) fn status_journal(&self) -> bool {
        self.decisions.is_some() && matches!(self.cli.as_str(), "claude" | "agy")
    }
    pub(super) fn before_input(&mut self, queued: bool) {
        if !self.status_journal() || self.turn.is_none() {
            return;
        }
        // A queued Claude prompt may join work up to the linked Stop.
        // agy has no queued flag. Only a live tool step establishes a join.
        if self.settlement.concluded() || !queued || (self.cli == "agy" && !self.settlement.tool) {
            self.close_status("next_input", false);
        }
    }

    pub(super) fn background_tool(&mut self, block: &Value) {
        self.settlement.tool = true;
        if block["input"]["run_in_background"] == true
            || matches!(
                block["name"].as_str(),
                Some("Monitor" | "ScheduleWakeup" | "CronCreate")
            )
        {
            self.continuation.background = true;
        }
    }
    pub(super) fn system_prompt(&mut self, row: &Value, at: Option<u64>) -> Check {
        if !self.status_journal() {
            self.continued();
            return Ok(());
        }
        let uuid = required(&row["uuid"])?;
        if !self.remember(uuid) {
            return Ok(());
        }
        // After a Stop or a cancellation Claude starts this prompt by itself,
        // usually when a background task ends, while its pane may still read
        // working for other background work, so no idle sample has to have
        // ended the turn. The prompt is new work: end the turn here, before
        // its task leaves the outstanding ones, and let the prompt continue it.
        if self.settlement.concluded() {
            self.close_status("next_input", false);
        }
        let task = row["message"]["content"]
            .as_str()
            .and_then(|s| s.strip_prefix("<task-notification>"))
            .and_then(|s| s.split_once("<task-id>"))
            .and_then(|(_, s)| s.split_once("</task-id>"))
            .map(|(id, _)| id);
        let parent = task.and_then(|id| self.continuation.tasks.remove(id));
        self.continued();
        self.evidence.before_tool.clear();
        self.begin_continuation(uuid, parent);
        self.error_since = at;
        Ok(())
    }
    pub(super) fn background_task(&mut self, row: &Value) {
        if let (Some(id), Some(turn)) = (
            row["toolUseResult"]["backgroundTaskId"].as_str(),
            self.turn.as_ref(),
        ) {
            self.continuation.tasks.insert(id.into(), turn.clone());
        }
    }
    pub(super) fn begin_continuation(&mut self, id: &str, parent: Option<String>) {
        if !self.status_journal() || self.turn.is_some() {
            return;
        }
        // An isolated reader knows no earlier turn, so it starts nothing here.
        let Some(previous) = parent.or_else(|| self.continuation.previous.clone()) else {
            return;
        };
        self.begin_turn(format!("continuation:{id}"));
        self.continuation.parent = Some(previous);
        self.inputs.clear();
        self.publish(json!({"type":"turn.started","turn_id":self.turn,"source":self.cli,"inputs":[],
            "offset":self.offset,"continues_turn_id":self.continuation.parent,"observed_at_ms":now_unix_ms()}));
    }
    pub(super) fn continued(&mut self) {
        self.settlement = Settlement::default();
    }

    pub(super) fn claude_output(&mut self, row: &Value) {
        self.continued();
        self.settlement.claude_message = row["message"]["id"].as_str().map(str::to_owned);
    }

    // A synthetic error can arrive on either side of the interrupt marker.
    // Preserve the interrupted model message and tool linkage across retries.
    fn reset_claude_error(&mut self) {
        self.settlement = Settlement {
            claude_message: self.settlement.claude_message.take(),
            tool: self.settlement.tool,
            ..Default::default()
        };
    }
    pub(super) fn claude_error(&mut self, row: &Value, at: Option<u64>) {
        if !self.accept_claude_record(row, at) {
            return;
        }
        let Some(error) = errors::claude(row) else {
            return;
        };
        self.reset_claude_error();
        self.error_since = at;
        self.evidence.before_tool.clear();
        self.settlement.claude_error_message = row["message"]["id"].as_str().map(str::to_owned);
        // Claude can stop on the synthetic message without any Stop hook.
        // Newer work can still supersede it until the journal settles.
        self.settlement.error = Some(error);
        self.settlement.confirmed = true;
    }

    pub(crate) fn claude_failed(&self) -> bool {
        self.cli == "claude" && self.settlement.error.is_some()
    }

    fn accept_claude_record(&mut self, row: &Value, at: Option<u64>) -> bool {
        self.status_journal()
            && self.turn.is_some()
            && self.offset >= self.published_from
            && !self.settlement.cancelled
            && at
                .zip(self.error_since)
                .is_some_and(|(t, start)| t >= start && (!self.settlement.confirmed || t > start))
            && required(&row["uuid"]).is_ok_and(|id| self.remember(id))
    }

    pub(super) fn claude_retry(&mut self, row: &Value, at: Option<u64>) {
        if self.accept_claude_record(row, at) && self.settlement.error.is_some() {
            self.reset_claude_error();
            self.error_since = at;
        }
    }

    pub(super) fn claude_stop(&mut self, row: &Value, at: Option<u64>) {
        if row["isSidechain"] != false || row["sessionId"] != self.session {
            return;
        }
        if self.turn_errors && row["type"] == "system" && row["subtype"] == "api_error" {
            self.claude_retry(row, at);
            return;
        }
        if self.offset >= self.turn_errors_from
            && (self.settlement.concluded()
                || at.zip(self.error_since).is_some_and(|(t, input)| t < input))
        {
            return;
        }
        if self.settlement.claude_record.is_some()
            && row["parentUuid"].as_str() == self.settlement.claude_record.as_deref()
        {
            if row["type"] == "attachment" {
                self.settlement.claude_record = row["uuid"].as_str().map(str::to_owned);
            } else if row["subtype"] == "stop_hook_summary" {
                self.settlement.confirmed = row["preventedContinuation"] == false;
                self.error_since = self.error_since.max(at);
            }
        }
    }
    pub(super) fn claude_interrupted(&mut self, row: &Value) {
        let content = &row["message"]["content"];
        let text = match content.as_array().map(Vec::as_slice) {
            Some([block]) if block["type"] == "text" => block["text"].as_str(),
            _ => content.as_str(),
        };
        let linked = match row.get("interruptedMessageId") {
            Some(id) => id.as_str().is_some_and(|id| {
                self.settlement.claude_message.as_deref() == Some(id)
                    || self.settlement.claude_error_message.as_deref() == Some(id)
            }),
            None => {
                text == Some("[Request interrupted by user for tool use]") && self.settlement.tool
            }
        };
        if self.turn.is_some()
            && linked
            && row.get("rowSource").is_none_or(|v| v == "harness")
            && row.get("promptSource").is_none()
            && row["entrypoint"] == "cli"
            && matches!(
                text,
                Some(
                    "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
                )
            )
        {
            self.continued();
            self.evidence.before_tool.clear();
            self.settlement.cancelled = true;
        }
    }
    pub(super) fn claude_end(&mut self, uuid: &str, event: Option<&Value>) {
        if let Some(event) = event {
            self.error_since = self.error_since.max(event["source_at_ms"].as_u64());
        }
        self.settlement.claude_record = Some(uuid.to_owned());
        self.settlement.candidate = event.map(|e| source_id(&self.cli, &self.session, e));
    }

    pub(super) fn agy_resume(&mut self, step: u64, at: Option<u64>) {
        // A Stop can precede idle by the lifetime of a background command.
        // A subsequent planner response must not replace that stopped answer.
        if self.settlement.confirmed && self.settlement.background {
            self.close_status("background_stop", false);
        }
        if self.turn.is_none() {
            let parent = self.continuation.agy_parent.take();
            self.begin_continuation(&step.to_string(), parent);
            self.agy_step_index = Some(step);
            self.error_since = at;
        }
    }
    pub(super) fn agy_step(&mut self, row: &Value, at: Option<u64>) {
        // Background Stops have no reply digest. When a previous task is
        // outstanding, another no-tool planner answer can be its report,
        // even in the same file read as the foreground answer.
        if self.continuation.agy_parent.is_some()
            && !self.inputs.is_empty()
            && self.settlement.candidate.is_some()
            && row["type"] == "PLANNER_RESPONSE"
            && row["status"] == "DONE"
            && row["source"] == "MODEL"
            && row
                .get("tool_calls")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        {
            return;
        }
        self.continued();
        self.settlement.tool = row["tool_calls"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty());
        self.settlement.cancelled = row["status"] == "CANCELED"
            && row["source"] == "MODEL"
            && matches!(row["type"].as_str(), Some("PLANNER_RESPONSE" | "GENERIC"))
            && row["step_index"].is_u64();
        if self.turn_errors
            && self.status_journal()
            && self.offset >= self.published_from
            && row["step_index"].is_u64()
            && !self.settlement.tool
        {
            if let Some(error) = errors::agy(row) {
                self.settlement.error_step = row["step_index"].as_u64();
                self.settlement.agy_created = at.or(self.error_since);
                self.settlement.error = Some(error);
            }
        }
    }
    pub(super) fn agy_answer(&mut self, event: &Value) {
        if self.settlement.candidate.is_some() {
            return;
        }
        let Some(text) = event["text"].as_str() else {
            return;
        };
        self.error_since = self.error_since.max(event["source_at_ms"].as_u64());
        self.settlement.candidate = Some(source_id(&self.cli, &self.session, event));
        self.settlement.clipped = event["source_truncated"] == true;
        self.settlement.agy_digest = Some(Sha256::digest(text).into());
        self.settlement.agy_created = event["source_at_ms"].as_u64();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn confirm_agy(&mut self, proof: crate::terminal::state::AgyProof) -> bool {
        let Some(seq) = proof
            .stop
            .map(|p| p.0)
            .or(proof.background)
            .or(proof.error.map(|p| p.0))
        else {
            return false;
        };
        let matched = proof.stop.is_some_and(|(_, digest)| {
            self.settlement.agy_digest == Some(digest)
                || (self.settlement.clipped
                    && proof.clipped.is_some()
                    && self.settlement.agy_digest == proof.clipped)
        });
        let failed = proof.error.is_some_and(|(_, step)| {
            self.settlement.error_step == Some(step) && self.settlement.error.is_some()
        });
        if (matched
            || failed
            || proof.stop.is_none()
                && proof.background.is_some()
                && self.settlement.candidate.is_some())
            && seq > self.last_stop
            && self
                .settlement
                .agy_created
                .map_or(failed, |t| seq / 1_000_000 >= t)
        {
            self.last_stop = seq;
            self.error_since = self.error_since.max(self.settlement.agy_created);
            self.settlement.background = proof.background.is_some();
            if self.settlement.background && self.continuation.agy_parent.is_none() {
                self.continuation.agy_parent.clone_from(&self.turn);
            }
            self.settlement.confirmed = true;
            return true;
        }
        false
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn can_settle(&self) -> bool {
        self.turn.is_some()
            && (!self.inputs.is_empty() || self.continuation.parent.is_some())
            && !self.isolating
            && self.paused.is_none()
            && self.evidence.before_tool.is_empty()
            && !self.backpressured
            && self.ready.is_empty()
            && self.gaps.is_empty()
            && self.settlement.concluded()
    }

    /// Ends the turn on a confirmed idle sample. `background` says that only
    /// background work keeps the agent from reading idle, which is evidence
    /// of background work like the work the turn itself started.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn settle(&mut self, background: bool) {
        self.settlement.background |= background;
        self.close_status("status_idle", false);
    }

    pub(super) fn close_status(&mut self, evidence: &str, isolated: bool) {
        if self.turn.is_none() {
            return;
        }
        let reason = if isolated {
            "unconfirmed"
        } else if self.settlement.cancelled {
            "cancelled"
        } else if self.settlement.confirmed {
            "completed"
        } else {
            "unconfirmed"
        };
        let background = self.settlement.background
            || self.continuation.background
            || !self.continuation.tasks.is_empty();
        let mut event = json!({"type":"turn.ended","source":self.cli,"turn_id":self.turn,"observed_at_ms":now_unix_ms(),
            "inputs":self.inputs,"reason":reason,"evidence":evidence,"background_pending":background,
            "offset":self.offset,"final":if reason=="completed"{self.settlement.candidate.take()}else{None}});
        if reason == "completed" && event["final"].is_null() {
            if let Some(error) = self.settlement.error.take() {
                if self.cli == "claude" {
                    self.continuation.claude_error_at = self.error_since;
                }
                event["error"] = error;
            }
        }
        if let Some(parent) = self.continuation.parent.take() {
            event["continues_turn_id"] = json!(parent);
        }
        self.publish(event);
        self.continuation.previous = self.turn.clone();
        self.continuation.background = false;
        self.turn = None;
        self.inputs.clear();
        self.stuck = false;
        self.continued();
    }
}
