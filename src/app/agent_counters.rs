//! Counters whose values clients keep and compare with later ones.
//!
//! A client records a value, such as an agent's state change seq or the seq of
//! its latest reply, and waits for a greater one. So no counter may hand out a
//! value at or below one handed out earlier, not even when the next server of
//! the session takes over after a live handoff or a restart.
//!
//! The session snapshot records the last value of every counter. That carries
//! them exactly across a live handoff, whose manifest holds a snapshot taken
//! at the handoff, and across a restart as of the last save. A saved session
//! can be older than the last value handed out, since saves follow layout
//! changes rather than agent events, and builds from before this record
//! nothing. So every counter also starts no lower than the wall-clock time in
//! unix milliseconds, as terminal ids do: a server hands out far fewer than one
//! value per millisecond, so its values stay below the time at which the next
//! server starts. Milliseconds also stay below 2^53 for a long time, so
//! clients that read the values as JSON doubles keep them exact.

use serde::{Deserialize, Serialize};

use super::AppState;

/// The last value each counter handed out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AgentCounters {
    #[serde(default)]
    pub state_change_seq: u64,
    #[serde(default)]
    pub reply_seq: u64,
    #[serde(default)]
    pub request_id: u64,
    #[serde(default)]
    pub tool_call_seq: u64,
    #[serde(default)]
    pub call_id: u64,
}

impl AppState {
    /// The last value each counter handed out, for the session snapshot.
    pub(crate) fn agent_counters(&self) -> AgentCounters {
        AgentCounters {
            state_change_seq: self.next_agent_state_change_seq,
            reply_seq: self.next_agent_reply_seq,
            request_id: self.next_agent_request_id,
            tool_call_seq: self.next_agent_tool_call_seq,
            call_id: self.agent_calls.last_call_id(),
        }
    }

    /// Continues the counters of the session's earlier servers: every value
    /// handed out from now on is above the one `recorded` holds and above the
    /// current wall-clock time in unix milliseconds. `recorded` is `None`
    /// when the earlier server recorded no counters.
    pub(crate) fn continue_agent_counters(&mut self, recorded: Option<AgentCounters>) {
        let now = u64::try_from(crate::wall_clock::now_unix_ms()).unwrap_or(0);
        let recorded = recorded.unwrap_or_default();
        continue_after(
            &mut self.next_agent_state_change_seq,
            recorded.state_change_seq.max(now),
        );
        continue_after(&mut self.next_agent_reply_seq, recorded.reply_seq.max(now));
        continue_after(
            &mut self.next_agent_request_id,
            recorded.request_id.max(now),
        );
        continue_after(
            &mut self.next_agent_tool_call_seq,
            recorded.tool_call_seq.max(now),
        );
        self.agent_calls
            .continue_call_ids_after(recorded.call_id.max(now));
    }

    /// Counts a restore as a state change of every agent it brought back,
    /// all with one new seq. A client compares an agent's state change seq
    /// with the one the agent had before the handoff or restart, which this
    /// server does not know, so each agent needs a seq above every earlier
    /// one. The restore is no completed turn, so no agent gets a
    /// `completion_seq`. Call it after `continue_agent_counters`.
    pub(crate) fn count_restore_as_a_state_change_of_every_agent(&mut self) {
        self.next_agent_state_change_seq += 1;
        let seq = self.next_agent_state_change_seq;
        for terminal in self.terminals.values_mut() {
            if terminal.is_agent_terminal() {
                terminal.last_agent_state_change_seq = Some(seq);
                terminal.last_agent_completion_seq = None;
            }
        }
    }
}

