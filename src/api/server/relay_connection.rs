//! The API connections of the relay: the long-lived connection that holds
//! its registration, and the requests that go through it.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::api::relay::{Forward, PendingReply, Relay, RelayRegisterError, RelayReply};
use crate::api::schema::{
    AgentCallParams, FromRelay, Method, PaneTarget, RelayRefusal, RemoteCaller, Request,
    ResponseResult, ServerRelayRegisterParams, SuccessResponse, ToRelay,
};
use crate::api::ApiRequestSender;
use crate::ipc::{
    poll_local_stream_read_count, set_local_stream_polling, LocalStream, LocalStreamReadCount,
};

use super::{
    dispatch_to_app_with_timeout, error_response_json, should_stop_connection, write_json_line,
    write_text_line_allow_disconnect, APP_RESPONSE_TIMEOUT, CONNECTION_POLL_INTERVAL,
};

/// How often the relay connection looks for the relay's lines while a
/// message waits for its reply; answers should not wait for the idle poll.
const REPLY_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// The longest line the relay may write; answers carry pane reads.
const MAX_RELAY_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Serves `server.relay.register`: registers the relay, then writes the
/// messages for it and takes its replies until either side closes.
pub(super) fn serve_registration(
    mut stream: LocalStream,
    request_id: String,
    params: ServerRelayRegisterParams,
    relay: &Relay,
    running: &Arc<AtomicBool>,
) -> io::Result<()> {
    let lease = match relay.register(&params.machine) {
        Ok(lease) => lease,
        Err(error) => {
            let (code, message) = match error {
                RelayRegisterError::InvalidMachineName => (
                    "invalid_machine_name",
                    crate::api::relay::INVALID_MACHINE_NAME_MESSAGE.to_owned(),
                ),
                RelayRegisterError::AlreadyRegistered { machine } => (
                    "relay_already_registered",
                    format!("a relay for machine {machine} is already registered"),
                ),
            };
            return write_text_line_allow_disconnect(
                &mut stream,
                &error_response_json(request_id, code, message),
            );
        }
    };
    write_json_line(
        &mut stream,
        &SuccessResponse {
            id: request_id,
            result: ResponseResult::Ok {},
        },
    )?;
    tracing::info!(machine = %params.machine, "relay registered");

    set_local_stream_polling(&mut stream, true)?;
    let mut line = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let result = loop {
        if !running.load(Ordering::Relaxed) {
            break Ok(());
        }
        let wait = if lease.has_waiting() {
            REPLY_POLL_INTERVAL
        } else {
            CONNECTION_POLL_INTERVAL
        };
        if let Some(message) = lease.next_message(wait) {
            if let Err(error) = write_message(&mut stream, &message) {
                break Err(error);
            }
        }
        match read_relay_lines(&mut stream, &mut buffer, &mut line, |line| {
            lease.receive_line(line)
        }) {
            Ok(true) => {}
            Ok(false) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    tracing::info!(machine = %params.machine, "relay disconnected");
    result
}

/// Writes one message to the relay. The connection polls its reads, so the
/// write switches it back to blocking with the connection's write timeout.
fn write_message(stream: &mut LocalStream, message: &ToRelay) -> io::Result<()> {
    let encoded = serde_json::to_string(message).map_err(io::Error::other)?;
    set_local_stream_polling(stream, false)?;
    let written = stream
        .write_all(encoded.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.flush());
    set_local_stream_polling(stream, true)?;
    written
}

/// Reads what the relay wrote so far and passes each complete line to
/// `receive`; `false` when the relay closed the connection.
fn read_relay_lines(
    stream: &mut LocalStream,
    buffer: &mut [u8],
    line: &mut Vec<u8>,
    mut receive: impl FnMut(&str),
) -> io::Result<bool> {
    loop {
        let count = match poll_local_stream_read_count(stream, buffer)? {
            LocalStreamReadCount::Data(count) => count,
            LocalStreamReadCount::Pending => return Ok(true),
            LocalStreamReadCount::Closed => return Ok(false),
        };
        for &byte in &buffer[..count] {
            if byte != b'\n' {
                line.push(byte);
                continue;
            }
            receive(&String::from_utf8_lossy(line));
            line.clear();
        }
        if line.len() > MAX_RELAY_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "relay line is too large",
            ));
        }
    }
}

