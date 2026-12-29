#![cfg(unix)]

pub mod support;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use support::{
    cleanup_test_base, client_shell_handshake, register_runtime_dir, register_spawned_herdr_pid,
    send_client_shell_shift_enter, unregister_spawned_herdr_pid, wait_for_client_shell_bootstrap,
    wait_for_message_variant, wait_for_socket, SERVER_MESSAGE_ENDPOINT_CONTROL,
    SERVER_MESSAGE_SERVER_SHUTDOWN,
};

struct SpawnedHerdr {
    _master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

struct RequestError {
    retryable: bool,
    message: String,
}

impl Drop for SpawnedHerdr {
    fn drop(&mut self) {
        let pid = self.child.process_id();
        let _ = self.child.kill();
        unregister_spawned_herdr_pid(pid);
    }
}

fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unique_test_dir() -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(format!("/tmp/hlh-{}-{n}", std::process::id()))
}

fn spawn_server(config_home: &Path, runtime_dir: &Path, api_socket: &Path) -> SpawnedHerdr {
    spawn_server_with_env(config_home, runtime_dir, api_socket, &[])
}

fn spawn_server_with_env(
    config_home: &Path,
    runtime_dir: &Path,
    api_socket: &Path,
    extra_env: &[(&str, &str)],
) -> SpawnedHerdr {
    spawn_server_binary(
        Path::new(env!("CARGO_BIN_EXE_herdr")),
        config_home,
        runtime_dir,
        api_socket,
        extra_env,
    )
}

fn spawn_server_binary(
    binary: &Path,
    config_home: &Path,
    runtime_dir: &Path,
    api_socket: &Path,
    extra_env: &[(&str, &str)],
) -> SpawnedHerdr {
    fs::create_dir_all(config_home.join("herdr")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    if !config_home.join("herdr/config.toml").exists() {
        fs::write(
            config_home.join("herdr/config.toml"),
            "onboarding = false\n",
        )
        .unwrap();
    }

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(binary);
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env_remove("HERDR_SESSION");
    cmd.env("HERDR_SOCKET_PATH", api_socket);
    cmd.env(
        "HERDR_CLIENT_SOCKET_PATH",
        runtime_dir.join("herdr-client.sock"),
    );
    cmd.env("SHELL", "/bin/sh");
    for (key, value) in extra_env {
        cmd.env(key, value);
    }

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_herdr_pid(child.process_id());
    SpawnedHerdr {
        _master: pair.master,
        child,
    }
}

fn spawn_named_session_server(
    config_home: &Path,
    runtime_dir: &Path,
    session_name: &str,
) -> SpawnedHerdr {
    fs::create_dir_all(config_home.join("herdr-dev")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("herdr-dev/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_herdr"));
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env("HERDR_SESSION", session_name);
    cmd.env_remove("HERDR_SOCKET_PATH");
    cmd.env_remove("HERDR_CLIENT_SOCKET_PATH");
    cmd.env("SHELL", "/bin/sh");

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_herdr_pid(child.process_id());
    SpawnedHerdr {
        _master: pair.master,
        child,
    }
}

fn spawn_default_session_server(config_home: &Path, runtime_dir: &Path) -> SpawnedHerdr {
    fs::create_dir_all(config_home.join("herdr-dev")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("herdr-dev/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_herdr"));
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env("XDG_STATE_HOME", runtime_dir.join("state"));
    cmd.env_remove("HERDR_SESSION");
    cmd.env_remove("HERDR_SOCKET_PATH");
    cmd.env_remove("HERDR_CLIENT_SOCKET_PATH");
    cmd.env("SHELL", "/bin/sh");

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_herdr_pid(child.process_id());
    SpawnedHerdr {
        _master: pair.master,
        child,
    }
}

fn spawn_server_with_args_and_socket_env(
    config_home: &Path,
    runtime_dir: &Path,
    session_name: Option<&str>,
    api_socket_env: Option<&Path>,
    client_socket_env: Option<&Path>,
) -> SpawnedHerdr {
    fs::create_dir_all(config_home.join("herdr-dev")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("herdr-dev/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_herdr"));
    if let Some(session_name) = session_name {
        cmd.arg("--session");
        cmd.arg(session_name);
    }
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env_remove("HERDR_SESSION");
    if let Some(api_socket_env) = api_socket_env {
        cmd.env("HERDR_SOCKET_PATH", api_socket_env);
    } else {
        cmd.env_remove("HERDR_SOCKET_PATH");
    }
    if let Some(client_socket_env) = client_socket_env {
        cmd.env("HERDR_CLIENT_SOCKET_PATH", client_socket_env);
    } else {
        cmd.env_remove("HERDR_CLIENT_SOCKET_PATH");
    }
    cmd.env("SHELL", "/bin/sh");

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_herdr_pid(child.process_id());
    SpawnedHerdr {
        _master: pair.master,
        child,
    }
}

fn try_request(
    socket_path: &Path,
    request: &serde_json::Value,
    deadline: Option<Instant>,
) -> Result<serde_json::Value, RequestError> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| RequestError {
        retryable: true,
        message: format!("connect {}: {err}", socket_path.display()),
    })?;
    if let Some(end) = deadline {
        stream
            .set_write_timeout(Some(end.saturating_duration_since(Instant::now())))
            .unwrap();
    }
    let request_text = request.to_string();
    stream
        .write_all(request_text.as_bytes())
        .map_err(|err| RequestError {
            retryable: true,
            message: format!("write request to {}: {err}", socket_path.display()),
        })?;
    stream.write_all(b"\n").map_err(|err| RequestError {
        retryable: true,
        message: format!("write newline to {}: {err}", socket_path.display()),
    })?;
    stream.flush().map_err(|err| RequestError {
        retryable: true,
        message: format!("flush request to {}: {err}", socket_path.display()),
    })?;
    if let Some(end) = deadline {
        stream
            .set_read_timeout(Some(end.saturating_duration_since(Instant::now())))
            .unwrap();
    }
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|err| RequestError {
            retryable: true,
            message: format!("read response from {}: {err}", socket_path.display()),
        })?;
    if line.is_empty() {
        return Err(RequestError {
            retryable: true,
            message: format!(
                "empty response from {} for request {request_text}",
                socket_path.display()
            ),
        });
    }
    serde_json::from_str(&line).map_err(|err| RequestError {
        retryable: false,
        message: format!(
            "parse response from {} for request {request_text}: {err}; response was {line:?}",
            socket_path.display()
        ),
    })
}

fn request(socket_path: &Path, request: serde_json::Value) -> serde_json::Value {
    try_request(socket_path, &request, None).unwrap_or_else(|err| panic!("{}", err.message))
}

#[cfg(target_os = "linux")]
fn journal_reply(
    method: &str,
    deadline: Instant,
    mut send: impl FnMut() -> serde_json::Value,
) -> serde_json::Value {
    loop {
        let response = send();
        // The replacement can serve ping before the predecessor releases the
        // journal. Only replay explicit retry replies, never a lost response.
        let retry = response["error"]["message"] == "retry"
            || (method == "agent.events.info"
                && response["result"]["info"]["journal"]["error"] == "journal_busy");
        if !retry {
            assert!(response.get("result").is_some(), "{method} {response}");
            return response["result"].clone();
        }
        thread::sleep(
            Duration::from_millis(25).min(deadline.saturating_duration_since(Instant::now())),
        );
        assert!(
            Instant::now() < deadline,
            "{method} retry deadline exceeded: {response}"
        );
    }
}

#[cfg(target_os = "linux")]
fn call_ok(api: &Path, method: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({"id":"test","method":method,"params":params});
    if method == "agent.events" || method.starts_with("agent.events.") {
        let deadline = Instant::now() + Duration::from_secs(10);
        return journal_reply(method, deadline, || {
            try_request(api, &body, Some(deadline)).unwrap_or_else(|err| panic!("{}", err.message))
        });
    }
    let response = request(api, body);
    assert!(response.get("result").is_some(), "{method} {response}");
    response["result"].clone()
}

#[cfg(target_os = "linux")]
#[test]
fn journal_requests_retry_only_transient_replies() {
    use serde_json::json;
    let mut replies = [
        json!({"error":{"code":"writer_busy","message":"retry"}}),
        json!({"error":{"code":"journal_busy","message":"retry"}}),
        json!({"result":{"stream":{"last_seq":2}}}),
    ]
    .into_iter();
    let result = journal_reply(
        "agent.events",
        Instant::now() + Duration::from_secs(5),
        || replies.next().unwrap(),
    );
    assert_eq!(result["stream"]["last_seq"], 2);

    let mut replies = [
        json!({"result":{"info":{"journal":{"error":"journal_busy"}}}}),
        json!({"result":{"info":{"journal":{"journal_id":"fixture"}}}}),
    ]
    .into_iter();
    let state = journal_reply(
        "agent.events.info",
        Instant::now() + Duration::from_secs(5),
        || replies.next().unwrap(),
    );
    assert_eq!(state["info"]["journal"]["journal_id"], "fixture");
}

#[cfg(target_os = "linux")]
#[test]
#[should_panic(expected = "writer_lock_stalled")]
fn journal_requests_do_not_retry_stalled_writers() {
    let mut once =
        Some(serde_json::json!({"error":{"code":"writer_lock_stalled","message":"unavailable"}}));
    journal_reply(
        "agent.events",
        Instant::now() + Duration::from_secs(5),
        || once.take().unwrap(),
    );
}

#[cfg(target_os = "linux")]
#[test]
#[should_panic(expected = "retry deadline exceeded")]
fn journal_retries_share_one_deadline() {
    let mut once = Some(serde_json::json!({"error":{"code":"writer_busy","message":"retry"}}));
    journal_reply("agent.events", Instant::now(), || once.take().unwrap());
}

fn assert_ok(response: serde_json::Value) {
    assert!(
        response.get("result").is_some(),
        "api request failed: {response}"
    );
}

fn wait_for_api(socket_path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last_error = String::new();
    while Instant::now() < deadline {
        match try_request(
            socket_path,
            &serde_json::json!({"id":"test:ping","method":"ping","params":{}}),
            Some(deadline),
        ) {
            Ok(response) if response.get("result").is_some() => return,
            Ok(response) => panic!("api ping returned non-success response: {response}"),
            Err(err) if !err.retryable => panic!("{}", err.message),
            Err(err) => {
                last_error = err.message;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "api did not become ready at {}; last error: {last_error}",
        socket_path.display()
    );
}

fn write_plugin_manifest(root: &Path, plugin_id: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("herdr-plugin.toml"),
        format!(
            r#"id = "{plugin_id}"
name = "Live handoff test"
version = "0.1.0"
min_herdr_version = "0.6.10"
platforms = ["linux", "macos", "windows"]
"#
        ),
    )
    .unwrap();
}

fn link_plugin(socket_path: &Path, root: &Path) {
    assert_ok(request(
        socket_path,
        serde_json::json!({
            "id": "test:plugin:link",
            "method": "plugin.link",
            "params": {"path": root, "enabled": true}
        }),
    ));
}

fn listed_plugin_ids(socket_path: &Path) -> Vec<String> {
    let response = request(
        socket_path,
        serde_json::json!({"id":"test:plugin:list","method":"plugin.list","params":{}}),
    );
    assert_ok(response.clone());
    response["result"]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plugin| plugin["plugin_id"].as_str().unwrap().to_string())
        .collect()
}