/// Makes the next value of `counter`, which holds the last value handed out,
/// greater than `value`.
fn continue_after(counter: &mut u64, value: u64) {
    *counter = (*counter).max(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-11 09:00 UTC.
    const NOW: i64 = 1_796_979_600_000;

    fn counters(value: u64) -> AgentCounters {
        AgentCounters {
            state_change_seq: value,
            reply_seq: value + 1,
            request_id: value + 2,
            tool_call_seq: value + 3,
            call_id: value + 4,
        }
    }

    #[test]
    fn a_server_after_one_that_recorded_no_counters_starts_them_at_the_wall_clock() {
        // A build without recorded counters started every counter at zero and
        // hands out fewer than one value per millisecond, so this is above
        // every value it handed out.
        crate::wall_clock::set_for_test(NOW);
        let mut state = AppState::test_new();

        state.continue_agent_counters(None);

        let now = NOW as u64;
        assert_eq!(
            state.agent_counters(),
            AgentCounters {
                state_change_seq: now,
                reply_seq: now,
                request_id: now,
                tool_call_seq: now,
                call_id: now,
            }
        );
    }

    #[test]
    fn recorded_counters_ahead_of_the_wall_clock_are_continued() {
        // The clock can step back, and a burst can run a counter ahead of it.
        crate::wall_clock::set_for_test(NOW);
        let mut state = AppState::test_new();

        state.continue_agent_counters(Some(counters(NOW as u64 + 1_000)));

        assert_eq!(state.agent_counters(), counters(NOW as u64 + 1_000));
    }

    #[test]
    fn continuing_never_lowers_a_counter() {
        crate::wall_clock::set_for_test(NOW);
        let mut state = AppState::test_new();
        state.continue_agent_counters(Some(counters(NOW as u64 + 5_000)));

        state.continue_agent_counters(Some(counters(NOW as u64 + 1_000)));

        assert_eq!(state.agent_counters(), counters(NOW as u64 + 5_000));
    }

    #[test]
    fn a_restore_is_one_state_change_of_every_agent_and_no_completed_turn() {
        crate::wall_clock::set_for_test(NOW);
        let mut state = AppState::test_new();
        let mut workspace = crate::workspace::Workspace::test_new("restored");
        let agent_pane = workspace.tabs[0].root_pane;
        let other_agent_pane = workspace.test_split(ratatui::layout::Direction::Horizontal);
        let shell_pane = workspace.test_split(ratatui::layout::Direction::Vertical);
        state.workspaces = vec![workspace];
        state.ensure_test_terminals();
        for pane in [agent_pane, other_agent_pane] {
            let terminal = terminal_of(&mut state, pane);
            terminal.set_detected_state(
                Some(crate::detect::Agent::Claude),
                crate::detect::AgentState::Idle,
            );
            terminal.last_agent_completion_seq = Some(7);
        }
        state.continue_agent_counters(None);

        state.count_restore_as_a_state_change_of_every_agent();

        let restore_seq = NOW as u64 + 1;
        assert_eq!(state.agent_counters().state_change_seq, restore_seq);
        for pane in [agent_pane, other_agent_pane] {
            let terminal = terminal_of(&mut state, pane);
            assert_eq!(terminal.last_agent_state_change_seq, Some(restore_seq));
            assert_eq!(terminal.last_agent_completion_seq, None);
        }
        assert_eq!(
            terminal_of(&mut state, shell_pane).last_agent_state_change_seq,
            None
        );
    }

    fn terminal_of(
        state: &mut AppState,
        pane: crate::layout::PaneId,
    ) -> &mut crate::terminal::TerminalState {
        let terminal_id = state.workspaces[0]
            .pane_state(pane)
            .unwrap()
            .attached_terminal_id
            .clone();
        state.terminals.get_mut(&terminal_id).unwrap()
    }

    #[test]
    fn the_snapshot_in_a_handoff_manifest_carries_the_counters_to_the_next_server() {
        crate::wall_clock::set_for_test(NOW);
        let mut old = AppState::test_new();
        old.continue_agent_counters(Some(counters(NOW as u64 + 1_000)));
        let mut snapshot =
            crate::persist::capture(&[], &old.terminals, &Default::default(), None, 0);
        snapshot.agent_counters = Some(old.agent_counters());
        // A handoff manifest holds the snapshot as JSON.
        let sent = serde_json::to_string(&snapshot).unwrap();
        let received: crate::persist::SessionSnapshot = serde_json::from_str(&sent).unwrap();
        let mut new = AppState::test_new();

        new.continue_agent_counters(received.agent_counters);

        assert_eq!(new.agent_counters(), old.agent_counters());
    }
}
