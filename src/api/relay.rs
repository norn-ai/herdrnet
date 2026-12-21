//! The relay of this server: a process that carries requests for agents on
//! other machines to their servers and brings the answers back.
//!
//! A relay registers over a JSON API connection with `server.relay.register`
//! and names this server's machine; the registration lasts as long as that
//! connection. An agent on another machine is written `<target>@<machine>`.
//! [`route`] decides whether a request stays here or goes to the relay, and
//! the API server writes the requests for the relay to its connection (see
//! `api::server::relay_connection`).
//!
//! The relay also carries the notices of calls whose caller is on another
//! machine. A notice is kept until a relay accepts it: it goes to the next
//! relay that registers when the current one goes away without accepting
//! it, and to the relay again [`NOTICE_RETRY_AFTER_OFFLINE`] after the relay
//! could not reach the caller's machine.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::api::schema::{FromRelay, Method, RelayRefusal, Request, ToRelay};
use crate::app::agent_calls::RemoteCallNotice;

const MAX_MACHINE_NAME_LEN: usize = 64;

/// How long a notice waits before it goes to the relay again after the
/// relay could not reach the caller's machine.
pub(crate) const NOTICE_RETRY_AFTER_OFFLINE: Duration = Duration::from_secs(10);

pub(crate) const INVALID_MACHINE_NAME_MESSAGE: &str =
    "machine name must be 1-64 ASCII letters, digits, '-', '_' or '.'";

/// Whether `name` can name a machine in a target `<target>@<machine>`.
pub(crate) fn valid_machine_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_MACHINE_NAME_LEN
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// Splits `<target>@<machine>` into the target and the machine, or `None`
/// when `target` names no machine. Agent names and pane ids never contain
/// `@`, so the last one separates the machine.
pub(crate) fn split_machine(target: &str) -> Option<(&str, &str)> {
    let (local, machine) = target.rsplit_once('@')?;
    if local.is_empty() || machine.is_empty() {
        return None;
    }
    Some((local, machine))
}

/// Where a request goes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Route {
    /// This server handles the request. A target that named this server's
    /// machine no longer does.
    Here(Request),
    /// The request is for an agent on another machine.
    Machine(Forward),
    /// The request is for the agents of every machine, which the relay
    /// lists.
    Network,
    /// The request needs a relay, and none is registered. `machine` is the
    /// machine its target names, if any.
    NoRelay { machine: Option<String> },
}

/// A request for an agent on `machine`, which goes there from `own_machine`
/// through the relay. Its target no longer names the machine.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Forward {
    pub(crate) own_machine: String,
    pub(crate) machine: String,
    pub(crate) request: Request,
}

/// Decides where `request` goes, given the machine name of this server's
/// relay, if one is registered.
pub(crate) fn route(mut request: Request, own_machine: Option<&str>) -> Route {
    if matches!(request.method, Method::AgentListNetwork(_)) {
        return match own_machine {
            Some(_) => Route::Network,
            None => Route::NoRelay { machine: None },
        };
    }
    let Some(target) = machine_qualified_target(&mut request.method) else {
        return Route::Here(request);
    };
    let Some((local, machine)) = split_machine(target) else {
        return Route::Here(request);
    };
    let (local, machine) = (local.to_owned(), machine.to_owned());
    *target = local;
    match own_machine {
        None => Route::NoRelay {
            machine: Some(machine),
        },
        Some(own_machine) if own_machine == machine => Route::Here(request),
        Some(own_machine) => Route::Machine(Forward {
            own_machine: own_machine.to_owned(),
            machine,
            request,
        }),
    }
}

