//! Messages on a relay connection.
//!
//! A relay is a process that carries this server's requests for agents on
//! other machines to their servers and brings the answers back. It opens a
//! JSON API connection, sends `server.relay.register`, and keeps the
//! connection open. After the registration's response, both sides write one
//! JSON message per line: [`ToRelay`] from the server, [`FromRelay`] from the
//! relay.

use serde::{Deserialize, Serialize};

/// A message from the server to its relay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToRelay {
    /// Hand `request`, a JSON API request, to the server of `machine` and
    /// reply with that server's response. The target in `request` no
    /// longer names the machine.
    Forward {
        id: u64,
        machine: String,
        request: serde_json::Value,
    },
    /// Reply with an `agent_list` response that holds the agents of every
    /// machine the relay reaches, each with a `machine` field.
    ListAgents { id: u64 },
    /// Deliver a call notice to the calling agent `agent` in pane `pane_id`
    /// on `machine`, whose server takes it with `agent.deliver_call_notice`,
    /// and reply `accepted` once the relay has taken charge of it.
    Notice {
        id: u64,
        machine: String,
        pane_id: String,
        agent: String,
        /// The call's id on this server.
        call_id: u64,
        text: String,
    },
}

/// A message from the relay to the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromRelay {
    /// The reply to message `id`: a JSON API response, success or error,
    /// whose own `id` the server replaces.
    Answer {
        id: u64,
        response: serde_json::Value,
    },
    /// The relay has taken charge of notice `id`: it delivered the notice,
    /// keeps it for delivery, or learned that it can never be delivered.
    Accepted { id: u64 },
    /// Message `id` could not be delivered.
    Refused {
        id: u64,
        reason: RelayRefusal,
        /// Details for people, added to the error message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

/// Why the relay could not deliver a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelayRefusal {
    /// The relay knows no machine of that name.
    UnknownMachine,
    /// The machine, or the relay's way to the other machines, is not
    /// connected now.
    Offline,
}