fn saved_plugin_ids(registry_path: &Path) -> Vec<String> {
    let mut ids =
        serde_json::from_str::<Vec<serde_json::Value>>(&fs::read_to_string(registry_path).unwrap())
            .unwrap()
            .into_iter()
            .map(|plugin| plugin["plugin_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
    ids.sort();
    ids
}

fn wait_for_output(socket_path: &Path, pane_id: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last_text = String::new();
    let mut last_response = serde_json::Value::Null;
    while Instant::now() < deadline {
        let response = request(
            socket_path,
            serde_json::json!({
                "id": "test:pane:read",
                "method": "pane.read",
                "params": {
                    "pane_id": pane_id,
                    "source": "visible",
                    "lines": 20,
                    "format": "text",
                    "strip_ansi": true
                }
            }),
        );
        last_response = response.clone();
        let text = response["result"]["read"]["text"]
            .as_str()
            .unwrap_or_default();
        last_text = text.to_string();
        if text.contains(needle) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "pane output did not contain {needle:?}; last text was {last_text:?}; last response was {last_response}"
    );
}

fn wait_for_file_contains(path: &Path, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last_text = String::new();
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path) {
            last_text = text;
            if last_text.contains(needle) {
                return last_text;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "{} did not contain {needle:?}; last text was {last_text:?}",
        path.display()
    );
}

#[cfg(target_os = "linux")]
fn server_ptmx_fd_count(pid: u32) -> usize {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        // ptmx master node: /dev/ptmx or /dev/pts/ptmx (devpts); slaves /dev/pts/<N> excluded.
        .filter(|target| target == Path::new("/dev/ptmx") || target == Path::new("/dev/pts/ptmx"))
        .count()
}

#[cfg(target_os = "macos")]
fn server_ptmx_fd_count(pid: u32) -> usize {
    let Ok(output) = std::process::Command::new("lsof")
        .args(["-nP", "-p", &pid.to_string()])
        .output()
    else {
        return 0;
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("/dev/ptmx"))
        .count()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_server_ptmx_fd_count(pid: u32, expected: usize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last_count = 0;
    while Instant::now() < deadline {
        last_count = server_ptmx_fd_count(pid);
        if last_count == expected {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("server pid {pid} had {last_count} ptmx master fds; expected {expected}");
}

#[cfg(target_os = "linux")]
fn wait_for_replacement_server_pid(runtime_dir: &Path, old_pid: u32, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    let mut last_pids = Vec::new();
    while Instant::now() < deadline {
        last_pids = support::herdr_server_pids_for_runtime_dir(runtime_dir).unwrap_or_default();
        if let Some(pid) = last_pids.iter().copied().find(|pid| *pid != old_pid) {
            return pid;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "replacement server for {} did not appear; last pids: {:?}",
        runtime_dir.display(),
        last_pids
    );
}

#[cfg(target_os = "macos")]
fn wait_for_replacement_server_pid(_runtime_dir: &Path, old_pid: u32, timeout: Duration) -> u32 {
    let handoff_socket_pattern = format!("herdr-handoff-{old_pid}.sock");
    let deadline = Instant::now() + timeout;
    let mut last_stdout = String::new();
    while Instant::now() < deadline {
        if let Ok(output) = std::process::Command::new("pgrep")
            .args(["-af", &handoff_socket_pattern])
            .output()
        {
            last_stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            for line in last_stdout.lines() {
                let Some(pid_text) = line.split_whitespace().next() else {
                    continue;
                };
                let Ok(pid) = pid_text.parse::<u32>() else {
                    continue;
                };
                if pid != old_pid {
                    return pid;
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "replacement server for {} did not appear; last pgrep output: {}",
        _runtime_dir.display(),
        last_stdout
    );
}

fn unused_local_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for_http_contains(port: u16, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last_response = String::new();
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ =
                stream.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            last_response = response;
            if last_response.contains(needle) {
                return last_response;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "http server on port {port} did not return {needle:?}; last response was {last_response:?}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn live_server_holds_one_pty_master_fd_per_pane() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let server_pid = spawned
        .child
        .process_id()
        .expect("test server should expose pid");
    wait_for_server_ptmx_fd_count(server_pid, 0, Duration::from_secs(5));

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_server_ptmx_fd_count(server_pid, 1, Duration::from_secs(5));

    let second = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split-second",
            "method": "pane.split",
            "params": {
                "target_pane_id": pane_id,
                "direction": "right",
                "focus": true
            }
        }),
    );
    assert_ok(second.clone());
    let second_pane_id = second["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_server_ptmx_fd_count(server_pid, 2, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split-third",
            "method": "pane.split",
            "params": {
                "target_pane_id": second_pane_id,
                "direction": "down",
                "focus": true
            }
        }),
    ));
    wait_for_server_ptmx_fd_count(server_pid, 3, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    let replacement_pid =
        wait_for_replacement_server_pid(&runtime_dir, server_pid, Duration::from_secs(10));
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_server_ptmx_fd_count(replacement_pid, 3, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_unknown_pane_exit_preserves_session_on_shutdown() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .expect("root pane id")
        .to_string();
    let old_pid = spawned.child.process_id().expect("old server pid");

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    let replacement_pid =
        wait_for_replacement_server_pid(&runtime_dir, old_pid, Duration::from_secs(10));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    let process_info = request(
        &api_socket,
        serde_json::json!({
            "id": "test:process-info",
            "method": "pane.process_info",
            "params": {"pane_id": pane_id}
        }),
    );
    let shell_pid = process_info["result"]["process_info"]["shell_pid"]
        .as_u64()
        .expect("shell pid") as libc::pid_t;
    assert_eq!(unsafe { libc::kill(shell_pid, libc::SIGHUP) }, 0);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let panes = request(
            &api_socket,
            serde_json::json!({"id":"test:panes","method":"pane.list","params":{}}),
        );
        if panes["result"]["panes"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            break;
        }
        assert!(Instant::now() < deadline, "handoff pane was not removed");
        thread::sleep(Duration::from_millis(20));
    }

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while Path::new(&format!("/proc/{replacement_pid}")).exists() {
        assert!(Instant::now() < deadline, "replacement server did not stop");
        thread::sleep(Duration::from_millis(20));
    }

    let session: serde_json::Value = serde_json::from_slice(
        &fs::read(config_home.join("herdr-dev/session.json")).expect("saved session"),
    )
    .expect("valid session json");
    assert_eq!(session["workspaces"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        session["workspaces"][0]["tabs"][0]["panes"]
            .as_object()
            .map(serde_json::Map::len),
        Some(1)
    );

    cleanup_test_base(&base);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn live_handoff_carries_more_panes_than_one_scm_rights_message() {
    const PANES: usize = 70;

    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let server_pid = spawned
        .child
        .process_id()
        .expect("test server should expose pid");

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let workspace_id = created["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();

    // One pane per tab keeps the layout shallow, so this exercises the fd
    // transfer rather than the depth of a single split tree.
    for index in 1..PANES {
        assert_ok(request(
            &api_socket,
            serde_json::json!({
                "id": format!("test:tab:create-{index}"),
                "method": "tab.create",
                "params": {"workspace_id": workspace_id, "focus": false}
            }),
        ));
    }
    wait_for_server_ptmx_fd_count(server_pid, PANES, Duration::from_secs(60));

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    let replacement_pid =
        wait_for_replacement_server_pid(&runtime_dir, server_pid, Duration::from_secs(30));
    wait_for_api(&api_socket, Duration::from_secs(30));
    wait_for_server_ptmx_fd_count(replacement_pid, PANES, Duration::from_secs(30));

    let panes = request(
        &api_socket,
        serde_json::json!({"id":"test:pane:list","method":"pane.list","params":{}}),
    );
    assert_eq!(
        panes["result"]["panes"].as_array().map(Vec::len),
        Some(PANES),
        "replacement server should report every pane after handoff"
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_named_session_socket_paths() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let session_dir = config_home.join("herdr-dev/sessions/work");
    let api_socket = session_dir.join("herdr.sock");
    let client_socket = session_dir.join("herdr-client.sock");

    let spawned = spawn_named_session_server(&config_home, &runtime_dir, "work");
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));
    assert!(
        !config_home.join("herdr-dev/herdr.sock").exists(),
        "named handoff unexpectedly bound the default session API socket"
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_ignores_leaked_default_socket_env_for_named_session() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let default_session_dir = config_home.join("herdr-dev");
    let default_api_socket = default_session_dir.join("herdr.sock");
    let default_client_socket = default_session_dir.join("herdr-client.sock");
    let work_session_dir = config_home.join("herdr-dev/sessions/work");
    let work_api_socket = work_session_dir.join("herdr.sock");
    let work_client_socket = work_session_dir.join("herdr-client.sock");

    let default_spawned = spawn_default_session_server(&config_home, &runtime_dir);
    wait_for_socket(&default_api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let work_spawned = spawn_server_with_args_and_socket_env(
        &config_home,
        &runtime_dir,
        Some("work"),
        Some(&default_api_socket),
        Some(&default_client_socket),
    );
    wait_for_socket(&work_api_socket, Duration::from_secs(10));

    assert_ok(request(
        &work_api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(work_spawned);
    wait_for_api(&default_api_socket, Duration::from_secs(10));
    wait_for_api(&work_api_socket, Duration::from_secs(10));
    wait_for_socket(&work_client_socket, Duration::from_secs(5));

    let _ = request(
        &work_api_socket,
        serde_json::json!({"id":"test:stop-work","method":"server.stop","params":{}}),
    );
    let _ = request(
        &default_api_socket,
        serde_json::json!({"id":"test:stop-default","method":"server.stop","params":{}}),
    );
    drop(default_spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_client_socket_env_without_api_socket_env() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = config_home.join("herdr-dev/herdr.sock");
    let client_socket = runtime_dir.join("custom-client.sock");

    let spawned = spawn_server_with_args_and_socket_env(
        &config_home,
        &runtime_dir,
        None,
        None,
        Some(&client_socket),
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_installed_plugins() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = config_home.join("herdr-dev/herdr.sock");
    let registry_path = config_home.join("herdr-dev/plugins.json");
    let existing_plugin = base.join("plugins/existing");
    let added_plugin = base.join("plugins/added");
    write_plugin_manifest(&existing_plugin, "test.live-handoff-existing");
    write_plugin_manifest(&added_plugin, "test.live-handoff-added");

    let spawned = spawn_default_session_server(&config_home, &runtime_dir);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    link_plugin(&api_socket, &existing_plugin);
    assert_eq!(
        listed_plugin_ids(&api_socket),
        ["test.live-handoff-existing"]
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    assert_eq!(
        listed_plugin_ids(&api_socket),
        ["test.live-handoff-existing"]
    );
    link_plugin(&api_socket, &added_plugin);
    assert_eq!(
        saved_plugin_ids(&registry_path),
        ["test.live-handoff-added", "test.live-handoff-existing"]
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_pane_process_io() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let client_socket = runtime_dir.join("herdr-client.sock");
    let marker = base.join("child.pid");
    let second_marker = base.join("second-child.pid");
    let hup_marker = base.join("hup");
    let second_hup_marker = base.join("second-hup");
    let received_marker = base.join("received");
    let second_received_marker = base.join("second-received");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let split = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split",
            "method": "pane.split",
            "params": {
                "target_pane_id": pane_id,
                "direction": "right",
                "focus": false
            }
        }),
    );
    assert_ok(split.clone());
    let second_pane_id = split["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();

    let command = format!(
        "sh -c 'echo READY $$ > {}; trap \"echo HUP >> {}\" HUP; while read line; do echo got:$line; echo got:$line >> {}; done'",
        marker.display(),
        hup_marker.display(),
        received_marker.display()
    );
    let second_command = format!(
        "sh -c 'echo SECOND_READY $$ > {}; trap \"echo HUP >> {}\" HUP; while read line; do echo second:$line; echo second:$line >> {}; done'",
        second_marker.display(),
        second_hup_marker.display(),
        second_received_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:second-pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": second_pane_id, "text": second_command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&marker, Duration::from_secs(5));
    support::wait_for_file(&second_marker, Duration::from_secs(5));
    let pid_text = fs::read_to_string(&marker).unwrap();
    let child_pid: u32 = pid_text.split_whitespace().last().unwrap().parse().unwrap();
    let second_pid_text = fs::read_to_string(&second_marker).unwrap();
    let second_child_pid: u32 = second_pid_text
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);
    assert_eq!(unsafe { libc::kill(second_child_pid as libc::pid_t, 0) }, 0);

    let endpoint_generation = support::CURRENT_ENDPOINT_PROTOCOL_GENERATION;
    let mut client_stream = UnixStream::connect(&client_socket).unwrap();
    let (server_generation, error) =
        client_shell_handshake(&mut client_stream, endpoint_generation, 54, 23).unwrap();
    assert_eq!(server_generation, endpoint_generation);
    assert!(error.is_none(), "client shell handshake failed: {error:?}");
    assert!(
        wait_for_message_variant(
            &mut client_stream,
            Duration::from_secs(5),
            SERVER_MESSAGE_ENDPOINT_CONTROL,
        )
        .unwrap(),
        "client shell should receive a complete snapshot before handoff"
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:before-log",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": "before_replay", "keys": ["Enter"]}
        }),
    ));
    wait_for_output(&api_socket, &pane_id, "got:before_replay");

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    assert!(
        wait_for_message_variant(
            &mut client_stream,
            Duration::from_secs(5),
            SERVER_MESSAGE_SERVER_SHUTDOWN,
        )
        .unwrap(),
        "connected client shell should receive live-handoff shutdown"
    );
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);
    assert_eq!(unsafe { libc::kill(second_child_pid as libc::pid_t, 0) }, 0);
    assert!(
        !hup_marker.exists(),
        "pane process received HUP during handoff"
    );
    assert!(
        !second_hup_marker.exists(),
        "second pane process received HUP during handoff"
    );
    wait_for_output(&api_socket, &pane_id, "got:before_replay");

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:send",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": "after-handoff", "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &received_marker,
        "got:after-handoff",
        Duration::from_secs(5),
    );
    wait_for_output(&api_socket, &pane_id, "got:after-handoff");
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:second-pane:send",
            "method": "pane.send_input",
            "params": {"pane_id": second_pane_id, "text": "after-handoff-second", "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &second_received_marker,
        "second:after-handoff-second",
        Duration::from_secs(5),
    );
    wait_for_output(&api_socket, &second_pane_id, "second:after-handoff-sec");

    let mut reattached_shell = UnixStream::connect(&client_socket).unwrap();
    let (server_generation, error) = client_shell_handshake(
        &mut reattached_shell,
        support::CURRENT_ENDPOINT_PROTOCOL_GENERATION,
        54,
        23,
    )
    .unwrap();
    assert_eq!(
        server_generation,
        support::CURRENT_ENDPOINT_PROTOCOL_GENERATION
    );
    assert!(error.is_none(), "reattached client shell failed: {error:?}");
    wait_for_client_shell_bootstrap(&mut reattached_shell, Duration::from_secs(5))
        .expect("fresh client shell should receive restored snapshot before pane content");

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    let _ = client_socket;
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_keyboard_protocol_for_client_input() {
    check_keyboard_handoff(r"\x1b[>5u", "1b5b31333b3275");
}

#[test]
fn live_handoff_preserves_modify_other_keys_for_client_input() {
    check_keyboard_handoff(r"\x1b[>4;2m", "1b5b32373b323b31337e");
}

fn check_keyboard_handoff(mode: &str, expected: &str) {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let client_socket = runtime_dir.join("herdr-client.sock");
    let script = base.join("read-raw.py");
    let _cleanup = Cleanup(&base);
    let received_marker = base.join("keyboard-received");

    fs::create_dir_all(&base).unwrap();
    fs::write(
        &script,
        format!(
            r#"import os
import pathlib
import sys
import tty

tty.setraw(sys.stdin.fileno())
sys.stdout.buffer.write(b"{mode}input-ready")
sys.stdout.flush()
data = os.read(sys.stdin.fileno(), 32)
pathlib.Path({received:?}).write_text(data.hex())
"#,
            received = received_marker.display().to_string()
        ),
    )
    .unwrap();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("python3 {}", script.display()), "keys": ["Enter"]}
        }),
    ));
    // Wait for the terminal to consume the mode sequence before handoff.
    // Only start the input timeout once the new client sends Shift+Enter.
    wait_for_output(&api_socket, &pane_id, "input-ready");

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));

    let mut client_stream = UnixStream::connect(&client_socket).unwrap();
    let (server_generation, error) = client_shell_handshake(
        &mut client_stream,
        support::CURRENT_ENDPOINT_PROTOCOL_GENERATION,
        54,
        23,
    )
    .unwrap();
    assert_eq!(
        server_generation,
        support::CURRENT_ENDPOINT_PROTOCOL_GENERATION
    );
    assert!(error.is_none(), "client shell handshake failed: {error:?}");
    wait_for_client_shell_bootstrap(&mut client_stream, Duration::from_secs(5))
        .expect("client shell should receive restored state before sending input");
    send_client_shell_shift_enter(&mut client_stream, &pane_id).unwrap();

    wait_for_file_contains(&received_marker, expected, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
}

#[test]
fn live_handoff_accepts_canonical_pane_id_from_child_env() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let pane_id_marker = base.join("pane-id");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:print-id",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("printf '%s' \"$HERDR_PANE_ID\" > {}", pane_id_marker.display()), "keys": ["Enter"]}
        }),
    ));
    let old_pane_id = wait_for_file_contains(&pane_id_marker, &pane_id, Duration::from_secs(5));
    assert!(
        old_pane_id == pane_id,
        "unexpected pane id from env: {old_pane_id:?}"
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:old-pane-report",
            "method": "pane.report_agent",
            "params": {
                "pane_id": old_pane_id,
                "source": "handoff-test",
                "agent": "pi",
                "state": "working"
            }
        }),
    ));
    let agents = request(
        &api_socket,
        serde_json::json!({"id":"test:agent-list","method":"agent.list","params":{}}),
    );
    let found = agents["result"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|agent| {
            agent["agent"].as_str() == Some("pi")
                && agent["agent_status"].as_str() == Some("working")
        });
    assert!(
        found,
        "old pane id report did not update restored pane: {agents}"
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_keeps_unmanaged_agent_name_bound_to_saved_session() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let old_session = base.join("old-session.jsonl");
    let new_session = base.join("new-session.jsonl");
    let started_marker = base.join("agent-started");
    let fake_pi = base.join("pi");
    fs::create_dir_all(&base).unwrap();
    fs::write(
        &fake_pi,
        format!(
            "#!/bin/sh\nexport HERDR_AGENT=pi\necho started > {}\n/bin/sleep 30\n:\n",
            started_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_pi, fs::Permissions::from_mode(0o755)).unwrap();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:start-agent",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": fake_pi, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&started_marker, Duration::from_secs(5));
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:session",
            "method": "pane.report_agent_session",
            "params": {
                "pane_id": pane_id,
                "source": "herdr:pi",
                "agent": "pi",
                "seq": 1,
                "agent_session_path": old_session,
                "session_start_source": "startup"
            }
        }),
    ));
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:report",
            "method": "pane.report_agent",
            "params": {
                "pane_id": pane_id,
                "source": "herdr:pi",
                "agent": "pi",
                "state": "idle",
                "seq": 2,
                "agent_session_path": old_session
            }
        }),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = request(
            &api_socket,
            serde_json::json!({
                "id": "test:agent:wait-for-process",
                "method": "agent.get",
                "params": {"target": pane_id}
            }),
        );
        if response.get("result").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "agent process was not detected: {response}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:rename",
            "method": "agent.rename",
            "params": {"target": pane_id, "name": "reviewer"}
        }),
    ));

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:new-session",
            "method": "pane.report_agent_session",
            "params": {
                "pane_id": pane_id,
                "source": "herdr:pi",
                "agent": "pi",
                "seq": 3,
                "agent_session_path": new_session,
                "session_start_source": "new"
            }
        }),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let old_name = request(
            &api_socket,
            serde_json::json!({
                "id": "test:agent:get-old-name",
                "method": "agent.get",
                "params": {"target": "reviewer"}
            }),
        );
        if old_name["error"]["code"] == "agent_not_found" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "old session alias was not cleared: {old_name}"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