/// Hands the request to the relay and returns the response to write, or
/// `None` when the client went away first.
pub(super) fn forward(
    stream: &mut LocalStream,
    request_id: &str,
    forward: Forward,
    relay: &Relay,
    api_tx: &ApiRequestSender,
    running: &Arc<AtomicBool>,
) -> io::Result<Option<String>> {
    let Forward {
        own_machine,
        machine,
        request,
    } = forward;
    let request = match forwarded_request(request, &own_machine, api_tx) {
        Ok(request) => request,
        Err(response) => return Ok(Some(response)),
    };
    let sent = relay.send(|id| ToRelay::Forward {
        id,
        machine: machine.clone(),
        request,
    });
    let Some(pending) = sent else {
        return Ok(Some(no_relay_error(request_id, Some(&machine))));
    };
    let waited = wait_for_reply(stream, &pending, running)?;
    Ok(waited.map(|reply| response_to_reply(request_id, Some(&machine), reply)))
}

/// Asks the relay for the agents of every machine and returns the response
/// to write, or `None` when the client went away first.
pub(super) fn list_network_agents(
    stream: &mut LocalStream,
    request_id: &str,
    relay: &Relay,
    running: &Arc<AtomicBool>,
) -> io::Result<Option<String>> {
    let Some(pending) = relay.send(|id| ToRelay::ListAgents { id }) else {
        return Ok(Some(no_relay_error(request_id, None)));
    };
    let waited = wait_for_reply(stream, &pending, running)?;
    Ok(waited.map(|reply| response_to_reply(request_id, None, reply)))
}

/// The error for a request that needs a relay when none is registered.
pub(super) fn no_relay_error(request_id: &str, machine: Option<&str>) -> String {
    let message = match machine {
        Some(machine) => format!(
            "no relay is registered with this server, so machine {machine} cannot be reached"
        ),
        None => "no relay is registered with this server, so other machines cannot be reached"
            .to_owned(),
    };
    error_response_json(request_id.to_owned(), "relay_not_registered", message)
}

/// The relay's reply, or `Err(())` when the relay went away without one.
type Waited = Result<RelayReply, ()>;

fn wait_for_reply(
    stream: &mut LocalStream,
    pending: &PendingReply,
    running: &Arc<AtomicBool>,
) -> io::Result<Option<Waited>> {
    loop {
        match pending.wait(CONNECTION_POLL_INTERVAL) {
            Ok(reply) => return Ok(Some(Ok(reply))),
            Err(RecvTimeoutError::Disconnected) => return Ok(Some(Err(()))),
            Err(RecvTimeoutError::Timeout) => {
                if should_stop_connection(stream, running)? {
                    return Ok(None);
                }
            }
        }
    }
}

/// The response to the client for the relay's reply to its request.
fn response_to_reply(request_id: &str, machine: Option<&str>, waited: Waited) -> String {
    let reply = match waited {
        Ok(reply) => reply,
        Err(()) => {
            let message = match machine {
                Some(machine) => {
                    format!("the relay disconnected before machine {machine} answered")
                }
                None => "the relay disconnected before it answered".to_owned(),
            };
            return error_response_json(request_id.to_owned(), "relay_disconnected", message);
        }
    };
    match reply {
        Ok(FromRelay::Answer { response, .. }) => match answered_response(response, request_id) {
            Some(response) => response.to_string(),
            None => error_response_json(
                request_id.to_owned(),
                "relay_invalid_answer",
                "the relay's answer is not a JSON API response".to_owned(),
            ),
        },
        Ok(FromRelay::Refused {
            reason, message, ..
        }) => refusal_error(request_id, machine, reason, message),
        Ok(FromRelay::Accepted { .. }) => error_response_json(
            request_id.to_owned(),
            "relay_invalid_answer",
            "the relay accepted the request instead of answering it".to_owned(),
        ),
        Err(message) => error_response_json(request_id.to_owned(), "relay_invalid_answer", message),
    }
}

