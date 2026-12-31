use std::time::Duration;

use bytes::Bytes;

use crate::agent_history::{self, ReadOptions, TranscriptKind};
use crate::agent_resume::AgentSessionRefKind;
use crate::api::schema::{
    AgentHistoryParams, AgentInfo, AgentPromptParams, AgentRenameParams, AgentRepliesParams,
    AgentReplyInfo, AgentSendKeysParams, AgentShowParams, AgentStartParams, AgentTarget,
    AgentToolCallInfo, AgentToolCallsParams, ErrorBody, PaneReadResult, ResponseResult,
};
use crate::app::App;

/// An agent target resolved to the pane and terminal that host the agent.
/// What a blocking transcript read needs, taken from app state so that the
/// read itself does not touch it.
struct AgentHistoryPlan {
    agent: AgentInfo,
    home: std::path::PathBuf,
    kind: TranscriptKind,
    session_id: String,
    options: ReadOptions,
}

impl AgentHistoryPlan {
    fn run(self, id: String) -> String {
        match agent_history::read_history(&self.home, self.kind, &self.session_id, &self.options) {
            Ok(history) => encode_success(
                id,
                ResponseResult::AgentHistory {
                    agent: self.agent,
                    history,
                },
            ),
            Err(agent_history::HistoryError::TranscriptNotFound) => encode_error(
                id,
                "agent_transcript_not_found",
                format!(
                    "no {} transcript for session {} was found under the home directory of the user running herdr",
                    self.kind.label(),
                    self.session_id
                ),
            ),
            Err(agent_history::HistoryError::InvalidSessionId) => encode_error(
                id,
                "no_agent_session",
                "the recorded session id cannot name a transcript file",
            ),
            Err(agent_history::HistoryError::Io(err)) => {
                tracing::warn!(error = %err, kind = self.kind.label(), "failed to read agent transcript");
                encode_error(
                    id,
                    "agent_history_failed",
                    format!("failed to read the transcript: {err}"),
                )
            }
        }
    }
}

pub(super) struct ResolvedAgent {
    pub(super) ws_idx: usize,
    pub(super) pane_id: crate::layout::PaneId,
    pub(super) terminal_id: crate::terminal::TerminalId,
    pub(super) agent: AgentInfo,
}

use super::responses::{encode_error, encode_error_body, encode_success};

const AGENT_PROMPT_SUBMIT_DELAY: Duration = Duration::from_millis(300);

// Codex's Windows input reader does not surface bracketed paste. It detects the prompt as a
// "paste burst" and, while that burst is buffered, rewrites a following Enter into a newline
// instead of submitting. The burst only flushes after an idle timeout, so any size-based delay is
// a timing guess that fails when ConPTY delivery lags it. Codex flushes a buffered burst
// synchronously when it receives a non-character key, so appending one after the paste gives the
// submission a deterministic paste boundary regardless of prompt size or delivery speed.
#[cfg(windows)]
fn append_codex_paste_boundary(runtime: &crate::terminal::TerminalRuntime, text: &mut Vec<u8>) {
    let keys = match crate::app::api_helpers::encode_api_keys(runtime, &["right".to_string()]) {
        Ok(keys) => keys,
        Err(key) => {
            tracing::warn!(key = %key, "failed to encode Codex paste boundary key");
            return;
        }
    };
    if let Some(key) = keys.into_iter().find(|bytes| !bytes.is_empty()) {
        text.extend_from_slice(&key);
    }
}

impl App {
    pub(super) fn handle_agent_list(&mut self, id: String) -> String {
        encode_success(
            id,
            ResponseResult::AgentList {
                agents: self.collect_agent_infos(),
            },
        )
    }

    pub(super) fn handle_agent_get(&mut self, id: String, target: AgentTarget) -> String {
        self.reconcile_managed_agent_target(&target.target);
        let agent = match self.agent_info_for_target(&target.target) {
            Ok(agent) => agent,
            Err(err) => return encode_error_body(id, self.agent_target_error_body(err)),
        };

        encode_success(id, ResponseResult::AgentInfo { agent })
    }

    /// Resolves `target` like `agent.get` to the agent and the terminal hosting it.
    pub(super) fn resolve_agent(&mut self, target: &str) -> Result<ResolvedAgent, ErrorBody> {
        self.reconcile_managed_agent_target(target);
        let resolved = self
            .resolve_agent_target(target)
            .map_err(|err| self.agent_target_error_body(err))?;
        let agent = self.agent_info(resolved.ws_idx, resolved.pane_id);
        let terminal_id = self
            .state
            .terminal_id_for_pane(resolved.ws_idx, resolved.pane_id);
        let (Some(agent), Some(terminal_id)) = (agent, terminal_id) else {
            return Err(self.agent_target_error_body(
                crate::app::terminal_targets::TerminalTargetError::NotFound {
                    target: target.to_string(),
                },
            ));
        };
        Ok(ResolvedAgent {
            ws_idx: resolved.ws_idx,
            pane_id: resolved.pane_id,
            terminal_id,
            agent,
        })
    }

    pub(super) fn handle_agent_events(
        &mut self,
        id: String,
        params: crate::api::schema::AgentEventsParams,
    ) -> String {
        if params.generation.is_none() && (params.after_seq.is_some() || params.target.is_none()) {
            return encode_error(
                id,
                "invalid_request",
                "a cursor or a closed stream requires generation",
            );
        }
        let stream = if let Some(target) = params.target {
            let resolved = match self.resolve_agent(&target) {
                Ok(agent) => agent,
                Err(err) => return encode_error_body(id, err),
            };
            self.read_transcript(
                &resolved.terminal_id,
                params.after_seq,
                params.generation.as_deref(),
            )
        } else {
            self.transcripts.closed_stream(
                params.generation.as_deref().unwrap_or_default(),
                params.after_seq,
            )
        };
        if let Some(generation) = params.generation {
            if stream
                .as_ref()
                .is_none_or(|s| s["generation"] != generation)
            {
                return encode_error(
                    id,
                    "agent_events_reset",
                    "stream generation unavailable or changed",
                );
            }
        }
        match stream {
            Some(stream) => encode_success(id, ResponseResult::AgentEvents { stream }),
            None => encode_error(
                id,
                "agent_events_unavailable",
                "no matching registered transcript",
            ),
        }
    }

    pub(super) fn handle_agent_replies(
        &mut self,
        id: String,
        params: AgentRepliesParams,
    ) -> String {
        let resolved = match self.resolve_agent(&params.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, err),
        };
        let replies = self
            .state
            .terminals
            .get(&resolved.terminal_id)
            .map(|terminal| {
                terminal
                    .agent_replies()
                    .after(params.after_seq)
                    .map(|reply| AgentReplyInfo {
                        seq: reply.seq,
                        text: reply.text.clone(),
                        truncated: reply.truncated,
                    })
                    .collect()
            })
            .unwrap_or_default();

