//! Starting an agent in a shell pane through the JSON API and waiting until
//! it is ready for prompts.
//!
//! `agent.start` only types the launch command into the pane; whether the
//! agent then comes up is learned by asking again. The CLI runs these steps
//! against its server for `herdr agent start`, and the server runs them
//! itself for `agent.start_in_new_workspace`.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::api::schema::{
    AgentStartInNewWorkspaceParams, AgentStartParams, AgentTarget, EmptyParams, Method,
    PaneProcessInfoParams, PaneTarget, Request, WorkspaceCloseParams,
};

const AGENT_START_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PANE_SHELL_READINESS_RETRY_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_AGENT_START_TIMEOUT_MS: u64 = 30_000;

/// Sends the JSON API requests of a multi-step operation.
pub(crate) trait ApiRequests {
    /// Sends one request and returns its response, success or error.
    fn send(&mut self, request: &Request) -> std::io::Result<Value>;

    /// Sends one request of a polling loop; the CLI skips its per-request
    /// protocol check for these.
    fn poll(&mut self, request: &Request) -> std::io::Result<Value>;
}

/// An agent to start in an existing shell pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentStartRequest {
    pub(crate) name: String,
    /// Canonical agent kind label.
    pub(crate) kind: String,
    pub(crate) pane_id: String,
    pub(crate) agent_args: Vec<String>,
    pub(crate) timeout_ms: Option<u64>,
    /// Whether this start created the pane moments ago. Between fork and
    /// exec the pane child is still a copy of the Herdr process, so it does
    /// not yet look like a shell; such a pane is waited for instead of being
    /// refused as busy.
    pub(crate) pane_just_created: bool,
}

/// How starting an agent ended.
#[derive(Debug)]
pub(crate) enum AgentStartEnd {
    /// The agent is ready for prompts: the `agent.start` response, carrying
    /// the agent as it is now.
    Ready(Value),
    /// `agent.start` refused, so nothing was typed into the pane.
    Refused(Value),
    /// The launch was typed into the pane, but the agent did not become
    /// ready; the error response says why.
    NotReady(Value),
    /// The server stopped answering while the agent was starting.
    WaitFailed(std::io::Error),
}

/// The canonical label of agent kind `kind`, or the usage error for a kind
/// Herdr cannot start.
pub(crate) fn agent_kind_label(kind: &str) -> Result<String, String> {
    crate::detect::parse_agent_label(kind)
        .map(|agent| crate::detect::agent_label(agent).to_string())
        .ok_or_else(|| format!("unsupported interactive agent kind: {kind}"))
}

/// An error response with `code` and `message`.
pub(crate) fn error_response(id: &str, code: &str, message: impl Into<String>) -> Value {
    serde_json::json!({
        "id": id,
        "error": { "code": code, "message": message.into() }
    })
}

