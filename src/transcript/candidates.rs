//! Completed public text is progress. Neither a Claude Stop nor an idle
//! planner step proves that the user's turn has finished.
use super::*;
use crate::terminal::agent_replies::MAX_AGENT_REPLY_BYTES;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

#[derive(Default)]
pub(super) struct Evidence {
    blocks: HashSet<(String, u64)>,
    pub(super) before_tool: Vec<Value>,
}

fn timestamp(value: &Value) -> Option<u64> {
    let at = OffsetDateTime::parse(value.as_str()?, &Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

impl Reader {
    fn input(&mut self, id: String, at: Option<u64>, queued: bool) -> Check {
        if at.ok_or("missing_start")? / 1000 < self.since {
            return Ok(());
        }
        if !self.seen.insert(id.clone()) {
            return Ok(());
        }
        if !queued || self.turn.is_none() {
            self.turn = Some(id.clone());
            self.inputs.clear();
            self.evidence.before_tool.clear();
            self.stuck = false;
        }
        self.inputs.push(id);
        Ok(())
    }

    fn progress(&self, id: &str, text: &str, at: Option<u64>) -> Value {
        let end = text.floor_char_boundary(MAX_AGENT_REPLY_BYTES);
        json!({
            "type":"reply","phase":"progress","source":self.cli,"id":id,
            "turn_id":self.turn,"inputs":self.inputs,"offset":self.offset,
            "observed_at_ms":now_unix_ms(),"source_at_ms":at,
            "text":&text[..end],"truncated":end < text.len()
        })
    }

    pub(super) fn claude(&mut self, row: &Value) -> Check {
        if row["isSidechain"] != false || row["sessionId"] != self.session {
            return Ok(());
        }
        let msg = &row["message"];
        if row["type"] == "user" && row["interruptedMessageId"].is_string() {
            self.evidence.before_tool.clear();
            return Ok(());
        }
        let input = row["type"] == "user"
            && msg["role"] == "user"
            && matches!(row["promptSource"].as_str(), Some("typed" | "queued"));
        if !input && (self.turn.is_none() || row["type"] != "assistant") {
            return Ok(());
        }
        if [
            "isMeta",
            "isCompactSummary",
            "isAbortedMidStream",
            "isApiErrorMessage",
        ]
        .iter()
        .any(|key| row.get(key).is_some_and(|v| v != false))
        {
            self.evidence.before_tool.clear();
            return Ok(());
        }
        let at = timestamp(&row["timestamp"]);
        if at.is_some_and(|t| t / 1000 < self.since) {
            return Ok(());
        }
        if row["version"] != CLAUDE_VERSION || row["entrypoint"] != "cli" {
            return Err("unsupported_version_or_mode");
        }
        if input {
            self.version = Some(CLAUDE_VERSION.into());
            return self.input(
                required(&row["uuid"])?.into(),
                at,
                row["promptSource"] == "queued",
            );
        }
        if row["madeBy"] != "model"
            || msg["type"] != "message"
            || msg["role"] != "assistant"
            || !msg["model"]
                .as_str()
                .is_some_and(|v| !v.is_empty() && v != "<synthetic>")
        {
            return Ok(());
        }
        let Some([block]) = msg["content"].as_array().map(Vec::as_slice) else {
            return Err("missing_block");
        };
        if block["type"] != "text" && block["type"] != "tool_use" {
            return Ok(());
        }
        let index = row["apiBlockIndex"].as_u64().ok_or("missing_block_index")?;
        let model = required(&msg["id"])?;
        let uuid = required(&row["uuid"])?;
        if !self.evidence.blocks.insert((uuid.into(), index)) {
            return Ok(());
        }
        if block["type"] == "tool_use" {
            if msg["stop_reason"] == "tool_use" {
                for event in std::mem::take(&mut self.evidence.before_tool) {
                    if event["message_id"] == model
                        && event["apiBlockIndex"].as_u64().is_some_and(|i| i < index)
                    {
                        self.publish(event);
                    }
                }
            }
            return Ok(());
        }
        let text = block["text"].as_str().ok_or("invalid_text")?;
        if text.trim().is_empty() || text == "(no content)" {
            return Ok(());
        }
        let mut event = self.progress(uuid, text, at);
        event["uuid"] = json!(uuid);
        event["message_id"] = json!(model);
        event["apiBlockIndex"] = json!(index);
        match msg["stop_reason"].as_str() {
            Some("tool_use") => {
                if self.evidence.before_tool.len() >= MAX_EVENTS {
                    return Err("too_many_pending_blocks");
                }
                self.evidence.before_tool.push(event);
            }
            Some("end_turn") => self.publish(event),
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
        if input {
            let id = row["step_index"].as_u64().ok_or("missing_step")?;
            return self.input(id.to_string(), at, false);
        }
        if self.turn.is_none()
            || at.is_some_and(|t| t / 1000 < self.since)
            || row["type"] != "PLANNER_RESPONSE"
            || row["status"] != "DONE"
            || row["source"] != "MODEL"
        {
            return Ok(());
        }
        let Some(text) = row["content"].as_str().filter(|v| !v.trim().is_empty()) else {
            return Ok(());
        };
        let step = row["step_index"].as_u64().ok_or("missing_step")?;
        if self.evidence.blocks.insert((self.session.clone(), step)) {
            let mut event = self.progress(&step.to_string(), text, at);
            event["step_index"] = json!(step);
            self.publish(event);
        }
        Ok(())
    }
}