        encode_success(
            id,
            ResponseResult::AgentReplies {
                agent: resolved.agent,
                replies,
            },
        )
    }

    /// Reads the recent conversation of the agent's current session from its
    /// transcript file. The file is read on a separate thread, so the app
    /// keeps handling events; `respond_to` gets the response when it is done.
    pub(crate) fn start_agent_history(
        &mut self,
        id: String,
        params: AgentHistoryParams,
        home: Option<std::path::PathBuf>,
        respond_to: std::sync::mpsc::Sender<String>,
    ) {
        match self.plan_agent_history(&id, &params, home) {
            Ok(plan) => {
                let reply = respond_to.clone();
                let request_id = id.clone();
                if let Err(err) =
                    crate::thread_spawn::spawn_named("herdr-agent-history", move || {
                        let _ = reply.send(plan.run(request_id));
                    })
                {
                    let _ =
                        respond_to.send(encode_error(id, "agent_history_failed", err.to_string()));
                }
            }
            Err(response) => {
                let _ = respond_to.send(response);
            }
        }
    }

    fn plan_agent_history(
        &mut self,
        id: &str,
        params: &AgentHistoryParams,
        home: Option<std::path::PathBuf>,
    ) -> Result<AgentHistoryPlan, String> {
        let limit = match params.limit {
            None => agent_history::DEFAULT_LIMIT,
            Some(limit) if (1..=agent_history::MAX_LIMIT as u32).contains(&limit) => limit as usize,
            Some(_) => {
                return Err(encode_error(
                    id.to_string(),
                    "invalid_agent_history_limit",
                    format!("limit must be between 1 and {}", agent_history::MAX_LIMIT),
                ));
            }
        };
        let resolved = self
            .resolve_agent(&params.target)
            .map_err(|err| encode_error_body(id.to_string(), err))?;
        let agent = resolved.agent;

        let session = agent.agent_session.as_ref();
        let label = session
            .map(|session| session.agent.as_str())
            .or(agent.agent.as_deref())
            .unwrap_or_default();
        let Some(kind) = TranscriptKind::from_agent_label(label) else {
            return Err(encode_error(
                id.to_string(),
                "agent_history_unsupported",
                format!(
                    "agent history is only available for claude, codex and agy agents, not {}",
                    if label.is_empty() { "this pane" } else { label }
                ),
            ));
        };
        let session_id = session
            .filter(|session| session.kind == AgentSessionRefKind::Id)
            .map(|session| session.value.clone());
        let Some(session_id) = session_id else {
            return Err(encode_error(
                id.to_string(),
                "no_agent_session",
                format!(
                    "herdr has no session id for the {label} agent in this pane; it is recorded when the agent's integration reports it"
                ),
            ));
        };
        let Some(home) = home else {
            return Err(encode_error(
                id.to_string(),
                "agent_transcript_not_found",
                "the home directory of the user running herdr is unknown",
            ));
        };
        Ok(AgentHistoryPlan {
            agent,
            home,
            kind,
            session_id,
            options: ReadOptions::with_limit(limit),
        })
    }

    pub(super) fn handle_agent_tool_calls(
        &mut self,
        id: String,
        params: AgentToolCallsParams,
    ) -> String {
        let resolved = match self.resolve_agent(&params.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, err),
        };
        let tool_calls = self
            .state
            .terminals
            .get(&resolved.terminal_id)
            .map(|terminal| {
                terminal
                    .agent_tool_calls()
                    .after(params.after_seq)
                    .map(|event| AgentToolCallInfo {
                        seq: event.seq,
                        tool_call_id: event.tool_call_id.clone(),
                        phase: event.phase,
                        tool_name: event.tool_name.clone(),
                        title: event.title.clone(),
                        failed: event.failed,
                    })
                    .collect()
            })
            .unwrap_or_default();

        encode_success(
            id,
            ResponseResult::AgentToolCalls {
                agent: resolved.agent,
                tool_calls,
            },
        )
    }

    pub(super) fn handle_agent_focus(&mut self, id: String, target: AgentTarget) -> String {
        let agent = match self.focus_agent_target(&target.target) {
            Ok(agent) => agent,
            Err(err) => return encode_error_body(id, self.agent_target_error_body(err)),
        };

        encode_success(id, ResponseResult::AgentInfo { agent })
    }

    pub(super) fn handle_agent_hide(&mut self, id: String, target: AgentTarget) -> String {
        let resolved = match self.resolve_agent(&target.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, err),
        };
        let workspace = &self.state.workspaces[resolved.ws_idx];
        let ws_idx = if workspace.public_pane_numbers.len() > 1 {
            let response = self.move_pane(
                id.clone(),
                crate::api::schema::PaneMoveParams {
                    pane_id: resolved.agent.pane_id,
                    destination: crate::api::schema::PaneMoveDestination::NewWorkspace {
                        label: resolved.agent.name,
                        tab_label: None,
                    },
                    focus: false,
                },
                true,
            );
            let Some(ws_idx) = self.state.workspaces.iter().position(|workspace| {
                workspace.hidden
                    && workspace.pane_state(resolved.pane_id).is_some()
                    && workspace.public_pane_numbers.len() == 1
            }) else {
                return response;
            };
            ws_idx
        } else {
            self.set_agent_workspace_hidden(resolved.ws_idx, true)
        };
        self.agent_visibility_response(id, ws_idx, resolved.pane_id)
    }

    pub(super) fn handle_agent_show(&mut self, id: String, params: AgentShowParams) -> String {
        let resolved = match self.resolve_agent(&params.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, err),
        };
        let ws_idx = self.set_agent_workspace_hidden(resolved.ws_idx, false);
        if params.focus {
            self.state.focus_pane_in_workspace(ws_idx, resolved.pane_id);
            self.state.mark_active_tab_seen();
            self.state.mode = crate::app::Mode::Terminal;
        }
        self.agent_visibility_response(id, ws_idx, resolved.pane_id)
    }

    fn set_agent_workspace_hidden(&mut self, ws_idx: usize, hidden: bool) -> usize {
        if self.state.workspaces[ws_idx].hidden == hidden {
            return ws_idx;
        }
        let index = self.state.set_workspace_hidden(ws_idx, hidden);
        self.emit_workspace_updated(index);
        self.schedule_session_save();
        index
    }

    fn agent_visibility_response(
        &self,
        id: String,
        ws_idx: usize,
        pane_id: crate::layout::PaneId,
    ) -> String {
        let Some(agent) = self.agent_info(ws_idx, pane_id) else {
            return encode_error(id, "agent_not_found", "agent not found");
        };
        encode_success(id, ResponseResult::AgentInfo { agent })
    }

    pub(super) fn handle_agent_rename(&mut self, id: String, params: AgentRenameParams) -> String {
        let agent = match self.rename_agent_target(&params.target, params.name) {
            Ok(agent) => agent,
            Err(err) => return encode_error_body(id, self.agent_rename_error_body(err)),
        };

        encode_success(id, ResponseResult::AgentInfo { agent })
    }

    pub(super) fn handle_agent_start(&mut self, id: String, params: AgentStartParams) -> String {
        let (agent, argv) = match self.start_agent(params) {
            Ok(started) => started,
            Err(err) => return encode_error_body(id, self.agent_start_error_body(err)),
        };

        encode_success(id, ResponseResult::AgentStarted { agent, argv })
    }

    pub(crate) fn handle_deferred_agent_api_request(
        &mut self,
        request: crate::api::schema::Request,
        respond_to: std::sync::mpsc::Sender<String>,
    ) -> bool {
        let params = match request.method {
            crate::api::schema::Method::AgentPrompt(params) => params,
            crate::api::schema::Method::AgentCall(params) => {
                self.start_agent_call(request.id, params, respond_to);
                return true;
            }
            crate::api::schema::Method::AgentHistory(params) => {
                self.start_agent_history(
                    request.id,
                    params,
                    crate::worktree::home_dir(),
                    respond_to,
                );
                return true;
            }
            _ => return false,
        };
        match self.queue_agent_prompt(request.id.clone(), params) {
            Ok(submission) => {
                let id = request.id;
                submission.finish(move |agent, result| {
                    let response = match result {
                        Ok(()) => encode_success(id, ResponseResult::AgentPrompted { agent }),
                        Err(failure) => failure.encode(id),
                    };
                    let _ = respond_to.send(response);
                });
            }
            Err(response) => {
                let _ = respond_to.send(response);
            }
        }
        true
    }

    fn queue_agent_prompt(
        &mut self,
        id: String,
        params: AgentPromptParams,
    ) -> Result<AgentSubmission, String> {
        if params.text.is_empty() {
            return Err(encode_error(
                id,
                "empty_agent_prompt",
                "agent prompt must not be empty",
            ));
        }
        let resolved = match self.resolve_agent_target(&params.target) {
            Ok(resolved) => resolved,
            Err(err) => return Err(encode_error_body(id, self.agent_target_error_body(err))),
        };
        #[cfg(windows)]
        let submit_deadline = params
            .wait
            .as_ref()
            .and_then(|wait| wait.submission_deadline);
        #[cfg(not(windows))]
        let submit_deadline = None;
        if self
            .lookup_runtime_sender(resolved.ws_idx, resolved.pane_id)
            .is_some_and(has_visible_draft)
        {
            return Err(encode_error(
                id,
                "agent_busy",
                "agent input line has a draft",
            ));
        }
        let text = params.text;
        match self.submit_agent_prompt(resolved.ws_idx, resolved.pane_id, &text, submit_deadline) {
            Ok(submission) => Ok(submission),
            Err(err) => Err(err.encode(id, &params.target)),
        }
    }

    /// Types `text` into the agent in `pane_id` and submits it with Enter.
    ///
    /// This is the one submission path for `agent.prompt`, the task of
    /// `agent.call`, and call notices. It refuses a blocked agent, an agent
    /// that is still starting, and a pane whose foreground process is no
    /// longer the agent. The returned agent is the one that received `text`.
    pub(super) fn submit_agent_prompt(
        &mut self,
        ws_idx: usize,
        pane_id: crate::layout::PaneId,
        text: &str,
        submit_deadline: Option<std::time::Instant>,
    ) -> Result<AgentSubmission, AgentSubmitError> {
        let Some(terminal_id) = self
            .state
            .workspaces
            .get(ws_idx)
            .and_then(|workspace| workspace.terminal_id(pane_id))
            .cloned()
        else {
            return Err(AgentSubmitError::NotFound);
        };
        let Some(terminal) = self.state.terminals.get(&terminal_id) else {
            return Err(AgentSubmitError::NotFound);
        };
        if terminal.state == crate::detect::AgentState::Blocked {
            return Err(AgentSubmitError::Blocked);
        }
        let Some(expected_agent) = terminal.effective_known_agent() else {
            return Err(AgentSubmitError::NotReady);
        };
        if terminal.managed_agent_launch_pending() {
            return Err(AgentSubmitError::NotReady);
        }
        let Some(runtime) = self.lookup_runtime_sender(ws_idx, pane_id) else {
            return Err(AgentSubmitError::NotFound);
        };
        if self.takeover_blocks_prompt(runtime.child_pid(), terminal) {
            return Err(AgentSubmitError::Busy);
        }
        if !super::super::agents::runtime_hosts_agent(runtime, expected_agent) {
            return Err(AgentSubmitError::NotForeground);
        }
        // Reserve the waiter before writing any input. Otherwise a caller
        // retrying a rejected request could send the same prompt twice.
        let (waiter, work) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        crate::thread_spawn::spawn_named("herdr-agent-prompt", move || {
            if let Ok(finish) = work.recv() {
                finish();
            }
        })
        .map_err(|err| AgentSubmitError::Failed(err.to_string()))?;
        if expected_agent == crate::detect::Agent::GithubCopilot {
            // Copilot ignores synthetic Enter after focus loss until it receives focus gained.
            let focus = crate::ghostty::encode_focus(crate::ghostty::FocusEvent::Gained)
                .map_err(|err| AgentSubmitError::Failed(err.to_string()))?;
            runtime
                .try_send_bytes(Bytes::from(focus))
                .map_err(|err| AgentSubmitError::Failed(err.to_string()))?;
        }
        let (text, enter) = crate::app::api_helpers::encode_api_submission_parts(runtime, text);
        #[cfg(windows)]
        let text = if expected_agent == crate::detect::Agent::Codex {
            let mut text = text;
            append_codex_paste_boundary(runtime, &mut text);
            text
        } else {
            text
        };
        let Some(agent) = self.agent_info(ws_idx, pane_id) else {
            return Err(AgentSubmitError::NotFound);
        };
        let completion = runtime
            .queue_user_input_submission(
                Bytes::from(text),
                Bytes::from(enter),
                AGENT_PROMPT_SUBMIT_DELAY,
                submit_deadline,
            )
            .map_err(|err| AgentSubmitError::Failed(err.to_string()))?;
        Ok(AgentSubmission {
            agent,
            completion,
            waiter,
        })
    }

    pub(super) fn handle_agent_read(
        &mut self,
        id: String,
        params: crate::api::schema::AgentReadParams,
    ) -> String {
        let resolved = match self.resolve_agent_target(&params.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, self.agent_target_error_body(err)),
        };
        let Some((pane, workspace_id)) = self.lookup_runtime(resolved.ws_idx, resolved.pane_id)
        else {
            return agent_not_found(id, &params.target);
        };
        let snapshot = crate::app::api_helpers::read_terminal_snapshot(
            pane,
            params.source,
            params.format,
            params.lines,
        );

        encode_success(
            id,
            ResponseResult::PaneRead {
                read: PaneReadResult {
                    pane_id: self
                        .public_pane_id(resolved.ws_idx, resolved.pane_id)
                        .unwrap_or_else(|| params.target.clone()),
                    workspace_id,
                    tab_id: self
                        .public_tab_id(resolved.ws_idx, resolved.tab_idx)
                        .unwrap(),
                    source: params.source,
                    format: params.format,
                    text: snapshot.text,
                    revision: 0,
                    truncated: snapshot.truncated,
                },
            },
        )
    }

    pub(super) fn handle_agent_explain(&mut self, id: String, target: AgentTarget) -> String {
        let resolved = match self.resolve_agent_target(&target.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, self.agent_target_error_body(err)),
        };
        let Some((pane, _workspace_id)) = self.lookup_runtime(resolved.ws_idx, resolved.pane_id)
        else {
            return agent_not_found(id, &target.target);
        };
        let Some(terminal_id) = self
            .state
            .workspaces
            .get(resolved.ws_idx)
            .and_then(|workspace| workspace.terminal_id(resolved.pane_id))
        else {
            return agent_not_found(id, &target.target);
        };
        let Some(terminal) = self.state.terminals.get(terminal_id) else {
            return agent_not_found(id, &target.target);
        };
        if terminal.full_lifecycle_hook_authority_active() {
            let explain = serde_json::json!({
                "agent": terminal.effective_agent_label().unwrap_or("unknown"),
                "state": crate::detect::manifest::agent_state_label(terminal.state),
                "manifest_source": null,
                "manifest_version": null,
                "cached_remote_version": null,
                "local_override_shadowing_remote": false,
                "remote_update_status": null,
                "remote_update_error": null,
                "matched_rule": null,
                "visible_idle": false,
                "visible_blocker": false,
                "visible_working": false,
                "screen_detection_skipped": true,
                "screen_detection_skip_reason": "full_lifecycle_hook_authority",
                "skip_state_update": false,
                "skipped_update_reason": null,
                "fallback_reason": null,
                "warning": null,
                "evaluated_rules": [],
            });
            return encode_success(id, ResponseResult::AgentExplain { explain });
        }
        let Some(agent) = terminal.effective_known_agent().or(terminal.detected_agent) else {
            return encode_error(
                id,
                "agent_explain_unavailable",
                format!(
                    "agent target {} does not have a detected agent label",
                    target.target
                ),
            );
        };

        let screen = pane.detection_text();
        let osc_title = pane.agent_osc_title();
        let osc_progress = pane.agent_osc_progress();
        let explain = crate::detect::manifest::explain_with_input(
            agent,
            crate::detect::manifest::DetectionInput {
                screen: &screen,
                osc_title: &osc_title,
                osc_progress: &osc_progress,
            },
        );
        let value = crate::detect::manifest::explain_to_json_value(&explain);

        encode_success(id, ResponseResult::AgentExplain { explain: value })
    }

    pub(super) fn handle_agent_send_keys(
        &mut self,
        id: String,
        params: AgentSendKeysParams,
    ) -> String {
        let resolved = match self.resolve_agent_target(&params.target) {
            Ok(resolved) => resolved,
            Err(err) => return encode_error_body(id, self.agent_target_error_body(err)),
        };
        let Some(terminal_id) = self
            .state
            .workspaces
            .get(resolved.ws_idx)
            .and_then(|workspace| workspace.terminal_id(resolved.pane_id))
        else {
            return agent_not_found(id, &params.target);
        };
        let Some(expected_agent) = self
            .state
            .terminals
            .get(terminal_id)
            .and_then(|terminal| terminal.effective_known_agent())
        else {
            return agent_not_ready(id, &params.target);
        };
        let Some(runtime) = self.lookup_runtime_sender(resolved.ws_idx, resolved.pane_id) else {
            return agent_not_found(id, &params.target);
        };
        if !super::super::agents::runtime_hosts_agent(runtime, expected_agent) {
            return agent_not_ready(id, &params.target);
        }
        let encoded = match super::super::api_helpers::encode_api_keys(runtime, &params.keys) {
            Ok(encoded) => encoded,
            Err(key) => {
                return encode_error(id, "invalid_key", format!("unsupported key {key}"));
            }
        };
        let bytes: Vec<u8> = encoded.into_iter().flatten().collect();
        if let Err(err) = runtime.try_send_bytes(Bytes::from(bytes)) {
            return encode_error(id, "agent_send_keys_failed", err.to_string());
        }

        encode_success(id, ResponseResult::Ok {})
    }
}