/// Polls `agent.get` until `accept` takes the result, or fails after five seconds.
fn wait_for_agent(
    api_socket: &Path,
    pane_id: &str,
    what: &str,
    accept: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = request(
            api_socket,
            serde_json::json!({
                "id": "test:agent:get",
                "method": "agent.get",
                "params": {"target": pane_id}
            }),
        );
        if accept(&response) {
            return response;
        }
        assert!(Instant::now() < deadline, "{what}: {response}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn live_handoff_keeps_remote_answers_of_the_pane_agent() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let started_marker = base.join("agent-started");
    let fake_pi = base.join("pi");
    fs::create_dir_all(&base).unwrap();
    fs::write(
        &fake_pi,
        format!(
            "#!/bin/sh\nexport HERDR_AGENT=pi\necho started > {}\n/bin/sleep 30\n:\n",
            started_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_pi, fs::Permissions::from_mode(0o755)).unwrap();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:start-agent",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": fake_pi, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&started_marker, Duration::from_secs(5));
    wait_for_agent(
        &api_socket,
        &pane_id,
        "agent process was not detected",
        |response| response.get("result").is_some(),
    );
    let enabled = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:remote-answers",
            "method": "pane.set_remote_answers",
            "params": {"pane_id": pane_id, "enabled": true}
        }),
    );
    assert_eq!(
        enabled["result"]["pane"]["remote_answers"], true,
        "{enabled}"
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    wait_for_agent(
        &api_socket,
        &pane_id,
        "remote answers did not survive the handoff",
        |response| response["result"]["agent"]["remote_answers"] == true,
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

// Darwin may redact the initial environment of /bin/sh. Exercise native
// shell-script identification there, keeping the Linux hint fixtures intact.
fn pi_fixture_path(base: &Path, name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let dir = base.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.join("pi")
    }
    #[cfg(not(target_os = "macos"))]
    base.join(format!("{name}-pi"))
}

/// Starts a fake pi agent in `pane_id` and waits until Herdr detects it.
fn start_fake_pi(api_socket: &Path, base: &Path, pane_id: &str, name: &str) {
    use std::os::unix::fs::PermissionsExt;

    let started_marker = base.join(format!("{name}-started"));
    let fake_pi = pi_fixture_path(base, name);
    fs::write(
        &fake_pi,
        format!(
            "#!/bin/sh\necho ready\necho started > {}\n/bin/sleep 30\n:\n",
            started_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_pi, fs::Permissions::from_mode(0o755)).unwrap();
    #[cfg(target_os = "macos")]
    let command = format!("/bin/sh {}", fake_pi.display());
    #[cfg(not(target_os = "macos"))]
    let command = format!("HERDR_AGENT=pi {}", fake_pi.display());
    assert_ok(request(
        api_socket,
        serde_json::json!({
            "id": "test:pane:start-agent",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&started_marker, Duration::from_secs(5));
    wait_for_agent(
        api_socket,
        pane_id,
        "agent process was not detected",
        |response| response["result"]["agent"]["agent"] == "pi",
    );
}

/// Reports a state for the fake pi agent in `pane_id`. A custom source holds
/// state authority without the session anchoring of pi's own integration.
fn report_pi_state(api_socket: &Path, pane_id: &str, state: &str, seq: u64) {
    assert_ok(request(
        api_socket,
        serde_json::json!({
            "id": "test:agent:report",
            "method": "pane.report_agent",
            "params": {
                "pane_id": pane_id,
                "source": "test:pi",
                "agent": "pi",
                "state": state,
                "seq": seq
            }
        }),
    ));
    wait_for_agent(
        api_socket,
        pane_id,
        "reported state was not applied",
        |response| response["result"]["agent"]["agent_status"] == state,
    );
}

#[test]
fn live_handoff_keeps_an_agent_call_and_delivers_its_notice() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    fs::create_dir_all(&base).unwrap();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let caller = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let split = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split",
            "method": "pane.split",
            "params": {"target_pane_id": caller, "direction": "right"}
        }),
    );
    assert_ok(split.clone());
    let callee = split["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    start_fake_pi(&api_socket, &base, &caller, "caller");
    start_fake_pi(&api_socket, &base, &callee, "callee");
    report_pi_state(&api_socket, &caller, "working", 1);
    report_pi_state(&api_socket, &callee, "idle", 1);

    let called = request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:call",
            "method": "agent.call",
            "params": {"target": callee, "text": "count to three", "caller_pane_id": caller}
        }),
    );
    assert_eq!(called["result"]["type"], "agent_called", "{called}");
    let call_id = called["result"]["call_id"].as_u64().unwrap();
    report_pi_state(&api_socket, &callee, "working", 2);

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    // The replacement server learns the agents' states from their next reports.
    report_pi_state(&api_socket, &callee, "working", 3);
    report_pi_state(&api_socket, &callee, "idle", 4);
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:reply",
            "method": "pane.report_agent_reply",
            "params": {
                "pane_id": callee,
                "source": "herdr:pi",
                "agent": "pi",
                "seq": 5,
                "text": "one two three"
            }
        }),
    ));
    report_pi_state(&api_socket, &caller, "idle", 2);

    // The pane wraps the long notice, so only its start is matched.
    wait_for_output(&api_socket, &caller, &format!("[herdr] call {call_id}"));
    let replies = request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent:replies",
            "method": "agent.replies",
            "params": {"target": callee, "after_seq": 0}
        }),
    );
    assert_eq!(
        replies["result"]["replies"][0]["text"], "one two three",
        "{replies}"
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

/// Reports a state of the fake pi agent in `pane_id` through pi's own
/// integration, with the native session the agent runs. A live handoff
/// restores an agent that has a session the way it restores Claude Code and
/// Codex.
fn report_pi_session_state(
    api_socket: &Path,
    pane_id: &str,
    session: &Path,
    state: &str,
    seq: u64,
) {
    if seq == 1 {
        assert_ok(request(
            api_socket,
            serde_json::json!({
                "id": "test:agent:session",
                "method": "pane.report_agent_session",
                "params": {
                    "pane_id": pane_id,
                    "source": "herdr:pi",
                    "agent": "pi",
                    "seq": 1,
                    "agent_session_path": session,
                    "session_start_source": "startup"
                }
            }),
        ));
    }
    assert_ok(request(
        api_socket,
        serde_json::json!({
            "id": "test:agent:report",
            "method": "pane.report_agent",
            "params": {
                "pane_id": pane_id,
                "source": "herdr:pi",
                "agent": "pi",
                "state": state,
                "seq": seq + 1,
                "agent_session_path": session
            }
        }),
    ));
    wait_for_agent(
        api_socket,
        pane_id,
        "reported state was not applied",
        |response| response["result"]["agent"]["agent_status"] == state,
    );
}

/// What `agent.get` reports of the agent in `pane_id`.
fn agent_info(api_socket: &Path, pane_id: &str) -> serde_json::Value {
    let response = request(
        api_socket,
        serde_json::json!({
            "id": "test:agent:get",
            "method": "agent.get",
            "params": {"target": pane_id}
        }),
    );
    response["result"]["agent"].clone()
}

/// The seq of the latest state change of the agent in `pane_id`.
fn state_change_seq(api_socket: &Path, pane_id: &str) -> u64 {
    let agent = agent_info(api_socket, pane_id);
    agent["state_change_seq"]
        .as_u64()
        .unwrap_or_else(|| panic!("agent has no state change seq: {agent}"))
}

/// Reports a final reply of the fake pi agent in `pane_id` and returns the
/// reply seq that Herdr handed out for it.
fn report_pi_reply(api_socket: &Path, pane_id: &str, seq: u64) -> u64 {
    assert_ok(request(
        api_socket,
        serde_json::json!({
            "id": "test:agent:reply",
            "method": "pane.report_agent_reply",
            "params": {
                "pane_id": pane_id,
                "source": "herdr:pi",
                "agent": "pi",
                "seq": seq,
                "text": format!("reply {seq}")
            }
        }),
    ));
    let agent = agent_info(api_socket, pane_id);
    agent["reply_seq"]
        .as_u64()
        .unwrap_or_else(|| panic!("reply was not recorded: {agent}"))
}

/// Reports the start of a tool call of the fake pi agent in `pane_id` and
/// returns the tool call seq that Herdr handed out for it.
fn report_pi_tool_call(api_socket: &Path, pane_id: &str, tool_call_id: &str) -> u64 {
    assert_ok(request(
        api_socket,
        serde_json::json!({
            "id": "test:agent:tool-call",
            "method": "pane.report_agent_tool_call",
            "params": {
                "pane_id": pane_id,
                "source": "herdr:pi",
                "agent": "pi",
                "tool_call_id": tool_call_id,
                "phase": "start",
                "tool_name": "bash"
            }
        }),
    ));
    let agent = agent_info(api_socket, pane_id);
    agent["tool_call_seq"]
        .as_u64()
        .unwrap_or_else(|| panic!("tool call was not recorded: {agent}"))
}

/// Has the idle agent in `callee` take a task from the agent in `caller`
/// and returns the call id.
fn call_agent(api_socket: &Path, caller: &str, callee: &str) -> u64 {
    let called = request(
        api_socket,
        serde_json::json!({
            "id": "test:agent:call",
            "method": "agent.call",
            "params": {"target": callee, "text": "count to three", "caller_pane_id": caller}
        }),
    );
    called["result"]["call_id"]
        .as_u64()
        .unwrap_or_else(|| panic!("call was not taken: {called}"))
}

/// Fails unless each value handed out after is above the one of the same
/// name handed out before, and names every one that is not.
fn assert_every_value_went_up(values: &[(&str, u64, u64)]) {
    let backwards: Vec<String> = values
        .iter()
        .filter(|(_, before, after)| after <= before)
        .map(|(name, before, after)| format!("{name} went from {before} to {after}"))
        .collect();
    assert!(backwards.is_empty(), "{}", backwards.join("; "));
}

#[test]
fn live_handoff_hands_out_agent_seqs_above_those_of_the_previous_server() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let state_home = base.join("state");
    fs::create_dir_all(&base).unwrap();

    let spawned = spawn_server_with_env(
        &config_home,
        &runtime_dir,
        &api_socket,
        &[("XDG_STATE_HOME", state_home.to_str().unwrap())],
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    start_fake_pi(&api_socket, &base, &pane, "agent");
    for (seq, state) in [(1, "working"), (2, "idle"), (3, "working"), (4, "idle")] {
        report_pi_state(&api_socket, &pane, state, seq);
    }
    let state_change_before = state_change_seq(&api_socket, &pane);
    report_pi_reply(&api_socket, &pane, 5);
    let reply_before = report_pi_reply(&api_socket, &pane, 6);
    report_pi_tool_call(&api_socket, &pane, "toolu_1");
    let tool_call_before = report_pi_tool_call(&api_socket, &pane, "toolu_2");

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    // A client that recorded a value before the handoff waits for a greater
    // one, so every value handed out afterwards must be above it.
    report_pi_state(&api_socket, &pane, "working", 7);
    let state_change_after = state_change_seq(&api_socket, &pane);
    let reply_after = report_pi_reply(&api_socket, &pane, 8);
    let tool_call_after = report_pi_tool_call(&api_socket, &pane, "toolu_3");
    assert_every_value_went_up(&[
        ("state change seq", state_change_before, state_change_after),
        ("reply seq", reply_before, reply_after),
        ("tool call seq", tool_call_before, tool_call_after),
    ]);

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_reports_restored_agents_above_their_state_change_seq_without_ending_a_turn() {
    restored_agents(false);
}

#[test]
fn live_handoff_waits_for_a_busy_alternate_screen_to_redraw() {
    restored_agents(true);
}

fn restored_agents(alternate: bool) {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let state_home = base.join("state");
    fs::create_dir_all(&base).unwrap();

    let spawned = spawn_server_with_env(
        &config_home,
        &runtime_dir,
        &api_socket,
        &[("XDG_STATE_HOME", state_home.to_str().unwrap())],
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let idle = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let split = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split",
            "method": "pane.split",
            "params": {"target_pane_id": idle, "direction": "right"}
        }),
    );
    let busy = split["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap_or_else(|| panic!("split failed: {split}"))
        .to_string();

    // Launch both panes before waiting. The shell itself runs the read builtin.
    for (pane, name, script) in [
        (&idle, "idle", "read -r line"),
        (
            &busy,
            "busy",
            if alternate {
                "read -r line && printf '\\033[?1049hWorking...\\n' && read -r line"
            } else {
                "read -r line && echo Working... && read -r line"
            },
        ),
    ] {
        let path = pi_fixture_path(&base, name);
        fs::write(&path, script).unwrap();
        #[cfg(target_os = "macos")]
        let command = format!("/bin/sh {}", path.display());
        #[cfg(not(target_os = "macos"))]
        let command = format!("HERDR_AGENT=pi /bin/sh {}", path.display());
        assert_ok(request(
            &api_socket,
            serde_json::json!({
                "id": "test:pane:start-agent",
                "method": "pane.send_input",
                "params": {"pane_id": pane, "text": command, "keys": ["Enter"]}
            }),
        ));
    }
    for pane in [&idle, &busy] {
        wait_for_agent(
            &api_socket,
            pane,
            &format!("pi was not detected in {pane}"),
            |response| response["result"]["agent"]["agent"] == "pi",
        );
    }

    // Capture both detection sequences before either hook can establish
    // agent identity on its own.
    let idle_detected = state_change_seq(&api_socket, &idle);
    let busy_detected = state_change_seq(&api_socket, &busy);

    // One agent finishes its turn before the handoff and stays idle.
    let idle_session = base.join("idle-session.jsonl");
    report_pi_session_state(&api_socket, &idle, &idle_session, "working", 1);
    report_pi_session_state(&api_socket, &idle, &idle_session, "idle", 2);
    let idle_before = state_change_seq(&api_socket, &idle);
    assert!(idle_before > idle_detected);

    // The other takes input and is still working during the handoff.
    let busy_session = base.join("busy-session.jsonl");
    report_pi_session_state(&api_socket, &busy, &busy_session, "idle", 1);
    let busy_input = state_change_seq(&api_socket, &busy);
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:input",
            "method": "pane.send_input",
            "params": {"pane_id": busy, "text": "go", "keys": ["Enter"]}
        }),
    ));
    wait_for_output(&api_socket, &busy, "Working...");
    report_pi_session_state(&api_socket, &busy, &busy_session, "working", 2);
    let busy_before = state_change_seq(&api_socket, &busy);
    assert!(busy_before > busy_detected);

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    // The alternate screen is absent after import. A real CLI can defer
    // SIGWINCH handling while a foreground tool runs.
    if alternate {
        thread::sleep(Duration::from_secs(5));
    }
    // A client waits for idle and a state change seq above the one it
    // recorded. Each agent must never report a seq below the one it had,
    // the idle agent must end up idle above it, and the busy agent must not
    // look idle above the seq recorded at its input while it still works.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let idle_agent = agent_info(&api_socket, &idle);
        let busy_agent = agent_info(&api_socket, &busy);
        for (agent, before) in [(&idle_agent, idle_before), (&busy_agent, busy_before)] {
            if let Some(seq) = agent["state_change_seq"].as_u64() {
                assert!(
                    seq > before,
                    "state change seq went from {before} to {seq}: {agent}"
                );
            }
        }
        let busy_seq = busy_agent["state_change_seq"].as_u64().unwrap_or(0);
        assert!(
            !(busy_agent["agent_status"] == "idle" && busy_seq > busy_input),
            "the busy agent looks done: {busy_agent}"
        );
        if idle_agent["agent_status"] == "idle"
            && (busy_agent["agent_status"] == "working"
                || alternate && busy_agent["agent_status"] != "idle")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "agents were not seen again: {idle_agent} {busy_agent}"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn a_restarted_server_hands_out_agent_seqs_and_call_ids_above_those_of_the_stopped_one() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let state_home = base.join("state");
    let extra_env = [("XDG_STATE_HOME", state_home.to_str().unwrap())];
    fs::create_dir_all(&base).unwrap();

    let mut spawned = spawn_server_with_env(&config_home, &runtime_dir, &api_socket, &extra_env);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let caller = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let split = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split",
            "method": "pane.split",
            "params": {"target_pane_id": caller, "direction": "right"}
        }),
    );
    let callee = split["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap_or_else(|| panic!("split failed: {split}"))
        .to_string();
    start_fake_pi(&api_socket, &base, &caller, "caller");
    start_fake_pi(&api_socket, &base, &callee, "callee");
    report_pi_state(&api_socket, &caller, "working", 1);
    for (seq, state) in [(1, "working"), (2, "idle"), (3, "working"), (4, "idle")] {
        report_pi_state(&api_socket, &callee, state, seq);
    }
    let state_change_before = state_change_seq(&api_socket, &callee);
    let call_before = call_agent(&api_socket, &caller, &callee);
    report_pi_reply(&api_socket, &callee, 5);
    let reply_before = report_pi_reply(&api_socket, &callee, 6);
    report_pi_tool_call(&api_socket, &callee, "toolu_1");
    let tool_call_before = report_pi_tool_call(&api_socket, &callee, "toolu_2");

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while spawned.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "server did not stop");
        thread::sleep(Duration::from_millis(20));
    }
    drop(spawned);

    let spawned = spawn_server_with_env(&config_home, &runtime_dir, &api_socket, &extra_env);
    wait_for_api(&api_socket, Duration::from_secs(10));
    start_fake_pi(&api_socket, &base, &caller, "caller-again");
    start_fake_pi(&api_socket, &base, &callee, "callee-again");
    report_pi_state(&api_socket, &caller, "working", 7);
    report_pi_state(&api_socket, &callee, "working", 7);
    let state_change_after = state_change_seq(&api_socket, &callee);
    report_pi_state(&api_socket, &callee, "idle", 8);
    let call_after = call_agent(&api_socket, &caller, &callee);
    let reply_after = report_pi_reply(&api_socket, &callee, 9);
    let tool_call_after = report_pi_tool_call(&api_socket, &callee, "toolu_3");
    assert_every_value_went_up(&[
        ("state change seq", state_change_before, state_change_after),
        ("call id", call_before, call_after),
        ("reply seq", reply_before, reply_after),
        ("tool call seq", tool_call_before, tool_call_after),
    ]);

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_keeps_agent_started_pane_after_agent_exits() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let started_marker = base.join("agent-started");
    let exited_marker = base.join("agent-exited");
    let ready_marker = base.join("shell-ready");
    let shell_marker = base.join("shell-after-agent");
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let delayed_shell = bin.join("delayed-shell");
    fs::write(&delayed_shell, "#!/bin/sh\n/bin/sleep 0.4\nexec /bin/sh\n").unwrap();
    fs::set_permissions(&delayed_shell, fs::Permissions::from_mode(0o755)).unwrap();
    let fake_pi = bin.join("pi");
    fs::write(
        &fake_pi,
        format!(
            "#!/bin/sh\nexport HERDR_AGENT=pi\necho started > {}\nread -r finish || exit 1\necho exited > {}\n",
            started_marker.display(),
            exited_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_pi, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/bin:/usr/bin", bin.display());

    let spawned = spawn_server_with_env(
        &config_home,
        &runtime_dir,
        &api_socket,
        &[
            ("PATH", path.as_str()),
            ("SHELL", delayed_shell.to_str().unwrap()),
        ],
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let workspace = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace-create",
            "method": "workspace.create",
            "params": { "cwd": "/tmp", "focus": false }
        }),
    );
    assert_ok(workspace.clone());
    let pane_id = workspace["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:shell-ready",
            "method": "pane.send_input",
            "params": {
                "pane_id": pane_id,
                "text": format!("printf ready > {}", ready_marker.display()),
                "keys": ["Enter"]
            }
        }),
    ));
    // Creation acknowledges the PTY, not an idle interactive shell. A real
    // shell command must execute before this raw agent.start request.
    support::wait_for_file(&ready_marker, Duration::from_secs(5));

    let started = request(
        &api_socket,
        serde_json::json!({
            "id": "test:agent-start",
            "method": "agent.start",
            "params": {
                "name": "handoff-agent",
                "kind": "pi",
                "pane_id": pane_id,
                "timeout_ms": 5000
            }
        }),
    );
    assert_ok(started);
    support::wait_for_file(&started_marker, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    // Keep the foreground process alive through the handoff, then let it exit.
    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"finish","method":"pane.send_input","params":{"pane_id":pane_id,"text":"finish","keys":["Enter"]}}),
    ));
    support::wait_for_file(&exited_marker, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:shell-after-agent",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("echo alive > {}", shell_marker.display()), "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&shell_marker, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_keeps_shell_pane_after_foreground_process_exits() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let started_marker = base.join("foreground-started");
    let exited_marker = base.join("foreground-exited");
    let shell_marker = base.join("shell-after-foreground");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let command = format!(
        "sh -c 'echo started > {}; read -r finish && echo exited > {}'",
        started_marker.display(),
        exited_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run-foreground",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&started_marker, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    // Keep the foreground process alive through the handoff, then let it exit.
    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"finish","method":"pane.send_input","params":{"pane_id":pane_id,"text":"finish","keys":["Enter"]}}),
    ));
    support::wait_for_file(&exited_marker, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:shell-after-foreground",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("echo alive > {}", shell_marker.display()), "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&shell_marker, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_python_http_server() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let client_socket = runtime_dir.join("herdr-client.sock");
    let web_root = base.join("web");
    fs::create_dir_all(&web_root).unwrap();
    fs::write(
        web_root.join("index.html"),
        "hello-from-python-before-and-after",
    )
    .unwrap();
    let port = unused_local_port();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": web_root, "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run-python",
            "method": "pane.send_input",
            "params": {
                "pane_id": pane_id,
                "text": format!("python3 -m http.server {port} --bind 127.0.0.1"),
                "keys": ["Enter"]
            }
        }),
    ));
    wait_for_http_contains(
        port,
        "hello-from-python-before-and-after",
        Duration::from_secs(10),
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_http_contains(
        port,
        "hello-from-python-before-and-after",
        Duration::from_secs(10),
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    let _ = client_socket;
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_http_servers_across_multiple_sessions() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let sessions = [
        (None, config_home.join("herdr-dev/herdr.sock")),
        (
            Some("work"),
            config_home.join("herdr-dev/sessions/work/herdr.sock"),
        ),
    ];
    let mut spawned = Vec::new();
    let mut ports = Vec::new();

    for (session_name, api_socket) in &sessions {
        let web_root = base.join(format!("web-{}", session_name.unwrap_or("default")));
        fs::create_dir_all(&web_root).unwrap();
        fs::write(
            web_root.join("index.html"),
            format!("hello-from-{}", session_name.unwrap_or("default")),
        )
        .unwrap();
        let port = unused_local_port();
        let server = if let Some(session_name) = session_name {
            spawn_named_session_server(&config_home, &runtime_dir, session_name)
        } else {
            spawn_default_session_server(&config_home, &runtime_dir)
        };
        wait_for_socket(api_socket, Duration::from_secs(10));
        let created = request(
            api_socket,
            serde_json::json!({
                "id": "test:workspace:create",
                "method": "workspace.create",
                "params": {"cwd": web_root, "focus": true}
            }),
        );
        let pane_id = created["result"]["root_pane"]["pane_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ok(request(
            api_socket,
            serde_json::json!({
                "id": "test:pane:run-python",
                "method": "pane.send_input",
                "params": {
                    "pane_id": pane_id,
                    "text": format!("python3 -m http.server {port} --bind 127.0.0.1"),
                    "keys": ["Enter"]
                }
            }),
        ));
        wait_for_http_contains(
            port,
            &format!("hello-from-{}", session_name.unwrap_or("default")),
            Duration::from_secs(10),
        );
        spawned.push(server);
        ports.push((port, session_name.unwrap_or("default").to_string()));
    }
    register_runtime_dir(&runtime_dir);

    for (_session_name, api_socket) in &sessions {
        assert_ok(request(
            api_socket,
            serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
        ));
    }
    drop(spawned);

    for (_session_name, api_socket) in &sessions {
        wait_for_api(api_socket, Duration::from_secs(10));
    }
    for (port, label) in ports {
        wait_for_http_contains(
            port,
            &format!("hello-from-{label}"),
            Duration::from_secs(10),
        );
    }

    for (_session_name, api_socket) in &sessions {
        let _ = request(
            api_socket,
            serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
        );
    }
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_bad_expected_protocol_rolls_back_old_server() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let marker = base.join("child.pid");
    let received_marker = base.join("received");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let command = format!(
        "sh -c 'echo READY $$ > {}; while read line; do echo got:$line; echo got:$line >> {}; done'",
        marker.display(),
        received_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&marker, Duration::from_secs(5));
    let pid_text = fs::read_to_string(&marker).unwrap();
    let child_pid: u32 = pid_text.split_whitespace().last().unwrap().parse().unwrap();

    let failed = request(
        &api_socket,
        serde_json::json!({
            "id": "test:bad-handoff",
            "method": "server.live_handoff",
            "params": {"expected_protocol": 999999}
        }),
    );
    assert!(
        failed.get("error").is_some(),
        "bad protocol handoff should fail: {failed}"
    );
    wait_for_api(&api_socket, Duration::from_secs(5));
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:send-after-failed-handoff",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": "after-failed-handoff", "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &received_marker,
        "got:after-failed-handoff",
        Duration::from_secs(5),
    );
    wait_for_output(&api_socket, &pane_id, "got:after-failed-handoff");

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