/// Starts the agent in its pane and waits until it is ready for prompts.
///
/// `request_id` is the id of the `agent.start` request and of the polls
/// that follow it; the pane checks use ids derived from it.
pub(crate) fn start_agent_in_pane(
    api: &mut impl ApiRequests,
    request_id: &str,
    request: &AgentStartRequest,
) -> std::io::Result<AgentStartEnd> {
    let AgentStartRequest {
        name,
        kind,
        pane_id,
        agent_args,
        timeout_ms,
        pane_just_created,
    } = request;
    let timeout = Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_AGENT_START_TIMEOUT_MS));
    let retryable_timeout = timeout > crate::app::AGENT_START_SETTLE_DELAY
        && timeout <= crate::app::MAX_AGENT_START_TIMEOUT;
    let pane_request_id = format!("{request_id}:pane");
    let process_info_request_id = format!("{request_id}:process_info");
    let pinned_terminal_id = pane_terminal_id(api, &pane_request_id, pane_id)?;
    let mut retry_deadline = None;
    let mut previous_busy_response: Option<Value> = None;
    let mut response = loop {
        if let Some(previous_busy_response) = previous_busy_response.as_ref() {
            let retry_expired =
                || retry_deadline.is_some_and(|deadline| Instant::now() >= deadline);
            if retry_expired()
                || pane_terminal_id(api, &pane_request_id, pane_id)? != pinned_terminal_id
                || !pane_shell_is_initializing(
                    api,
                    &process_info_request_id,
                    pane_id,
                    *pane_just_created,
                )?
                // Both readiness probes can block. Do not submit another
                // launch if the retry window expired while they ran.
                || retry_expired()
            {
                return Ok(AgentStartEnd::Refused(previous_busy_response.clone()));
            }
        }

        let response = api.send(&Request {
            id: request_id.into(),
            method: Method::AgentStart(AgentStartParams {
                name: name.clone(),
                kind: kind.clone(),
                pane_id: pane_id.clone(),
                args: agent_args.clone(),
                timeout_ms: *timeout_ms,
            }),
        })?;
        if response.get("error").is_none() {
            break response;
        }
        if response["error"]["code"].as_str() != Some("agent_pane_busy")
            || !retryable_timeout
            || pinned_terminal_id.is_none()
            || pane_terminal_id(api, &pane_request_id, pane_id)? != pinned_terminal_id
            || !pane_shell_is_initializing(
                api,
                &process_info_request_id,
                pane_id,
                *pane_just_created,
            )?
        {
            return Ok(AgentStartEnd::Refused(response));
        }

        let deadline = *retry_deadline
            .get_or_insert_with(|| Instant::now() + PANE_SHELL_READINESS_RETRY_TIMEOUT);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(AgentStartEnd::Refused(response));
        }
        previous_busy_response = Some(response);
        std::thread::sleep(AGENT_START_POLL_INTERVAL.min(remaining));
    };

    let Some(expected_terminal_id) = response["result"]["agent"]["terminal_id"].as_str() else {
        return Ok(AgentStartEnd::NotReady(error_response(
            request_id,
            "agent_start_failed",
            "agent start response did not include terminal_id",
        )));
    };
    if pinned_terminal_id
        .as_deref()
        .is_some_and(|pinned| pinned != expected_terminal_id)
    {
        return Ok(AgentStartEnd::NotReady(agent_name_lost_error(
            request_id, name,
        )));
    }
    let expected_terminal_id = expected_terminal_id.to_owned();
    let waited = wait_for_named_agent(
        api,
        request_id,
        name,
        pane_id,
        timeout,
        kind,
        &expected_terminal_id,
    );
    Ok(match waited {
        Ok(Ok(agent)) => {
            response["result"]["agent"] = agent;
            AgentStartEnd::Ready(response)
        }
        Ok(Err(error)) => AgentStartEnd::NotReady(error),
        Err(err) => AgentStartEnd::WaitFailed(err),
    })
}

/// Opens a workspace in `params.cwd`, starts the agent in its shell, and
/// returns the response once the agent is ready for prompts.
///
/// What can be checked before the workspace exists is checked first, and a
/// start that `agent.start` refuses closes the workspace again, so a refused
/// request leaves nothing behind. When the agent was launched but did not
/// become ready, the workspace stays open and the error identifies it so
/// that a person can deal with the agent there.
pub(crate) fn start_agent_in_new_workspace(
    api: &mut impl ApiRequests,
    request_id: &str,
    params: &AgentStartInNewWorkspaceParams,
) -> std::io::Result<Value> {
    let kind = match agent_kind_label(&params.kind) {
        Ok(kind) => kind,
        Err(_) => {
            return Ok(error_response(
                request_id,
                "unsupported_agent_kind",
                format!("unsupported interactive agent kind {}", params.kind),
            ))
        }
    };
    if let Some(refusal) = refuse_new_workspace_start(api, request_id, params)? {
        return Ok(refusal);
    }

    let created = api.send(&Request {
        id: format!("{request_id}:workspace"),
        method: Method::AgentStartInNewWorkspace(params.clone()),
    })?;
    if created.get("error").is_some() {
        return Ok(with_id(created, request_id));
    }
    let workspace_id = created["result"]["workspace"]["workspace_id"].as_str();
    let pane_id = created["result"]["root_pane"]["pane_id"].as_str();
    let (Some(workspace_id), Some(pane_id)) = (workspace_id, pane_id) else {
        return Ok(error_response(
            request_id,
            "workspace_create_failed",
            "workspace create response did not include the workspace and its pane",
        ));
    };

    let start = AgentStartRequest {
        name: params.name.clone(),
        kind,
        pane_id: pane_id.to_owned(),
        agent_args: params.args.clone(),
        timeout_ms: params.timeout_ms,
        pane_just_created: true,
    };
    let response = match start_agent_in_pane(api, request_id, &start)? {
        AgentStartEnd::Ready(response) => response,
        AgentStartEnd::Refused(response) => {
            close_workspace(api, request_id, workspace_id)?;
            response
        }
        AgentStartEnd::NotReady(response) => kept_workspace_error(response, workspace_id, pane_id),
        AgentStartEnd::WaitFailed(err) => return Err(err),
    };
    Ok(with_id(response, request_id))
}

