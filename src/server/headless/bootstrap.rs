use super::*;

/// Run the headless server. This is the entry point called from main.rs.
pub fn run_server() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let handoff_import = args.get(2).map(String::as_str) == Some("--handoff-import");
    let process_context = crate::platform::prepare_server_process(handoff_import);
    init_logging();
    match process_context {
        Ok(true) => info!("server using persistent user service context"),
        Ok(false) => {}
        Err(err) => {
            warn!(%err, "could not select persistent user service context; retaining inherited context")
        }
    }
    crate::platform::raise_server_nofile_limit();

    if handoff_import {
        let socket_path = args
            .get(3)
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing handoff socket"))?;
        let token = args
            .get(4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing handoff token"))?;
        return run_handoff_import_server(&socket_path, token);
    }

    let loaded_config = config::Config::load();
    let (api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
    let event_hub = api::EventHub::default();
    let relay = api::relay::Relay::default();
    let should_quit = Arc::new(AtomicBool::new(false));

    // Start the JSON API socket server.
    let _api_server = match api::start_server_with_stop_control(
        api_tx.clone(),
        event_hub.clone(),
        relay.clone(),
        should_quit.clone(),
    ) {
        Ok(server) => server,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
            eprintln!("error: herdr server is already running");
            eprintln!("api socket: {}", api::socket_path().display());
            std::process::exit(1);
        }
        Err(err) => return Err(err),
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(io::Error::other)?;

    let result = rt.block_on(async {
        // Create the App (with AppState, event channels, etc.).
        let mut app = app::App::new(
            &loaded_config.config,
            app::AppPolicy::PRODUCTION,
            config::config_diagnostic_summary(&loaded_config.diagnostics),
            api_rx,
            event_hub,
        );
        // The API server started first, with the relay that the app uses
        // for the notices of calls whose caller is on another machine.
        app.relay = relay;
        seed_startup_workspace_if_empty(&mut app);

        // Create the headless server.
        let mut server = match HeadlessServer::new(
            app,
            &loaded_config.diagnostics,
            Some(api_tx.clone()),
            Some(_api_server),
            should_quit,
        ) {
            Ok(server) => server,
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                eprintln!("error: herdr server is already running");
                eprintln!("client socket: {}", client_socket_path().display());
                std::process::exit(1);
            }
            Err(err) => return Err(err),
        };

        info!(
            api_socket = %api::socket_path().display(),
            client_socket = %client_socket_path().display(),
            "herdr server started"
        );
        print_ready_message(&api::socket_path(), &client_socket_path());
        server.app.run_plugin_startup_hooks();

        server.run().await
    });

    rt.shutdown_timeout(Duration::from_millis(100));
    crate::logging::shutdown("server");
    result
}

fn seed_startup_workspace_if_empty(app: &mut app::App) {
    let Some(cwd) = take_startup_cwd() else {
        return;
    };

    if !app.state.workspaces.is_empty() {
        info!(
            cwd = %cwd.display(),
            "restored session already has workspaces; ignoring startup cwd"
        );
        return;
    }

    match app.create_workspace_with_options(cwd.clone(), true) {
        Ok(_) => {
            info!(cwd = %cwd.display(), "created startup workspace");
        }
        Err(err) => {
            warn!(cwd = %cwd.display(), err = %err, "failed to create startup workspace");
            app.state.mode = app::Mode::Navigate;
        }
    }
}

fn take_startup_cwd() -> Option<PathBuf> {
    let cwd = std::env::var_os(crate::server::autodetect::STARTUP_CWD_ENV_VAR)?;
    std::env::remove_var(crate::server::autodetect::STARTUP_CWD_ENV_VAR);
    (!cwd.is_empty()).then(|| PathBuf::from(cwd))
}

// A cold restore with native resume disabled leaves the session ID on a
// shell. If another pane resumed it, layout order must not let that shell
// reserve the ID before the running Claude is imported. Only discard stale
// copies when exactly one imported foreground process proves ownership.
#[cfg(unix)]
fn retain_live_claude_session(
    snapshot: &mut crate::persist::SessionSnapshot,
    imports: &HashMap<u32, crate::handoff_runtime::ImportedHandoffRuntime>,
) {
    let mut sessions: HashMap<_, Vec<_>> = HashMap::new();
    for (id, pane) in snapshot
        .workspaces
        .iter_mut()
        .flat_map(|ws| &mut ws.tabs)
        .flat_map(|tab| &mut tab.panes)
    {
        let Some(runtime) = imports.get(id) else {
            continue;
        };
        let Some(session) = &pane.agent_session else {
            continue;
        };
        if session.source == "herdr:claude"
            && session.agent == "claude"
            && session.kind == crate::agent_resume::AgentSessionRefKind::Id
        {
            sessions
                .entry(session.value.clone())
                .or_default()
                .push((&runtime.state, &mut pane.agent_session));
        }
    }
    let checks = crate::platform::WriterChecks::default();
    for (session, panes) in sessions {
        if panes.len() < 2 {
            continue;
        }
        let mut owners = panes.iter().filter_map(|(runtime, _)| {
            runtime.terminal_id.as_ref()?;
            let (owner, _, _) =
                crate::platform::owned_transcript(runtime.child_pid, "claude", &session, &checks)
                    .ok()?;
            checks.verify("claude", &session, owner).ok()?;
            Some(runtime.pane_id)
        });
        if let (Some(owner), None) = (owners.next(), owners.next()) {
            for (runtime, saved) in panes {
                if runtime.pane_id != owner {
                    *saved = None;
                }
            }
        }
    }
}

