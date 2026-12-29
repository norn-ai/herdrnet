use super::*;
use crate::terminal::agent_replies::MAX_AGENT_REPLY_BYTES;

fn limit_reply(reply: &mut Value) {
    if let Some(Value::String(text)) = reply.get_mut("text") {
        let truncated = text.len() > MAX_AGENT_REPLY_BYTES;
        text.truncate(text.floor_char_boundary(MAX_AGENT_REPLY_BYTES));
        reply["truncated"] = json!(truncated);
        reply["source_truncated"] = json!(false);
        reply["display_truncated"] = json!(truncated);
    }
}

impl Reader {
    pub(super) fn publish_pending_progress(&mut self) {
        if let Some(mut reply) = self.pending.take() {
            reply["phase"] = json!("progress");
            limit_reply(&mut reply);
            self.publish(reply);
        }
    }

    // A matching turn_id identifies the completion even without timestamps.
    // completed_at only has second precision, unlike the input item.
    fn codex_error_time(&self, row: &Value) -> bool {
        let p = &row["payload"];
        let Some(input) = self.error_since else {
            return true;
        };
        p["completed_at"].as_u64().is_none_or(|t| t >= input / 1000)
            && p["completed_at_ms"].as_u64().is_none_or(|t| t >= input)
            && candidates::timestamp(&row["timestamp"]).is_none_or(|t| t >= input)
    }