fn live_handoff_import_failure_rolls_back_old_server_at(failure_point: &str) {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("herdr.sock");
    let client_socket = runtime_dir.join("herdr-client.sock");
    let marker = base.join("child.pid");
    let received_marker = base.join("received");

    let spawned = spawn_server_with_env(
        &config_home,
        &runtime_dir,
        &api_socket,
        &[("HERDR_TEST_HANDOFF_IMPORT_FAIL", failure_point)],
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let command = format!(
        "sh -c 'echo READY $$ > {}; while read line; do echo got:$line; echo got:$line >> {}; done'",
        marker.display(),
        received_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&marker, Duration::from_secs(5));
    let pid_text = fs::read_to_string(&marker).unwrap();
    let child_pid: u32 = pid_text.split_whitespace().last().unwrap().parse().unwrap();

    let failed = request(
        &api_socket,
        serde_json::json!({"id":"test:handoff-fail","method":"server.live_handoff","params":{}}),
    );
    assert!(
        failed.get("error").is_some(),
        "{failure_point} handoff should fail: {failed}"
    );
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:send-after-import-failure",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": failure_point, "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &received_marker,
        &format!("got:{failure_point}"),
        Duration::from_secs(5),
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_after_restored_failure_rolls_back_old_server() {
    live_handoff_import_failure_rolls_back_old_server_at("after_restored");
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_reopens_owned_journal_before_resuming_the_same_turn() {
    check_journal_transfer(false, false, None);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_recovers_pending_journal_release_after_old_process_exits() {
    check_journal_transfer(true, false, None);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_first_round_returns_to_original_journal() {
    check_journal_transfer(false, true, None);
}

#[cfg(target_os = "linux")]
#[test]
fn suspended_journal_resumes_in_foreground_after_handoff() {
    check_journal_transfer(false, false, Some("fg"));
}
#[cfg(target_os = "linux")]
#[test]
fn suspended_journal_resumes_in_background_after_handoff() {
    check_journal_transfer(false, false, Some("bg"));
}
#[cfg(target_os = "linux")]
fn check_journal_transfer(delay_release: bool, downgrade: bool, resume: Option<&str>) {
    let _lock = test_lock();
    let base = unique_test_dir();
    run_journal_transfer(&base, delay_release, downgrade, resume);
    assert!(
        !base.exists(),
        "leaked journal fixture at {}",
        base.display()
    );
}

// After handoff the successor has no SpawnedHerdr guard. Clean up on unwind too.
struct Cleanup<'a>(&'a Path);
impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        cleanup_test_base(self.0);
    }
}

#[cfg(target_os = "linux")]
fn run_journal_transfer(base: &Path, delay_release: bool, downgrade: bool, resume: Option<&str>) {
    use serde_json::json;
    let _cleanup = Cleanup(base);
    fs::create_dir_all(base).unwrap();
    let old = std::env::var_os("HERDR_TEST_FIRST_ROUND").filter(|_| downgrade);
    let fixture = downgrade && old.is_none();
    let old = if fixture {
        use std::os::unix::fs::PermissionsExt;
        let path = base.join("first-round");
        fs::write(&path, include_str!("support/legacy_journal_handoff.py")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_herdr"), base.join("successor")).unwrap();
        Some(path)
    } else {
        old.map(|path| fs::canonicalize(path).unwrap())
    };
    let home = base.join("config");
    let runtime = base.join("runtime");
    let api = runtime.join("herdr.sock");
    let dir = base.join(".codex/sessions/2099/01/01");
    fs::create_dir_all(&dir).unwrap();
    let rollout = dir.join("rollout-fixture-main.jsonl");
    let mut server = spawn_server_with_env(
        &home,
        &runtime,
        &api,
        &[
            ("HOME", base.to_str().unwrap()),
            ("XDG_STATE_HOME", base.to_str().unwrap()),
        ],
    );
    wait_for_socket(&api, Duration::from_secs(10));
    register_runtime_dir(&runtime);
    let call = |method: &str, params| call_ok(&api, method, params);
    let pane =
        call("workspace.create", json!({"cwd":base,"focus":true}))["root_pane"]["pane_id"].clone();
    let pane_id = pane.as_str().unwrap();
    let script = base.join("fixture");
    if resume.is_some() {
        assert!(std::process::Command::new("mkfifo")
            .arg(base.join("fixture-input"))
            .status()
            .unwrap()
            .success());
    }
    fs::write(
        &script,
        format!(
            "exec 3>>{}\necho $$ > fixture-pid\nif test -p fixture-input; then exec 0<>fixture-input; fi\necho online\nwhile IFS= read -r input; do printf '%s\\n' \"$input\" >> prompts; done\n",
            rollout.display()
        ),
    )
    .unwrap();
    call(
        "pane.send_input",
        json!({"pane_id":pane,"text":format!("HERDR_AGENT=codex /bin/sh {}",script.display()),"keys":["Enter"]}),
    );
    wait_for_agent(&api, pane_id, "Codex fixture", |r| {
        r["result"]["agent"]["agent"] == "codex"
    });
    for (n, session) in ["before", "old", "main"].into_iter().enumerate() {
        call(
            "pane.report_agent_session",
            json!({"pane_id":pane,"agent":"codex","source":"herdr:codex","seq":n+1,"agent_session_id":session,"session_start_source":"startup"}),
        );
    }
    let open = || {
        call("agent.events.open",json!({"target":pane,"instance":"fixture","session_id":"main","reader":"a","start":"process"}))["stream"].clone()
    };
    let terminal = agent_info(&api, pane_id)["terminal_id"].clone();
    assert!(terminal.is_string());
    let registered = open();
    assert_eq!(
        registered["binding"]["boot"],
        fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap()
    );
    let log = registered["log_id"].clone();
    call(
        "agent.events.open",
        json!({"target":pane,"instance":"fixture","session_id":"main","reader":"retired","start":"process"}),
    );
    assert_eq!(
        call(
            "agent.events.retire_reader",
            json!({"log_id":log,"reader":"retired","through":0,"confirm":true})
        )["stream"]["retired"],
        "retired"
    );
    assert!(
        registered["binding"]["epoch"].as_u64().unwrap() > 0,
        "{registered}"
    );
    let info = || call("agent.events.info", json!({}))["info"]["journal"].clone();
    let identity = info()["journal_id"].clone();
    assert!(identity.is_string());
    let append = |v: serde_json::Value| {
        let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
        writeln!(file, "{v}").unwrap();
    };
    append(
        json!({"type":"session_meta","payload":{"id":"main","session_id":"main","source":"cli","thread_source":"user","originator":"codex-tui","cli_version":"0.177.4"}}),
    );
    let event = |p: serde_json::Value| {
        append(json!({"timestamp":"2099-01-01T00:00:00Z","type":"event_msg","payload":p}))
    };
    event(json!({"type":"task_started","turn_id":"one","started_at":4102444800_u64}));
    let item = |body: serde_json::Value| {
        event(json!({"type":"item_completed","turn_id":"one","thread_id":"main","item":body}))
    };
    item(json!({"type":"UserMessage","id":"u","content":[{"type":"text","text":"sample"}]}));
    let reply = |id: &str| {
        item(
            json!({"type":"AgentMessage","id":id,"phase":"commentary","content":[{"type":"Text","text":id}]}),
        )
    };
    let wait = |count: u64| {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            let v = call("agent.events", json!({"log_id":log,"reader":"a"}));
            let page = &v["stream"];
            if page["last_seq"] == count {
                return page.clone();
            }
            assert!(Instant::now() < until, "{v} {}", info());
            thread::sleep(Duration::from_millis(30));
        }
    };
    reply("first");
    assert_eq!(wait(1)["events"][0]["event"]["text"], "first");
    let suspended = || {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let page = wait(1);
            if page["paused"] == "agent_suspended" {
                break;
            }
            assert!(Instant::now() < until, "{page} {}", info());
            thread::sleep(Duration::from_millis(30));
        }
    };
    if resume.is_some() {
        let pid: i32 = fs::read_to_string(base.join("fixture-pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(registered["binding"]["pid"], pid);
        assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
        suspended();
    }
    // A reserved SQLite lock allows the identity read but delays the
    // release marker until the old process has exited on its own.
    let blocker = delay_release.then(|| {
        let dir = if cfg!(debug_assertions) {
            "herdr-dev"
        } else {
            "herdr"
        };
        let conn =
            rusqlite::Connection::open(home.join(dir).join("agent-events/events.db")).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn
    });
    call(
        "server.live_handoff",
        old.as_ref()
            .map_or(json!({}), |path| json!({"import_exe":path})),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while server.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "old server did not exit");
        thread::sleep(Duration::from_millis(10));
    }
    drop(blocker);
    drop(server);
    let wait_for_writer = || {
        wait_for_api(&api, Duration::from_secs(10));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = call("agent.events.info", json!({}))["info"].clone();
            if state["durable_accept"] == true {
                assert_eq!(state["journal"]["journal_id"], identity);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "successor has not acquired the writer: {state}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    };
    if downgrade {
        if fixture {
            reply("downgraded");
            fs::write(base.join("resume"), b"").unwrap();
        } else {
            wait_for_api(&api, Duration::from_secs(10));
            assert_eq!(
                call("agent.events.info", json!({}))["info"]["generation"],
                1
            );
            reply("downgraded");
            call(
                "server.live_handoff",
                json!({"import_exe":env!("CARGO_BIN_EXE_herdr")}),
            );
        }
        wait_for_writer();
        let page = wait(2);
        assert_eq!(page["events"][1]["event"]["text"], "downgraded");
        assert_eq!(
            open(),
            json!({"version":1,"log_id":log,"instance":"fixture","binding":registered["binding"],"ack":0,"floor":0,"last_seq":2})
        );
        assert_eq!(info()["journal_id"], identity);
        reply("returned");
        assert_eq!(wait(3)["events"][2]["event"]["text"], "returned");
        call("server.live_handoff", json!({}));
        wait_for_writer();
        assert_eq!(open()["log_id"], log);
        reply("after-next-transfer");
        assert_eq!(wait(4)["events"][3]["event"]["text"], "after-next-transfer");
        call("server.stop", json!({}));
        return;
    }
    wait_for_writer();
    let page = wait(1);
    if resume.is_none() {
        assert_eq!(agent_info(&api, pane_id)["terminal_id"], terminal);
    }
    assert_eq!(page["events"][0]["seq"], 1);
    assert_eq!(info()["journal_id"], identity);
    if let Some(command) = resume {
        suspended();
        call(
            "pane.send_input",
            json!({"pane_id":pane,"text":command,"keys":["Enter"]}),
        );
        if command == "fg" {
            wait_for_agent(&api, pane_id, "resumed Codex", |r| {
                r["result"]["agent"]["agent"] == "codex"
            });
            // fg does not run SessionStart again.
        }
        reply("second");
        let page = wait(2);
        assert_eq!(page["log_id"], log);
        assert_eq!(page["events"][1]["event"]["text"], "second");
        assert!(page["paused"].is_null(), "{page}");
        if command == "fg" {
            wait_for_agent(&api, pane_id, "restored terminal", |r| {
                r["result"]["agent"]["terminal_id"] == terminal
            });
        }
        call("server.stop", json!({}));
        return;
    }
    assert_eq!(open()["log_id"], log);
    reply("second");
    assert_eq!(wait(2)["events"][1]["event"]["text"], "second");
    if !delay_release {
        // Go through the child server's real socket parser and journal dispatch.
        let client = std::process::Command::new("python3")
            .args([
                "-B",
                "-c",
                r#"
from scripts import agent_event_sender as sender
import sys
sock,log,root=sys.argv[1:]
fact=dict(log_id=log,session_id="main",turn_id="one",id="receipt",action="completed")
try:
    sender.request(sock,dict(fact,version=1,unknown=True),5)
except ConnectionError:
    pass
else:
    raise AssertionError("protocol error consumed as a receipt")
response=sender.request(sock,dict(fact,version=1,action="request_open"),5)
assert response["error"]==dict(code="invalid_fact",message="rejected"),response
box=sender.Outbox(root,sock)
for _ in range(2):
    box.put(fact)
    assert box.flush(timeout=5)
"#,
            ])
            .arg(&api)
            .arg(log.as_str().unwrap())
            .arg(base.join("pending"))
            .output()
            .unwrap();
        assert!(
            client.status.success(),
            "{}",
            String::from_utf8_lossy(&client.stderr)
        );
        assert_eq!(wait(3)["last_seq"], 3);
        let delivered = call(
            "agent.prompt",
            json!({"target":pane,"text":"journal input"}),
        );
        assert_eq!(delivered["agent"]["terminal_id"], terminal);
        let control = |id: &str, terminal: &str| {
            request(
                &api,
                json!({"id":id,"method":"agent.control","params":{"terminal_id":terminal,"operation":"agent.prompt","params":{"target":pane,"text":"journal input"}}}),
            )
        };
        assert_eq!(
            control("wrong", "another")["error"]["code"],
            "instance_mismatch"
        );
        let result = control("controlled", terminal.as_str().unwrap());
        assert_eq!(
            result["result"]["agent"]["terminal_id"], terminal,
            "{result}"
        );
        let until = Instant::now() + Duration::from_secs(4);
        let input = loop {
            let value = fs::read_to_string(base.join("prompts")).unwrap_or_default();
            if value.lines().count() >= 2 {
                break value;
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(20));
        };
        for (i, line) in input.lines().enumerate() {
            assert_eq!(line, "journal input", "{i}");
            item(
                json!({"type":"UserMessage","id":format!("prompt-{i}"),"content":[{"type":"text","text":line}]}),
            );
        }
        event(json!({"type":"turn_aborted","turn_id":"one"}));
        assert_eq!(
            wait(4)["events"][3]["event"]["inputs"],
            json!(["u", "prompt-0", "prompt-1"])
        );
    }
    let state = info();
    call("server.stop", json!({}));
    let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(base).unwrap());
    assert!(
        matches!(state["release"].as_str(), Some("confirmed" | "pending")),
        "{state}"
    );
    assert!(
        matches!(state["transfer"].as_str(), Some("verified" | "recovered")),
        "{state}"
    );
    if delay_release {
        assert_eq!(state["release"], "pending", "{state}");
        assert_eq!(state["transfer"], "recovered", "{state}");
    }
    let audit = &state["recent_retirements"][0];
    assert_eq!(audit["reader"], "retired");
    assert_eq!(audit["pid"], std::process::id());
    assert_eq!(audit["uid"], owner);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_preserves_journal_error_without_a_known_id() {
    check_degraded_handoff("writer_busy", false);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_rejects_future_journal_without_losing_the_pane() {
    check_degraded_handoff("journal_invalid", true);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_checks_future_journal_before_sqlite_even_if_exclusively_locked() {
    check_degraded_handoff("journal_invalid", false);
}

#[cfg(target_os = "linux")]
fn check_degraded_handoff(error: &str, wal: bool) {
    use serde_json::json;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let _lock = test_lock();
    let base = unique_test_dir();
    let home = base.join("config");
    let runtime = base.join("runtime");
    let api = runtime.join("herdr.sock");
    let root = home
        .join(if cfg!(debug_assertions) {
            "herdr-dev"
        } else {
            "herdr"
        })
        .join("agent-events");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .unwrap();
    let lock = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(root.join("events.db"))
        .unwrap();
    let path = root.join("events.db");
    let mut exclusive = None;
    if error == "writer_busy" {
        lock.try_lock().unwrap();
    } else {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE identity(id TEXT NOT NULL);
            INSERT INTO identity VALUES(lower(hex(randomblob(16))));
            CREATE TABLE pending(id); CREATE TABLE streams(log);
            CREATE TABLE readers(log); CREATE TABLE events(seq);
            CREATE TABLE receipts(seq); CREATE TABLE ranges(log);
            PRAGMA user_version=4;",
        )
        .unwrap();
        if wal {
            db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        } else {
            // Even an identity query would get SQLITE_BUSY. Only a raw header
            // rejection can report journal_invalid before reaching SQLite.
            exclusive = Some(db);
        }
    }
    let original = fs::read(&path).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    // Closing any other descriptor for this inode releases the process's
    // POSIX locks, so take the byte snapshot before starting the transaction.
    if let Some(db) = exclusive.as_ref() {
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    }
    let server = spawn_server_with_env(
        &home,
        &runtime,
        &api,
        &[
            ("HOME", base.to_str().unwrap()),
            ("XDG_STATE_HOME", base.to_str().unwrap()),
        ],
    );
    wait_for_api(&api, Duration::from_secs(10));
    register_runtime_dir(&runtime);
    let info = || call_ok(&api, "agent.events.info", json!({}))["info"]["journal"].clone();
    let probe = request(
        &api,
        json!({"id":"before","method":"agent.events","params":{"log_id":"unknown","reader":"a"}}),
    );
    assert_eq!(probe["error"]["code"], error, "{probe}");
    let until = Instant::now() + Duration::from_secs(8);
    while info()["error"] != error {
        assert!(Instant::now() < until, "{}", info());
        thread::sleep(Duration::from_millis(30));
    }
    assert!(info()["handoff_error"].is_null());
    let pane = request(
        &api,
        json!({"id":"create","method":"workspace.create","params":{"cwd":base,"focus":true}}),
    )["result"]["root_pane"]["pane_id"]
        .clone();
    assert!(pane.is_string());
    let r = request(
        &api,
        json!({"id":"move","method":"server.live_handoff","params":{}}),
    );
    assert!(r.get("result").is_some(), "{r}");
    drop(server);
    wait_for_api(&api, Duration::from_secs(10));
    let until = Instant::now() + Duration::from_secs(8);
    while info()["error"] != error {
        assert!(Instant::now() < until, "{}", info());
        thread::sleep(Duration::from_millis(30));
    }
    // info can be seeded from the manifest. Force the successor itself
    // through open before accepting its diagnostic.
    let probe = request(
        &api,
        json!({"id":"probe","method":"agent.events","params":{"log_id":"unknown","reader":"a"}}),
    );
    let state = info();
    let panes = request(&api, json!({"id":"list","method":"pane.list","params":{}}));
    let unchanged = fs::metadata(&path).unwrap().modified().unwrap() == modified
        && fs::read(&path).unwrap() == original
        && fs::read_dir(&root).unwrap().count() == 1;
    request(
        &api,
        json!({"id":"stop","method":"server.stop","params":{}}),
    );
    drop(exclusive);
    drop(lock);
    cleanup_test_base(&base);
    assert_eq!(probe["error"]["code"], error, "{probe}");
    assert!(unchanged);
    assert!(
        panes["result"]["panes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pane_id"] == pane),
        "{panes}"
    );
    assert_eq!(state["handoff_error"], error, "{state}");
    assert!(state["journal_id"].is_null());
}

#[cfg(target_os = "linux")]
#[test]
fn handoff_keeps_resumed_claude_on_the_live_pane_after_cold_restore() {
    cold_claude_restore(false);
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_transfer_allows_first_prompt_with_empty_claude_file() {
    cold_claude_restore(true);
}

#[cfg(target_os = "linux")]
fn cold_claude_restore(interrupted: bool) {
    use serde_json::json;
    let _lock = test_lock();
    let base = unique_test_dir();
    let _cleanup = Cleanup(&base);
    let home = base.join("config");
    let runtime = base.join("runtime");
    let api = runtime.join("herdr.sock");
    let config = home.join(if cfg!(debug_assertions) {
        "herdr-dev"
    } else {
        "herdr"
    });
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "onboarding = false\n[session]\nresume_agents_on_restore = false\n",
    )
    .unwrap();
    let start = || {
        let server = spawn_server_with_env(
            &home,
            &runtime,
            &api,
            &[
                ("PATH", "/usr/bin:/bin"),
                ("HOME", base.to_str().unwrap()),
                ("XDG_STATE_HOME", base.to_str().unwrap()),
            ],
        );
        wait_for_socket(&api, Duration::from_secs(10));
        register_runtime_dir(&runtime);
        server
    };
    let call = |method: &str, params| call_ok(&api, method, params);
    let finish = |mut server: SpawnedHerdr| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "server did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    };
    let pane_info = |id: &str| call("pane.get", json!({"pane_id":id}))["pane"].clone();
    let launch = |args: &str, source: &str| {
        let pane = call("workspace.create", json!({"cwd":base,"focus":true}))["root_pane"]
            ["pane_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let script = if interrupted {
            r#"echo $$ > active-pid; echo online; read -r line; echo "$line" > first-input; read -r next"#
        } else if source == "resume" {
            "echo online; while [ ! -f redraw ]; do sleep 0.05; done; echo ready; read line"
        } else {
            "echo online; read line"
        };
        // Claude reserves -c for continuing a previous session. Keep the
        // shell's -c out of argv so a new session uses fresh registration.
        fs::write(base.join("claude"), script).unwrap();
        call(
            "pane.send_input",
            json!({"pane_id":pane,"text":format!("HERDR_AGENT=claude /bin/sh ./claude {args}"),"keys":["Enter"]}),
        );
        wait_for_agent(&api, &pane, "Claude fixture", |r| {
            r["result"]["agent"]["agent"] == "claude"
        });
        call(
            "pane.report_agent_session",
            json!({"pane_id":pane,"agent":"claude","source":"herdr:claude","seq":1,"agent_session_id":"main","session_start_source":source}),
        );
        pane
    };

    // Cold restore starts a shell but retains its previous session ID.
    let first = start();
    let old = launch("", "startup");
    if interrupted {
        let seed=call("agent.events.open",json!({"target":old,"instance":"seed","session_id":"main","reader":"a","start":"process"}))["stream"].clone();
        call(
            "agent.events.close",
            json!({"instance":"seed","log_id":seed["log_id"]}),
        );
    }
    call("server.stop", json!({}));
    finish(first);
    if interrupted {
        let db = rusqlite::Connection::open_with_flags(
            config.join("agent-events/events.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        db.execute("INSERT OR REPLACE INTO transfer VALUES(1,'released')", [])
            .unwrap();
        fs::remove_file(base.join("active-pid")).unwrap();
    }
    let server = start();
    if interrupted {
        let journal = || call("agent.events.info", json!({}))["info"]["journal"].clone();
        let until = Instant::now() + Duration::from_secs(10);
        while journal()["transfer"] != "handoff_interrupted" {
            assert!(Instant::now() < until, "{}", journal());
            thread::sleep(Duration::from_millis(30));
        }
        let pane = launch("", "startup");
        let pid: u32 = fs::read_to_string(base.join("active-pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let born = stat.split_whitespace().nth(21).unwrap();
        fs::create_dir_all(base.join(".claude/sessions")).unwrap();
        fs::write(base.join(format!(".claude/sessions/{pid}.json")),json!({"pid":pid,"procStart":born,"sessionId":"main","entrypoint":"cli","kind":"interactive","cwd":"/fixture"}).to_string()).unwrap();
        let file = base.join(".claude/projects/-fixture/main.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "").unwrap();
        let opened = call(
            "agent.events.open",
            json!({"target":pane,"instance":"empty","reader":"a","start":"process"}),
        );
        assert_eq!(
            opened["stream"]["binding"]["fresh"]["prefix"]["end"], 0,
            "{opened}"
        );
        let log = &opened["stream"]["log_id"];
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let page = call("agent.events", json!({"log_id":log,"reader":"a"}))["stream"].clone();
            if page["paused"] == "awaiting_records" {
                assert_eq!(page["recovery"], "next_turn", "{page}");
                assert_eq!(page["continuity_verified"], true, "{page} {}", journal());
                if journal()["transfer"] == "recovered" {
                    break;
                }
            }
            assert!(Instant::now() < until, "{page} {}", journal());
            thread::sleep(Duration::from_millis(30));
        }
        call("agent.prompt", json!({"target":pane,"text":"hello"}));
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(input) = fs::read_to_string(base.join("first-input")) {
                if input.contains("hello") {
                    assert_eq!(input, "hello\n");
                    break;
                }
            }
            assert!(Instant::now() < until, "first prompt never reached Claude");
            thread::sleep(Duration::from_millis(30));
        }
        call("server.stop", json!({}));
        finish(server);
        return;
    }
    let dormant = pane_info(&old);
    assert_eq!(dormant["agent_session"]["value"], "main", "{dormant}");
    assert!(dormant["agent"].is_null(), "{dormant}");

    let pane = launch("--resume main", "resume");
    let live = pane_info(&pane);
    assert_ne!(pane, old);
    assert_eq!(live["agent_session"], dormant["agent_session"]);
    assert!(live["terminal_id"].is_string());
    // Model the CLI registry for the real foreground job in this PTY.
    let open = || {
        call("agent.events.open",json!({"target":pane,"instance":"fixture","session_id":"main","reader":"a","start":"process"}))["stream"].clone()
    };
    let registered = open();
    let pid = registered["binding"]["pid"].as_u64().unwrap();
    let born = registered["binding"]["start_ticks"].to_string();
    fs::create_dir_all(base.join(".claude/sessions")).unwrap();
    fs::write(base.join(format!(".claude/sessions/{pid}.json")),json!({"pid":pid,"procStart":born,"sessionId":"main","entrypoint":"cli","kind":"interactive","cwd":"/fixture"}).to_string()).unwrap();
    let file = base.join(".claude/projects/-fixture/main.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();

    let journal = || call("agent.events.info", json!({}))["info"]["journal"]["journal_id"].clone();
    let identity = journal();
    assert!(identity.is_string());
    let read = || {
        call(
            "agent.events",
            json!({"log_id":registered["log_id"],"reader":"a"}),
        )["stream"]
            .clone()
    };
    let append = |mut row: serde_json::Value| {
        row["sessionId"] = json!("main");
        row["isSidechain"] = json!(false);
        row["entrypoint"] = json!("cli");
        row["version"] = json!("2.1.352");
        row["timestamp"] = json!("2099-01-01T00:00:00Z");
        let mut out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(out, "{row}").unwrap();
    };
    let reply = |id: &str, reason: &str| {
        append(
            json!({"type":"assistant","uuid":id,"apiBlockIndex":0,"madeBy":"model","message":{"id":id,"role":"assistant","type":"message","model":"sample","stop_reason":reason,"content":[{"type":"text","text":id}]}}),
        )
    };
    let wait = |count: usize| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let page = read();
            assert_eq!(page["continuity_verified"], true, "{page}");
            if page["events"].as_array().unwrap().len() >= count {
                return page;
            }
            assert!(Instant::now() < until, "{page} {}", agent_info(&api, &pane));
            thread::sleep(Duration::from_millis(30));
        }
    };
    append(
        json!({"type":"user","uuid":"input","promptSource":"typed","message":{"role":"user","content":"sample"}}),
    );
    reply("first", "tool_use");
    append(
        json!({"type":"assistant","uuid":"tool","apiBlockIndex":1,"madeBy":"model","message":{"id":"first","role":"assistant","type":"message","model":"sample","stop_reason":"tool_use","content":[{"type":"tool_use","id":"call","name":"Read","input":{}}]}}),
    );
    let before = wait(1);
    assert_eq!(before["last_seq"], 1);
    assert_eq!(before["events"][0]["event"]["text"], "first");
    assert_eq!(before["events"][0]["event"]["turn_id"], "input");

    call("server.live_handoff", json!({}));
    finish(server);
    wait_for_api(&api, Duration::from_secs(10));
    assert_eq!(journal(), identity);
    reply("last", "end_turn");
    append(
        json!({"type":"system","subtype":"stop_hook_summary","parentUuid":"last","preventedContinuation":false}),
    );
    // A blank imported screen is deliberately not idle evidence. Model
    // the CLI repainting its prompt when the resumed turn completes.
    fs::write(base.join("redraw"), "").unwrap();
    let after = wait(3);
    let events = after["events"].as_array().unwrap();
    assert_eq!(events.len(), 3, "{after}");
    assert_eq!(events[0], before["events"][0]);
    assert_eq!(events[1]["event"]["type"], "reply");
    assert_eq!(events[1]["event"]["text"], "last");
    let end = &events[2]["event"];
    assert_eq!(end["type"], "turn.ended");
    assert_eq!(end["reason"], "completed");
    assert_eq!(end["final"], events[1]["source_id"]);
    for (index, row) in events.iter().enumerate() {
        assert_eq!(row["seq"], index + 1);
        assert_eq!(row["event"]["turn_id"], "input");
        assert_eq!(row["event"]["inputs"], json!(["input"]));
        assert_eq!(row["event"]["session_id"], "main");
    }
    assert!(
        after["paused"].is_null() && after["gap_from_byte"].is_null(),
        "{after}"
    );
    let resumed = open();
    assert_eq!(resumed["log_id"], registered["log_id"]);
    assert_eq!(resumed["binding"], registered["binding"]);
    assert_eq!(resumed["last_seq"], 3);
    let current = pane_info(&pane);
    assert_eq!(current["terminal_id"], live["terminal_id"]);
    assert_eq!(current["agent_session"], live["agent_session"]);
    let shell = pane_info(&old);
    assert_eq!(shell["terminal_id"], dormant["terminal_id"]);
    assert!(
        shell["agent"].is_null() && shell["agent_session"].is_null(),
        "{shell}"
    );
    let rejected = request(
        &api,
        json!({"id":"old","method":"agent.events.open","params":{
            "target":old,"instance":"old","session_id":"main","reader":"b","start":"process"
        }}),
    );
    assert_eq!(
        rejected["error"]["code"], "ownership_unverified",
        "{rejected}"
    );
    call("server.stop", json!({}));
}

/// A server whose panes find stand-ins for agent CLIs, which record how they
/// were started and run until they get a line.
#[cfg(target_os = "linux")]
struct AgentCliFixture {
    base: PathBuf,
    home: PathBuf,
    runtime: PathBuf,
    api: PathBuf,
}

#[cfg(target_os = "linux")]
impl Drop for AgentCliFixture {
    fn drop(&mut self) {
        cleanup_test_base(&self.base);
    }
}

#[cfg(target_os = "linux")]
impl AgentCliFixture {
    fn new(agents: &[&str]) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let base = unique_test_dir();
        let runtime = base.join("runtime");
        let fixture = Self {
            home: base.join("config"),
            api: runtime.join("herdr.sock"),
            runtime,
            base,
        };
        for name in ["herdr", "herdr-dev"] {
            fs::create_dir_all(fixture.home.join(name)).unwrap();
            // A login shell would replace PATH and find the real CLIs.
            fs::write(
                fixture.home.join(name).join("config.toml"),
                "onboarding = false\n[terminal]\nshell_mode = \"non_login\"\n",
            )
            .unwrap();
        }
        fs::create_dir_all(fixture.base.join("bin")).unwrap();
        for agent in agents {
            let cli = fixture.base.join("bin").join(agent);
            fs::write(
                &cli,
                "#!/bin/sh\necho \"$*\" >> \"$HOME/started\"\necho online\nread -r line\n",
            )
            .unwrap();
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fixture
    }

    fn start(&self) -> SpawnedHerdr {
        let path = format!("{}:/usr/bin:/bin", self.base.join("bin").display());
        let base = self.base.to_str().unwrap();
        let server = spawn_server_with_env(
            &self.home,
            &self.runtime,
            &self.api,
            &[
                ("PATH", path.as_str()),
                ("HOME", base),
                ("XDG_STATE_HOME", base),
            ],
        );
        wait_for_socket(&self.api, Duration::from_secs(10));
        register_runtime_dir(&self.runtime);
        server
    }

    /// `server` hands over to a new one.
    fn hand_over(&self, server: &mut SpawnedHerdr) {
        self.call("server.live_handoff", serde_json::json!({}));
        let until = Instant::now() + Duration::from_secs(10);
        while server.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until, "server did not hand over");
            thread::sleep(Duration::from_millis(10));
        }
        wait_for_api(&self.api, Duration::from_secs(10));
    }

    fn stop(&self, mut server: SpawnedHerdr) {
        self.call("server.stop", serde_json::json!({}));
        let until = Instant::now() + Duration::from_secs(10);
        while server.child.try_wait().unwrap().is_none() || self.api.exists() {
            assert!(Instant::now() < until, "server did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn call(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let request_json = serde_json::json!({"id":"cli","method":method,"params":params});
        let v = request(&self.api, request_json);
        assert!(v.get("error").is_none(), "{method} {v}");
        v["result"].clone()
    }

    fn new_pane(&self) -> String {
        let params = serde_json::json!({"cwd":self.base,"focus":true});
        let created = self.call("workspace.create", params);
        created["root_pane"]["pane_id"].as_str().unwrap().to_owned()
    }

    fn type_line(&self, pane: &str, text: &str) {
        self.call(
            "pane.send_input",
            serde_json::json!({"pane_id":pane,"text":text,"keys":["Enter"]}),
        );
    }

    fn wait_for_agent(&self, pane: &str, agent: &str, running: bool) {
        wait_for_agent(&self.api, pane, agent, |r| {
            (r["result"]["agent"]["agent"] == agent) == running
        });
    }

    fn report_session(&self, pane: &str, agent: &str, session: &str, seq: u64) {
        self.call(
            "pane.report_agent_session",
            serde_json::json!({
                "pane_id": pane,
                "agent": agent,
                "source": format!("herdr:{agent}"),
                "seq": seq,
                "agent_session_id": session,
                "session_start_source": "startup",
            }),
        );
    }

    /// The arguments of the last `last` of `count` starts, sorted because panes
    /// are restored side by side.
    fn started(&self, count: usize, last: usize) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let mut lines: Vec<String> = fs::read_to_string(self.base.join("started"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect();
            if lines.len() >= count {
                assert_eq!(lines.len(), count, "{lines:?}");
                let mut last = lines.split_off(count - last);
                last.sort();
                return last;
            }
            assert!(Instant::now() < until, "{lines:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The agent session in the session file of the only pane.
    fn saved_agent_session(&self) -> serde_json::Value {
        let config = if cfg!(debug_assertions) {
            "herdr-dev"
        } else {
            "herdr"
        };
        let file = fs::read(self.home.join(config).join("session.json")).unwrap();
        let session: serde_json::Value = serde_json::from_slice(&file).unwrap();
        let panes = &session["workspaces"][0]["tabs"][0]["panes"];
        let pane = panes.as_object().unwrap().values().next().unwrap();
        pane["agent_session"].clone()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn resumed_agent_keeps_its_launch_options_across_restarts_and_handoff() {
    let _lock = test_lock();
    let cli = AgentCliFixture::new(&["claude"]);
    let launch = |pane: &str, options: &str, session: &str, seq: u64| {
        cli.type_line(pane, &format!("claude {options}"));
        cli.wait_for_agent(pane, "claude", true);
        cli.report_session(pane, "claude", session, seq);
    };

    let mut server = cli.start();
    let (pane, empty) = (cli.new_pane(), cli.new_pane());
    launch(&pane, "--dangerously-skip-permissions", "ended", 1);
    cli.type_line(&pane, "end");
    cli.wait_for_agent(&pane, "claude", false);
    launch(
        &pane,
        "--model x --permission-mode plan 'do --permission-mode auto'",
        "first",
        2,
    );
    cli.started(2, 1);
    let first = "--resume first --permission-mode plan";
    for count in [3, 4] {
        cli.stop(server);
        server = cli.start();
        assert_eq!(cli.started(count, 1), [first]);
        // It reports the same session again, before the next server is stopped
        // and possibly before the detection task looked at the pane.
        cli.report_session(&pane, "claude", "first", count as u64);
    }

    cli.hand_over(&mut server);
    launch(&empty, "--permission-mode auto", "second", 5);
    cli.started(5, 1);
    cli.stop(server);
    let _server = cli.start();
    assert_eq!(
        cli.started(7, 2),
        [first, "--resume second --permission-mode auto"]
    );
    cli.call("server.stop", serde_json::json!({}));
}

#[cfg(target_os = "linux")]
#[test]
fn manual_resume_after_a_failed_command_does_not_reuse_bypass() {
    let _lock = test_lock();
    let cli = AgentCliFixture::new(&["claude"]);
    let server = cli.start();
    let pane = cli.new_pane();
    cli.type_line(&pane, "claude --dangerously-skip-permissions");
    cli.wait_for_agent(&pane, "claude", true);
    cli.report_session(&pane, "claude", "first", 1);
    cli.stop(server);

    // The restore exits before the first probe. A person then opens the same
    // conversation in plan mode and stops the server as soon as it reports.
    fs::write(
        cli.base.join("bin/claude"),
        r#"#!/bin/sh
echo "$*" >> "$HOME/started"
if [ "$3" = --dangerously-skip-permissions ]; then exit 1; fi
read -r line
"#,
    )
    .unwrap();
    let server = cli.start();
    assert_eq!(
        cli.started(2, 1),
        ["--resume first --dangerously-skip-permissions"]
    );
    cli.type_line(&pane, "claude --resume first --permission-mode plan");
    assert_eq!(cli.started(3, 1), ["--resume first --permission-mode plan"]);
    cli.report_session(&pane, "claude", "first", 2);
    cli.stop(server);
    let saved = cli.saved_agent_session();
    assert_eq!(saved["value"], "first");
    let options = &saved["launch_options"];
    assert!(
        options.is_null() || *options == serde_json::json!(["--permission-mode", "plan"]),
        "{saved}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_session_is_not_saved_with_the_launch_options_of_the_process_before_it() {
    let _lock = test_lock();
    let cli = AgentCliFixture::new(&["codex"]);
    let server = cli.start();
    let pane = cli.new_pane();
    cli.type_line(&pane, "codex --yolo; codex");
    cli.wait_for_agent(&pane, "codex", true);
    cli.report_session(&pane, "codex", "first", 1);
    assert_eq!(cli.started(1, 1), ["--yolo"]);

    // The second one reports its session before the detection task looks at the
    // pane again.
    cli.type_line(&pane, "end");
    assert_eq!(cli.started(2, 1), [""]);
    cli.report_session(&pane, "codex", "second", 2);
    cli.stop(server);
    let saved = cli.saved_agent_session();
    // It is missing if the end of the first one was noticed in between.
    assert!(
        saved.is_null() || saved["value"] == "second" && saved["launch_options"].is_null(),
        "{saved}"
    );
}

/// Hands over from a real server that still marked prompts, in the middle of
/// a Claude turn whose checkpoint is behind events it already committed.
/// `HERDR_TEST_MARKED_SERVER` names a build of a75043fc.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs HERDR_TEST_MARKED_SERVER, a herdr binary that marks prompts"]
fn live_handoff_from_a_marking_server_keeps_a_claude_turn_publishing_once() {
    use serde_json::json;
    let old = PathBuf::from(
        std::env::var_os("HERDR_TEST_MARKED_SERVER").expect("HERDR_TEST_MARKED_SERVER"),
    );
    let _lock = test_lock();
    let base = unique_test_dir();
    let _cleanup = Cleanup(&base);
    let runtime = base.join("runtime");
    let api = runtime.join("herdr.sock");
    let mut server = spawn_server_binary(
        &old,
        &base.join("config"),
        &runtime,
        &api,
        &[
            ("PATH", "/usr/bin:/bin"),
            ("HOME", base.to_str().unwrap()),
            ("XDG_STATE_HOME", base.to_str().unwrap()),
        ],
    );
    wait_for_socket(&api, Duration::from_secs(10));
    register_runtime_dir(&runtime);
    let call = |method: &str, params| call_ok(&api, method, params);
    let pane = call("workspace.create", json!({"cwd":base,"focus":true}))["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(
        base.join("claude"),
        "echo online; read -r line; echo \"$line\" > received; \
         while [ ! -f redraw ]; do sleep 0.05; done; echo ready; read line",
    )
    .unwrap();
    call(
        "pane.send_input",
        json!({"pane_id":pane,"text":"HERDR_AGENT=claude /bin/sh ./claude","keys":["Enter"]}),
    );
    wait_for_agent(&api, &pane, "Claude fixture", |r| {
        r["result"]["agent"]["agent"] == "claude"
    });
    call(
        "pane.report_agent_session",
        json!({"pane_id":pane,"agent":"claude","source":"herdr:claude","seq":1,"agent_session_id":"main","session_start_source":"startup"}),
    );
    let file = base.join(".claude/projects/-fixture/main.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "").unwrap();
    let open = json!({"target":pane,"instance":"fixture","session_id":"main","reader":"a",
        "start":"process","features":["turn_started"]});
    // The pid the registry must name is only known from a registration.
    let probe = call("agent.events.open", open.clone())["stream"].clone();
    let pid = probe["binding"]["pid"].as_u64().unwrap();
    let born = probe["binding"]["start_ticks"].to_string();
    fs::create_dir_all(base.join(".claude/sessions")).unwrap();
    fs::write(base.join(format!(".claude/sessions/{pid}.json")),json!({"pid":pid,"procStart":born,"sessionId":"main","entrypoint":"cli","kind":"interactive","cwd":"/fixture"}).to_string()).unwrap();
    let log = probe["log_id"].clone();
    let read = || call("agent.events", json!({"log_id":log,"reader":"a"}))["stream"].clone();
    let until = Instant::now() + Duration::from_secs(10);
    while read()["paused"] != "awaiting_records" {
        assert!(Instant::now() < until, "{}", read());
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        call("agent.prompt", json!({"target":pane,"text":"sample"}))["marked"],
        true
    );
    let prompt = loop {
        let line = fs::read_to_string(base.join("received")).unwrap_or_default();
        if line.ends_with('\n') {
            break line.trim_end().to_owned();
        }
        assert!(Instant::now() < until, "the prompt never reached Claude");
        thread::sleep(Duration::from_millis(30));
    };
    assert!(prompt.starts_with("[h:"), "{prompt}");
    // One write, so the server reads all rows on one page. The last text block
    // still waits for its tool call, which keeps the checkpoint behind the
    // turn.started committed from that page.
    let append = |rows: &[serde_json::Value]| {
        let mut text = String::new();
        for row in rows {
            let mut row = row.clone();
            row["sessionId"] = json!("main");
            row["isSidechain"] = json!(false);
            row["entrypoint"] = json!("cli");
            row["version"] = json!("2.1.352");
            row["timestamp"] = json!("2099-01-01T00:00:00Z");
            text.push_str(&format!("{row}\n"));
        }
        let mut out = fs::OpenOptions::new().append(true).open(&file).unwrap();
        out.write_all(text.as_bytes()).unwrap();
    };
    let block = |id: &str, message: &str, index: u64, reason: &str, content: serde_json::Value| json!({"type":"assistant","uuid":id,"apiBlockIndex":index,"madeBy":"model","message":{"id":message,"role":"assistant","type":"message","model":"sample","stop_reason":reason,"content":[content]}});
    let wait = |count: usize| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let page = read();
            assert_ne!(page["paused"], "source_conflict", "{page}");
            if page["events"].as_array().unwrap().len() >= count {
                return page;
            }
            assert!(Instant::now() < until, "{page}");
            thread::sleep(Duration::from_millis(30));
        }
    };
    let text = |id: &str, message: &str, stop: &str| {
        block(id, message, 0, stop, json!({"type":"text","text":id}))
    };
    let tool = |id: &str, message: &str| {
        [
            block(
                id,
                message,
                1,
                "tool_use",
                json!({"type":"tool_use","id":id,"name":"Read","input":{}}),
            ),
            json!({"type":"user","uuid":format!("{id}-result"),"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"sample"}]}}),
        ]
    };
    let [call_first, first_result] = tool("call", "first");
    append(&[
        json!({"type":"user","uuid":"input","promptSource":"typed","message":{"role":"user","content":prompt}}),
        text("first", "first", "tool_use"),
        call_first,
        first_result,
        text("checking", "checking", "tool_use"),
    ]);
    let before = wait(2);
    assert_eq!(before["events"][0]["event"]["type"], "turn.started");
    assert!(
        before["events"][0]["event"]["prompt_ids"][0].is_string(),
        "{before}"
    );

    call(
        "server.live_handoff",
        json!({"import_exe":env!("CARGO_BIN_EXE_herdr")}),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "old server did not exit");
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_api(&api, Duration::from_secs(10));
    let [call_again, again_result] = tool("again", "checking");
    append(&[
        call_again,
        again_result,
        text("last", "last", "end_turn"),
        json!({"type":"system","subtype":"stop_hook_summary","parentUuid":"last","preventedContinuation":false}),
    ]);
    fs::write(base.join("redraw"), "").unwrap();
    let after = wait(5);
    let events = after["events"].as_array().unwrap();
    assert!(after["paused"].is_null(), "{after}");
    assert_eq!(events[..2], before["events"].as_array().unwrap()[..2]);
    let types: Vec<_> = events
        .iter()
        .map(|e| e["event"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["turn.started", "reply", "reply", "reply", "turn.ended"],
        "{after}"
    );
    assert!(events[4]["event"].get("prompt_ids").is_none(), "{after}");
    call("server.stop", json!({}));
}

#[cfg(target_os = "linux")]
#[test]
fn official_requests_follow_the_journal_and_waiting_socket() {
    official_requests("handoff");
}
#[cfg(target_os = "linux")]
#[test]
fn official_requests_end_before_detached_exit() {
    official_requests("detach");
}
#[cfg(target_os = "linux")]
#[test]
fn official_requests_end_before_process_exit() {
    official_requests("exit");
}
#[cfg(target_os = "linux")]
#[test]
fn official_requests_end_before_binding_change() {
    official_requests("binding");
}
#[cfg(target_os = "linux")]
#[test]
fn official_requests_before_empty_records() {
    official_requests("empty");
}
#[cfg(target_os = "linux")]
#[test]
fn official_requests_before_missing_claude_records() {
    official_requests("missing");
}
#[cfg(target_os = "linux")]
#[test]
fn official_requests_without_claude_registry_end_safely() {
    official_requests("unverified");
}

#[cfg(target_os = "linux")]
fn official_requests(mode: &str) {
    use serde_json::json;
    use std::process::{Command, Stdio};
    let _lock = test_lock();
    for cli in ["codex", "claude"] {
        let startup = matches!(mode, "empty" | "missing" | "unverified");
        if cli == "codex" && matches!(mode, "missing" | "unverified" | "binding") {
            continue;
        }
        let base = unique_test_dir();
        let _cleanup = Cleanup(&base);
        let runtime = base.join("runtime");
        let api = runtime.join("herdr.sock");
        let transcript = base.join(if cli == "codex" {
            ".codex/sessions/2099/01/01/rollout-fixture-main.jsonl"
        } else {
            ".claude/projects/-fixture/main.jsonl"
        });
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::create_dir_all(base.join(".claude/sessions")).unwrap();
        fs::write(&transcript,if cli=="codex" && !startup {concat!(r#"{"type":"session_meta","payload":{"id":"main","session_id":"main","source":"cli","thread_source":"user","originator":"codex-tui","cli_version":"0.177.4"}}"#,"\n")}else{""}).unwrap();
        let missing = matches!(mode, "missing" | "unverified");
        if missing {
            fs::remove_file(&transcript).unwrap();
        }
        let server = spawn_server_with_env(
            &base.join("config"),
            &runtime,
            &api,
            &[
                ("HOME", base.to_str().unwrap()),
                ("XDG_STATE_HOME", base.to_str().unwrap()),
            ],
        );
        wait_for_socket(&api, Duration::from_secs(10));
        register_runtime_dir(&runtime);
        let call = |method: &str, params| call_ok(&api, method, params);
        let pane = call("workspace.create", json!({"cwd":base,"focus":true}))["root_pane"]
            ["pane_id"]
            .clone();
        let target = pane.as_str().unwrap();
        let fixture = base.join(cli);
        fs::write(&fixture,format!(r#"{}
python3 - "$$" <<'PY'
import sys,json
pid=int(sys.argv[1])
birth=open(f'/proc/{{pid}}/stat').read().split()[21]
json.dump(dict(pid=pid,procStart=birth,sessionId="main",entrypoint="cli",kind="interactive",cwd="/fixture"),open(f".claude/sessions/{{pid}}.json","w"))
PY
echo online
while read -r input; do [ "$input" = exit ] && break; echo "$input" >> received; done
"#,if missing {String::new()} else {format!("exec 3>>{}",transcript.display())})).unwrap();
        call(
            "pane.send_input",
            json!({"pane_id":pane,"text":format!("HERDR_AGENT={cli} /bin/sh {}",fixture.display()),"keys":["Enter"]}),
        );
        wait_for_agent(&api, target, cli, |r| r["result"]["agent"]["agent"] == cli);
        call(
            "pane.report_agent_session",
            json!({"pane_id":pane,"agent":cli,"source":format!("herdr:{cli}"),"seq":1,"agent_session_id":"main","session_start_source":"startup"}),
        );
        call(
            "pane.set_remote_answers",
            json!({"pane_id":pane,"enabled":true}),
        );
        let mut open = json!({"target":pane,"instance":"fixture","reader":"a","start":"process"});
        if !startup {
            open["session_id"] = json!("main");
        }
        let registered = call("agent.events.open", open)["stream"].clone();
        let log = registered["log_id"].clone();
        let page = || call("agent.events", json!({"log_id":log,"reader":"a"}))["stream"].clone();
        if mode == "empty" {
            call(
                "pane.send_input",
                json!({"pane_id":pane,"text":"❯ unsent draft"}),
            );
            wait_for_output(&api, target, "unsent draft");
            let blocked = request(
                &api,
                json!({"id":"blocked","method":"agent.prompt","params":{"target":pane,"text":"first"}}),
            );
            assert_eq!(blocked["error"]["code"], "agent_busy", "{blocked}");
            assert!(!base.join("received").exists());
            call("pane.send_input", json!({"pane_id":pane,"text":"\u{15}"}));
        }
        if startup {
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                let p = page();
                if p["paused"] == "awaiting_records" && p["recovery"] == "next_turn" {
                    break;
                }
                assert!(Instant::now() < until, "{p}");
                thread::sleep(Duration::from_millis(30));
            }
            call("agent.prompt", json!({"target":pane,"text":"first"}));
            while !fs::read_to_string(base.join("received"))
                .unwrap_or_default()
                .contains("first")
            {
                assert!(Instant::now() < until, "fixture did not receive prompt");
                thread::sleep(Duration::from_millis(30));
            }
            if mode == "unverified" {
                fs::remove_file(base.join(format!(
                    ".claude/sessions/{}.json",
                    registered["binding"]["pid"]
                )))
                .unwrap();
            }
        }
        let wait = |n: usize| {
            let end = Instant::now() + Duration::from_secs(8);
            loop {
                let p = page();
                let facts = p["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["event"]["type"] == "integration")
                    .map(|e| e["event"].clone())
                    .collect::<Vec<_>>();
                if facts.len() >= n {
                    assert_eq!(facts.len(), n, "{p}");
                    break facts;
                }
                assert!(Instant::now() < end, "{cli} wanted {n}: {p}");
                thread::sleep(Duration::from_millis(25));
            }
        };
        for n in 0..if cli == "claude" { 2 } else { 1 } {
            let input = if n == 0 {
                json!({"tool_name":"Bash","tool_input":{"command":"echo example"}})
            } else {
                json!({"tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Color?","header":"Color","multiSelect":false,"options":[{"label":"Red","description":"First"},{"label":"Blue","description":"Second"}]}]}})
            };
            let mut body = input;
            body["session_id"] = json!("main");
            body["hook_event_name"] = json!("PermissionRequest");
            let mut hook = Command::new("bash")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("src/integration/assets/{cli}/herdr-agent-state.sh")),
                )
                .arg("permission")
                .env("HOME", &base)
                .env("HERDR_ENV", "1")
                .env("HERDR_SOCKET_PATH", &api)
                .env("HERDR_PANE_ID", target)
                .env_remove("CODEX_THREAD_ID")
                .env_remove("GROK_SESSION_ID")
                .env_remove("CURSOR_VERSION")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            writeln!(hook.stdin.take().unwrap(), "{body}").unwrap();
            if mode == "unverified" {
                let deadline = Instant::now() + Duration::from_secs(12);
                while hook.try_wait().unwrap().is_none() {
                    assert!(
                        Instant::now() < deadline,
                        "hook hung without proof: {}",
                        page()
                    );
                    thread::sleep(Duration::from_millis(50));
                }
                assert_eq!(page()["last_seq"], 0);
                assert_eq!(
                    call("agent.requests", json!({"target":pane}))["requests"],
                    json!([])
                );
                break;
            }
            let r = wait_for_agent(&api, target, "pending hook", |r| {
                r["result"]["agent"]["request_ids"][0].is_u64()
            });
            let id = r["result"]["agent"]["request_ids"][0].clone();
            let facts = wait(n * 2 + 1);
            assert_eq!(facts[n * 2]["action"], "request_open");
            assert_eq!(facts[n * 2]["request_id"], id);
            assert_eq!(facts[n * 2]["session_id"], "main");
            if matches!(mode, "detach" | "exit" | "binding") {
                let close = || {
                    call(
                        "agent.events.close",
                        json!({"instance":"fixture","log_id":log}),
                    )
                };
                match mode {
                    "detach" => {
                        close();
                    }
                    "exit" => {
                        call(
                            "pane.send_input",
                            json!({"pane_id":pane,"text":"exit","keys":["Enter"]}),
                        );
                    }
                    _ => {
                        call(
                            "pane.report_agent_session",
                            json!({"pane_id":pane,"agent":cli,"source":format!("herdr:{cli}"),"seq":2,"agent_session_id":"other","session_start_source":"clear"}),
                        );
                    }
                }
                let until = Instant::now() + Duration::from_secs(10);
                let terminal = loop {
                    let row = page();
                    if row["events"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v["event"]["type"] == "exited")
                    {
                        break row;
                    }
                    assert!(Instant::now() < until, "{cli}: {row}");
                    thread::sleep(Duration::from_millis(30));
                };
                let events = terminal["events"].as_array().unwrap();
                assert_eq!(
                    events.last().unwrap()["event"]["type"],
                    "exited",
                    "{terminal}"
                );
                assert_eq!(
                    events
                        .iter()
                        .filter(|v| v["event"]["action"] == "request_withdraw"
                            && v["event"]["request_id"] == id)
                        .count(),
                    1,
                    "{terminal}"
                );
                close();
                call(
                    "pane.set_remote_answers",
                    json!({"pane_id":pane,"enabled":false}),
                );
                assert_eq!(page()["events"], terminal["events"]);
                assert_eq!(page()["last_seq"], terminal["last_seq"]);
                break;
            }
            if n == 0 && mode == "handoff" {
                call("server.live_handoff", json!({}));
                wait_for_replacement_server_pid(
                    &runtime,
                    server.child.process_id().unwrap(),
                    Duration::from_secs(10),
                );
                wait_for_api(&api, Duration::from_secs(10));
                assert_eq!(
                    call("agent.requests", json!({"target":pane}))["requests"][0]["id"],
                    id
                );
            }
            let answer = if n == 0 {
                json!({"target":pane,"request_id":id,"decision":"allow"})
            } else {
                json!({"target":pane,"request_id":id,"answers":{"Color?":["Red"]}})
            };
            call("agent.answer", answer);
            let output = hook.wait_with_output().unwrap();
            assert!(
                output.status.success() && !output.stdout.is_empty(),
                "{output:?}"
            );
            let facts = wait(n * 2 + 2);
            assert_eq!(facts[n * 2 + 1]["action"], "request_withdraw");
            assert_eq!(facts[n * 2 + 1]["request_id"], id);
            if startup {
                assert_eq!(
                    fs::metadata(&transcript).ok().map(|m| m.len()),
                    (!missing).then_some(0)
                );
            }
        }
        call("server.stop", json!({}));
    }
}
