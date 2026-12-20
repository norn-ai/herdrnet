use super::*;
use crate::transcript::tests::{candidate_rows, codex, complete, lines, message, start};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, Write},
    path::Path,
    process::{Command, Stdio},
};

#[test]
fn live_recovery_preserves_pending_final_and_end() {
    recover_held_final(true);
}

#[test]
fn live_recovery_preserves_events_held_by_accept() {
    recover_held_final(false);
}

fn recover_held_final(held_in_parser: bool) {
    let (mut feed, owner, file, path, end) = codex_snapshot();
    let now = Instant::now();
    let mut scan = Scan::default();
    scan.read_verified(
        &feed.binding,
        owner,
        (file.try_clone().unwrap(), end),
        held_in_parser,
        false,
        &Sweep::new(now),
    );
    feed.accept(scan, true);
    assert!(feed.events.is_empty());
    let mut scan = feed.scan.take().unwrap();
    let trusted = scan.reader.clone();
    assert_eq!(
        trusted.as_ref().unwrap().events.len(),
        if held_in_parser { 0 } else { 2 }
    );
    let stale = Sweep::new(now + CONFLICT_INTERVAL);
    stale.writers.verify("codex", "main", owner).unwrap();
    let writer = append_competing_turn(&path);
    let grown = writer.metadata().unwrap().len();
    scan.read_verified(
        &feed.binding,
        owner,
        (file.try_clone().unwrap(), grown),
        false,
        false,
        &stale,
    );
    assert!(scan.contested);
    assert_eq!(scan.error, Some("writer_conflict"));
    assert_eq!(scan.verified_end, Some(end));
    assert!(scan.reader == trusted);
    feed.accept(scan, false);
    assert!(feed.events.is_empty());
    drop(writer);
    for tick in 2..=4 {
        let mut scan = feed.scan.take().unwrap();
        let held = tick == 2;
        scan.read_verified(
            &feed.binding,
            owner,
            (file.try_clone().unwrap(), grown),
            false,
            held,
            &Sweep::new(now + CONFLICT_INTERVAL * tick),
        );
        feed.accept(scan, held);
        assert_eq!(feed.events.len(), if held { 0 } else { 2 });
    }
    assert_eq!(feed.paused, Some("waiting_for_clean_turn"));
    assert_eq!(feed.events[0]["phase"], "final");
    assert_eq!(feed.events[0]["text"], "verified");
    assert_eq!(feed.events[1]["type"], "turn.ended");
    assert_eq!(feed.events[1]["seq"], 2);
}

#[test]
fn contested_first_batch_with_file_and_reader_cannot_drain() {
    let (feed, owner, file, path, _) = codex_snapshot();
    fs::remove_file(path).unwrap();
    for reason in ["writer_conflict", "writer_check_failed"] {
        let mut scan = Scan {
            owner: Some(owner),
            reader: Some(Reader::new("codex", "main", 0)),
            file: Some(file.try_clone().unwrap()),
            contested: true,
            error: Some(reason),
            ..Default::default()
        };
        let before = scan.reader.clone();
        assert_eq!(scan.drain(&feed.binding, &Default::default()), Err(reason));
        assert!(scan.reader == before);
    }
}

// The registry is process-global. Give only this child a synthetic HOME.
fn isolated_home(test: &str) -> Option<std::path::PathBuf> {
    const CHILD: &str = "HERDR_CONFLICT_TEST_HOME";
    if let Some(path) = std::env::var_os(CHILD) {
        return Some(path.into());
    }
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(generation());
    fs::create_dir(&root).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("app::transcripts::tests::conflict::{test}"),
        ])
        .env(CHILD, &root)
        .env("HOME", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && out.contains("1 passed"),
        "{out}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    None
}

