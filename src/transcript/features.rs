//! Opt-in journal events for Claude and agy: the start of a root turn and
//! tool calls. A reader publishes them only when the journal open named
//! them, so a client that predates them keeps receiving the same stream.
//! Tool events include a short title when available and omit all other input and output.
use super::*;

pub(crate) const TURN_STARTED: &str = "turn_started";
pub(crate) const TOOL_CALLS: &str = "tool_calls";

// A turn that never reports results cannot grow the checkpoint without bound.
const MAX_OPEN_CALLS: usize = 128;

/// The opt-in events a kind's transcript can supply.
pub(crate) fn supported(cli: &str) -> &'static [&'static str] {
    match cli {
        "claude" | "agy" => &[TURN_STARTED, TOOL_CALLS],
        _ => &[],
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Features {
    pub(crate) turn_started: bool,
    pub(crate) tool_calls: bool,
    /// Transcript offset of the first record read under these features.
    /// Records before it were read earlier, and their events were committed
    /// then. Publishing new events for them would put them out of order.
    pub(crate) since: u64,
}

impl Features {
    /// Keep the known names this kind supports. Unknown names are ignored
    /// so that a newer client can ask an older server.
    pub(crate) fn requested(cli: &str, names: &[String], since: u64) -> Self {
        let wanted = |name: &str| supported(cli).contains(&name) && names.iter().any(|n| n == name);
        Self {
            turn_started: wanted(TURN_STARTED),
            tool_calls: wanted(TOOL_CALLS),
            since,
        }
    }

    pub(crate) fn from_names(names: &[String], since: u64) -> Self {
        let named = |name: &str| names.iter().any(|n| n == name);
        Self {
            turn_started: named(TURN_STARTED),
            tool_calls: named(TOOL_CALLS),
            since,
        }
    }

    pub(crate) fn names(&self) -> Vec<&'static str> {
        [
            (self.turn_started, TURN_STARTED),
            (self.tool_calls, TOOL_CALLS),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.turn_started && !self.tool_calls
    }

    /// Whether `other` enables an event these features leave off.
    pub(crate) fn lacks_any_of(&self, other: &Self) -> bool {
        (other.turn_started && !self.turn_started) || (other.tool_calls && !self.tool_calls)
    }
}

/// Tool calls started in the journal and still waiting for their result.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Calls {
    open: VecDeque<Call>,
    // agy steps only increase. A step at or below this one is a repeated row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agy_step: Option<u64>,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Call {
    id: String,
    name: String,
    // Result records have no input, so an open call must keep its title across restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    turn: String,
}

impl Calls {
    pub(super) fn is_empty(&self) -> bool {
        self.open.is_empty() && self.agy_step.is_none()
    }
}

impl Reader {
    fn wants(&self, enabled: bool) -> bool {
        enabled && self.offset >= self.features.since
    }

    /// The current record opened a new root turn and its input is recorded.
    /// Anything the same record closed was published first, so the start
    /// follows the previous turn's end.
    pub(super) fn root_turn_started(&mut self, at: Option<u64>) {
        // Results of an earlier turn's calls can no longer arrive.
        self.calls.open.clear();
        if !self.wants(self.features.turn_started) {
            return;
        }
        let event = json!({"type":"turn.started","source":self.cli,"turn_id":self.turn,
            "inputs":self.inputs,"offset":self.offset,
            "observed_at_ms":now_unix_ms(),"source_at_ms":at});
        self.ready.push_back(event);
    }

    // Queue behind text the same record released, which the model wrote first.
    fn tool_started(&mut self, id: &str, name: &str, title: Option<String>, at: Option<u64>) {
        let Some(turn) = self.turn.clone() else {
            return;
        };
        if id.is_empty() || name.is_empty() {
            return;
        }
        if self.calls.open.len() == MAX_OPEN_CALLS {
            self.calls.open.pop_front();
        }
        self.calls.open.push_back(Call {
            id: id.into(),
            name: name.into(),
            title: title.clone(),
            turn: turn.clone(),
        });
        let mut event = json!({"type":"tool","source":self.cli,"turn_id":turn,"inputs":self.inputs,
            "id":id,"name":name,"phase":"start","offset":self.offset,
            "observed_at_ms":now_unix_ms(),"source_at_ms":at,"started_at_ms":at});
        if let Some(title) = title {
            event["title"] = Value::String(title);
        }
        self.ready.push_back(event);
    }

    fn tool_ended(&mut self, call: Call, result: &str, at: Option<u64>) {
        // A result after its turn closed must not reopen it in the client.
        let inputs = if self.turn.as_ref() == Some(&call.turn) {
            json!(self.inputs)
        } else {
            Value::Null
        };
        let mut event = json!({"type":"tool","source":self.cli,"turn_id":call.turn,"inputs":inputs,
            "id":call.id,"name":call.name,"phase":"end","result":result,"offset":self.offset,
            "observed_at_ms":now_unix_ms(),"source_at_ms":at,"ended_at_ms":at});
        if let Some(title) = call.title {
            event["title"] = Value::String(title);
        }
        self.ready.push_back(event);
    }

    pub(super) fn claude_tool_use(&mut self, block: &Value, cwd: Option<&str>, at: Option<u64>) {
        if !self.wants(self.features.tool_calls) {
            return;
        }
        if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) {
            self.tool_started(id, name, titles::claude(name, &block["input"], cwd), at);
        }
    }

    /// Claude writes each tool result in a user record without promptSource.
    /// Only calls this journal started can end.
    pub(super) fn claude_tool_results(&mut self, content: &Value, at: Option<u64>) {
        if !self.wants(self.features.tool_calls) {
            return;
        }
        for block in content.as_array().into_iter().flatten() {
            if block["type"] != "tool_result" {
                continue;
            }
            let Some(id) = block["tool_use_id"].as_str() else {
                continue;
            };
            let Some(call) = self
                .calls
                .open
                .iter()
                .position(|call| call.id == id)
                .and_then(|i| self.calls.open.remove(i))
            else {
                continue;
            };
            // An omitted is_error means success in the Messages API.
            let result = if block["is_error"] == true {
                "failed"
            } else {
                "success"
            };
            self.tool_ended(call, result, at);
        }
    }

    /// agy records no call IDs. A planner step lists its calls, and the
    /// following model steps report their results in the same order. The
    /// call ID is the planner step and the call's position in it.
    pub(super) fn agy_tools(&mut self, row: &Value, at: Option<u64>) {
        if !self.wants(self.features.tool_calls) {
            return;
        }
        let Some(step) = row["step_index"].as_u64() else {
            return;
        };
        if self.calls.agy_step.is_some_and(|last| step <= last) {
            return;
        }
        self.calls.agy_step = Some(step);
        if row["type"] == "PLANNER_RESPONSE" {
            // The model moved on. A call without a result keeps no end.
            self.calls.open.clear();
            if row["status"] != "DONE" {
                return;
            }
            let calls = row["tool_calls"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let names: Option<Vec<&str>> = calls
                .iter()
                .map(|call| call["name"].as_str().filter(|name| !name.is_empty()))
                .collect();
            for (n, name) in names.into_iter().flatten().enumerate() {
                let title = titles::agy(&calls[n]["args"]);
                self.tool_started(&format!("{step}.{n}"), name, title, at);
            }
            return;
        }
        if row["source"] != "MODEL" {
            return;
        }
        let Some(call) = self.calls.open.pop_front() else {
            return;
        };
        let result = match (row["status"].as_str(), row["exit_code"].as_i64()) {
            (Some("DONE"), Some(code)) if code != 0 => "failed",
            (Some("DONE"), _) => "success",
            (Some("ERROR" | "INVALID"), _) => "failed",
            (Some("CANCELED"), _) => "cancelled",
            // A RUNNING command returned to the model and continues alone.
            _ => "unknown",
        };
        self.tool_ended(call, result, at);
    }
}
