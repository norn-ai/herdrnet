use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::common::{AgentStatus, ReadFormat, ReadSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentReadParams {
    pub target: String,
    pub source: ReadSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
    #[serde(default)]
    pub format: ReadFormat,
    #[serde(default = "super::common::default_true")]
    pub strip_ansi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentEventsParams {
    pub target: Option<String>,
    pub generation: Option<String>,
    pub after_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentEventsUnregisterParams {
    pub terminal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentRepliesParams {
    pub target: String,
    /// Return only replies with a greater seq.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
}

/// A final assistant reply retained for an agent, in memory only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentReplyInfo {
    pub seq: u64,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentHistoryParams {
    pub target: String,
    /// How many entries to return, newest last. Defaults to 10; at most 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Who wrote an entry of an agent's conversation history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentHistoryFrom {
    /// An input the agent received: typed, queued, or relayed by another tool.
    Owner,
    /// A final reply of the agent.
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentHistoryEntry {
    pub from: AgentHistoryFrom,
    /// Timestamp of the record as the agent wrote it, usually RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub text: String,
    /// The text was cut; the text itself says how much.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub truncated: bool,
}

/// The recent conversation of an agent's current session, read from the
/// agent's own transcript file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentHistoryInfo {
    /// `claude`, `codex` or `agy`.
    pub kind: String,
    pub session_id: String,
    /// When the transcript file was last written, RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<String>,
    /// Oldest first.
    pub entries: Vec<AgentHistoryEntry>,
    /// The read bound was reached before `limit` entries were found, so
    /// older entries may exist.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentToolCallsParams {
    pub target: String,
    /// Return only tool call events with a greater seq.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
}

/// Whether a tool call event marks the start or the end of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentToolCallPhase {
    Start,
    End,
}

/// A tool call event retained for an agent, in memory only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentToolCallInfo {
    pub seq: u64,
    /// Pairs the start and end events of one call.
    pub tool_call_id: String,
    pub phase: AgentToolCallPhase,
    pub tool_name: String,
    /// Short human-readable label built by the integration hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The call failed; only end events fail.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub failed: bool,
}

/// What an agent asks the user through an integration hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRequestKind {
    /// Permission to use a tool.
    Permission,
    /// Questions for the user, such as Claude Code's AskUserQuestion.
    Question,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRequestDecision {
    Allow,
    /// Allow and stop asking for matching uses.
    AllowAlways,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentQuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AgentQuestionOption>,
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub multi_select: bool,
}

/// A request an agent is waiting on, as reported by its integration hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentRequestContent {
    pub kind: AgentRequestKind,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Preview of the tool input, at most 8 KiB of UTF-8.
    pub input_preview: String,
    /// Permission requests only: the decisions the user may choose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<AgentRequestDecision>,
    /// Question requests only: one to four questions with distinct text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AgentQuestion>,
}

/// A pending agent request, in memory only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentRequestInfo {
    pub id: u64,
    #[serde(flatten)]
    pub content: AgentRequestContent,
}

/// `decision` and an optional `message` answer a permission request; `answers`
/// answers a question request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentRequestAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<AgentRequestDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Question text to the chosen answers, one entry per question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, Vec<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentAnswerParams {
    pub target: String,
    pub request_id: u64,
    #[serde(flatten)]
    pub answer: AgentRequestAnswer,
}