fn ticks(pid: u32) -> u64 {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .unwrap()
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn claude_rolls_back_text_and_tool_evidence_after_a_late_claim() {
    let Some(home) = isolated_home("claude_rolls_back_text_and_tool_evidence_after_a_late_claim")
    else {
        return;
    };
    let dir = home.join(".claude/sessions");
    fs::create_dir_all(&dir).unwrap();
    let mut feed = checking_feed("claude");
    let (_, owner, file, path, _) = codex_snapshot();
    let rows = candidate_rows("claude");
    let prefix = lines(&rows[..2]);
    fs::write(&path, &prefix).unwrap();
    let now = Instant::now();
    let mut scan = Scan::default();
    scan.read_verified(
        &feed.binding,
        owner,
        (file.try_clone().unwrap(), prefix.len() as u64),
        false,
        false,
        &Sweep::new(now),
    );
    assert_eq!(scan.error, None);
    let before = scan.reader.clone();
    let sweep = Sweep::new(now + CONFLICT_INTERVAL);
    sweep.writers.verify("claude", "main", owner).unwrap();
    let pid = std::process::id();
    let claim = json!({
        "pid":pid,"procStart":ticks(pid).to_string(),"kind":"interactive",
        "entrypoint":"sdk-cli","sessionId":"main"
    });
    fs::write(dir.join(format!("{pid}.json")), claim.to_string()).unwrap();
    append(&path, &lines(&rows[2..]));
    fs::remove_file(path).unwrap();
    let len = file.metadata().unwrap().len();
    scan.read_verified(&feed.binding, owner, (file, len), false, false, &sweep);
    assert_eq!(scan.error, Some("writer_conflict"));
    assert_eq!(scan.verified_end, Some(prefix.len() as u64));
    assert!(scan.contested && scan.reader == before);
    feed.accept(scan, false);
    assert!(feed.events.is_empty());
}

fn append(path: &Path, text: &str) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

#[test]
fn agy_exit_rechecks_presence_after_reading_a_new_tail() {
    let Some(home) = isolated_home("agy_exit_rechecks_presence_after_reading_a_new_tail") else {
        return;
    };
    let dir = home.join(".gemini/antigravity-cli/presence");
    fs::create_dir_all(&dir).unwrap();
    let path_lock = dir.join("main.lock");
    fs::write(&path_lock, "").unwrap();
    for (conflict, grow) in [(false, true), (true, true), (true, false)] {
        let feed = checking_feed("agy");
        let (_, owner, file, path, _) = codex_snapshot();
        let rows = candidate_rows("agy");
        let prefix = lines(&rows[..1]);
        fs::write(&path, &prefix).unwrap();
        let mut scan = Scan::default();
        scan.read_verified(
            &feed.binding,
            owner,
            (file, prefix.len() as u64),
            false,
            false,
            &Sweep::new(Instant::now()),
        );
        assert_eq!(scan.error, None);
        let stale = platform::WriterChecks::default();
        // Prime the shared descriptor index before the lock fd exists.
        stale.verify("codex", "main", owner).unwrap();
        let lock = OpenOptions::new().write(true).open(&path_lock).unwrap();
        if conflict {
            lock.lock().unwrap();
            let fresh = platform::WriterChecks::default();
            assert_eq!(fresh.verify("agy", "main", owner), Err("writer_conflict"));
            let me = std::process::id();
            let original = TranscriptOwner {
                pid: me,
                born: ticks(me),
                ..owner
            };
            assert_eq!(fresh.verify("agy", "main", original), Ok(()));
            assert_eq!(
                fresh.verify(
                    "agy",
                    "main",
                    TranscriptOwner {
                        born: 0,
                        ..original
                    }
                ),
                Err("writer_conflict")
            );
        }
        assert_eq!(stale.verify("agy", "main", owner), Ok(()));
        // With no growth there is no post-read check to mask a missing
        // precheck. The competing lock must still appear on exited.
        let current = platform::WriterChecks::default();
        if grow {
            append(&path, &lines(&rows[1..]));
        }
        fs::remove_file(path).unwrap();
        scan.drain(&feed.binding, if grow { &stale } else { &current })
            .unwrap();
        let events = scan.reader.unwrap().events;
        let exit = events.back().unwrap();
        assert_eq!(exit["drain_complete"], true);
        if conflict {
            assert_eq!(events.len(), 1);
            assert_eq!(exit["writer_issue"], "writer_conflict");
            assert_eq!(exit["tail_excluded"], grow);
            assert_eq!(exit["drain_limit_bytes"], prefix.len());
        } else {
            assert_eq!(events.len(), 5);
            assert!(exit.get("writer_issue").is_none());
        }
    }
}

#[test]
fn recovery_reads_the_unconsumed_verified_prefix_before_the_gap() {
    let (feed, owner, file, path, _) = codex_snapshot();
    let mut extra = start("second");
    extra.push(message("second", "f", "final_answer", "also verified"));
    extra.push(complete("second", "also verified"));
    append(&path, &lines(&extra));
    let bound = file.metadata().unwrap().len();
    let mut scan = Scan::default();
    scan.poll_file(
        &feed.binding,
        owner,
        (file.try_clone().unwrap(), bound),
        true,
        false,
    );
    assert_eq!(scan.verified_end, Some(bound));
    let writer = append_competing_turn(&path);
    let end = writer.metadata().unwrap().len();
    drop(writer);
    scan.contested = true;
    scan.poll_file(&feed.binding, owner, (file, end), false, false);
    let events = scan.reader.unwrap().events;
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["text"], "verified");
    assert_eq!(events[2]["text"], "also verified");
    assert_eq!(events[3]["type"], "turn.ended");
}

