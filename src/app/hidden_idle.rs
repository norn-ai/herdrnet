//! Closing agents that stay idle in hidden workspaces.
//!
//! Automatic helpers run in hidden workspaces and nobody looks at them again,
//! so their panes would pile up. A scheduled sweep closes the ones that have
//! had no activity for `session.hidden_idle_close_days` days.

use std::time::{Duration, Instant};

use tracing::info;

use crate::api::schema::PaneTarget;
use crate::detect::AgentState;
use crate::layout::PaneId;
use crate::pane::PaneState;
use crate::wall_clock::{self, UnixMillis, MILLIS_PER_DAY};

use super::App;

/// How often the sweep runs: a few times an hour, never per render.
pub(crate) const HIDDEN_IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(15 * 60);

impl App {
    /// Runs the sweep when its deadline has passed and schedules the next one.
    /// Returns whether a pane was closed.
    pub(crate) fn run_hidden_idle_sweep_if_due(&mut self, now: Instant) -> bool {
        let due = self
            .next_hidden_idle_sweep
            .is_some_and(|deadline| now >= deadline);
        if !due {
            return false;
        }
        self.next_hidden_idle_sweep = Some(now + HIDDEN_IDLE_SWEEP_INTERVAL);
        self.close_idle_hidden_panes(wall_clock::now_unix_ms()) > 0
    }

    /// When the loop must wake up to sweep. There is nothing to wait for while
    /// no workspace is hidden or closing is switched off, so an idle server
    /// does not wake up for it.
    pub(crate) fn hidden_idle_sweep_deadline(&self) -> Option<Instant> {
        let has_hidden_workspace =
            self.state.visible_workspace_count() < self.state.workspaces.len();
        let closing_enabled = self.state.hidden_idle_close_days > 0;
        (has_hidden_workspace && closing_enabled)
            .then_some(self.next_hidden_idle_sweep)
            .flatten()
    }

    /// Closes every pane in a hidden workspace that is not working, not
    /// blocked, not the callee of a live call, and has had no activity for
    /// the configured number of days up to `now_ms`. Returns how many panes
    /// were closed.
    pub(crate) fn close_idle_hidden_panes(&mut self, now_ms: UnixMillis) -> usize {
        let days = self.state.hidden_idle_close_days;
        if days == 0 {
            return 0;
        }
        let idle_since = now_ms - i64::from(days) * MILLIS_PER_DAY;
        let candidates = self.hidden_panes_without_activity_since(idle_since);
        let mut closed = 0;
        for pane_id in candidates {
            if self.close_idle_hidden_pane(pane_id) {
                closed += 1;
            }
        }
        if closed > 0 {
            info!(closed, days, "closed hidden agents that stayed idle");
        }
        closed
    }

    fn hidden_panes_without_activity_since(&self, idle_since: UnixMillis) -> Vec<PaneId> {
        let first_hidden = self.state.visible_workspace_count();
        self.state.workspaces[first_hidden..]
            .iter()
            .flat_map(|workspace| workspace.tabs.iter())
            .flat_map(|tab| tab.panes.iter())
            .filter(|(pane_id, pane)| {
                self.pane_is_at_rest(**pane_id, pane) && self.last_activity_ms(pane) <= idle_since
            })
            .map(|(pane_id, _)| *pane_id)
            .collect()
    }

    /// Whether the pane can be closed without losing work in progress.
    fn pane_is_at_rest(&self, pane_id: PaneId, pane: &PaneState) -> bool {
        let Some(terminal) = self.state.terminals.get(&pane.attached_terminal_id) else {
            return false;
        };
        let working = matches!(terminal.state, AgentState::Working | AgentState::Blocked);
        !working && self.state.agent_call_of_callee(pane_id).is_none()
    }

    /// The later of the pane's own activity time and its last input.
    fn last_activity_ms(&self, pane: &PaneState) -> UnixMillis {
        let last_input = self
            .terminal_runtimes
            .get(&pane.attached_terminal_id)
            .and_then(|runtime| runtime.last_user_input_ms());
        pane.last_activity_ms.max(last_input.unwrap_or(0))
    }

