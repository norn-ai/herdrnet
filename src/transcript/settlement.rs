//! A Stop can corroborate a transcript candidate, never supply its body.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Settlement {
    candidate: Option<Value>,
    claude_message: Option<String>,
    claude_record: Option<String>,
    agy_digest: Option<[u8; 32]>,
    agy_created: Option<u64>,
    confirmed: bool,
    cancelled: bool,
}

impl Reader {
    pub(super) fn continued(&mut self) {
        self.settlement = Settlement::default();
    }

    pub(super) fn claude_output(&mut self, row: &Value) {
        self.continued();
        self.settlement.claude_message = row["message"]["id"].as_str().map(str::to_owned);
    }

    pub(super) fn claude_stop(&mut self, row: &Value) {
        if row["isSidechain"] == false
            && row["sessionId"] == self.session
            && self.settlement.claude_record.is_some()
            && row["parentUuid"].as_str() == self.settlement.claude_record.as_deref()
        {
            if row["type"] == "attachment" {
                self.settlement.claude_record = row["uuid"].as_str().map(str::to_owned);
            } else if row["subtype"] == "stop_hook_summary" {
                self.settlement.confirmed = row["preventedContinuation"] == false;
            }
        }
    }
    pub(super) fn claude_interrupted(&mut self, row: &Value) {
        let matches = self.settlement.claude_message.is_some()
            && row["interruptedMessageId"].as_str() == self.settlement.claude_message.as_deref()
            && row["rowSource"] == "harness"
            && row.get("promptSource").is_none()
            && row["entrypoint"] == "cli";
        self.continued();
        self.settlement.cancelled = matches;
    }
    pub(super) fn claude_end(&mut self, uuid: &str, event: Option<&Value>) {
        self.settlement.claude_record = Some(uuid.to_owned());
        self.settlement.candidate = event.map(|e| source_id(&self.cli, &self.session, e));
    }

    pub(super) fn agy_step(&mut self, row: &Value) {
        self.continued();
        self.settlement.cancelled = row["status"] == "CANCELED"
            && row["source"] == "MODEL"
            && matches!(row["type"].as_str(), Some("PLANNER_RESPONSE" | "GENERIC"))
            && row["step_index"].is_u64();
    }
    pub(super) fn agy_answer(&mut self, event: &Value) {
        let Some(text) = event["text"].as_str() else {
            return;
        };
        self.settlement.candidate = Some(source_id(&self.cli, &self.session, event));
        self.settlement.agy_digest = Some(Sha256::digest(text).into());
        self.settlement.agy_created = event["source_at_ms"].as_u64();
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn confirm_agy(&mut self, stop: Option<(u64, [u8; 32])>) -> bool {
        let Some((seq, digest)) = stop else {
            return false;
        };
        if self.settlement.agy_digest == Some(digest)
            && seq > self.last_stop
            && self
                .settlement
                .agy_created
                .is_some_and(|t| seq / 1_000_000 >= t)
        {
            self.last_stop = seq;
            self.settlement.confirmed = true;
            return true;
        }
        false
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn can_settle(&self) -> bool {
        self.turn.is_some()
            && !self.inputs.is_empty()
            && !self.isolating
            && self.paused.is_none()
            && self.evidence.before_tool.is_empty()
            && !self.backpressured
            && self.ready.is_empty()
            && self.gaps.is_empty()
            && (self.settlement.confirmed || self.settlement.cancelled)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn settle(&mut self) {
        let reason = if self.settlement.cancelled {
            "cancelled"
        } else {
            "completed"
        };
        self.publish(
            json!({"type":"turn.ended","observed_at_ms":now_unix_ms(),"source":self.cli,"turn_id":self.turn,
            "inputs":self.inputs,"reason":reason,"evidence":"status_idle",
            "offset":self.offset,"final":self.settlement.candidate}),
        );
        self.turn = None;
        self.inputs.clear();
        self.stuck = false;
        self.continued();
    }
}