/// Text typed into an agent's terminal; `completion` reports when Enter was sent.
pub(super) struct AgentSubmission {
    agent: AgentInfo,
    completion: std::sync::mpsc::Receiver<std::io::Result<()>>,
    waiter: std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl AgentSubmission {
    pub(super) fn finish(
        self,
        handle: impl FnOnce(AgentInfo, Result<(), SubmissionFailure>) + Send + 'static,
    ) {
        let _ = self.waiter.send(Box::new(move || {
            handle(self.agent, wait_for_submission(self.completion))
        }));
    }
}

// Only treat text between a live editor prompt and its cursor as a
// draft. Text to the right can be a placeholder or a completion hint.
fn has_visible_draft(runtime: &crate::terminal::TerminalRuntime) -> bool {
    let Some((_, screen, seq)) = runtime.screen_text_snapshot_with_seq() else {
        return false;
    };
    let Some(cursor) = runtime.cursor_state(
        ratatui::layout::Rect::new(0, 0, screen.cols, screen.rows.len() as u16),
        true,
    ) else {
        return false;
    };
    if runtime.content_seq() != seq {
        return false;
    }
    let Some(row) = screen.rows.get(cursor.y as usize) else {
        return false;
    };
    let prefix: String = row
        .cells
        .iter()
        .take(cursor.x as usize)
        .flat_map(|cell| cell.graphemes.iter().filter_map(|c| char::from_u32(*c)))
        .collect();
    prefix
        .trim_start()
        .strip_prefix(['❯', '›', '>'])
        .is_some_and(|s| !s.trim().is_empty())
}

/// Why [`App::submit_agent_prompt`] typed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AgentSubmitError {
    Busy,
    NotFound,
    Blocked,
    NotReady,
    NotForeground,
    Failed(String),
}