#[test]
fn reparented_pre_exec_writer_keeps_the_verified_exit_sequence() {
    // A separate subreaper adopts and reaps the grandchild. Pipes keep it
    // between fork and exec until the drain has actually finished.
    let (mut feed, mut owner, file, path, _) = codex_snapshot();
    let mut rows = codex();
    rows.extend([
        message("one", "p", "commentary", "progress"),
        message("one", "f", "final_answer", "verified"),
        complete("one", "verified"),
    ]);
    fs::write(&path, lines(&rows)).unwrap();
    let end = file.metadata().unwrap().len();
    let mut helper = Command::new("python3")
        .args([
            "-I",
            "-c",
            r#"
import ctypes, os, sys
if ctypes.CDLL(None).prctl(36, 1, 0, 0, 0): raise RuntimeError('PR_SET_CHILD_SUBREAPER')
r,w=os.pipe()
owner=os.fork()
if owner==0:
    fd=os.open(sys.argv[1],os.O_WRONLY|os.O_APPEND)
    print(os.getpid(),flush=True)
    if not os.read(0,1): os._exit(1)
    child=os.fork()
    if child==0:
        os.write(w,str(os.getpid()).encode())
        os.read(0,1)
        os._exit(0)
    os._exit(0)
os.close(w)
if os.waitpid(owner,0)[1]: sys.exit(1)
child=int(os.read(r,64))
print(child,flush=True)
sys.exit(os.waitpid(child,0)[1])
"#,
        ])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ids = BufReader::new(helper.stdout.take().unwrap()).lines();
    owner.pid = ids.next().unwrap().unwrap().parse().unwrap();
    owner.born = ticks(owner.pid);
    let mut scan = Scan::default();
    scan.read_verified(
        &feed.binding,
        owner,
        (file, end),
        true,
        false,
        &Sweep::new(Instant::now()),
    );
    assert_eq!(scan.verified_end, Some(end));
    feed.accept(scan, true);
    helper.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    let child: u32 = ids.next().unwrap().unwrap().parse().unwrap();
    let stat = fs::read_to_string(format!("/proc/{child}/stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    assert_eq!(fields[1].parse::<u32>().unwrap(), helper.id());
    assert_ne!(fields[6].parse::<u32>().unwrap() & 0x40, 0);
    fs::remove_file(path).unwrap();
    let mut scan = feed.scan.take().unwrap();
    let result = scan.drain(&feed.binding, &Default::default());
    assert!(helper.wait().unwrap().success());
    result.unwrap();
    feed.draining = true;
    feed.accept(scan, false);
    assert_eq!(feed.events.len(), 4);
    assert_eq!(feed.events[0]["phase"], "progress");
    assert_eq!(feed.events[1]["phase"], "final");
    assert_eq!(feed.events[1]["text"], "verified");
    assert_eq!(feed.events[2]["type"], "turn.ended");
    let exit = &feed.events[3];
    assert_eq!(exit["type"], "exited");
    assert_eq!(exit["writer_issue"], "writer_conflict");
    assert_eq!(exit["drain_limit_bytes"], end);
    assert_eq!(exit["drain_complete"], true);
}