    fn close_idle_hidden_pane(&mut self, pane_id: PaneId) -> bool {
        let Some(public_id) = self
            .find_pane(pane_id)
            .and_then(|(ws_idx, _)| self.public_pane_id(ws_idx, pane_id))
        else {
            return false;
        };
        match self.close_pane(
            public_id.clone(),
            &PaneTarget {
                pane_id: public_id.clone(),
            },
        ) {
            Ok(()) => true,
            Err(response) => {
                info!(pane = %public_id, %response, "skipped closing an idle hidden pane");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use ratatui::layout::Direction;

    use super::*;
    use crate::app::agent_calls::{CallCaller, NewAgentCall};
    use crate::app::App;
    use crate::detect::{Agent, AgentState};
    use crate::events::AppEvent;
    use crate::layout::PaneId;
    use crate::workspace::Workspace;

    /// Where the fixture's clock starts: a day number far from zero, so that
    /// subtracting days never goes negative.
    const START: UnixMillis = 1_000 * MILLIS_PER_DAY;

    fn days_after_start(days: i64) -> UnixMillis {
        START + days * MILLIS_PER_DAY
    }

    /// A visible workspace with one idle agent, and a hidden workspace with
    /// one pane for each situation the sweep treats differently. Every pane
    /// was created, and every agent changed state, at `START`.
    struct Fixture {
        app: App,
        visible_pane: PaneId,
        idle: PaneId,
        working: PaneId,
        blocked: PaneId,
        callee: PaneId,
    }

    fn fixture() -> Fixture {
        wall_clock::set_for_test(START);
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &crate::config::Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let visible = Workspace::test_new("visible");
        let visible_pane = visible.tabs[0].root_pane;
        let mut hidden = Workspace::test_new("hidden");
        let idle = hidden.tabs[0].root_pane;
        let working = hidden.test_split(Direction::Horizontal);
        let blocked = hidden.test_split(Direction::Horizontal);
        let callee = hidden.test_split(Direction::Horizontal);
        app.state.workspaces = vec![visible, hidden];
        app.state.ensure_test_terminals();
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.set_workspace_hidden(1, true);

        let mut fixture = Fixture {
            app,
            visible_pane,
            idle,
            working,
            blocked,
            callee,
        };
        for (pane, state) in [
            (visible_pane, AgentState::Idle),
            (idle, AgentState::Idle),
            (working, AgentState::Working),
            (blocked, AgentState::Blocked),
            (callee, AgentState::Idle),
        ] {
            fixture.report_state(pane, state);
        }
        fixture
    }

    impl Fixture {
        fn report_state(&mut self, pane_id: PaneId, state: AgentState) {
            self.app.handle_internal_event(AppEvent::StateChanged {
                pane_id,
                agent: Some(Agent::Claude),
                state,
                visible_blocker: state == AgentState::Blocked,
                visible_working: state == AgentState::Working,
                input_open: false,
                process_exited: false,
                observed_at: Instant::now(),
            });
        }

        fn is_open(&self, pane_id: PaneId) -> bool {
            self.app.find_pane(pane_id).is_some()
        }

        fn call_the_callee(&mut self) {
            self.app.state.register_agent_call(NewAgentCall {
                caller: CallCaller::Pane {
                    pane: self.visible_pane,
                    agent: Agent::Claude,
                },
                callee_pane: self.callee,
                callee_agent: Agent::Claude,
                answer_requests: false,
                turns_remote_answers_off: false,
            });
        }
    }

    #[test]
    fn an_idle_pane_in_a_hidden_workspace_is_closed_after_the_configured_days() {
        let mut f = fixture();

        let closed = f.app.close_idle_hidden_panes(days_after_start(3));

        assert_eq!(
            closed, 2,
            "the idle pane and the callee, which is not on a call here"
        );
        assert!(!f.is_open(f.idle));
        f.app.state.assert_invariants_for_test();
    }

    #[test]
    fn a_pane_that_is_younger_than_the_configured_days_stays() {
        let mut f = fixture();

        let closed = f.app.close_idle_hidden_panes(days_after_start(3) - 1);

        assert_eq!(closed, 0);
        assert!(f.is_open(f.idle));
    }

    #[test]
    fn the_limit_follows_the_configuration() {
        let mut f = fixture();
        f.app.state.hidden_idle_close_days = 10;

        assert_eq!(f.app.close_idle_hidden_panes(days_after_start(9)), 0);
        assert_eq!(f.app.close_idle_hidden_panes(days_after_start(10)), 2);
    }

    #[test]
    fn working_and_blocked_panes_stay_however_old_they_are() {
        let mut f = fixture();

        f.app.close_idle_hidden_panes(days_after_start(300));

        assert!(f.is_open(f.working));
        assert!(f.is_open(f.blocked));
        assert!(!f.is_open(f.idle));
    }

    #[test]
    fn the_callee_of_a_live_call_stays_until_the_call_ends() {
        let mut f = fixture();
        f.call_the_callee();

        f.app.close_idle_hidden_panes(days_after_start(300));

        assert!(f.is_open(f.callee));
        assert!(!f.is_open(f.idle));
    }

    #[test]
    fn a_pane_in_a_visible_workspace_is_never_closed() {
        let mut f = fixture();

        f.app.close_idle_hidden_panes(days_after_start(300));

        assert!(f.is_open(f.visible_pane));
    }

    #[test]
    fn zero_days_closes_nothing() {
        let mut f = fixture();
        f.app.state.hidden_idle_close_days = 0;

        assert_eq!(f.app.close_idle_hidden_panes(days_after_start(10_000)), 0);
        assert!(f.is_open(f.idle));
    }

    #[test]
    fn a_state_change_restarts_the_clock() {
        let mut f = fixture();
        wall_clock::set_for_test(days_after_start(2));
        f.report_state(f.idle, AgentState::Working);
        f.report_state(f.idle, AgentState::Idle);

        f.app.close_idle_hidden_panes(days_after_start(3));
        assert!(f.is_open(f.idle));

        f.app.close_idle_hidden_panes(days_after_start(5));
        assert!(!f.is_open(f.idle));
    }

    #[tokio::test]
    async fn input_sent_to_a_pane_restarts_the_clock() {
        let mut f = fixture();
        let terminal_id = f
            .app
            .find_pane(f.idle)
            .unwrap()
            .1
            .attached_terminal_id
            .clone();
        let (runtime, _input) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        f.app.terminal_runtimes.insert(terminal_id, runtime);

        wall_clock::set_for_test(days_after_start(2));
        let runtime = f
            .app
            .terminal_runtimes
            .get(&f.app.find_pane(f.idle).unwrap().1.attached_terminal_id)
            .unwrap();
        runtime
            .try_send_bytes(Bytes::from_static(b"hello"))
            .unwrap();

        f.app.close_idle_hidden_panes(days_after_start(3));
        assert!(f.is_open(f.idle));

        f.app.close_idle_hidden_panes(days_after_start(5));
        assert!(!f.is_open(f.idle));
    }

    #[test]
    fn closing_the_last_pane_of_a_hidden_workspace_removes_it_and_keeps_the_focus() {
        let mut f = fixture();
        f.app.state.hidden_idle_close_days = 1;
        // The working and blocked agents finish.
        f.report_state(f.working, AgentState::Idle);
        f.report_state(f.blocked, AgentState::Idle);

        let closed = f.app.close_idle_hidden_panes(days_after_start(1));

        assert_eq!(closed, 4);
        assert_eq!(f.app.state.workspaces.len(), 1);
        assert_eq!(f.app.state.active, Some(0));
        assert_eq!(f.app.state.selected, 0);
        assert!(f.is_open(f.visible_pane));
        f.app.state.assert_invariants_for_test();
    }

    #[test]
    fn a_pane_whose_close_needs_confirmation_is_skipped() {
        let mut f = fixture();
        // The hidden workspace is the parent of a worktree group with a
        // visible linked worktree, so closing its last pane asks first.
        let mut visible = Workspace::test_new("linked");
        visible.worktree_space = Some(worktree_space(true));
        f.app.state.workspaces.insert(0, visible);
        f.app.state.ensure_test_terminals();
        let hidden = f.app.state.workspaces.len() - 1;
        f.app.state.workspaces[hidden].worktree_space = Some(worktree_space(false));
        f.report_state(f.working, AgentState::Idle);
        f.report_state(f.blocked, AgentState::Idle);
        f.app.state.hidden_idle_close_days = 1;
        let before = f.app.state.workspaces.len();

        f.app.close_idle_hidden_panes(days_after_start(1));

        assert_eq!(f.app.state.workspaces.len(), before);
        let remaining = f.app.state.workspaces[hidden].tabs[0].panes.len();
        assert_eq!(remaining, 1, "the last pane of the parent worktree stays");
        f.app.state.assert_invariants_for_test();
    }

    fn worktree_space(is_linked_worktree: bool) -> crate::workspace::WorktreeSpaceMembership {
        crate::workspace::WorktreeSpaceMembership {
            key: "repo-key".into(),
            label: "herdr".into(),
            repo_root: "/repo/herdr".into(),
            checkout_path: if is_linked_worktree {
                "/repo/worktree".into()
            } else {
                "/repo/herdr".into()
            },
            is_linked_worktree,
        }
    }

    #[test]
    fn closing_goes_through_the_normal_close_path_and_announces_the_pane_closed() {
        let mut f = fixture();
        let before = f.app.event_hub.current_sequence();

        f.app.close_idle_hidden_panes(days_after_start(3));

        let closed_events = f
            .app
            .event_hub
            .events_after(before)
            .iter()
            .filter(|(_, event)| event.event == crate::api::schema::EventKind::PaneClosed)
            .count();
        assert_eq!(closed_events, 2);
    }

    #[test]
    fn the_scheduled_sweep_waits_for_its_deadline_and_then_schedules_the_next_one() {
        let mut f = fixture();
        wall_clock::set_for_test(days_after_start(3));
        let due = f.app.next_hidden_idle_sweep.expect("a sweep is scheduled");

        assert!(!f
            .app
            .run_hidden_idle_sweep_if_due(due - Duration::from_millis(1)));
        assert!(f.is_open(f.idle));

        assert!(f.app.run_hidden_idle_sweep_if_due(due));
        assert!(!f.is_open(f.idle));
        assert_eq!(
            f.app.next_hidden_idle_sweep,
            Some(due + HIDDEN_IDLE_SWEEP_INTERVAL)
        );
    }

    #[test]
    fn the_server_loop_does_not_wake_for_a_sweep_that_has_nothing_to_do() {
        let mut f = fixture();
        let now = Instant::now();
        f.app.session_save_deadline = None;
        f.app.next_auto_update_check = None;
        f.app.next_agent_manifest_update_check = None;
        let deadline =
            |app: &App| app.next_headless_loop_deadline_with_git_refresh(now, false, false);

        f.app.state.hidden_idle_close_days = 0;
        assert_eq!(deadline(&f.app), None, "closing is switched off");

        f.app.state.hidden_idle_close_days = 3;
        f.app.state.set_workspace_hidden(1, false);
        assert_eq!(deadline(&f.app), None, "no workspace is hidden");
    }

    #[test]
    fn the_scheduled_sweep_is_among_the_server_loop_deadlines() {
        let mut f = fixture();
        let now = Instant::now();
        f.app.session_save_deadline = None;
        f.app.next_auto_update_check = None;
        f.app.next_agent_manifest_update_check = None;
        f.app.next_hidden_idle_sweep = Some(now + Duration::from_secs(5));

        assert_eq!(
            f.app
                .next_headless_loop_deadline_with_git_refresh(now, false, false),
            f.app.next_hidden_idle_sweep
        );
    }
}