impl AgentSubmitError {
    /// The `agent.prompt` error response for a prompt to `target`.
    pub(super) fn encode(self, id: String, target: &str) -> String {
        match self {
            Self::Busy => encode_error(id, "agent_busy", "waiting for idle after journal takeover"),
            Self::NotFound => agent_not_found(id, target),
            Self::Blocked => encode_error(
                id,
                "agent_blocked",
                format!("agent {target} is blocked and requires interactive input"),
            ),
            Self::NotReady => agent_not_ready(id, target),
            Self::NotForeground => encode_error(
                id,
                "agent_not_ready",
                format!("agent {target} is no longer the pane foreground process"),
            ),
            Self::Failed(message) => encode_error(id, "agent_prompt_failed", message),
        }
    }
}

/// Why a queued submission did not reach the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SubmissionFailure {
    code: &'static str,
    message: String,
}

impl SubmissionFailure {
    pub(super) fn encode(self, id: String) -> String {
        encode_error(id, self.code, self.message)
    }
}

impl std::fmt::Display for SubmissionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// Waits until a queued submission sent Enter to the terminal.
fn wait_for_submission(
    completion: std::sync::mpsc::Receiver<std::io::Result<()>>,
) -> Result<(), SubmissionFailure> {
    match completion.recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::TimedOut => Err(SubmissionFailure {
            code: "timeout",
            message: err.to_string(),
        }),
        Ok(Err(err)) => Err(SubmissionFailure {
            code: "agent_prompt_failed",
            message: err.to_string(),
        }),
        Err(_) => Err(SubmissionFailure {
            code: "agent_prompt_failed",
            message: "pty actor closed".into(),
        }),
    }
}

fn agent_not_ready(id: String, target: &str) -> String {
    encode_error(
        id,
        "agent_not_ready",
        format!("agent {target} is not an active named agent"),
    )
}