/// The error response for a new-workspace start that cannot succeed, found
/// before any workspace exists, or `None` when the start may go ahead.
fn refuse_new_workspace_start(
    api: &mut impl ApiRequests,
    request_id: &str,
    params: &AgentStartInNewWorkspaceParams,
) -> std::io::Result<Option<Value>> {
    if !crate::app::valid_agent_name(&params.name) {
        return Ok(Some(error_response(
            request_id,
            "invalid_agent_name",
            crate::app::INVALID_AGENT_NAME_MESSAGE,
        )));
    }
    // The server's machine is the one that runs the agent, so the directory
    // must exist here.
    let cwd = Path::new(&params.cwd);
    if !cwd.is_absolute() {
        return Ok(Some(error_response(
            request_id,
            "agent_cwd_not_found",
            format!("The directory {} must be an absolute path.", params.cwd),
        )));
    }
    if !cwd.is_dir() {
        return Ok(Some(error_response(
            request_id,
            "agent_cwd_not_found",
            format!(
                "The directory {} does not exist on this machine.",
                params.cwd
            ),
        )));
    }
    let agents = api.send(&Request {
        id: format!("{request_id}:agents"),
        method: Method::AgentList(EmptyParams::default()),
    })?;
    if agents.get("error").is_some() {
        return Ok(Some(with_id(agents, request_id)));
    }
    let taken = agents["result"]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|agent| agent["name"].as_str() == Some(params.name.as_str()));
    if taken {
        return Ok(Some(error_response(
            request_id,
            "agent_name_taken",
            format!("agent name {} is already used", params.name),
        )));
    }
    Ok(None)
}

fn close_workspace(
    api: &mut impl ApiRequests,
    request_id: &str,
    workspace_id: &str,
) -> std::io::Result<()> {
    let closed = api.send(&Request {
        id: format!("{request_id}:close"),
        method: Method::WorkspaceClose(WorkspaceCloseParams {
            workspace_id: workspace_id.to_owned(),
            close_group: false,
        }),
    })?;
    if closed.get("error").is_some() {
        tracing::warn!(%workspace_id, response = %closed, "could not close the workspace of a refused agent start");
    }
    Ok(())
}

/// Adds the workspace and pane that a failed new-workspace start keeps to
/// the error `response`.
fn kept_workspace_error(mut response: Value, workspace_id: &str, pane_id: &str) -> Value {
    if let Some(error) = response.get_mut("error").and_then(Value::as_object_mut) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let message = format!(
            "{}. The new workspace {workspace_id} remains open with pane {pane_id}.",
            message.trim_end_matches('.'),
        );
        error.insert("message".into(), message.into());
        error.insert("workspace_id".into(), workspace_id.into());
        error.insert("pane_id".into(), pane_id.into());
    }
    response
}

fn with_id(mut response: Value, request_id: &str) -> Value {
    if let Some(object) = response.as_object_mut() {
        object.insert("id".into(), request_id.into());
    }
    response
}