/// The target of the methods that may name an agent on another machine.
fn machine_qualified_target(method: &mut Method) -> Option<&mut String> {
    match method {
        Method::AgentGet(params) | Method::AgentRequests(params) | Method::AgentHide(params) => {
            Some(&mut params.target)
        }
        Method::AgentShow(params) => Some(&mut params.target),
        Method::AgentRead(params) => Some(&mut params.target),
        Method::AgentReplies(params) => Some(&mut params.target),
        Method::AgentHistory(params) => Some(&mut params.target),
        Method::AgentAnswer(params) => Some(&mut params.target),
        Method::AgentPrompt(params) => Some(&mut params.target),
        Method::AgentCall(params) => Some(&mut params.target),
        Method::AgentStartInNewWorkspace(params) => Some(&mut params.name),
        // Closes the pane of an agent that the caller started there.
        Method::PaneClose(params) => Some(&mut params.pane_id),
        _ => None,
    }
}

/// The relay registered with this server, if any. Clones share one
/// registration.
#[derive(Clone, Default)]
pub(crate) struct Relay {
    state: Arc<Mutex<RelayState>>,
}

#[derive(Default)]
struct RelayState {
    registration: Option<Registration>,
    /// Ids of messages to the relay; they are not reused, even across
    /// registrations.
    next_message_id: u64,
    /// Notices for callers on other machines that no relay has accepted
    /// yet, oldest first. They outlast registrations.
    notices: Vec<KeptNotice>,
}

struct KeptNotice {
    notice: RemoteCallNotice,
    delivery: NoticeDelivery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeDelivery {
    /// Waits for a relay to register.
    Unsent,
    /// Handed to the registered relay as message `id`, which waits for the
    /// relay's reply.
    Sent { id: u64 },
    /// The relay could not deliver it; it goes to the relay again at this
    /// time.
    RetryAt(Instant),
}

impl RelayState {
    fn take_message_id(&mut self) -> u64 {
        self.next_message_id += 1;
        self.next_message_id
    }

    /// Hands the kept notice at `index` to the registered relay, if any,
    /// and returns the message to write.
    fn send_notice(&mut self, index: usize) -> Option<ToRelay> {
        self.registration.as_ref()?;
        let id = self.take_message_id();
        let kept = &mut self.notices[index];
        kept.delivery = NoticeDelivery::Sent { id };
        Some(notice_message(id, &kept.notice))
    }

    /// Takes the relay's reply to notice message `id`; false when no kept
    /// notice waits for that reply.
    fn notice_replied(&mut self, id: u64, reply: RelayReply, now: Instant) -> bool {
        let Some(index) = self
            .notices
            .iter()
            .position(|kept| kept.delivery == NoticeDelivery::Sent { id })
        else {
            return false;
        };
        let notice = &self.notices[index].notice;
        let (call_id, machine) = (notice.call_id, notice.machine.clone());
        match reply {
            Ok(FromRelay::Accepted { .. }) => {
                tracing::debug!(call_id, %machine, "relay accepted an agent call notice");
                self.notices.remove(index);
            }
            Ok(FromRelay::Answer { .. }) => {
                tracing::warn!(
                    call_id,
                    %machine,
                    "relay answered an agent call notice instead of accepting it; taking it as accepted"
                );
                self.notices.remove(index);
            }
            Ok(FromRelay::Refused {
                reason: RelayRefusal::UnknownMachine,
                message,
                ..
            }) => {
                tracing::warn!(
                    call_id,
                    %machine,
                    ?message,
                    "dropping an agent call notice for a machine that the relay does not know"
                );
                self.notices.remove(index);
            }
            Ok(FromRelay::Refused {
                reason: RelayRefusal::Offline,
                ..
            }) => {
                tracing::debug!(call_id, %machine, "agent call notice waits for its machine");
                self.notices[index].delivery =
                    NoticeDelivery::RetryAt(now + NOTICE_RETRY_AFTER_OFFLINE);
            }
            Err(error) => {
                tracing::warn!(call_id, %machine, %error, "agent call notice goes to the relay again");
                self.notices[index].delivery =
                    NoticeDelivery::RetryAt(now + NOTICE_RETRY_AFTER_OFFLINE);
            }
        }
        true
    }
}

fn notice_message(id: u64, notice: &RemoteCallNotice) -> ToRelay {
    ToRelay::Notice {
        id,
        machine: notice.machine.clone(),
        pane_id: notice.pane_id.clone(),
        agent: notice.agent.clone(),
        call_id: notice.call_id,
        text: notice.text.clone(),
    }
}

struct Registration {
    machine: String,
    outbox: mpsc::Sender<ToRelay>,
    /// Messages sent to the relay that wait for its reply, by message id.
    waiting: HashMap<u64, mpsc::Sender<RelayReply>>,
}

/// What the relay replied to a message: its reply, or why the reply could
/// not be read.
pub(crate) type RelayReply = Result<FromRelay, String>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RelayRegisterError {
    InvalidMachineName,
    AlreadyRegistered { machine: String },
}

impl Relay {
    /// Registers the relay of `machine`; the registration lasts as long as
    /// the returned lease.
    pub(crate) fn register(&self, machine: &str) -> Result<RelayLease, RelayRegisterError> {
        if !valid_machine_name(machine) {
            return Err(RelayRegisterError::InvalidMachineName);
        }
        let mut state = self.lock();
        if let Some(registration) = &state.registration {
            return Err(RelayRegisterError::AlreadyRegistered {
                machine: registration.machine.clone(),
            });
        }
        let (outbox, messages) = mpsc::channel();
        state.registration = Some(Registration {
            machine: machine.to_owned(),
            outbox: outbox.clone(),
            waiting: HashMap::new(),
        });
        // The notices that no relay accepted go to the new one first.
        for index in 0..state.notices.len() {
            if let Some(message) = state.send_notice(index) {
                let _ = outbox.send(message);
            }
        }
        Ok(RelayLease {
            relay: self.clone(),
            messages,
        })
    }