fn agent_not_found(id: String, target: &str) -> String {
    encode_error(
        id,
        "agent_not_found",
        format!("agent target {target} not found"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::schema::{AgentStatus, SuccessResponse},
        app::Mode,
        config::Config,
        detect::{Agent, AgentState},
        workspace::Workspace,
    };

    fn app_with_agent() -> App {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = vec![Workspace::test_new("agent")];
        app.state.ensure_test_terminals();
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app
    }

    fn start_deferred_agent_prompt(
        app: &mut App,
        id: &str,
        params: AgentPromptParams,
    ) -> std::sync::mpsc::Receiver<String> {
        let (respond_to, response_rx) = std::sync::mpsc::channel();
        assert!(app.handle_deferred_agent_api_request(
            crate::api::schema::Request {
                id: id.into(),
                method: crate::api::schema::Method::AgentPrompt(params),
            },
            respond_to,
        ));
        response_rx
    }

    fn run_deferred_agent_prompt(app: &mut App, id: &str, params: AgentPromptParams) -> String {
        start_deferred_agent_prompt(app, id, params)
            .recv_timeout(Duration::from_secs(1))
            .expect("agent prompt responds after submission")
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_codex_prompt_flushes_paste_burst_before_enter() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::Codex), AgentState::Idle);
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.state.insert_test_runtime(pane_id, runtime);

        let response = run_deferred_agent_prompt(
            &mut app,
            "req",
            AgentPromptParams {
                target: "reviewer".into(),
                text: "A != B".into(),
                wait: None,
            },
        );
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert!(matches!(
            success.result,
            ResponseResult::AgentPrompted { .. }
        ));
        // The non-character key must precede Enter so Codex commits the paste burst first.
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"A != B\x1b[C"));
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"\r"));
    }

    #[tokio::test]
    async fn a_false_process_exit_makes_a_named_live_agent_unreachable_by_name() {
        // Reproduces the registration loss reported on #3225 by rszrszrsz:
        // a live agent pane with an assigned name stops resolving by that name
        // while its process keeps running, and renaming is the only recovery.
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let observed_at = std::time::Instant::now();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_detected_state(Some(Agent::Pi), AgentState::Working);
        terminal.set_agent_name("reviewer".into());

        let found = app.handle_agent_get(
            "req:before".into(),
            AgentTarget {
                target: "reviewer".into(),
            },
        );
        assert!(
            serde_json::from_str::<SuccessResponse>(&found).is_ok(),
            "the assigned name must resolve while the agent is running: {found}"
        );

        // One process-exit observation, then the same agent is observed alive
        // again on the next probe - the process never actually went away.
        app.handle_internal_event(crate::events::AppEvent::StateChanged {
            pane_id,
            agent: Some(Agent::Pi),
            state: AgentState::Idle,
            visible_blocker: false,
            visible_working: false,
            input_open: false,
            process_exited: true,
            observed_at,
        });
        app.handle_internal_event(crate::events::AppEvent::AgentProcessDetected {
            pane_id,
            agent: Agent::Pi,
            observed_at: observed_at + std::time::Duration::from_secs(1),
        });

        let terminal = &app.state.terminals[&terminal_id];
        assert_eq!(
            terminal.detected_agent,
            Some(Agent::Pi),
            "the agent process is still there"
        );

        let after = app.handle_agent_get(
            "req:after".into(),
            AgentTarget {
                target: "reviewer".into(),
            },
        );
        assert!(
            serde_json::from_str::<SuccessResponse>(&after).is_ok(),
            "a live agent must stay reachable by its assigned name: {after}"
        );
    }

    #[tokio::test]
    async fn agent_prompt_sends_text_then_delays_enter() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::OpenCode), AgentState::Working);
        let (runtime, mut rx) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                80, 24, 0, b"", 2,
            );
        runtime.test_process_pty_bytes(b"\x1b[?2004h");
        app.state.insert_test_runtime(pane_id, runtime);

        let public_pane_id = app.public_pane_id(0, pane_id).unwrap();
        let bracketed_started = std::time::Instant::now();
        let response_rx = start_deferred_agent_prompt(
            &mut app,
            "req",
            AgentPromptParams {
                target: public_pane_id,
                text: "A != B".into(),
                wait: None,
            },
        );
        assert!(response_rx.try_recv().is_err());
        let response = response_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("agent prompt responds after submission");
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::AgentPrompted { agent, .. } = success.result else {
            panic!("expected prompted response");
        };
        assert_eq!(agent.name.as_deref(), Some("reviewer"));
        assert_eq!(
            rx.try_recv().unwrap(),
            Bytes::from_static(b"\x1b[200~A != B\x1b[201~")
        );
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"\r"));
        assert!(bracketed_started.elapsed() >= AGENT_PROMPT_SUBMIT_DELAY);

        app.lookup_runtime_sender(0, pane_id)
            .unwrap()
            .test_process_pty_bytes(b"\x1b[?2004l");
        let raw_started = std::time::Instant::now();
        let raw = run_deferred_agent_prompt(
            &mut app,
            "req-raw",
            AgentPromptParams {
                target: "reviewer".into(),
                text: "A != B".into(),
                wait: None,
            },
        );
        let raw: SuccessResponse = serde_json::from_str(&raw).unwrap();
        assert!(matches!(raw.result, ResponseResult::AgentPrompted { .. }));
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"A != B"));
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"\r"));
        assert!(raw_started.elapsed() >= AGENT_PROMPT_SUBMIT_DELAY);

        let rejected = run_deferred_agent_prompt(
            &mut app,
            "req-label",
            AgentPromptParams {
                target: "opencode".into(),
                text: "wrong target".into(),
                wait: None,
            },
        );
        let error: crate::api::schema::ErrorResponse = serde_json::from_str(&rejected).unwrap();
        assert_eq!(error.error.code, "agent_not_found");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn agent_prompt_waiter_spawn_failure_fails_before_submitting() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::OpenCode), AgentState::Idle);
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.state.insert_test_runtime(pane_id, runtime);

        crate::thread_spawn::test_hook::fail_next_spawns(1);
        let response = run_deferred_agent_prompt(
            &mut app,
            "req",
            AgentPromptParams {
                target: "reviewer".into(),
                text: "hello".into(),
                wait: None,
            },
        );

        let error: crate::api::schema::ErrorResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(error.error.code, "agent_prompt_failed");
        assert!(rx.try_recv().is_err(), "a failed prompt must not be sent");
    }

    #[tokio::test]
    async fn agent_prompt_validation_errors_win_over_waiter_spawn_failure() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::OpenCode), AgentState::Idle);
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.state.insert_test_runtime(pane_id, runtime);

        for (target, text, code) in [
            ("reviewer", "", "empty_agent_prompt"),
            ("missing", "hello", "agent_not_found"),
        ] {
            crate::thread_spawn::test_hook::fail_next_spawns(1);
            let response = run_deferred_agent_prompt(
                &mut app,
                "req",
                AgentPromptParams {
                    target: target.into(),
                    text: text.into(),
                    wait: None,
                },
            );

            let error: crate::api::schema::ErrorResponse = serde_json::from_str(&response).unwrap();
            assert_eq!(error.error.code, code);
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn history_spawn_failure_returns_an_error_to_the_requester() {
        let (mut app, pane_id) = claude_app();
        let home = history_home("spawn-failure");
        report_session(
            &mut app,
            &pane_id,
            "herdr:claude",
            "claude",
            "missing-session",
        );
        crate::thread_spawn::test_hook::fail_next_spawns(1);
        let response = agent_history(&mut app, Some(home.clone()), &pane_id, None);
        assert_eq!(response["error"]["code"], "agent_history_failed");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn agent_prompt_rejects_blocked_agent_without_writing() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::GithubCopilot), AgentState::Blocked);
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.state.insert_test_runtime(pane_id, runtime);

        let response = run_deferred_agent_prompt(
            &mut app,
            "req",
            AgentPromptParams {
                target: "reviewer".into(),
                text: "unrelated prompt".into(),
                wait: None,
            },
        );

        let error: crate::api::schema::ErrorResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(error.error.code, "agent_blocked");
        assert!(
            tokio::time::timeout(
                AGENT_PROMPT_SUBMIT_DELAY + Duration::from_millis(100),
                rx.recv()
            )
            .await
            .is_err(),
            "blocked prompt wrote or scheduled terminal input"
        );
    }

    #[tokio::test]
    async fn agent_prompt_focuses_copilot_before_submitting() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::GithubCopilot), AgentState::Idle);
        let (runtime, mut rx) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                80, 24, 0, b"", 3,
            );
        runtime.test_process_pty_bytes(b"\x1b[?2004h");
        app.state.insert_test_runtime(pane_id, runtime);

        let response = run_deferred_agent_prompt(
            &mut app,
            "req",
            AgentPromptParams {
                target: "reviewer".into(),
                text: "A != B".into(),
                wait: None,
            },
        );
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert!(matches!(
            success.result,
            ResponseResult::AgentPrompted { .. }
        ));
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"\x1b[I"));
        assert_eq!(
            rx.try_recv().unwrap(),
            Bytes::from_static(b"\x1b[200~A != B\x1b[201~")
        );
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"\r"));
    }

    #[tokio::test]
    async fn agent_send_keys_validates_every_key_before_writing() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_agent_name("reviewer".into());
        terminal.set_detected_state(Some(Agent::Pi), AgentState::Idle);
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.state.insert_test_runtime(pane_id, runtime);

        let rejected = app.handle_agent_send_keys(
            "req-invalid".into(),
            AgentSendKeysParams {
                target: "reviewer".into(),
                keys: vec!["enter".into(), "not-a-key".into()],
            },
        );
        let error: crate::api::schema::ErrorResponse = serde_json::from_str(&rejected).unwrap();
        assert_eq!(error.error.code, "invalid_key");
        assert!(rx.try_recv().is_err());

        let sent = app.handle_agent_send_keys(
            "req-valid".into(),
            AgentSendKeysParams {
                target: "reviewer".into(),
                keys: vec!["up".into(), "enter".into()],
            },
        );
        let success: SuccessResponse = serde_json::from_str(&sent).unwrap();
        assert!(matches!(success.result, ResponseResult::Ok {}));
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"\x1b[A\r"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn agent_prompt_rejects_managed_agent_while_startup_is_pending() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        let now = std::time::Instant::now();
        terminal.begin_managed_agent(
            "reviewer".into(),
            Agent::OpenCode,
            now,
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(10),
        );
        terminal.set_detected_state(Some(Agent::OpenCode), AgentState::Idle);
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.state.insert_test_runtime(pane_id, runtime);

        let response = run_deferred_agent_prompt(
            &mut app,
            "req-pending",
            AgentPromptParams {
                target: "reviewer".into(),
                text: "A != B".into(),
                wait: None,
            },
        );
        let error: crate::api::schema::ErrorResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(error.error.code, "agent_not_ready");
        assert!(rx.try_recv().is_err());
    }

    fn api_request(app: &mut App, method: crate::api::schema::Method) -> serde_json::Value {
        let response = app.handle_api_request(crate::api::schema::Request {
            id: "req".into(),
            method,
        });
        serde_json::from_str(&response).unwrap()
    }

    fn report_reply(
        app: &mut App,
        pane_id: &str,
        source: &str,
        agent: &str,
        seq: u64,
        text: &str,
    ) -> serde_json::Value {
        api_request(
            app,
            crate::api::schema::Method::PaneReportAgentReply(
                crate::api::schema::PaneReportAgentReplyParams {
                    pane_id: pane_id.into(),
                    source: source.into(),
                    agent: agent.into(),
                    seq: Some(seq),
                    agent_session_id: None,
                    text: text.into(),
                    truncated: false,
                },
            ),
        )
    }

    fn agent_replies(app: &mut App, target: &str, after_seq: Option<u64>) -> serde_json::Value {
        api_request(
            app,
            crate::api::schema::Method::AgentReplies(crate::api::schema::AgentRepliesParams {
                target: target.into(),
                after_seq,
            }),
        )
    }

    fn claude_app() -> (App, String) {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&terminal_id)
            .unwrap()
            .set_detected_state(Some(Agent::Claude), AgentState::Idle);
        let public_pane_id = app.public_pane_id(0, pane_id).unwrap();
        (app, public_pane_id)
    }

    #[test]
    fn transcript_info_reflects_registration_without_starting_or_resetting_a_reader() {
        use crate::api::schema::{EmptyParams, Method};
        let (mut app, target) = claude_app();
        let result = api_request(&mut app, Method::AgentEventsInfo(EmptyParams::default()));
        let info = &result["result"]["info"];
        assert_eq!(info["active"], serde_json::json!([]));
        assert_eq!(info["registered"], serde_json::json!([]));
        let response = api_request(
            &mut app,
            Method::AgentEventsRegister(crate::api::schema::AgentTarget { target }),
        );
        let terminal = response["result"]["stream"]["terminal_id"]
            .as_str()
            .unwrap();
        for _ in 0..2 {
            let registered = api_request(&mut app, Method::AgentEventsInfo(EmptyParams::default()));
            assert_eq!(
                registered["result"]["info"]["registered"],
                serde_json::json!([terminal])
            );
            assert_eq!(
                registered["result"]["info"]["active"],
                serde_json::json!([])
            );
        }
        api_request(
            &mut app,
            Method::AgentEventsUnregister(crate::api::schema::AgentEventsUnregisterParams {
                terminal_id: terminal.into(),
            }),
        );
        let cleared = api_request(&mut app, Method::AgentEventsInfo(EmptyParams::default()));
        assert_eq!(cleared["result"]["info"], *info);
        assert!(info["server_instance"].is_string());
        for flag in [
            "durable_accept",
            "continuous_replay",
            "ack",
            "handoff",
            "ready",
        ] {
            assert_eq!(info[flag], false);
        }
        for cli in ["claude", "agy"] {
            let caps = &info["integrations"][cli];
            assert_eq!(
                caps["public_messages"],
                crate::platform::transcript_ownership(cli)
            );
            assert_eq!(caps["progress"], crate::platform::transcript_ownership(cli));
            assert_eq!(caps["mode"], "interactive");
            assert!(caps.get("cli_version").is_none());
            assert!(caps.get("build_sha256").is_none());
            assert_eq!(caps["failures"], serde_json::json!([]));
            assert!(caps["paused"].is_null());
            assert_eq!(
                caps["complete_paused"],
                "status_evidence_and_transcript_drain_pending"
            );
            for flag in ["complete", "final", "cancel"] {
                assert_eq!(caps[flag], false);
            }
        }
        assert_eq!(info["integrations"]["codex"]["cancel"], "turn_aborted");
    }

    #[test]
    fn agent_replies_returns_reported_replies_after_a_seq() {
        let (mut app, pane_id) = claude_app();
        for (seq, text) in [(10, "first"), (11, "第二条 **reply**"), (12, "third")] {
            let response = report_reply(&mut app, &pane_id, "herdr:claude", "claude", seq, text);
            assert_eq!(response["result"]["type"], "ok", "{response}");
        }

        let all = agent_replies(&mut app, &pane_id, None);
        assert_eq!(all["result"]["type"], "agent_replies", "{all}");
        assert_eq!(all["result"]["agent"]["pane_id"], pane_id.as_str());
        assert_eq!(all["result"]["agent"]["reply_seq"], 3);
        assert_eq!(
            all["result"]["replies"],
            serde_json::json!([
                {"seq": 1, "text": "first", "truncated": false},
                {"seq": 2, "text": "第二条 **reply**", "truncated": false},
                {"seq": 3, "text": "third", "truncated": false},
            ])
        );

        let after = agent_replies(&mut app, &pane_id, Some(1));
        let seqs: Vec<u64> = after["result"]["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|reply| reply["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, [2, 3]);
        assert_eq!(
            agent_replies(&mut app, &pane_id, Some(3))["result"]["replies"],
            serde_json::json!([])
        );

        let agent = api_request(
            &mut app,
            crate::api::schema::Method::AgentGet(AgentTarget {
                target: pane_id.clone(),
            }),
        );
        assert_eq!(agent["result"]["agent"]["reply_seq"], 3);
    }

    #[test]
    fn agent_replies_is_empty_without_replies_and_rejects_unknown_targets() {
        let (mut app, pane_id) = claude_app();

        let empty = agent_replies(&mut app, &pane_id, None);
        assert_eq!(empty["result"]["replies"], serde_json::json!([]), "{empty}");
        assert!(empty["result"]["agent"].get("reply_seq").is_none());

        let missing = agent_replies(&mut app, "no-such-agent", None);
        assert_eq!(missing["error"]["code"], "agent_not_found", "{missing}");
    }

    #[test]
    fn pane_report_agent_reply_acknowledges_ignored_reports() {
        let (mut app, pane_id) = claude_app();

        for (source, agent, seq, text) in [
            ("custom:claude", "claude", 1, "unofficial"),
            ("herdr:codex", "codex", 2, "other agent"),
            ("herdr:claude", "claude", 3, ""),
        ] {
            let response = report_reply(&mut app, &pane_id, source, agent, seq, text);
            assert_eq!(response["result"]["type"], "ok", "{response}");
        }
        assert_eq!(
            report_reply(&mut app, &pane_id, "herdr:claude", "claude", 5, "kept")["result"]["type"],
            "ok"
        );
        let stale = report_reply(&mut app, &pane_id, "herdr:claude", "claude", 4, "stale");
        assert_eq!(stale["result"]["type"], "ok", "{stale}");

        let replies = agent_replies(&mut app, &pane_id, None);
        assert_eq!(
            replies["result"]["replies"],
            serde_json::json!([{"seq": 1, "text": "kept", "truncated": false}])
        );

        let invalid = report_reply(&mut app, &pane_id, "herdr:claude", " ", 6, "text");
        assert_eq!(invalid["error"]["code"], "invalid_agent", "{invalid}");
        let missing = report_reply(&mut app, "w9:p9", "herdr:claude", "claude", 7, "text");
        assert_eq!(missing["error"]["code"], "pane_not_found", "{missing}");
    }

    #[test]
    fn agent_reply_methods_do_not_change_the_ui() {
        for method in [
            crate::api::schema::Method::PaneReportAgentReply(
                crate::api::schema::PaneReportAgentReplyParams {
                    pane_id: "w1:p1".into(),
                    source: "herdr:claude".into(),
                    agent: "claude".into(),
                    seq: None,
                    agent_session_id: None,
                    text: "done".into(),
                    truncated: false,
                },
            ),
            crate::api::schema::Method::AgentReplies(crate::api::schema::AgentRepliesParams {
                target: "w1:p1".into(),
                after_seq: None,
            }),
        ] {
            assert!(!crate::api::request_changes_ui(
                &crate::api::schema::Request {
                    id: "req".into(),
                    method,
                }
            ));
        }
    }

    fn tool_call_report(
        pane_id: &str,
        source: &str,
        agent: &str,
        tool_call_id: &str,
        phase: crate::api::schema::AgentToolCallPhase,
    ) -> crate::api::schema::PaneReportAgentToolCallParams {
        crate::api::schema::PaneReportAgentToolCallParams {
            pane_id: pane_id.into(),
            source: source.into(),
            agent: agent.into(),
            agent_session_id: None,
            tool_call_id: tool_call_id.into(),
            phase,
            tool_name: "Bash".into(),
            title: None,
            failed: false,
        }
    }

    fn report_tool_call(
        app: &mut App,
        params: crate::api::schema::PaneReportAgentToolCallParams,
    ) -> serde_json::Value {
        api_request(
            app,
            crate::api::schema::Method::PaneReportAgentToolCall(params),
        )
    }

    fn agent_tool_calls(app: &mut App, target: &str, after_seq: Option<u64>) -> serde_json::Value {
        api_request(
            app,
            crate::api::schema::Method::AgentToolCalls(crate::api::schema::AgentToolCallsParams {
                target: target.into(),
                after_seq,
            }),
        )
    }

    #[test]
    fn agent_tool_calls_returns_reported_events_after_a_seq() {
        use crate::api::schema::AgentToolCallPhase::{End, Start};
        let (mut app, pane_id) = claude_app();
        let titled = crate::api::schema::PaneReportAgentToolCallParams {
            title: Some("运行 cargo test".into()),
            ..tool_call_report(&pane_id, "herdr:claude", "claude", "toolu_1", Start)
        };
        let parallel = tool_call_report(&pane_id, "herdr:claude", "claude", "toolu_2", Start);
        let failed = crate::api::schema::PaneReportAgentToolCallParams {
            failed: true,
            ..tool_call_report(&pane_id, "herdr:claude", "claude", "toolu_2", End)
        };
        let done = tool_call_report(&pane_id, "herdr:claude", "claude", "toolu_1", End);
        for params in [titled, parallel, failed, done] {
            let response = report_tool_call(&mut app, params);
            assert_eq!(response["result"]["type"], "ok", "{response}");
        }

        let all = agent_tool_calls(&mut app, &pane_id, None);
        assert_eq!(all["result"]["type"], "agent_tool_calls", "{all}");
        assert_eq!(all["result"]["agent"]["pane_id"], pane_id.as_str());
        assert_eq!(all["result"]["agent"]["tool_call_seq"], 4);
        assert_eq!(
            all["result"]["tool_calls"],
            serde_json::json!([
                {"seq": 1, "tool_call_id": "toolu_1", "phase": "start", "tool_name": "Bash", "title": "运行 cargo test"},
                {"seq": 2, "tool_call_id": "toolu_2", "phase": "start", "tool_name": "Bash"},
                {"seq": 3, "tool_call_id": "toolu_2", "phase": "end", "tool_name": "Bash", "failed": true},
                {"seq": 4, "tool_call_id": "toolu_1", "phase": "end", "tool_name": "Bash"},
            ])
        );

        let after = agent_tool_calls(&mut app, &pane_id, Some(2));
        let seqs: Vec<u64> = after["result"]["tool_calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, [3, 4]);
        assert_eq!(
            agent_tool_calls(&mut app, &pane_id, Some(4))["result"]["tool_calls"],
            serde_json::json!([])
        );

        let agent = api_request(
            &mut app,
            crate::api::schema::Method::AgentGet(AgentTarget {
                target: pane_id.clone(),
            }),
        );
        assert_eq!(agent["result"]["agent"]["tool_call_seq"], 4);
    }

    #[test]
    fn agent_tool_calls_is_empty_without_events_and_rejects_unknown_targets() {
        let (mut app, pane_id) = claude_app();

        let empty = agent_tool_calls(&mut app, &pane_id, None);
        assert_eq!(
            empty["result"]["tool_calls"],
            serde_json::json!([]),
            "{empty}"
        );
        assert!(empty["result"]["agent"].get("tool_call_seq").is_none());

        let missing = agent_tool_calls(&mut app, "no-such-agent", None);
        assert_eq!(missing["error"]["code"], "agent_not_found", "{missing}");
    }

    #[test]
    fn pane_report_agent_tool_call_acknowledges_ignored_reports() {
        use crate::api::schema::AgentToolCallPhase::Start;
        let (mut app, pane_id) = claude_app();

        for params in [
            tool_call_report(&pane_id, "custom:claude", "claude", "a", Start),
            tool_call_report(&pane_id, "herdr:codex", "codex", "b", Start),
            tool_call_report(&pane_id, "herdr:claude", "claude", "", Start),
        ] {
            let response = report_tool_call(&mut app, params);
            assert_eq!(response["result"]["type"], "ok", "{response}");
        }
        let kept = tool_call_report(&pane_id, "herdr:claude", "claude", "d", Start);
        assert_eq!(report_tool_call(&mut app, kept)["result"]["type"], "ok");

        let tool_calls = agent_tool_calls(&mut app, &pane_id, None);
        assert_eq!(
            tool_calls["result"]["tool_calls"],
            serde_json::json!([{"seq": 1, "tool_call_id": "d", "phase": "start", "tool_name": "Bash"}])
        );

        let invalid = report_tool_call(
            &mut app,
            tool_call_report(&pane_id, "herdr:claude", " ", "e", Start),
        );
        assert_eq!(invalid["error"]["code"], "invalid_agent", "{invalid}");
        let missing = report_tool_call(
            &mut app,
            tool_call_report("w9:p9", "herdr:claude", "claude", "f", Start),
        );
        assert_eq!(missing["error"]["code"], "pane_not_found", "{missing}");
    }

    #[test]
    fn agent_tool_call_methods_do_not_change_the_ui() {
        for method in [
            crate::api::schema::Method::PaneReportAgentToolCall(tool_call_report(
                "w1:p1",
                "herdr:claude",
                "claude",
                "a",
                crate::api::schema::AgentToolCallPhase::Start,
            )),
            crate::api::schema::Method::AgentToolCalls(crate::api::schema::AgentToolCallsParams {
                target: "w1:p1".into(),
                after_seq: None,
            }),
        ] {
            assert!(!crate::api::request_changes_ui(
                &crate::api::schema::Request {
                    id: "req".into(),
                    method,
                }
            ));
        }
    }

    #[test]
    fn agent_focus_marks_already_focused_done_agent_seen() {
        let mut app = app_with_agent();
        app.state.outer_terminal_focus = Some(false);

        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&terminal_id)
            .unwrap()
            .set_detected_state(Some(Agent::Pi), AgentState::Idle);
        app.state.workspaces[0].tabs[0]
            .panes
            .get_mut(&pane_id)
            .unwrap()
            .seen = false;
        app.state.workspaces[0].tabs[0].layout.focus_pane(pane_id);

        let response = app.handle_agent_focus(
            "req".into(),
            AgentTarget {
                target: app.public_pane_id(0, pane_id).unwrap(),
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::AgentInfo { agent } = success.result else {
            panic!("expected agent info response");
        };
        assert_eq!(agent.agent_status, AgentStatus::Idle);
    }

    #[test]
    fn agent_rename_does_not_replace_the_pane_label() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_manual_label("shell-pane".into());
        terminal.set_detected_state(Some(Agent::Pi), AgentState::Idle);
        let target = app.public_pane_id(0, pane_id).unwrap();

        for name in [Some("reviewer".to_string()), None] {
            let response = app.handle_agent_rename(
                "req".into(),
                AgentRenameParams {
                    target: target.clone(),
                    name,
                },
            );
            let success: SuccessResponse = serde_json::from_str(&response).unwrap();
            assert!(matches!(success.result, ResponseResult::AgentInfo { .. }));
            assert_eq!(
                app.state.terminals[&terminal_id].manual_label.as_deref(),
                Some("shell-pane")
            );
        }
    }

    fn history_home(name: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!(
            "herdr-agent-history-app-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    fn report_session(app: &mut App, pane_id: &str, source: &str, agent: &str, session_id: &str) {
        let response = api_request(
            app,
            crate::api::schema::Method::PaneReportAgentSession(
                crate::api::schema::PaneReportAgentSessionParams {
                    pane_id: pane_id.into(),
                    source: source.into(),
                    agent: agent.into(),
                    seq: None,
                    agent_session_id: Some(session_id.into()),
                    agent_session_path: None,
                    session_start_source: None,
                    background_work_pending: None,
                    error_step: None,
                },
            ),
        );
        assert_eq!(response["result"]["type"], "ok", "{response}");
    }

    fn agent_history(
        app: &mut App,
        home: Option<std::path::PathBuf>,
        target: &str,
        limit: Option<u32>,
    ) -> serde_json::Value {
        let (respond_to, response_rx) = std::sync::mpsc::channel();
        app.start_agent_history(
            "req".into(),
            crate::api::schema::AgentHistoryParams {
                target: target.into(),
                limit,
            },
            home,
            respond_to,
        );
        let response = response_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("agent history responds");
        serde_json::from_str(&response).unwrap()
    }

    #[test]
    fn agent_history_reads_the_transcript_of_the_recorded_session() {
        let (mut app, pane_id) = claude_app();
        let session = "0c5e9b66-72a5-4c53-8d1a-52d129be308d";
        report_session(&mut app, &pane_id, "herdr:claude", "claude", session);
        let home = history_home("reads");
        let transcript = home.join(format!(".claude/projects/-work/{session}.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"user","promptSource":"typed","timestamp":"2026-12-03T01:00:00Z","message":{"content":"hello"}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2026-12-03T01:00:01Z","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"hi"}]}}"#,
                "\n",
            ),
        )
        .unwrap();

        let response = agent_history(&mut app, Some(home.clone()), &pane_id, None);

        assert_eq!(response["result"]["type"], "agent_history", "{response}");
        assert_eq!(response["result"]["agent"]["pane_id"], pane_id.as_str());
        let history = &response["result"]["history"];
        assert_eq!(history["kind"], "claude");
        assert_eq!(history["session_id"], session);
        assert_eq!(
            history["entries"],
            serde_json::json!([
                {"from": "owner", "at": "2026-12-03T01:00:00Z", "text": "hello"},
                {"from": "agent", "at": "2026-12-03T01:00:01Z", "text": "hi"},
            ])
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn agent_history_errors_say_what_is_missing() {
        let (mut app, pane_id) = claude_app();
        let home = history_home("errors");

        let no_session = agent_history(&mut app, Some(home.clone()), &pane_id, None);
        assert_eq!(
            no_session["error"]["code"], "no_agent_session",
            "{no_session}"
        );

        report_session(
            &mut app,
            &pane_id,
            "herdr:claude",
            "claude",
            "missing-session",
        );
        let no_file = agent_history(&mut app, Some(home.clone()), &pane_id, None);
        assert_eq!(
            no_file["error"]["code"], "agent_transcript_not_found",
            "{no_file}"
        );

        let no_home = agent_history(&mut app, None, &pane_id, None);
        assert_eq!(
            no_home["error"]["code"], "agent_transcript_not_found",
            "{no_home}"
        );

        for limit in [0, 101] {
            let bad_limit = agent_history(&mut app, Some(home.clone()), &pane_id, Some(limit));
            assert_eq!(
                bad_limit["error"]["code"], "invalid_agent_history_limit",
                "{bad_limit}"
            );
        }

        let unknown = agent_history(&mut app, Some(home.clone()), "no-such-agent", None);
        assert!(unknown["error"]["code"].is_string(), "{unknown}");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn agent_history_refuses_agents_it_cannot_read() {
        let mut app = app_with_agent();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&terminal_id)
            .unwrap()
            .set_detected_state(Some(Agent::Pi), AgentState::Idle);
        let public_pane_id = app.public_pane_id(0, pane_id).unwrap();
        report_session(&mut app, &public_pane_id, "herdr:pi", "pi", "some-session");
        let home = history_home("unsupported");

        let response = agent_history(&mut app, Some(home.clone()), &public_pane_id, None);

        assert_eq!(
            response["error"]["code"], "agent_history_unsupported",
            "{response}"
        );
        std::fs::remove_dir_all(home).unwrap();
    }
}