/// Polls the agent named `name` until it is ready for prompts, or until it
/// fails or `timeout` passes; the inner error is the response to report.
fn wait_for_named_agent(
    api: &mut impl ApiRequests,
    request_id: &str,
    name: &str,
    fallback_pane_id: &str,
    timeout: Duration,
    expected_kind: &str,
    expected_terminal_id: &str,
) -> std::io::Result<Result<Value, Value>> {
    let deadline = Instant::now().checked_add(timeout);
    let mut first_poll = true;
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            // Let the server reconcile its matching startup deadline before
            // returning so the pending name is immediately reusable.
            let _ = api.poll(&agent_get_request(name, &format!("{request_id}:timeout")));
            return Ok(Err(error_response(
                request_id,
                "timeout",
                "timed out waiting for agent startup",
            )));
        }
        let mut response = if first_poll {
            first_poll = false;
            api.send(&agent_get_request(name, request_id))?
        } else {
            api.poll(&agent_get_request(name, request_id))?
        };
        if response.get("error").is_some() {
            response = api.poll(&agent_get_request(fallback_pane_id, request_id))?;
            if response.get("error").is_some() {
                std::thread::sleep(AGENT_START_POLL_INTERVAL);
                continue;
            }
        }
        let agent = &response["result"]["agent"];
        let outcome = if agent["terminal_id"].as_str() != Some(expected_terminal_id) {
            Some(Err(agent_name_lost_error(request_id, name)))
        } else if let Some(actual) = agent["agent"]
            .as_str()
            .filter(|actual| *actual != expected_kind)
        {
            Some(Err(error_response(
                request_id,
                "agent_kind_mismatch",
                format!("expected {expected_kind}, detected {actual}"),
            )))
        } else if agent["name"].as_str() != Some(name) {
            Some(Err(agent_name_lost_error(request_id, name)))
        } else {
            match agent["agent_status"].as_str() {
                Some("blocked") => Some(Err(error_response(
                    request_id,
                    "agent_not_ready",
                    format!("agent {name} is blocked during startup and is not ready for prompts"),
                ))),
                Some("working" | "unknown") => None,
                Some("idle" | "done") if agent["interactive_ready"].as_bool() == Some(true) => {
                    Some(Ok(agent.clone()))
                }
                Some("idle" | "done") if !agent["launch_pending"].as_bool().unwrap_or(false) => {
                    Some(Err(error_response(
                        request_id,
                        "agent_start_failed",
                        "agent process exited before becoming interactive",
                    )))
                }
                _ => None,
            }
        };
        if let Some(outcome) = outcome {
            return Ok(outcome);
        }
        std::thread::sleep(AGENT_START_POLL_INTERVAL);
    }
}

fn agent_get_request(target: &str, request_id: &str) -> Request {
    Request {
        id: request_id.into(),
        method: Method::AgentGet(AgentTarget {
            target: target.to_owned(),
        }),
    }
}

fn pane_terminal_id(
    api: &mut impl ApiRequests,
    request_id: &str,
    pane_id: &str,
) -> std::io::Result<Option<String>> {
    let response = api.send(&Request {
        id: request_id.into(),
        method: Method::PaneGet(PaneTarget {
            pane_id: pane_id.to_owned(),
        }),
    })?;
    Ok(response["result"]["pane"]["terminal_id"]
        .as_str()
        .map(str::to_owned))
}

fn pane_shell_is_initializing(
    api: &mut impl ApiRequests,
    request_id: &str,
    pane_id: &str,
    pane_just_created: bool,
) -> std::io::Result<bool> {
    let response = api.send(&Request {
        id: request_id.into(),
        method: Method::PaneProcessInfo(PaneProcessInfoParams {
            pane_id: Some(pane_id.to_owned()),
        }),
    })?;
    let process_info = &response["result"]["process_info"];
    Ok(process_info_shows_shell_initialization(process_info)
        || (pane_just_created && process_info_shows_pane_child_before_exec(process_info)))
}

#[cfg(unix)]
fn process_info_shows_shell_initialization(process_info: &Value) -> bool {
    let Some(shell_pid) = process_info["shell_pid"].as_u64() else {
        return false;
    };
    if process_info["foreground_process_group_id"].as_u64() != Some(shell_pid) {
        return false;
    }
    process_info["foreground_processes"]
        .as_array()
        .is_some_and(|processes| {
            processes.iter().any(|process| {
                process["pid"].as_u64() == Some(shell_pid)
                    && (process["name"]
                        .as_str()
                        .is_some_and(crate::platform::is_pane_shell_process_name)
                        || process["argv"]
                            .as_array()
                            .and_then(|argv| argv.first())
                            .and_then(Value::as_str)
                            .is_some_and(crate::platform::is_pane_shell_process_name))
            })
        })
}

