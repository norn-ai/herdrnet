use super::*;

fn api_message(
    id: &str,
    method: api::schema::Method,
    stream_active: Option<Arc<AtomicBool>>,
) -> (api::ApiRequestMessage, std::sync::mpsc::Receiver<String>) {
    let (respond_to, response_rx) = std::sync::mpsc::channel();
    (
        api::ApiRequestMessage {
            request: api::schema::Request {
                id: id.into(),
                method,
            },
            respond_to,
            response_write_complete: None,
            stream_active,
        },
        response_rx,
    )
}

#[tokio::test]
async fn a_reported_agent_request_is_answered_on_the_hook_channel() {
    let mut server = test_headless_server();
    server.app.state.workspaces = vec![crate::workspace::Workspace::test_new("agent")];
    server.app.state.ensure_test_terminals();
    let pane_id = server.app.state.workspaces[0].tabs[0].root_pane;
    let terminal_id = server.app.state.workspaces[0].panes[&pane_id]
        .attached_terminal_id
        .clone();
    server
        .app
        .state
        .terminals
        .get_mut(&terminal_id)
        .unwrap()
        .set_detected_state(
            Some(crate::detect::Agent::Claude),
            crate::detect::AgentState::Working,
        );
    let public_pane_id = server.app.public_pane_id(0, pane_id).unwrap();
    let (remote_answers, remote_answers_rx) = api_message(
        "remote-answers",
        api::schema::Method::PaneSetRemoteAnswers(api::schema::PaneSetRemoteAnswersParams {
            pane_id: public_pane_id.clone(),
            enabled: true,
        }),
        None,
    );
    server.handle_api_request_with_shutdown_check(remote_answers);
    let enabled: serde_json::Value = serde_json::from_str(
        &remote_answers_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        enabled["result"]["pane"]["remote_answers"], true,
        "{enabled}"
    );

    let waiting = Arc::new(AtomicBool::new(true));
    let (report, hook_rx) = api_message(
        "hook",
        api::schema::Method::PaneReportAgentRequest(api::schema::PaneReportAgentRequestParams {
            pane_id: public_pane_id.clone(),
            source: "herdr:claude".into(),
            agent: "claude".into(),
            agent_session_id: None,
            request: api::schema::AgentRequestContent {
                kind: api::schema::AgentRequestKind::Permission,
                tool_name: "Bash".into(),
                description: None,
                input_preview: "ls".into(),
                decisions: vec![api::schema::AgentRequestDecision::Allow],
                questions: Vec::new(),
            },
            timeout_ms: None,
        }),
        Some(Arc::clone(&waiting)),
    );
    assert!(!server.handle_api_request_with_shutdown_check(report));
    assert!(hook_rx.try_recv().is_err(), "the hook waits for an answer");

    let (runtime, mut bytes) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
    server
        .app
        .terminal_runtimes
        .insert(terminal_id.clone(), runtime);
    use serde_json::json;
    for (op, params) in [
        (
            "agent.prompt",
            json!({"target":public_pane_id,"text":"never"}),
        ),
        (
            "agent.send_keys",
            json!({"target":public_pane_id,"keys":["esc"]}),
        ),
        (
            "agent.answer",
            json!({"target":public_pane_id,"request_id":1,"decision":"allow"}),
        ),
        (
            "pane.set_remote_answers",
            json!({"pane_id":public_pane_id,"enabled":true}),
        ),
        (
            "pane.set_remote_answers",
            json!({"pane_id":public_pane_id,"enabled":false}),
        ),
        ("pane.close", json!({"pane_id":public_pane_id})),
    ] {
        let control = |id: &str| {
            serde_json::from_value(json!({"terminal_id":id,"operation":op,"params":params}))
                .unwrap()
        };
        assert!(server
            .app
            .checked_control(control(&terminal_id.to_string()))
            .is_some());
        let (msg, rx) = api_message(
            "guard",
            api::schema::Method::AgentControl(control("superseded")),
            None,
        );
        server.handle_api_request_with_shutdown_check(msg);
        let value: serde_json::Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(1)).unwrap()).unwrap();
        assert_eq!(value["error"]["code"], "instance_mismatch", "{op}");
        assert!(hook_rx.try_recv().is_err());
        assert!(bytes.try_recv().is_err());
        assert_eq!(
            server.app.state.terminal_id_for_pane(0, pane_id).as_ref(),
            Some(&terminal_id)
        );
    }

    let (answer, answer_rx) = api_message(
        "answer",
        api::schema::Method::AgentAnswer(api::schema::AgentAnswerParams {
            target: public_pane_id,
            request_id: 1,
            answer: api::schema::AgentRequestAnswer {
                decision: Some(api::schema::AgentRequestDecision::Allow),
                message: None,
                answers: None,
            },
        }),
        None,
    );
    server.handle_api_request_with_shutdown_check(answer);

    let answered: serde_json::Value =
        serde_json::from_str(&answer_rx.recv_timeout(Duration::from_secs(1)).unwrap()).unwrap();
    assert_eq!(answered["result"]["type"], "agent_info", "{answered}");
    let hook: serde_json::Value =
        serde_json::from_str(&hook_rx.recv_timeout(Duration::from_secs(1)).unwrap()).unwrap();
    assert_eq!(
        hook,
        serde_json::json!({
            "id": "hook",
            "result": {"type": "agent_request_answered", "request_id": 1, "decision": "allow"},
        })
    );
    shutdown_test_runtimes(&mut server);
}