/// Why an agent request ended without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRequestEndReason {
    /// Remote answers are off for the pane's agent, or the report does not
    /// belong to the pane's current agent.
    Ignored,
    Timeout,
    /// The turn ended, remote answers were turned off, or the agent changed,
    /// exited, or was released.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentSendKeysParams {
    pub target: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentWaitParams {
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub until: Vec<AgentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptWaitOptions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub until: Vec<AgentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) submission_deadline: Option<std::time::Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentRenameParams {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentViewSetParams {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<AgentViewFilter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sort: Vec<AgentViewSort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
pub struct AgentViewClearParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AgentViewFilter {
    All {
        filters: Vec<AgentViewFilter>,
    },
    Any {
        filters: Vec<AgentViewFilter>,
    },
    Not {
        filter: Box<AgentViewFilter>,
    },
    Eq {
        field: AgentViewField,
        value: AgentViewValue,
    },
    In {
        field: AgentViewField,
        values: Vec<AgentViewValue>,
    },
    Exists {
        field: AgentViewField,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum AgentViewField {
    Builtin(AgentViewBuiltinField),
    Token { token: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentViewBuiltinField {
    Status,
    WorkspaceId,
    TabId,
    PaneId,
    Agent,
    Seen,
    StateChangeSeq,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum AgentViewValue {
    String(String),
    Bool(bool),
    Number(u64),
    Context { context: AgentViewContext },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentViewContext {
    CurrentWorkspaceId,
    CurrentTabId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentViewSort {
    pub field: AgentViewSortField,
    #[serde(default)]
    pub order: AgentViewSortOrder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum AgentViewSortField {
    Builtin(AgentViewBuiltinSortField),
    Token { token: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentViewBuiltinSortField {
    WorkspaceOrder,
    TabOrder,
    PaneOrder,
    Attention,
    Status,
    Agent,
    Seen,
    StateChangeSeq,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentViewSortOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentStartParams {
    pub name: String,
    pub kind: String,
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Startup timeout in milliseconds. Values must be greater than 3000 and at most 300000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentShowParams {
    pub target: String,
    #[serde(default = "super::common::default_true")]
    pub focus: bool,
}

/// Opens a new workspace in `cwd` and starts an agent in its shell, the way
/// `agent.start` does in an existing pane, then answers once the agent is
/// ready for prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentStartInNewWorkspaceParams {
    /// Name of the new agent and the default workspace label.
    pub name: String,
    pub kind: String,
    /// Absolute path of an existing directory on the server's machine.
    pub cwd: String,
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Startup timeout in milliseconds. Values must be greater than 3000 and at most 300000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptParams {
    pub target: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<AgentPromptWaitOptions>,
}

/// Hands a task to an idle agent; the calling agent gets a notice when the
/// task's turn ends, when the target waits for input, and when it goes away.
/// The calling agent is named by exactly one of `caller_pane_id` and
/// `remote_caller`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentCallParams {
    /// The agent that does the task, written like an `agent.prompt` target.
    pub target: String,
    /// The task, submitted to the target like an `agent.prompt` text.
    pub text: String,
    /// Pane of the calling agent on this server; it receives the notices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_pane_id: Option<String>,
    /// The calling agent on another machine; its notices go there through
    /// this server's relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_caller: Option<RemoteCaller>,
    /// Turns remote answers on for the target during the call so that the
    /// calling agent can answer its requests with `agent.answer`; the
    /// previous setting returns when the call ends.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub answer_requests: bool,
}

/// A calling agent on another machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteCaller {
    /// The caller's machine, as the relays name it.
    pub machine: String,
    /// The caller's pane on that machine.
    pub pane_id: String,
    /// The caller's agent kind, such as `claude`.
    pub agent: String,
}

/// Queues a notice of a call that an agent on another machine took, for the
/// calling agent in `pane_id`. The notice waits for that agent the way the
/// notices of local calls do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentDeliverCallNoticeParams {
    /// Pane of the calling agent on this server.
    pub pane_id: String,
    /// The calling agent's kind; only that agent receives the notice.
    pub agent: String,
    /// The call's id on the target's server, for logs.
    pub call_id: u64,
    /// The notice: one line of text.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentInfo {
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub hidden: bool,
    pub terminal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title_stripped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<String>,
    pub agent_status: AgentStatus,
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub screen_detection_skipped: bool,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub state_labels: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[schemars(schema_with = "super::common::metadata_token_values_schema")]
    pub tokens: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session: Option<AgentSessionInfo>,
    pub workspace_id: String,
    pub tab_id: String,
    pub pane_id: String,
    pub focused: bool,
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub launch_pending: bool,
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub interactive_ready: bool,
    #[serde(default)]
    pub state_change_seq: u64,
    /// The current idle transition completed work, independently of who has viewed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_seq: Option<u64>,
    /// Seq of the latest retained reply; read the text with `agent.replies`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_seq: Option<u64>,
    /// Seq of the latest retained tool call event; read the events with `agent.tool_calls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_seq: Option<u64>,
    /// Ids of pending requests in ascending order; read them with `agent.requests`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_ids: Vec<u64>,
    /// Requests reported by this agent wait for an answer through
    /// `agent.answer`; see `pane.set_remote_answers`.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub remote_answers: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_cwd: Option<String>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentSessionInfo {
    pub source: String,
    pub agent: String,
    pub kind: crate::agent_resume::AgentSessionRefKind,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JournalAction {
    ToolStart,
    ToolSuccess,
    ToolFailure,
    RequestOpen,
    RequestWithdraw,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentIngestParams {
    pub version: u32,
    pub log_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub id: String,
    pub action: JournalAction,
    pub request_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JournalStart {
    Process,
    Takeover,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalOpen {
    pub target: String,
    pub instance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub reader: String,
    pub start: JournalStart,
    /// Opt-in events this reader understands, from the kind's
    /// `agent.events.info` `features`. Unknown names are ignored. The
    /// latest open of a log decides which events later records produce.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalRead {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_while_paused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    pub log_id: String,
    pub reader: String,
    pub after_seq: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalAck {
    pub log_id: String,
    pub reader: String,
    pub through: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalClose {
    pub log_id: String,
    pub instance: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalRetireReader {
    pub log_id: String,
    pub reader: String,
    pub through: u64,
    pub confirm: bool,
    #[serde(skip)]
    pub(crate) peer: Option<(u32, i32)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentControl {
    pub terminal_id: String,
    #[serde(flatten)]
    pub action: ControlOperation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "operation", content = "params")]
pub enum ControlOperation {
    #[serde(rename = "agent.prompt")]
    Prompt { target: String, text: String },
    #[serde(rename = "agent.answer")]
    Answer(AgentAnswerParams),
    #[serde(rename = "agent.send_keys")]
    SendKeys(AgentSendKeysParams),
    #[serde(rename = "pane.close")]
    Close(super::PaneTarget),
    #[serde(rename = "pane.set_remote_answers")]
    RemoteAnswers(super::PaneSetRemoteAnswersParams),
}

#[test]
fn prerequisites_wire_contract() {
    for (method, params) in [
        (
            "agent.events.open",
            serde_json::json!({"target":"p","instance":"i","reader":"r","start":"process"}),
        ),
        (
            "agent.events",
            serde_json::json!({"log_id":"l","reader":"r","wait_ms":25000}),
        ),
        (
            "agent.control",
            serde_json::json!({"terminal_id":"t","operation":"pane.close","params":{"pane_id":"p"}}),
        ),
    ] {
        let input = serde_json::json!({"method":method,"params":params});
        let parsed: super::Method = serde_json::from_value(input.clone()).unwrap();
        let encoded = serde_json::to_value(parsed).unwrap();
        for (key, value) in input["params"].as_object().unwrap() {
            assert_eq!(&encoded["params"][key], value);
        }
    }
}
