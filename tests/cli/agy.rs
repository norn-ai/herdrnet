//! Agent start and agent state for a stand-in agy that replays the screens
//! Antigravity CLI 1.5.28 showed on 2026-12-10 (see
//! `tests/fixtures/agent-screens/agy-1.5.28/`).

use super::harness::*;

const READY: &str = include_str!("../fixtures/agent-screens/agy-1.5.28/ready.txt");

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
/// live. Then it draws agy's input box and records each line it reads.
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
