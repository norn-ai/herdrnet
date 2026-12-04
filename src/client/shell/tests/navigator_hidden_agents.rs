use super::*;
use crate::protocol::endpoint::{EndpointShellSnapshot, HiddenAgent};

fn state_with_hidden_agents(hidden_agents: Vec<HiddenAgent>) -> ClientShellState {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_endpoint_methods(Some(vec![
        "workspace.focus".into(),
        "pane.focus".into(),
        "agent.show".into(),
    ]));
    state.set_shell_snapshot(Box::new(EndpointShellSnapshot {
        projection: snapshot(),
        hidden_agents,
    }));
    state.set_pane_surface(surface());
    state
}

fn sample_hidden_agents() -> Vec<HiddenAgent> {
    vec![
        HiddenAgent {
            pane_id: "w9:p1".into(),
            name: Some("helper".into()),
            agent: Some("pi".into()),
            agent_status: AgentStatus::Working,
            workspace_label: "Bridge · Topic 1".into(),
        },
        HiddenAgent {
            pane_id: "w10:p1".into(),
            name: None,
            agent: Some("claude".into()),
            agent_status: AgentStatus::Blocked,
            workspace_label: "nightly".into(),
        },
    ]
}

#[test]
fn navigator_lists_hidden_agents_section_with_name_or_kind_status_and_workspace_label() {
    let mut state = state_with_hidden_agents(sample_hidden_agents());
    state.open_navigator_overlay();
    let frame = state.compose(120, 30).expect("navigator frame");
    let rows = frame_rows(&frame);
    let popup = state.hits.navigator_popup;

    let visible_ws_row = cell_symbol_position(&frame, popup, "client-shell").1;
    let (heading_col, heading_row) = cell_symbol_position(&frame, popup, "Hidden agents");
    assert!(
        heading_row > visible_ws_row,
        "hidden agents heading should appear after visible workspace rows"
    );

    let helper_row = cell_symbol_position(&frame, popup, "helper").1;
    assert!(helper_row > heading_row);
    let helper_line = &rows[helper_row as usize];
    assert!(
        helper_line.contains("Bridge · Topic 1"),
        "named hidden agent row should show workspace label: {helper_line:?}"
    );
    assert!(
        helper_line.contains("working"),
        "named hidden agent row should show status text: {helper_line:?}"
    );
    assert!(
        helper_line.contains(status_dot(AgentStatus::Working)),
        "named hidden agent row should show status indicator: {helper_line:?}"
    );

    let unnamed_row = cell_symbol_position(&frame, popup, "nightly").1;
    assert!(unnamed_row > helper_row);
    let unnamed_line = &rows[unnamed_row as usize];
    assert!(
        unnamed_line.contains("claude"),
        "unnamed hidden agent row should fall back to agent kind: {unnamed_line:?}"
    );
    assert!(
        unnamed_line.contains("blocked"),
        "unnamed hidden agent row should show status text: {unnamed_line:?}"
    );
    assert!(
        unnamed_line.contains(status_dot(AgentStatus::Blocked)),
        "unnamed hidden agent row should show status indicator: {unnamed_line:?}"
    );

    // Clicking the plain heading must neither dispatch a request nor close the navigator.
    let click_heading = state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: heading_col,
        row: heading_row,
        modifiers: KeyModifiers::empty(),
    })]);
    assert!(click_heading.actions.is_empty());
    assert!(matches!(
        state.overlay,
        Some(ClientShellOverlay::Navigator(_))
    ));
}

#[test]
fn navigator_omits_hidden_agents_section_when_snapshot_has_no_hidden_agents() {
    let mut state = state_with_hidden_agents(Vec::new());
    state.open_navigator_overlay();
    let frame = state.compose(120, 30).expect("navigator frame");
    let text = frame_rows(&frame).join("\n");
    assert!(!text.contains("Hidden agents"));
}

#[test]
fn navigator_omits_hidden_agents_section_when_server_does_not_advertise_agent_show() {
    let mut state = state_with_hidden_agents(sample_hidden_agents());
    state.set_endpoint_methods(Some(vec!["workspace.focus".into(), "pane.focus".into()]));
    state.open_navigator_overlay();
    let frame = state.compose(120, 30).expect("navigator frame");
    let text = frame_rows(&frame).join("\n");
    assert!(!text.contains("Hidden agents"));
    assert!(!text.contains("helper"));
    assert!(!text.contains("Bridge · Topic 1"));
}

#[test]
fn navigator_keyboard_selection_shows_and_focuses_hidden_agent() {
    let mut state = state_with_hidden_agents(sample_hidden_agents());
    state.open_navigator_overlay();

    // Default selection starts on the current visible pane; moving down skips the heading.
    state.handle_input_bytes(b"j");
    state.handle_input_bytes(b"j");
    state.handle_input_bytes(b"k");
    let outcome = state.handle_input_bytes(b"\r");
    assert!(state.overlay.is_none());
    assert!(
        matches!(
            outcome.actions.as_slice(),
            [ClientShellAction::Endpoint { request, .. }]
                if matches!(
                    &request.method,
                    crate::api::schema::Method::AgentShow(params)
                        if params.target == "w9:p1" && params.focus
                )
        ),
        "expected agent.show with focus for w9:p1, got {:?}",
        outcome.actions
    );
}

#[test]
fn navigator_mouse_click_shows_and_focuses_hidden_agent() {
    let mut state = state_with_hidden_agents(sample_hidden_agents());
    state.open_navigator_overlay();
    let frame = state.compose(120, 30).expect("navigator frame");
    let (column, row) = cell_symbol_position(&frame, state.hits.navigator_popup, "nightly");

    let outcome = state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::empty(),
    })]);
    assert!(state.overlay.is_none());
    assert!(
        matches!(
            outcome.actions.as_slice(),
            [ClientShellAction::Endpoint { request, .. }]
                if matches!(
                    &request.method,
                    crate::api::schema::Method::AgentShow(params)
                        if params.target == "w10:p1" && params.focus
                )
        ),
        "expected agent.show with focus for w10:p1, got {:?}",
        outcome.actions
    );
}

#[test]
fn navigator_filters_hidden_agents_by_query_and_status() {
    let mut state = state_with_hidden_agents(sample_hidden_agents());
    state.open_navigator_overlay();

    // Filtering by a status with no hidden matches omits the hidden section.
    if let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_mut() {
        navigator.filter = Some(ClientNavigatorFilter::Idle);
        navigator.selected = None;
    }
    let idle_frame = state.compose(120, 30).expect("idle filtered frame");
    assert!(!frame_rows(&idle_frame).join("\n").contains("Hidden agents"));

    // Searching for a hidden agent workspace label selects that hidden agent directly.
    if let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_mut() {
        navigator.filter = None;
        navigator.query = "nightly".into();
        navigator.selected = None;
    }
    let query_frame = state.compose(120, 30).expect("query filtered frame");
    let query_text = frame_rows(&query_frame).join("\n");
    assert!(query_text.contains("Hidden agents"));
    assert!(query_text.contains("nightly"));
    assert!(!query_text.contains("helper"));

    let outcome = state.handle_input_bytes(b"\r");
    assert!(state.overlay.is_none());
    assert!(
        matches!(
            outcome.actions.as_slice(),
            [ClientShellAction::Endpoint { request, .. }]
                if matches!(
                    &request.method,
                    crate::api::schema::Method::AgentShow(params)
                        if params.target == "w10:p1" && params.focus
                )
        ),
        "expected agent.show with focus for filtered w10:p1, got {:?}",
        outcome.actions
    );
}
