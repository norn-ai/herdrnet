//! Agent start and agent state for a stand-in agy that replays the screens
//! Antigravity CLI 1.5.28 showed on 2026-12-10 (see
//! `tests/fixtures/agent-screens/agy-1.5.28/`).

use super::harness::*;

const READY: &str = include_str!("../fixtures/agent-screens/agy-1.5.28/ready.txt");
const BACKGROUND_COMMAND_RUNNING: &str =
    include_str!("../fixtures/agent-screens/agy-1.5.28/background-command-running.txt");
const BACKGROUND_COMMAND_FINISHED: &str =
    include_str!("../fixtures/agent-screens/agy-1.5.28/background-command-finished.txt");

struct FakeAgy {
    bin: PathBuf,
    /// Created right before the stand-in draws its input box.
    drawn: PathBuf,
    /// Every line the stand-in read from its terminal.
    prompts: PathBuf,
}

/// Writes an `agy` that behaves like Antigravity CLI 1.5.28 where it
/// matters to Herdr. For `startup_seconds` it draws nothing, so the screen
/// still shows the shell line that launched it, and it discards whatever was
/// typed meanwhile, as agy loses a prompt typed before its input box is
/// live. Then it draws agy's input box and records each line it reads; the
/// line `background` draws agy's screen while a background command runs and
/// `finish` the screen after that command finished.
fn write_fake_agy(base: &Path, startup_seconds: u32) -> FakeAgy {
    use std::os::unix::fs::PermissionsExt;

    let bin = base.join("bin");
    let screens = base.join("agy-screens");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&screens).unwrap();
    // agy draws below the shell line that launched it; the captured screen
    // starts with that line, which is on the stand-in's screen already.
    let ready_box = READY
        .lines()
        .skip_while(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(screens.join("ready.txt"), ready_box + "\n").unwrap();
    fs::write(screens.join("running.txt"), BACKGROUND_COMMAND_RUNNING).unwrap();
    fs::write(screens.join("finished.txt"), BACKGROUND_COMMAND_FINISHED).unwrap();

    let drawn = base.join("agy-drawn");
    let prompts = base.join("agy-prompts");
    let script = format!(
        r#"#!/bin/sh
PATH=/usr/bin:/bin
export PATH
sleep {startup_seconds}
python3 -c 'import sys, termios; termios.tcflush(sys.stdin.fileno(), termios.TCIFLUSH)'
: > '{drawn}'
cat '{screens}/ready.txt'
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{prompts}'
  case "$line" in
    background) printf '\033[H\033[2J'; cat '{screens}/running.txt' ;;
    finish) printf '\033[H\033[2J'; cat '{screens}/finished.txt' ;;
  esac
done
"#,
        drawn = drawn.display(),
        screens = screens.display(),
        prompts = prompts.display(),
    );
    let agy = bin.join("agy");
    fs::write(&agy, script).unwrap();
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o755)).unwrap();
    FakeAgy {
        bin,
        drawn,
        prompts,
    }
}

fn start_agy(socket_path: &Path, name: &str, cwd: &Path) -> serde_json::Value {
    run_cli_json(
        socket_path,
        &[
            "agent",
            "start",
            name,
            "--kind",
            "agy",
            "--cwd",
            cwd.to_str().unwrap(),
            "--hidden",
            "--timeout",
            "30000",
        ],
    )
}

fn agent_status(socket_path: &Path, name: &str) -> String {
    run_cli_json(socket_path, &["agent", "get", name])["result"]["agent"]["agent_status"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn prompts_read(fake: &FakeAgy) -> String {
    fs::read_to_string(&fake.prompts).unwrap_or_default()
}

#[test]
fn agent_start_reports_a_slow_agy_ready_only_once_its_input_box_is_drawn() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    // Herdr waits 3 s after the launch before an agent may count as ready;
    // agy 1.5.28 took 4.8 to 5.3 s to draw its input box on a busy machine.
    let fake = write_fake_agy(&base, 7);
    let herdr = spawn_herdr_with_path(&config_home, &runtime_dir, &socket_path, Some(&fake.bin));
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let started = start_agy(&socket_path, "slow", &base);

    assert_eq!(started["result"]["agent"]["interactive_ready"], true);
    assert!(
        fake.drawn.exists(),
        "agent start reported agy ready before it drew its input box"
    );
    run_cli_json(&socket_path, &["agent", "prompt", "slow", "first task"]);
    assert!(
        wait_until(Duration::from_secs(5), Duration::from_millis(25), || {
            prompts_read(&fake).contains("first task")
        }),
        "the prompt sent right after agent start did not reach agy: {:?}",
        prompts_read(&fake)
    );

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn agy_stays_working_while_its_background_command_runs() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let fake = write_fake_agy(&base, 0);
    let herdr = spawn_herdr_with_path(&config_home, &runtime_dir, &socket_path, Some(&fake.bin));
    wait_for_socket(&socket_path, Duration::from_secs(5));
    start_agy(&socket_path, "tester", &base);

    run_cli_json(&socket_path, &["agent", "prompt", "tester", "background"]);
    assert!(
        wait_until(Duration::from_secs(5), Duration::from_millis(25), || {
            prompts_read(&fake).contains("background")
        }),
        "agy did not get the prompt"
    );
    // The screen now shows "● [17:53:27] sleep 30 && echo finished running"
    // under agy's input box, and nothing else changes on it.
    let mut statuses = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        statuses.push(agent_status(&socket_path, "tester"));
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        statuses[statuses.len() / 2..]
            .iter()
            .all(|status| status == "working"),
        "agy was not reported working while its background command ran: {statuses:?}"
    );

    run_cli_json(&socket_path, &["agent", "prompt", "tester", "finish"]);
    assert!(
        wait_until(Duration::from_secs(5), Duration::from_millis(50), || {
            agent_status(&socket_path, "tester") == "done"
        }),
        "agy was not reported done once its background command finished: {}",
        agent_status(&socket_path, "tester")
    );

    cleanup_spawned_herdr(herdr, base);
}