/// Whether the pane child is the only foreground process and has not yet
/// become a shell, which is how a pane looks between fork and exec.
///
/// This is only meaningful for a pane that was created moments ago: in any
/// other pane the same picture is a program running directly as the pane
/// child, which is busy.
#[cfg(unix)]
fn process_info_shows_pane_child_before_exec(process_info: &Value) -> bool {
    let Some(shell_pid) = process_info["shell_pid"].as_u64() else {
        return false;
    };
    if process_info["foreground_process_group_id"].as_u64() != Some(shell_pid) {
        return false;
    }
    process_info["foreground_processes"]
        .as_array()
        .is_some_and(|processes| {
            !processes.is_empty()
                && processes
                    .iter()
                    .all(|process| process["pid"].as_u64() == Some(shell_pid))
        })
}

#[cfg(not(unix))]
fn process_info_shows_pane_child_before_exec(_process_info: &Value) -> bool {
    false
}

// Windows exposes no foreground process group, so shell initialization is not
// observable and a busy `agent.start` is not retried there.
#[cfg(not(unix))]
fn process_info_shows_shell_initialization(_process_info: &Value) -> bool {
    false
}

fn agent_name_lost_error(request_id: &str, expected_name: &str) -> Value {
    error_response(
        request_id,
        "agent_name_not_found",
        format!("named agent {expected_name} no longer owns the target terminal"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{HashMap, VecDeque};

    /// Answers each method from a queue of canned responses; the last
    /// response of a queue is repeated once the queue is down to it.
    struct ScriptedApi {
        responses: HashMap<&'static str, VecDeque<Value>>,
        methods_seen: Vec<String>,
    }

    impl ScriptedApi {
        fn new(responses: Vec<(&'static str, Vec<Value>)>) -> Self {
            Self {
                responses: responses
                    .into_iter()
                    .map(|(method, queue)| (method, queue.into()))
                    .collect(),
                methods_seen: Vec::new(),
            }
        }

        fn count(&self, method: &str) -> usize {
            self.methods_seen.iter().filter(|m| *m == method).count()
        }
    }

    impl ApiRequests for ScriptedApi {
        fn send(&mut self, request: &Request) -> std::io::Result<Value> {
            let value = serde_json::to_value(request).unwrap();
            let method = value["method"].as_str().unwrap().to_owned();
            self.methods_seen.push(method.clone());
            let queue = self
                .responses
                .iter_mut()
                .find(|(name, _)| **name == method)
                .map(|(_, queue)| queue)
                .unwrap_or_else(|| panic!("unexpected request {method}"));
            let mut response = if queue.len() > 1 {
                queue.pop_front().unwrap()
            } else {
                queue.front().unwrap().clone()
            };
            response["id"] = value["id"].clone();
            Ok(response)
        }

        fn poll(&mut self, request: &Request) -> std::io::Result<Value> {
            self.send(request)
        }
    }

    fn busy_error() -> Value {
        json!({ "error": { "code": "agent_pane_busy", "message": "not an available shell" } })
    }

    fn process_info(shell_pid: u64, processes: Value) -> Value {
        json!({ "result": { "type": "pane_process_info", "process_info": {
            "pane_id": "w1:p1",
            "shell_pid": shell_pid,
            "foreground_process_group_id": shell_pid,
            "foreground_processes": processes,
        } } })
    }

    /// The pane child after fork and before exec: still the herdr image.
    fn pre_exec_process_info() -> Value {
        process_info(10, json!([{ "pid": 10, "name": "herdr" }]))
    }

    fn ready_agent() -> Value {
        json!({ "result": { "type": "agent_info", "agent": {
            "terminal_id": "term_1",
            "name": "reviewer",
            "agent": "pi",
            "agent_status": "idle",
            "interactive_ready": true,
        } } })
    }

    fn started() -> Value {
        json!({ "result": { "type": "agent_started", "agent": { "terminal_id": "term_1" } } })
    }

    fn new_workspace_api(
        agent_start: Vec<Value>,
        process_info_responses: Vec<Value>,
    ) -> ScriptedApi {
        ScriptedApi::new(vec![
            ("agent.list", vec![json!({ "result": { "agents": [] } })]),
            (
                "agent.start_in_new_workspace",
                vec![json!({ "result": {
                    "workspace": { "workspace_id": "w1" },
                    "root_pane": { "pane_id": "w1:p1" },
                } })],
            ),
            (
                "pane.get",
                vec![json!({ "result": { "pane": { "terminal_id": "term_1" } } })],
            ),
            ("agent.start", agent_start),
            ("pane.process_info", process_info_responses),
            ("agent.get", vec![ready_agent()]),
            ("workspace.close", vec![json!({ "result": {} })]),
        ])
    }

    fn new_workspace_params() -> AgentStartInNewWorkspaceParams {
        AgentStartInNewWorkspaceParams {
            name: "reviewer".into(),
            kind: "pi".into(),
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            hidden: true,
            label: None,
            args: Vec::new(),
            timeout_ms: None,
        }
    }

    #[test]
    fn new_workspace_start_waits_for_a_pane_that_has_not_exec_d_its_shell() {
        let mut api =
            new_workspace_api(vec![busy_error(), started()], vec![pre_exec_process_info()]);

        let response =
            start_agent_in_new_workspace(&mut api, "req", &new_workspace_params()).unwrap();

        assert!(response.get("error").is_none(), "{response}");
        assert_eq!(api.count("agent.start"), 2);
        assert_eq!(api.count("workspace.close"), 0);
    }

    #[test]
    fn slow_shell_probe_cannot_authorize_a_start_after_the_retry_deadline() {
        struct SlowProbe(ScriptedApi);
        impl ApiRequests for SlowProbe {
            fn send(&mut self, request: &Request) -> std::io::Result<Value> {
                if matches!(request.method, Method::PaneProcessInfo(_))
                    && self.0.count("pane.process_info") == 1
                {
                    // The last readiness probe started in time but returned too late.
                    std::thread::sleep(PANE_SHELL_READINESS_RETRY_TIMEOUT);
                }
                self.0.send(request)
            }

            fn poll(&mut self, request: &Request) -> std::io::Result<Value> {
                self.send(request)
            }
        }
        let mut api = SlowProbe(new_workspace_api(
            vec![busy_error(), started()],
            vec![pre_exec_process_info()],
        ));
        let response =
            start_agent_in_new_workspace(&mut api, "req", &new_workspace_params()).unwrap();
        assert_eq!(api.0.count("agent.start"), 1);
        assert_eq!(response["error"]["code"], "agent_pane_busy");
        assert_eq!(api.0.count("workspace.close"), 1);
    }

    #[test]
    fn new_workspace_start_still_refuses_a_pane_with_other_foreground_processes() {
        let mut api = new_workspace_api(
            vec![busy_error()],
            vec![process_info(
                10,
                json!([{ "pid": 10, "name": "herdr" }, { "pid": 11, "name": "helper" }]),
            )],
        );

        let response =
            start_agent_in_new_workspace(&mut api, "req", &new_workspace_params()).unwrap();

        assert_eq!(response["error"]["code"], "agent_pane_busy");
        assert_eq!(api.count("agent.start"), 1);
        assert_eq!(api.count("workspace.close"), 1);
    }

    #[test]
    fn start_in_an_existing_pane_still_refuses_a_non_shell_pane_child() {
        let mut api = new_workspace_api(vec![busy_error()], vec![pre_exec_process_info()]);
        let request = AgentStartRequest {
            name: "reviewer".into(),
            kind: "pi".into(),
            pane_id: "w1:p1".into(),
            agent_args: Vec::new(),
            timeout_ms: None,
            pane_just_created: false,
        };

        let end = start_agent_in_pane(&mut api, "req", &request).unwrap();

        assert!(matches!(end, AgentStartEnd::Refused(_)), "{end:?}");
        assert_eq!(api.count("agent.start"), 1);
    }
}