/// The relay's answer with the client's request id, if it is a response at
/// all: an object with a `result` or an `error`.
fn answered_response(mut response: Value, request_id: &str) -> Option<Value> {
    let object = response.as_object_mut()?;
    if !object.contains_key("result") && !object.contains_key("error") {
        return None;
    }
    object.insert("id".into(), request_id.into());
    Some(response)
}

fn refusal_error(
    request_id: &str,
    machine: Option<&str>,
    reason: RelayRefusal,
    detail: Option<String>,
) -> String {
    let (code, message) = match (reason, machine) {
        (RelayRefusal::UnknownMachine, Some(machine)) => (
            "machine_unknown",
            format!("machine {machine} is not known to the relay"),
        ),
        (RelayRefusal::UnknownMachine, None) => (
            "machine_unknown",
            "the relay knows no such machine".to_owned(),
        ),
        (RelayRefusal::Offline, Some(machine)) => {
            ("machine_offline", format!("machine {machine} is offline"))
        }
        (RelayRefusal::Offline, None) => (
            "machine_offline",
            "the relay cannot reach the other machines now".to_owned(),
        ),
    };
    let message = match detail {
        Some(detail) => format!("{message}: {detail}"),
        None => message,
    };
    error_response_json(request_id.to_owned(), code, message)
}

/// The request as the other machine's server gets it, or the error response
/// when it cannot leave this server.
fn forwarded_request(
    request: Request,
    own_machine: &str,
    api_tx: &ApiRequestSender,
) -> Result<Value, String> {
    let Request { id, method } = request;
    match method {
        Method::AgentCall(params) => forwarded_call(id, params, own_machine, api_tx),
        method => serde_json::to_value(Request {
            id: id.clone(),
            method,
        })
        .map_err(|error| {
            error_response_json(
                id,
                "internal_error",
                format!("cannot encode request: {error}"),
            )
        }),
    }
}

/// Checks that the caller of a call for another machine is an agent here,
/// as for a local call, and names it for the target's server in
/// `remote_caller`, since `caller_pane_id` only names a pane of this server.
fn forwarded_call(
    id: String,
    params: AgentCallParams,
    own_machine: &str,
    api_tx: &ApiRequestSender,
) -> Result<Value, String> {
    let caller_pane_id = match (&params.caller_pane_id, &params.remote_caller) {
        (Some(caller_pane_id), None) => caller_pane_id.clone(),
        _ => {
            return Err(error_response_json(
                id,
                "invalid_request",
                "a call for an agent on another machine names its caller with caller_pane_id"
                    .to_owned(),
            ))
        }
    };
    let caller = dispatch_to_app_with_timeout(
        Request {
            id: format!("{id}:caller"),
            method: Method::PaneGet(PaneTarget {
                pane_id: caller_pane_id.clone(),
            }),
        },
        api_tx,
        Some(APP_RESPONSE_TIMEOUT),
    );
    let caller: Value = serde_json::from_str(&caller).map_err(|error| {
        error_response_json(
            id.clone(),
            "internal_error",
            format!("cannot read the caller pane: {error}"),
        )
    })?;
    if let Some(error) = caller.get("error") {
        let code = error["code"].as_str().unwrap_or("internal_error");
        let message = error["message"].as_str().unwrap_or_default().to_owned();
        return Err(error_response_json(id, code, message));
    }
    let pane = &caller["result"]["pane"];
    let agent = pane["agent"]
        .as_str()
        .filter(|agent| crate::detect::parse_agent_label(agent).is_some());
    let Some(agent) = agent else {
        return Err(error_response_json(
            id,
            "caller_not_agent",
            format!("caller pane {caller_pane_id} does not run an agent"),
        ));
    };
    let pane_id = pane["pane_id"]
        .as_str()
        .unwrap_or(&caller_pane_id)
        .to_owned();
    let forwarded = Request {
        id: id.clone(),
        method: Method::AgentCall(AgentCallParams {
            target: params.target,
            text: params.text,
            caller_pane_id: None,
            remote_caller: Some(RemoteCaller {
                machine: own_machine.to_owned(),
                pane_id,
                agent: agent.to_owned(),
            }),
            answer_requests: params.answer_requests,
        }),
    };
    serde_json::to_value(forwarded).map_err(|error| {
        error_response_json(
            id,
            "internal_error",
            format!("cannot encode request: {error}"),
        )
    })
}