    pub(super) fn codex(&mut self, row: &Value, held: bool) -> Check {
        let p = &row["payload"];
        if row["type"] == "session_meta" {
            // This line records how the thread was created. Codex does not
            // rewrite it when another process continues the thread. A thread
            // started in the TUI has the source `cli`, and one started
            // through a shared app server has the source `vscode`. Resuming
            // the second kind in the terminal appends to the same file, so
            // the user's main thread can carry either source. `exec` and
            // subagents have sources of their own and stay excluded.
            // The originator names the client that created the first thread,
            // and forks inherit it. It says nothing about the current process
            // and is not checked. The caller has already proved that process:
            // the pane's foreground process holds this file open for writing,
            // no other process does, and its hook reported this session ID.
            if p["id"] != self.session
                || p["session_id"] != self.session
                || !matches!(p["source"].as_str(), Some("cli" | "vscode"))
                || p["thread_source"] != "user"
            {
                return Err("unverified_thread");
            }
            self.format_verified = true;
            self.version = reported_version(&p["cli_version"]);
            return Ok(());
        }
        if !self.format_verified {
            return Err("missing_metadata");
        }
        if row["type"] != "event_msg" {
            return Ok(());
        }
        let kind = required(&p["type"])?;
        if kind == "task_started" {
            let turn = required(&p["turn_id"])?;
            if p["started_at"].as_u64().ok_or("missing_start")? < self.since {
                if self.fresh {
                    return Err("history_conflict");
                }
                return Ok(());
            }
            if self.end.is_some() && !held {
                self.finish();
            }
            if self.finished.contains(turn) || self.turn.as_deref() == Some(turn) {
                return Ok(());
            }
            if self.turn.is_some() {
                self.isolate_turn("unsettled_turn");
            }
            self.begin_turn(turn.into());
            self.error_since = p["started_at"].as_u64().and_then(|s| s.checked_mul(1000));
            return Ok(());
        }
        if !matches!(kind, "item_completed" | "turn_aborted" | "task_complete") {
            return Ok(());
        }
        let turn = required(&p["turn_id"])?;
        let item = &p["item"];
        if kind == "item_completed" && p["thread_id"] != self.session {
            return Err("thread_mismatch");
        }
        if self.isolating {
            return Ok(());
        }
        let late = self.finished.contains(turn);
        if self.turn.as_deref() != Some(turn) && !late {
            // Prior turns in a resumed file predate the owning process.
            if self.turn.is_none() {
                return Ok(());
            }
            return Err("turn_mismatch");
        }
        let mut event = json!({
            "turn_id":turn, "offset":self.offset, "observed_at_ms":now_unix_ms(),
            "source_at_ms":p["completed_at_ms"].as_u64(), "source":"codex", "inputs":self.inputs
        });
        if kind != "item_completed" {
            if late || self.end.is_some() {
                return Ok(());
            }
            if self.inputs.is_empty() {
                return Err("missing_input");
            }
            if kind == "turn_aborted" {
                self.publish_pending_progress();
                event["reason"] = json!("cancelled");
            } else {
                // The summary is optional evidence. Never produce text from it.
                // A present string must match the full item before truncation.
                let text = self.pending.as_ref().and_then(|v| v["text"].as_str());
                match p.get("last_agent_message") {
                    Some(Value::Null) => {}
                    Some(Value::String(summary)) if text.unwrap_or_default() == summary => {}
                    _ => return Err("final_mismatch"),
                }
                if let Some(reply) = &mut self.pending {
                    limit_reply(reply);
                } else if self.turn_errors && self.codex_error_time(row) {
                    if let Some(error) = errors::codex(&p["error"]) {
                        event["error"] = error;
                    }
                }
                event["reason"] = json!("completed");
            }
            event["type"] = json!("turn.ended");
            event["evidence"] = json!(kind);
            event["final"] = self.pending.as_ref().map_or(Value::Null, |reply| {
                source_id(&self.cli, &self.session, reply)
            });
            event["source_at_ms"] =
                json!(p["completed_at"].as_u64().and_then(|s| s.checked_mul(1000)));
            self.end = Some(event);
            return Ok(());
        }
        let ty = required(&item["type"])?;
        if !matches!(ty, "UserMessage" | "AgentMessage" | "CommandExecution") {
            return Ok(());
        }
        let id = required(&item["id"])?;
        if late && ty != "CommandExecution" {
            return Ok(());
        }
        if !late && !self.seen.insert(id.into()) {
            return Ok(());
        }
        if ty == "UserMessage" {
            if self.end.is_some() {
                return Err("input_after_completion");
            }
            // A joined input supersedes the apparent final. Publish it once
            // for the inputs present when it was observed, before joining.
            self.publish_pending_progress();
            self.error_since = self
                .error_since
                .max(p["completed_at_ms"].as_u64())
                .max(candidates::timestamp(&row["timestamp"]));
            self.inputs.push(id.into());
            return Ok(());
        }
        if !late && self.inputs.is_empty() {
            return Err("missing_input");
        }
        event["id"] = json!(id);
        if ty == "CommandExecution" {
            event["type"] = json!("tool");
            event["name"] = json!("CommandExecution");
            if let Some(title) = item["command"].as_str().and_then(titles::one_line) {
                event["title"] = Value::String(title);
            }
            event["phase"] = json!("end");
            event["started_at_ms"] = json!(p["started_at_ms"].as_u64());
            event["ended_at_ms"] = json!(p["completed_at_ms"].as_u64());
            event["exit_code"] = json!(item["exit_code"].as_i64());
            event["result"] = json!(
                match (item["status"].as_str(), item["exit_code"].as_i64()) {
                    (Some("failed"), _) => "failed",
                    (Some("completed"), Some(0)) => "success",
                    (_, Some(n)) if n != 0 => "failed",
                    _ => "unknown",
                }
            );
            if late {
                event["inputs"] = Value::Null;
            }
            self.publish(event);
            return Ok(());
        }
        if self.end.is_some() || self.pending.is_some() {
            return Err("unexpected_continuation");
        }
        let phase = match (item["phase"].as_str(), item.get("delivery")) {
            (Some("commentary" | "final_answer"), Some(v)) if v == "async" => "progress",
            (Some("commentary"), None) => "progress",
            (Some("final_answer"), None) => "final",
            _ => return Err("unknown_phase"),
        };
        let mut text = String::new();
        for part in item["content"].as_array().ok_or("missing_content")? {
            if part["type"] != "Text" {
                return Err("unknown_content");
            }
            if !text.is_empty() {
                text.push('\n')
            }
            text.push_str(part["text"].as_str().ok_or("invalid_text")?);
        }
        if text.trim().is_empty() {
            return Ok(());
        }
        event["type"] = json!("reply");
        event["phase"] = json!(phase);
        event["text"] = Value::String(text);
        if phase == "final" {
            self.pending = Some(event);
        } else {
            limit_reply(&mut event);
            self.publish(event);
        }
        Ok(())
    }
}
