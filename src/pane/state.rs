use crate::terminal::TerminalId;
use crate::wall_clock::{self, UnixMillis};

/// Viewport state for a pane.
///
/// Terminal identity, cwd, labels, and agent metadata live in TerminalState.
pub struct PaneState {
    pub attached_terminal_id: TerminalId,
    /// Whether the user has seen this pane since its last state change to Idle.
    /// False = "Done" (agent finished while user was in another workspace).
    pub seen: bool,
    /// Whether unmodified right-click gestures should be forwarded to the pane application.
    pub right_click_passthrough: bool,
    /// When the pane was created, last changed agent state, was shown, or was
    /// restored, in unix milliseconds. Input sent to the pane is recorded by
    /// its runtime and combined with this time when the pane's activity is read.
    pub last_activity_ms: UnixMillis,
}

impl PaneState {
    pub fn new(attached_terminal_id: TerminalId) -> Self {
        Self::restored(attached_terminal_id, None)
    }

    /// A pane brought back from a saved session. A snapshot that predates the
    /// activity time starts the pane's clock now.
    pub fn restored(
        attached_terminal_id: TerminalId,
        saved_activity_ms: Option<UnixMillis>,
    ) -> Self {
        Self {
            attached_terminal_id,
            seen: true,
            right_click_passthrough: false,
            last_activity_ms: saved_activity_ms.unwrap_or_else(wall_clock::now_unix_ms),
        }
    }

    pub fn record_activity(&mut self, now_ms: UnixMillis) {
        self.last_activity_ms = now_ms;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_pane_starts_its_clock_now() {
        wall_clock::set_for_test(5_000);
        assert_eq!(PaneState::new(TerminalId::alloc()).last_activity_ms, 5_000);
    }

    #[test]
    fn a_restored_pane_keeps_its_saved_time_or_starts_now_without_one() {
        wall_clock::set_for_test(5_000);
        assert_eq!(
            PaneState::restored(TerminalId::alloc(), Some(1_000)).last_activity_ms,
            1_000
        );
        assert_eq!(
            PaneState::restored(TerminalId::alloc(), None).last_activity_ms,
            5_000
        );
    }
}
