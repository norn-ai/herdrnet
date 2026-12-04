use super::*;
use crate::workspace::Workspace;

fn request(
    server: &mut HeadlessServer,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let (respond_to, response) = std::sync::mpsc::channel();
    server.handle_api_request_with_shutdown_check(api::ApiRequestMessage {
        request: serde_json::from_value(serde_json::json!({
            "id": "hidden-workspaces",
            "method": method,
            "params": params,
        }))
        .unwrap(),
        respond_to,
        response_write_complete: None,
        stream_active: None,
    });
    let response: serde_json::Value = serde_json::from_str(&response.recv().unwrap()).unwrap();
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

fn name_agent(server: &mut HeadlessServer, index: usize, pane: crate::layout::PaneId) {
    let terminal_id = server.app.state.workspaces[index]
        .terminal_id(pane)
        .unwrap();
    let terminal = server.app.state.terminals.get_mut(terminal_id).unwrap();
    terminal.agent_name = Some("helper".into());
    terminal.set_detected_state(
        Some(crate::detect::Agent::Pi),
        crate::detect::AgentState::Idle,
    );
    terminal.last_agent_state_change_seq = Some(3);
    terminal.last_agent_completion_seq = Some(3);
}

#[test]
fn hide_moves_only_the_target_and_projects_hidden_metadata_in_json() {
    let hub = api::EventHub::default();
    let mut server = test_headless_server_with_event_hub(hub.clone());
    let mut shared = Workspace::test_adversarial_identity_state();
    let other = shared.tabs[0].root_pane;
    let target = shared.test_split(ratatui::layout::Direction::Horizontal);
    server.app.state.workspaces = vec![shared, Workspace::test_new("second")];
    server.app.state.active = Some(0);
    server.app.state.ensure_test_terminals();
    name_agent(&mut server, 0, target);
    let original_id = server.app.public_workspace_id(0);
    let terminal_id = server.app.state.workspaces[0]
        .terminal_id(target)
        .unwrap()
        .clone();
    let others = server.app.state.workspaces[0].public_pane_numbers.len() - 1;

    let result = request(
        &mut server,
        "agent.hide",
        serde_json::json!({"target": "helper"}),
    );
    let hidden_id = server.app.public_workspace_id(2);
    let pane_id = result["agent"]["pane_id"].as_str().unwrap();
    assert_eq!(result["agent"]["hidden"], true);
    assert_eq!(result["agent"]["workspace_id"], hidden_id);
    assert_eq!(
        server.app.state.workspaces[2].terminal_id(target),
        Some(&terminal_id)
    );
    assert_eq!(
        server.app.state.workspaces[0].public_pane_numbers.len(),
        others
    );
    assert!(server.app.state.workspaces[0].pane_state(other).is_some());
    assert_eq!(server.app.public_workspace_id(0), original_id);
    assert!(hub.events_after(0).iter().any(|(_, event)| matches!(
        &event.data,
        api::schema::EventData::WorkspaceCreated { workspace }
            if workspace.hidden && workspace.workspace_id == hidden_id
    )));

    let (snapshot, completions) =
        crate::server::client_shell::snapshot_with_completions(&server.app, "boot", 1, None, None);
    let projected = &snapshot.projection;
    assert_eq!(
        projected
            .workspaces
            .iter()
            .map(|ws| ws.number)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(projected
        .workspaces
        .iter()
        .all(|ws| ws.workspace_id != hidden_id));
    assert!(projected
        .tabs
        .iter()
        .all(|tab| tab.workspace_id != hidden_id));
    assert!(projected
        .panes
        .iter()
        .all(|pane| pane.workspace_id != hidden_id));
    assert!(projected
        .agents
        .iter()
        .all(|agent| agent.workspace_id != hidden_id));
    assert!(!projected.agent_order.iter().any(|id| id == pane_id));
    assert!(!completions.completions.contains_key(pane_id));
    let [agent] = snapshot.hidden_agents.as_slice() else {
        panic!("expected one hidden agent");
    };
    assert_eq!(agent.pane_id, pane_id);
    assert_eq!(agent.name.as_deref(), Some("helper"));
    assert_eq!(agent.agent.as_deref(), Some("pi"));
    assert_eq!(agent.workspace_label, "helper");

    let result = request(&mut server, "session.snapshot", serde_json::json!({}));
    for collection in ["workspaces", "tabs", "panes", "agents"] {
        let hidden = result["snapshot"][collection]
            .as_array()
            .unwrap()
            .iter()
            .find(|resource| resource["workspace_id"] == hidden_id)
            .unwrap();
        assert_eq!(hidden["hidden"], true, "{collection}");
    }

    server.app.state.workspaces[2]
        .pane_state_mut(target)
        .unwrap()
        .seen = false;
    request(
        &mut server,
        "agent.show",
        serde_json::json!({"target": pane_id, "focus": false}),
    );
    assert!(
        !server.app.state.workspaces[2]
            .pane_state(target)
            .unwrap()
            .seen
    );
    assert_eq!(server.app.state.active, Some(0));

    let shown = request(
        &mut server,
        "agent.show",
        serde_json::json!({"target": pane_id}),
    );
    assert!(
        server.app.state.workspaces[2]
            .pane_state(target)
            .unwrap()
            .seen
    );
    assert_eq!(shown["agent"]["focused"], true);
    assert_eq!(server.app.state.active, Some(2));
    server.app.state.assert_invariants_for_test();
}

#[test]
fn hiding_a_client_workspace_chooses_the_nearest_visible_workspace() {
    let mut server = test_headless_server();
    server.app.state.workspaces = ["A", "B", "C", "D"].map(Workspace::test_new).into();
    server.app.state.ensure_test_terminals();
    server.app.state.active = Some(3);
    server.app.state.selected = 3;
    let pane = server.app.state.workspaces[1].tabs[0].root_pane;
    name_agent(&mut server, 1, pane);
    let hidden_id = server.app.public_workspace_id(1);
    let expected = server.app.public_workspace_id(2);
    let mut client = ClientConnection::new(
        (80, 24),
        Default::default(),
        1,
        RenderEncoding::SemanticFrame,
        None,
    );
    let mut location = crate::server::clients::ClientShellLocation::default();
    location.focus_workspace(hidden_id.clone());
    client.shell_location = Some(location);
    server.clients.insert(1, client);

    request(
        &mut server,
        "agent.hide",
        serde_json::json!({"target": "helper"}),
    );

    assert_eq!(
        server.clients[&1]
            .shell_location
            .as_ref()
            .unwrap()
            .focused_workspace_id
            .as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(server.app.public_workspace_id(3), hidden_id);
    assert_eq!(server.app.state.active, Some(2));
    server.app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn all_hidden_session_gets_a_visible_default_workspace() {
    let mut server = test_headless_server();
    server.app.state.workspaces = vec![Workspace::test_new("hidden")];
    server.app.state.ensure_test_terminals();
    server.app.state.set_workspace_hidden(0, true);
    let hidden_id = server.app.public_workspace_id(0);

    assert!(server.app.ensure_default_workspace());

    assert_eq!(server.app.state.visible_workspace_count(), 1);
    assert_eq!(server.app.state.active, Some(0));
    assert_eq!(server.app.public_workspace_id(1), hidden_id);
    assert!(server.app.state.workspaces[1].hidden);
    server.app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn explicit_focus_reveals_a_hidden_workspace_at_its_new_index() {
    for method in [
        "workspace.focus",
        "tab.focus",
        "pane.focus",
        "agent.focus",
        "tab.create",
    ] {
        let mut server = test_headless_server();
        server.app.state.workspaces = ["visible", "another hidden", "target"]
            .map(Workspace::test_new)
            .into();
        server.app.state.ensure_test_terminals();
        server.app.state.active = Some(0);
        server.app.state.set_workspace_hidden(1, true);
        server.app.state.set_workspace_hidden(1, true);
        let pane = server.app.state.workspaces[2].tabs[0].root_pane;
        name_agent(&mut server, 2, pane);
        let workspace_id = server.app.public_workspace_id(2);
        let params = match method {
            "workspace.focus" => serde_json::json!({"workspace_id": workspace_id}),
            "tab.focus" => serde_json::json!({"tab_id": server.app.public_tab_id(2,0).unwrap()}),
            "pane.focus" => {
                serde_json::json!({"pane_id": server.app.public_pane_id(2,pane).unwrap()})
            }
            "agent.focus" => serde_json::json!({"target": "helper"}),
            "tab.create" => serde_json::json!({"workspace_id": workspace_id, "focus": true}),
            _ => unreachable!(),
        };
        let result = request(&mut server, method, params);
        assert_eq!(server.app.state.active, Some(1), "{method}: {result}");
        assert_eq!(server.app.public_workspace_id(1), workspace_id, "{method}");
        assert_eq!(server.app.state.visible_workspace_count(), 2);
        server.app.state.assert_invariants_for_test();
    }
}

#[test]
fn showing_an_agent_counts_as_activity_on_its_pane() {
    crate::wall_clock::set_for_test(1_000);
    let mut server = test_headless_server_with_event_hub(api::EventHub::default());
    let mut shared = Workspace::test_new("shared");
    let target = shared.test_split(ratatui::layout::Direction::Horizontal);
    server.app.state.workspaces = vec![shared];
    server.app.state.active = Some(0);
    server.app.state.ensure_test_terminals();
    name_agent(&mut server, 0, target);
    request(
        &mut server,
        "agent.hide",
        serde_json::json!({"target": "helper"}),
    );

    crate::wall_clock::set_for_test(90_000);
    request(
        &mut server,
        "agent.show",
        serde_json::json!({"target": "helper", "focus": false}),
    );

    let (_, pane) = server.app.find_pane(target).unwrap();
    assert_eq!(pane.last_activity_ms, 90_000);
}