#[cfg(unix)]
fn run_handoff_import_server(socket_path: &Path, token: &str) -> io::Result<()> {
    let loaded_config = config::Config::load();
    let mut received = crate::server::handoff::receive(socket_path, token)?;
    crate::server::handoff::log_import_result(received.manifest.panes.len());

    let (api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
    let event_hub = api::EventHub::default();
    let should_quit = Arc::new(AtomicBool::new(false));

    let mut imports = HashMap::new();
    let mut ids = std::collections::HashSet::new();
    // recv_fds transfers ownership, PTYs first and hook sockets last.
    let hook_fds: Vec<std::os::fd::OwnedFd> = received
        .fds
        .split_off(received.manifest.panes.len())
        .into_iter()
        .map(|fd| unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) })
        .collect();
    for (pane, fd) in received.manifest.panes.into_iter().zip(received.fds) {
        if imports.contains_key(&pane.pane_id)
            || pane
                .terminal_id
                .as_ref()
                .is_some_and(|id| id.as_str().is_empty() || !ids.insert(id.clone()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid or duplicate handoff identity",
            ));
        }
        let pane_id = pane.pane_id;
        imports.insert(
            pane_id,
            crate::handoff_runtime::ImportedHandoffRuntime {
                master_fd: fd,
                state: pane,
            },
        );
    }

    retain_live_claude_session(&mut received.manifest.snapshot, &imports);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(io::Error::other)?;

    let result = rt.block_on(async {
        let app = app::App::new_from_handoff(
            &loaded_config.config,
            config::config_diagnostic_summary(&loaded_config.diagnostics),
            api_rx,
            event_hub.clone(),
            &received.manifest.snapshot,
            &received.manifest.public_pane_aliases,
            std::mem::take(&mut received.manifest.agent_calls),
            &mut imports,
        )?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let app = app.expect_journal(
            received.manifest.journal_id.take(),
            received.manifest.journal_error.take(),
        );
        crate::server::handoff::report_restored(&mut received.stream)?;
        if std::env::var("HERDR_TEST_HANDOFF_IMPORT_FAIL").as_deref() == Ok("after_restored") {
            return Err(io::Error::other(
                "test handoff import failure after restored",
            ));
        }
        wait_for_old_public_sockets_to_close(Duration::from_secs(5))?;

        let api_server = api::start_server_with_stop_control(
            api_tx.clone(),
            event_hub.clone(),
            app.relay.clone(),
            should_quit.clone(),
        )?;
        let mut server = HeadlessServer::new(
            app,
            &loaded_config.diagnostics,
            Some(api_tx.clone()),
            Some(api_server),
            should_quit,
        )?;
        // Carried across before any client attaches, so the first title sent is
        // the override rather than the configured one it replaced.
        server.api_window_title = received.manifest.api_window_title.take();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(batch) = received.manifest.hook_reports.take() {
            server.app.import_hook_reports(batch)?;
        }
        for (r, fd) in received.manifest.requests.into_iter().zip(hook_fds) {
            server.app.import_hook(r, fd)?;
        }
        crate::server::handoff::report_ready(&mut received.stream)?;
        crate::server::handoff::wait_committed(&mut received.stream)?;
        server.app.assume_handoff_ownership();
        server.app.unpause_handoff_readers();
        server.pending_handoff_repaint_nudge = true;
        if let Err(err) = crate::server::handoff::report_owned(&mut received.stream) {
            warn!(err = %err, "failed to report handoff ownership; continuing as owner");
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if received.manifest.journal_release_notice {
            server.app.receive_journal_release(received.stream);
        }
        info!("handoff import server started");
        print_ready_message(&api::socket_path(), &client_socket_path());
        server.app.run_plugin_startup_hooks();
        server.run().await
    });

    rt.shutdown_timeout(Duration::from_millis(100));
    crate::logging::shutdown("server");
    result
}

#[cfg(not(unix))]
fn run_handoff_import_server(_socket_path: &Path, _token: &str) -> io::Result<()> {
    Err(io::Error::other("live handoff is only supported on Unix"))
}

fn print_ready_message(api_socket: &Path, client_socket: &Path) {
    eprintln!("herdr server running; you can use any herdr CLI command in another terminal.");
    eprintln!("api socket: {}", api_socket.display());
    eprintln!("client socket: {}", client_socket.display());
    eprintln!(
        "logs: {}",
        crate::session::data_dir()
            .join("herdr-server.log")
            .display()
    );
    eprintln!("did you mean to open the Herdr TUI? run `herdr`; you do not need `herdr server`.");
}

/// Initialize logging for the server process.
fn init_logging() {
    crate::logging::init_file_logging("herdr-server.log");
}