    /// The name of this server's machine, as the registered relay gave it.
    pub(crate) fn machine(&self) -> Option<String> {
        self.lock()
            .registration
            .as_ref()
            .map(|registration| registration.machine.clone())
    }

    /// Keeps a notice for a calling agent on another machine until a relay
    /// accepts it, and hands it to the registered relay now, if any.
    pub(crate) fn send_notice(&self, notice: RemoteCallNotice) {
        let mut state = self.lock();
        state.notices.push(KeptNotice {
            notice,
            delivery: NoticeDelivery::Unsent,
        });
        let index = state.notices.len() - 1;
        let Some(message) = state.send_notice(index) else {
            return;
        };
        let sent = state
            .registration
            .as_ref()
            .is_some_and(|registration| registration.outbox.send(message).is_ok());
        if !sent {
            state.notices[index].delivery = NoticeDelivery::Unsent;
        }
    }

    /// The notices that no relay has accepted yet, oldest first.
    pub(crate) fn kept_notices(&self) -> Vec<RemoteCallNotice> {
        self.lock()
            .notices
            .iter()
            .map(|kept| kept.notice.clone())
            .collect()
    }

    /// Sends the relay the message that `message` builds from a fresh id,
    /// and returns the reply to wait for, or `None` when no relay is
    /// registered.
    pub(crate) fn send(&self, message: impl FnOnce(u64) -> ToRelay) -> Option<PendingReply> {
        let mut state = self.lock();
        let id = state.take_message_id();
        let registration = state.registration.as_mut()?;
        registration.outbox.send(message(id)).ok()?;
        let (reply_to, reply) = mpsc::channel();
        registration.waiting.insert(id, reply_to);
        Some(PendingReply {
            relay: self.clone(),
            id,
            reply,
        })
    }

    fn lock(&self) -> MutexGuard<'_, RelayState> {
        // The state stays consistent between statements, so a panic while
        // it was locked leaves nothing half done.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The registration of the relay connection that holds it. Dropping it ends
/// the registration: the messages still waiting for a reply learn that the
/// relay is gone, and the notices it did not accept wait for the next relay.
pub(crate) struct RelayLease {
    relay: Relay,
    messages: mpsc::Receiver<ToRelay>,
}

impl RelayLease {
    /// Waits up to `timeout` for the next message to write to the relay. A
    /// notice whose retry is due comes first.
    pub(crate) fn next_message(&self, timeout: Duration) -> Option<ToRelay> {
        if let Some(message) = self.due_notice(Instant::now()) {
            return Some(message);
        }
        self.messages.recv_timeout(timeout).ok()
    }

