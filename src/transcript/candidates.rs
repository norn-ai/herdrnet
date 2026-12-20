//! These formats lack independent public visibility evidence. Track only
//! locations and phase evidence, never retain candidate text or tool payloads.
use super::*;

#[derive(Default)]
pub(super) struct Evidence {
    blocks: HashSet<(String, u64)>,
    before_tool: Vec<(String, u64)>,
    pub(super) progress: usize,
    end_candidate: bool,
    pub(super) stop_seen: bool,
    cancelled_step: bool,
}

impl Reader {
    pub(super) fn claude(&mut self, row: &Value) -> Check {
        if row["isSidechain"] != false || row["sessionId"] != self.session {
            return Ok(());
        }
        let msg = &row["message"];
        if row["type"] == "user"
            && matches!(row["promptSource"].as_str(), Some("typed" | "queued"))
            && row["isMeta"] != true
            && row["isCompactSummary"] != true
        {
            self.turn.get_or_insert(required(&row["uuid"])?.into());
            self.evidence.end_candidate = false;
            self.evidence.stop_seen = false;
        }
        if self.turn.is_none() {
            return Ok(());
        }
        if row["type"] == "system" && row["subtype"] == "stop_hook_summary" {
            self.evidence.stop_seen =
                self.evidence.end_candidate && row["preventedContinuation"] == false;
        }
        if row["type"] != "assistant" || msg["role"] != "assistant" {
            return Ok(());
        }
        self.evidence.stop_seen = false;
        // An interrupted stream can leave a valid JSON line with a UUID,
        // block index and partial text. It cannot supply phase evidence.
        if row["isAbortedMidStream"] == true {
            self.evidence.end_candidate = false;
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
        if !self
            .evidence
            .blocks
            .insert((required(&row["uuid"])?.into(), index))
        {
            return Ok(());
        }
        if block["type"] == "tool_use" {
            self.evidence.end_candidate = false;
            let before = self.evidence.before_tool.len();
            self.evidence
                .before_tool
                .retain(|(m, i)| m != model || *i >= index);
            self.evidence.progress += before - self.evidence.before_tool.len();
        } else if msg["model"]
            .as_str()
            .is_some_and(|v| !v.is_empty() && v != "<synthetic>")
            && block["text"].as_str().is_some_and(|v| !v.trim().is_empty())
        {
            self.candidates += 1;
            self.evidence.before_tool.push((model.into(), index));
            self.evidence.end_candidate = msg["stop_reason"] == "end_turn";
        }
        Ok(())
    }

    pub(super) fn agy(&mut self, row: &Value, background: bool) -> Check {
        if self.offset == 0 && row["type"] != "USER_INPUT" {
            return Err("unverified_conversation");
        }
        if row["status"] == "CANCELED" {
            self.evidence.cancelled_step = true;
            return Ok(());
        }
        if row["status"] != "DONE" {
            return Ok(());
        }
        if row["type"] == "USER_INPUT" && row["source"] == "USER_EXPLICIT" {
            self.turn.get_or_insert(
                row["step_index"]
                    .as_u64()
                    .ok_or("missing_step")?
                    .to_string(),
            );
        }
        if self.turn.is_some()
            && row["type"] == "PLANNER_RESPONSE"
            && row["source"] == "MODEL"
            && row["content"]
                .as_str()
                .is_some_and(|v| !v.trim().is_empty())
        {
            let step = row["step_index"].as_u64().ok_or("missing_step")?;
            if self.evidence.blocks.insert((self.session.clone(), step)) {
                self.candidates += 1;
                if background
                    || row["tool_calls"]
                        .as_array()
                        .is_some_and(|calls| !calls.is_empty())
                {
                    self.evidence.progress += 1;
                }
            }
        }
        Ok(())
    }
}