    /// A kept notice whose retry is due at `now`, handed to the relay again.
    fn due_notice(&self, now: Instant) -> Option<ToRelay> {
        let mut state = self.relay.lock();
        let index = state
            .notices
            .iter()
            .position(|kept| matches!(kept.delivery, NoticeDelivery::RetryAt(at) if at <= now))?;
        state.send_notice(index)
    }

    /// Whether messages wait for the relay's reply.
    pub(crate) fn has_waiting(&self) -> bool {
        self.relay
            .lock()
            .registration
            .as_ref()
            .is_some_and(|registration| !registration.waiting.is_empty())
    }

    /// Takes one line that the relay wrote and hands the reply to the
    /// message it answers.
    pub(crate) fn receive_line(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let (id, reply) = match serde_json::from_str::<FromRelay>(line) {
            Ok(reply) => (reply_id(&reply), Ok(reply)),
            Err(error) => {
                // A reply that names its message but cannot be read still
                // ends the wait for it, so its caller does not wait forever.
                let Some(id) = unreadable_reply_id(line) else {
                    tracing::warn!(%error, "relay wrote a line that is not a reply");
                    return;
                };
                (
                    id,
                    Err(format!("the relay's reply cannot be read: {error}")),
                )
            }
        };
        let mut state = self.relay.lock();
        let waiting = state
            .registration
            .as_mut()
            .and_then(|registration| registration.waiting.remove(&id));
        if let Some(reply_to) = waiting {
            let _ = reply_to.send(reply);
            return;
        }
        if !state.notice_replied(id, reply, Instant::now()) {
            tracing::debug!(id, "relay replied to a message that no longer waits");
        }
    }
}

impl Drop for RelayLease {
    fn drop(&mut self) {
        let mut state = self.relay.lock();
        state.registration = None;
        // The next relay gets every notice that this one did not accept.
        for kept in &mut state.notices {
            kept.delivery = NoticeDelivery::Unsent;
        }
    }
}

fn reply_id(reply: &FromRelay) -> u64 {
    match reply {
        FromRelay::Answer { id, .. }
        | FromRelay::Accepted { id }
        | FromRelay::Refused { id, .. } => *id,
    }
}

fn unreadable_reply_id(line: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()?
        .get("id")?
        .as_u64()
}

/// A message sent to the relay that waits for its reply. Dropping it stops
/// the wait; a late reply is then dropped.
pub(crate) struct PendingReply {
    relay: Relay,
    id: u64,
    reply: mpsc::Receiver<RelayReply>,
}

impl PendingReply {
    /// Waits up to `timeout` for the reply. `Disconnected` means the relay
    /// went away without replying.
    pub(crate) fn wait(&self, timeout: Duration) -> Result<RelayReply, mpsc::RecvTimeoutError> {
        self.reply.recv_timeout(timeout)
    }
}

impl Drop for PendingReply {
    fn drop(&mut self) {
        if let Some(registration) = self.relay.lock().registration.as_mut() {
            registration.waiting.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::schema::{
        AgentCallParams, AgentHistoryParams, AgentReadParams, AgentTarget, EmptyParams, PaneTarget,
        ReadFormat, ReadSource,
    };

    fn get(target: &str) -> Request {
        Request {
            id: "get".into(),
            method: Method::AgentGet(AgentTarget {
                target: target.into(),
            }),
        }
    }

    #[test]
    fn split_machine_takes_the_machine_after_the_last_at() {
        assert_eq!(split_machine("reviewer@cpu1"), Some(("reviewer", "cpu1")));
        assert_eq!(split_machine("w1:p2@cpu1"), Some(("w1:p2", "cpu1")));
        assert_eq!(split_machine("a@b@cpu1"), Some(("a@b", "cpu1")));
        for target in ["reviewer", "@cpu1", "reviewer@", ""] {
            assert_eq!(split_machine(target), None, "{target}");
        }
    }

    #[test]
    fn machine_names_are_short_plain_words() {
        for name in ["cpu1", "cpu1-butler", "gpu_2", "host.local"] {
            assert!(valid_machine_name(name), "{name}");
        }
        let long = "a".repeat(65);
        for name in ["", "cpu 1", "cpu@1", "机器", "cpu1\n", long.as_str()] {
            assert!(!valid_machine_name(name), "{name:?}");
        }
    }

    #[test]
    fn transcript_event_methods_never_leave_the_local_server() {
        use serde_json::json;
        for (method, params) in [
            ("agent.events.info", json!({})),
            (
                "agent.control",
                json!({"operation":"agent.prompt","terminal_id":"t","params":{"target":"agent@cpu1","text":"local"}}),
            ),
            (
                "agent.events",
                json!({"reader":"r","log_id":"l","wait_ms":25000}),
            ),
            (
                "agent.events.open",
                json!({"target":"name@other","instance":"i","reader":"r","start":"process","session_id":"s"}),
            ),
            ("agent.events", json!({"log_id":"l","reader":"r"})),
            ("agent.ack", json!({"log_id":"l","reader":"r","through":1})),
            (
                "agent.events.retire_reader",
                json!({"log_id":"l","reader":"r","through":1,"confirm":true}),
            ),
            (
                "agent.ingest",
                json!({"log_id":"l","version":1,"id":"i","session_id":"s","turn_id":"t","action":"completed"}),
            ),
            ("agent.events.register", json!({"target":"reviewer@cpu1"})),
            ("agent.events.read", json!({"target":"reviewer@cpu1"})),
            (
                "agent.events.unregister",
                json!({"terminal_id":"terminal@cpu1"}),
            ),
        ] {
            let request: Request = serde_json::from_value(json!({
                "id":"local","method":method,"params":params
            }))
            .unwrap();
            for machine in [Some("cpu2"), Some("cpu1"), None] {
                assert_eq!(
                    route(request.clone(), machine),
                    Route::Here(request.clone()),
                    "{method}"
                );
            }
        }
    }

    #[test]
    fn targets_without_a_machine_or_with_this_machine_stay_here() {
        assert_eq!(
            route(get("reviewer"), Some("cpu2")),
            Route::Here(get("reviewer"))
        );
        assert_eq!(route(get("reviewer"), None), Route::Here(get("reviewer")));
        assert_eq!(
            route(get("reviewer@cpu2"), Some("cpu2")),
            Route::Here(get("reviewer"))
        );
        let list = Request {
            id: "list".into(),
            method: Method::AgentList(EmptyParams::default()),
        };
        assert_eq!(route(list.clone(), Some("cpu2")), Route::Here(list));
    }

    #[test]
    fn targets_on_another_machine_go_to_the_relay_without_the_machine() {
        assert_eq!(
            route(get("reviewer@cpu1"), Some("cpu2")),
            Route::Machine(Forward {
                own_machine: "cpu2".into(),
                machine: "cpu1".into(),
                request: get("reviewer"),
            })
        );
        let read = |target: &str| Request {
            id: "read".into(),
            method: Method::AgentRead(AgentReadParams {
                target: target.into(),
                source: ReadSource::Recent,
                lines: None,
                format: ReadFormat::Text,
                strip_ansi: true,
            }),
        };
        assert!(matches!(
            route(read("reviewer@cpu1"), Some("cpu2")),
            Route::Machine(Forward { request, .. }) if request == read("reviewer")
        ));
        let history = |target: &str| Request {
            id: "history".into(),
            method: Method::AgentHistory(AgentHistoryParams {
                target: target.into(),
                limit: Some(3),
            }),
        };
        assert!(matches!(
            route(history("reviewer@cpu1"), Some("cpu2")),
            Route::Machine(Forward { request, .. }) if request == history("reviewer")
        ));
        let close = |pane_id: &str| Request {
            id: "close".into(),
            method: Method::PaneClose(PaneTarget {
                pane_id: pane_id.into(),
            }),
        };
        assert!(matches!(
            route(close("w5:p1@cpu1"), Some("cpu2")),
            Route::Machine(Forward { request, .. }) if request == close("w5:p1")
        ));
        // The caller of a call stays a pane of this server.
        let call = |target: &str| Request {
            id: "call".into(),
            method: Method::AgentCall(AgentCallParams {
                target: target.into(),
                text: "review".into(),
                caller_pane_id: Some("w1:p1@cpu1".into()),
                remote_caller: None,
                answer_requests: false,
            }),
        };
        assert!(matches!(
            route(call("reviewer@cpu1"), Some("cpu2")),
            Route::Machine(Forward { request, .. }) if request == call("reviewer")
        ));
    }

    #[test]
    fn requests_for_other_machines_need_a_relay() {
        assert_eq!(
            route(get("reviewer@cpu1"), None),
            Route::NoRelay {
                machine: Some("cpu1".into())
            }
        );
        let network = Request {
            id: "network".into(),
            method: Method::AgentListNetwork(EmptyParams::default()),
        };
        assert_eq!(
            route(network.clone(), None),
            Route::NoRelay { machine: None }
        );
        assert_eq!(route(network, Some("cpu2")), Route::Network);
    }

    #[test]
    fn a_relay_registers_once_until_its_lease_ends() {
        let relay = Relay::default();
        assert_eq!(
            relay.register("cpu 2").err(),
            Some(RelayRegisterError::InvalidMachineName)
        );
        let lease = relay.register("cpu2").unwrap();
        assert_eq!(relay.machine().as_deref(), Some("cpu2"));
        assert_eq!(
            relay.register("cpu3").err(),
            Some(RelayRegisterError::AlreadyRegistered {
                machine: "cpu2".into()
            })
        );
        drop(lease);
        assert_eq!(relay.machine(), None);
        assert!(relay.register("cpu3").is_ok());
    }

    #[test]
    fn replies_reach_the_message_they_answer() {
        let relay = Relay::default();
        let lease = relay.register("cpu2").unwrap();
        let first = relay.send(|id| ToRelay::ListAgents { id }).unwrap();
        let second = relay.send(|id| ToRelay::ListAgents { id }).unwrap();
        assert!(lease.has_waiting());
        assert_eq!(
            lease.next_message(Duration::ZERO),
            Some(ToRelay::ListAgents { id: 1 })
        );
        assert_eq!(
            lease.next_message(Duration::ZERO),
            Some(ToRelay::ListAgents { id: 2 })
        );

        lease.receive_line(r#"{"type":"answer","id":2,"response":{"result":{"type":"ok"}}}"#);
        lease.receive_line(r#"{"type":"refused","id":1,"reason":"offline"}"#);
        lease.receive_line(r#"{"type":"answer","id":99,"response":{}}"#);
        lease.receive_line("not json");

        assert_eq!(
            second.wait(Duration::ZERO),
            Ok(Ok(FromRelay::Answer {
                id: 2,
                response: serde_json::json!({"result": {"type": "ok"}}),
            }))
        );
        assert_eq!(
            first.wait(Duration::ZERO),
            Ok(Ok(FromRelay::Refused {
                id: 1,
                reason: crate::api::schema::RelayRefusal::Offline,
                message: None,
            }))
        );
        assert!(!lease.has_waiting());
    }

    #[test]
    fn an_unreadable_reply_or_a_lost_relay_ends_the_wait() {
        let relay = Relay::default();
        let lease = relay.register("cpu2").unwrap();
        let unreadable = relay.send(|id| ToRelay::ListAgents { id }).unwrap();
        let lost = relay.send(|id| ToRelay::ListAgents { id }).unwrap();

        lease.receive_line(r#"{"type":"answered","id":1}"#);
        assert!(matches!(unreadable.wait(Duration::ZERO), Ok(Err(_))));

        drop(lease);
        assert_eq!(
            lost.wait(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(relay.send(|id| ToRelay::ListAgents { id }).is_none());
    }

    fn notice(machine: &str, text: &str) -> RemoteCallNotice {
        RemoteCallNotice {
            machine: machine.into(),
            pane_id: "w1:p1".into(),
            agent: "claude".into(),
            call_id: 3,
            text: text.into(),
        }
    }

    /// The id and text of a notice message, or a panic for anything else.
    fn notice_message(message: Option<ToRelay>) -> (u64, String) {
        match message {
            Some(ToRelay::Notice {
                id,
                machine,
                pane_id,
                agent,
                call_id,
                text,
            }) => {
                assert_eq!(
                    (pane_id.as_str(), agent.as_str(), call_id),
                    ("w1:p1", "claude", 3)
                );
                assert!(!machine.is_empty());
                (id, text)
            }
            other => panic!("expected a notice, got {other:?}"),
        }
    }

    #[test]
    fn a_notice_goes_to_every_relay_that_registers_until_one_accepts_it() {
        let relay = Relay::default();
        relay.send_notice(notice("cpu2", "first"));
        assert_eq!(relay.kept_notices(), [notice("cpu2", "first")]);

        let lease = relay.register("cpu1").unwrap();
        let (first_id, text) = notice_message(lease.next_message(Duration::ZERO));
        assert_eq!(text, "first");
        relay.send_notice(notice("cpu2", "second"));
        let (second_id, text) = notice_message(lease.next_message(Duration::ZERO));
        assert_eq!(text, "second");

        // The relay goes away without accepting either.
        drop(lease);
        let lease = relay.register("cpu1").unwrap();
        let (again_first, text) = notice_message(lease.next_message(Duration::ZERO));
        assert_eq!(text, "first");
        let (again_second, text) = notice_message(lease.next_message(Duration::ZERO));
        assert_eq!(text, "second");
        assert!(again_first > second_id && again_second > again_first);

        // A reply for the earlier registration's message counts for nothing.
        lease.receive_line(&format!(r#"{{"type":"accepted","id":{first_id}}}"#));
        assert_eq!(relay.kept_notices().len(), 2);
        lease.receive_line(&format!(r#"{{"type":"accepted","id":{again_first}}}"#));
        lease.receive_line(&format!(r#"{{"type":"accepted","id":{again_second}}}"#));
        assert!(relay.kept_notices().is_empty());

        drop(lease);
        let lease = relay.register("cpu1").unwrap();
        assert_eq!(lease.next_message(Duration::ZERO), None);
    }

    #[test]
    fn a_notice_for_an_offline_machine_goes_again_later_and_one_for_an_unknown_machine_is_dropped()
    {
        let relay = Relay::default();
        let lease = relay.register("cpu1").unwrap();
        relay.send_notice(notice("cpu2", "offline"));
        relay.send_notice(notice("cpu9", "unknown"));
        let (offline, _) = notice_message(lease.next_message(Duration::ZERO));
        let (unknown, _) = notice_message(lease.next_message(Duration::ZERO));

        lease.receive_line(&format!(
            r#"{{"type":"refused","id":{offline},"reason":"offline"}}"#
        ));
        lease.receive_line(&format!(
            r#"{{"type":"refused","id":{unknown},"reason":"unknown_machine"}}"#
        ));
        assert_eq!(relay.kept_notices(), [notice("cpu2", "offline")]);
        assert_eq!(
            lease.next_message(Duration::ZERO),
            None,
            "the retry is not due yet"
        );

        let due = Instant::now() + NOTICE_RETRY_AFTER_OFFLINE;
        let (retried, text) = notice_message(lease.due_notice(due));
        assert_eq!(text, "offline");
        assert!(retried > unknown);
        assert_eq!(lease.due_notice(due), None, "it waits for the reply again");

        // An unreadable reply also leaves the notice for a retry.
        lease.receive_line(&format!(r#"{{"type":"accepted","id":{retried},"x":}}"#));
        lease.receive_line(&format!(r#"{{"type":"refused","id":{retried}}}"#));
        assert_eq!(relay.kept_notices().len(), 1);
        let (_, text) =
            notice_message(lease.due_notice(Instant::now() + NOTICE_RETRY_AFTER_OFFLINE));
        assert_eq!(text, "offline");
    }
}
