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

#[test]
fn held_burst_survives_both_queues_or_reports_the_exit_gap() {
    let (mut feed, owner, file, path, _) = codex_snapshot();
    let mut rows = codex();
    for n in 0..17 {
        let name = if n == 0 {
            "one".to_owned()
        } else {
            format!("t{n}")
        };
        if n != 0 {
            rows.extend(start(&name));
        }
        rows.push(message(&name, &name, "final_answer", "sample"));
        rows.push(complete(&name, "sample"));
    }
    let data = lines(&rows);
    fs::write(&path, &data).unwrap();
    fs::remove_file(path).unwrap();
    let end = data.len() as u64;
    let poll = |scan: &mut Scan, binding: &Binding, held| {
        scan.read_verified(
            binding,
            owner,
            (file.try_clone().unwrap(), end),
            held,
            false,
            &Sweep::new(Instant::now()),
        );
    };
    let mut scan = Scan::default();
    poll(&mut scan, &feed.binding, true);
    assert!(scan.reader.as_ref().unwrap().events.is_empty());
    let mut exiting = Scan {
        reader: scan.reader.clone(),
        file: Some(file.try_clone().unwrap()),
        owner: Some(owner),
        verified_end: Some(end),
        ..Default::default()
    };
    poll(&mut scan, &feed.binding, false);
    feed.accept(scan, false);
    assert_eq!(feed.events.len(), 32);
    assert_eq!(feed.events.front().unwrap()["turn_id"], "one");
    let mut scan = feed.scan.take().unwrap();
    let state = scan.reader.clone();
    poll(&mut scan, &feed.binding, false);
    assert!(
        scan.reader == state,
        "unconsumed cache must stop file reads"
    );
    feed.accept(scan, false);
    let generation = feed.generation.clone();
    feed.advance_cursor(Some(&generation), Some(32));
    for _ in 0..2 {
        let mut scan = feed.scan.take().unwrap();
        poll(&mut scan, &feed.binding, false);
        feed.accept(scan, false);
    }
    assert!(feed.gaps(32).is_empty());
    assert_eq!(feed.events[30]["seq"], 33);
    assert_eq!(feed.events[31]["seq"], 34);
    assert_eq!(feed.events[31]["type"], "turn.ended");

    let mut closed = checking_feed("codex");
    closed.draining = true;
    exiting.drain(&closed.binding, &Default::default()).unwrap();
    closed.accept(exiting, false);
    assert_eq!(
        closed.status(&closed.terminal)["gaps"],
        json!([{"first_seq":1,"last_seq":3}])
    );
    assert_eq!(closed.events[31]["type"], "exited");
    assert_eq!(closed.events[31]["seq"], 35);
}

#[test]
fn cursor_only_releases_its_own_consumed_prefix() {
    let mut feed = checking_feed("codex");
    let generation = feed.generation.clone();
    for seq in 1..=32 {
        assert!(feed.cache(json!({"seq":seq})).is_none());
    }
    feed.advance_cursor(Some("other"), Some(32));
    feed.advance_cursor(Some(&generation), Some(33));
    let pending = feed.cache(json!({"seq":33})).unwrap();
    assert_eq!(feed.events[0]["seq"], 1);
    feed.advance_cursor(Some(&generation), Some(1));
    feed.advance_cursor(Some(&generation), Some(0));
    assert!(feed.cache(pending).is_none());
    assert_eq!(feed.events.front().unwrap()["seq"], 2);
    assert!(feed.cache(json!({"seq":34})).is_some());
    assert_eq!(feed.gaps(0), vec![json!({"first_seq":1,"last_seq":1})]);
    assert!(feed.gaps(1).is_empty());
    assert!(feed
        .cache(json!({"seq":34,"text":"x".repeat(CACHE_BYTES)}))
        .is_none());
    assert_eq!(feed.gaps(33), vec![json!({"first_seq":34,"last_seq":34})]);
}

#[test]
fn byte_pressure_preserves_pending_event_until_cursor_moves() {
    let mut feed = checking_feed("codex");
    let mut reader = Reader::new("codex", "main", 0);
    for seq in 1..=16 {
        reader
            .events
            .push_back(json!({"seq":seq,"text":"x".repeat(CACHE_BYTES/16)}));
    }
    feed.accept(
        Scan {
            reader: Some(reader),
            ..Default::default()
        },
        false,
    );
    assert!(feed.backpressured);
    assert_eq!(feed.events.len(), 15);
    let scan = feed.scan.take().unwrap();
    assert_eq!(scan.reader.as_ref().unwrap().events[0]["seq"], 16);
    let generation = feed.generation.clone();
    feed.advance_cursor(Some(&generation), Some(1));
    feed.accept(scan, false);
    assert!(!feed.backpressured);
    assert_eq!(feed.events[0]["seq"], 2);
    assert_eq!(feed.events[14]["seq"], 16);
    assert!(feed.gaps(1).is_empty());
}

#[test]
fn invalid_event_sequence_only_pauses_its_generation() {
    for bad in [
        json!({}),
        json!(false),
        Value::Null,
        json!({"seq":null}),
        json!({"seq":"3"}),
        json!({"seq":-1}),
        json!({"seq":0}),
        json!({"seq":1}),
        json!({"seq":2}),
        json!({"seq":4}),
        json!({"seq":u64::MAX}),
    ] {
        let mut feed = checking_feed("codex");
        let mut reader = Reader::new("codex", "main", 0);
        reader.events.extend([
            json!({"seq":1}),
            json!({"seq":2}),
            bad.clone(),
            json!({"seq":3,"text":"later"}),
        ]);
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            false,
        );
        assert_eq!(feed.paused, Some("invalid_event_sequence"), "{bad}");
        assert!(!feed.backpressured);
        assert_eq!(feed.through, 2);
        assert_eq!(feed.events.len(), 2);
        assert!(feed.gaps(0).is_empty());
        let mut scan = feed.scan.take().unwrap();
        assert!(scan.cache_full);
        scan.error = None;
        feed.accept(scan, false);
        let diag = feed.failure(Instant::now()).unwrap();
        assert_eq!(diag["reason"], "invalid_event_sequence");
        assert_eq!(diag["recovery"], "new_binding");
        assert_eq!(feed.through, 2);
        assert!(feed.retire(&Arc::new(Sweep::new(Instant::now()))));
        feed.ensure_exit();
        assert_eq!(feed.events.len(), 3);
        let exit = &feed.events[2];
        assert_eq!(exit["seq"], 3);
        assert_eq!(exit["type"], "exited");
        assert_eq!(exit["drain_error"], "invalid_event_sequence");
        assert_eq!(exit["drain_complete"], false);
        let mut other = checking_feed("codex");
        assert_ne!(other.generation, feed.generation);
        assert!(other.cache(json!({"seq":1})).is_none());
        assert_eq!(other.through, 1);
    }
}

#[test]
fn held_final_cannot_clear_an_invalid_sequence_failure_on_a_clean_scan() {
    let mut feed = checking_feed("codex");
    let mut reader = Reader::new("codex", "main", 0);
    reader.events.extend([
        json!({"seq":1,"type":"reply"}),
        json!({"type":"reply","phase":"final"}),
    ]);
    feed.accept(
        Scan {
            reader: Some(reader),
            ..Default::default()
        },
        false,
    );
    assert_eq!(feed.paused, Some("invalid_event_sequence"));

    // Holding the final prevents cache() from detecting its missing sequence again.
    let scan = feed.scan.take().unwrap();
    assert!(scan.error.is_none());
    feed.accept(scan, true);
    let mut feeds = Feeds::default();
    feeds.live.insert(feed.terminal.clone(), feed);
    let info = feeds.info();
    let active = &info["active"][0];
    assert_eq!(active["paused"], "invalid_event_sequence");
    assert_eq!(active["backpressured"], false);
    assert_eq!(active["last_seq"], 1);
    let failure = &info["integrations"]["codex"]["failures"][0];
    assert_eq!(failure["reason"], "invalid_event_sequence");
    assert_eq!(failure["recovery"], "new_binding");
}

#[test]
fn invalid_exit_sequence_cannot_rewind_the_cache_or_hide_exit() {
    for seq in [json!(null), json!(1), json!(2)] {
        let mut feed = checking_feed("codex");
        assert!(feed.cache(json!({"seq":1})).is_none());
        assert!(feed.cache(json!({"seq":2})).is_none());
        feed.draining = true;
        let mut reader = Reader::new("codex", "main", 0);
        reader
            .events
            .push_back(json!({"seq":seq,"type":"exited","drain_complete":true}));
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            false,
        );
        feed.ensure_exit();
        assert_eq!(feed.events.len(), 3);
        assert_eq!(feed.events[2]["seq"], 3);
        assert_eq!(feed.events[2]["drain_error"], "invalid_event_sequence");
    }
}

#[test]
fn last_sequence_is_reserved_for_a_cacheable_exit() {
    for bad in [
        json!({"type":"reply","seq":u64::MAX}),
        json!({"type":"exited","seq":u64::MAX,"turn_id":"x".repeat(CACHE_BYTES)}),
    ] {
        let mut feed = checking_feed("codex");
        feed.draining = true;
        feed.through = u64::MAX - 1;
        let mut reader = Reader::new("codex", "main", 0);
        reader.events.push_back(bad);
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            false,
        );
        feed.ensure_exit();
        assert_eq!(feed.events.len(), 1);
        assert_eq!(feed.events[0]["type"], "exited");
        assert_eq!(feed.events[0]["seq"], u64::MAX);
        assert_eq!(feed.events[0]["drain_error"], "invalid_event_sequence");
    }
}

#[test]
fn replacing_a_reader_cannot_reuse_a_consumed_sequence_in_place() {
    let mut feed = checking_feed("codex");
    let generation = feed.generation.clone();
    for text in ["first", "replacement"] {
        let mut reader = Reader::new("codex", "main", 0);
        let mut rows = codex();
        rows.push(message("one", "reply", "commentary", text));
        reader.poll(std::io::Cursor::new(lines(&rows)), false, false);
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            false,
        );
        feed.advance_cursor(Some(&generation), Some(1));
    }
    assert_eq!(feed.through, 1);
    assert_eq!(feed.events.len(), 1);
    assert_eq!(feed.events[0]["text"], "first");
    let mut feeds = Feeds::default();
    feeds.live.insert(feed.terminal.clone(), feed);
    let info = feeds.info();
    assert_eq!(
        info["integrations"]["codex"]["failures"][0]["reason"],
        "invalid_event_sequence"
    );
    assert_eq!(info["active"][0]["generation"], generation);
    assert_eq!(info["active"][0]["gaps"], json!([]));
}

fn full_codex_feed() -> (Feed, TranscriptOwner, std::fs::File, std::path::PathBuf) {
    let (mut feed, owner, file, path, _) = codex_snapshot();
    let mut rows = codex();
    for n in 0..30 {
        rows.push(message("one", &format!("p{n}"), "commentary", "cached"));
    }
    rows.push(message("one", "last", "final_answer", "cached"));
    rows.push(complete("one", "cached"));
    fs::write(&path, lines(&rows)).unwrap();
    pressure_tick(&mut feed, owner, &file, &Sweep::new(Instant::now()));
    assert!(feed.scan.as_ref().unwrap().cache_full);
    (feed, owner, file, path)
}

fn pressure_tick(feed: &mut Feed, owner: TranscriptOwner, file: &std::fs::File, sweep: &Sweep) {
    let mut scan = feed.scan.take().unwrap();
    scan.read_verified(
        &feed.binding,
        owner,
        (file.try_clone().unwrap(), file.metadata().unwrap().len()),
        false,
        false,
        sweep,
    );
    feed.accept(scan, false);
}

fn append_answer(writer: &mut std::fs::File, name: &str) {
    let mut rows = start(name);
    rows.push(message(name, name, "final_answer", name));
    rows.push(complete(name, name));
    writer.write_all(lines(&rows).as_bytes()).unwrap();
}

#[test]
fn pressure_detects_a_writer_before_it_appends_and_after_a_stale_index() {
    for stale in [false, true] {
        let (mut feed, owner, file, path) = full_codex_feed();
        let bound = file.metadata().unwrap().len();
        let sweep = Sweep::new(Instant::now());
        if stale {
            sweep.writers.verify("codex", "main", owner).unwrap();
        }
        let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
        fs::remove_file(path).unwrap();
        if stale {
            append_answer(&mut writer, "disputed");
        }
        pressure_tick(&mut feed, owner, &file, &sweep);
        assert_eq!(feed.paused, Some("writer_conflict"));
        let scan = feed.scan.as_ref().unwrap();
        assert!(scan.contested);
        assert_eq!(scan.verified_end, Some(bound));
        if !stale {
            append_answer(&mut writer, "disputed");
        }
        drop(writer);
        let generation = feed.generation.clone();
        feed.advance_cursor(Some(&generation), Some(32));
        for _ in 0..3 {
            pressure_tick(&mut feed, owner, &file, &Sweep::new(Instant::now()));
        }
        assert_eq!(feed.through, 32);
        assert!(feed.events.iter().all(|e| e["turn_id"] == "one"));
        assert_eq!(feed.paused, Some("waiting_for_clean_turn"));
    }
}

#[test]
fn pressure_preserves_clean_turns_on_both_sides_of_a_conflict() {
    let (mut feed, owner, file, path) = full_codex_feed();
    let before = feed.scan.as_ref().unwrap().reader.clone();
    let append = |name| {
        append_answer(
            &mut OpenOptions::new().append(true).open(&path).unwrap(),
            name,
        )
    };
    let tick = |feed: &mut Feed| pressure_tick(feed, owner, &file, &Sweep::new(Instant::now()));
    append("before");
    tick(&mut feed);
    let clean = file.metadata().unwrap().len();
    let scan = feed.scan.as_ref().unwrap();
    assert!(scan.reader == before);
    assert_eq!(scan.verified_end, Some(clean));
    let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
    append_answer(&mut writer, "disputed");
    tick(&mut feed);
    assert_eq!(feed.paused, Some("writer_conflict"));
    assert_eq!(feed.scan.as_ref().unwrap().verified_end, Some(clean));
    drop(writer);
    tick(&mut feed);
    let recovered = feed.scan.as_ref().unwrap();
    assert!(!recovered.contested);
    assert_eq!(recovered.verified_end, Some(file.metadata().unwrap().len()));
    append("after");
    fs::remove_file(path).unwrap();
    tick(&mut feed);
    assert_eq!(feed.through, 32);
    let generation = feed.generation.clone();
    feed.advance_cursor(Some(&generation), Some(32));
    for _ in 0..3 {
        tick(&mut feed);
    }
    let delivered: Vec<_> = feed
        .events
        .iter()
        .filter(|e| e.seq > 32)
        .map(|e| (&e["turn_id"], &e["type"]))
        .collect();
    assert_eq!(
        json!(delivered),
        json!([
            ["before", "reply"],
            ["before", "turn.ended"],
            ["after", "reply"],
            ["after", "turn.ended"]
        ])
    );
    assert!(feed.gaps(32).is_empty());
}

#[test]
fn pressure_exit_during_conflict_drains_through_the_last_clean_sample() {
    let (mut feed, owner, file, path) = full_codex_feed();
    append_answer(
        &mut OpenOptions::new().append(true).open(&path).unwrap(),
        "verified-under-pressure",
    );
    pressure_tick(&mut feed, owner, &file, &Sweep::new(Instant::now()));
    let clean = file.metadata().unwrap().len();
    let writer = append_competing_turn(&path);
    pressure_tick(&mut feed, owner, &file, &Sweep::new(Instant::now()));
    drop(writer);
    let mut scan = feed.scan.take().unwrap();
    assert!(scan.contested);
    feed.draining = true;
    scan.drain(&feed.binding, &Default::default()).unwrap();
    feed.accept(scan, false);
    assert_eq!(feed.events[29]["text"], "verified-under-pressure");
    assert_eq!(feed.events[30]["type"], "turn.ended");
    let exit = &feed.events[31];
    assert_eq!(exit["type"], "exited");
    assert_eq!(exit["drain_limit_bytes"], clean);
    assert_eq!(exit["writer_issue"], "writer_conflict");
    assert_eq!(exit["seq"], 35);
    assert!(feed.gaps(32).is_empty());
}

#[test]
fn synthetic_exit_does_not_fill_an_oversized_trailing_gap() {
    let mut feed = checking_feed("codex");
    assert!(feed.cache(json!({"seq":1,"type":"reply"})).is_none());
    assert!(feed
        .cache(json!({"seq":2,"text":"x".repeat(CACHE_BYTES)}))
        .is_none());
    assert_eq!(feed.paused, Some("event_too_large"));
    assert_eq!(feed.through, 2);
    assert_eq!(feed.events.back().unwrap().seq, 1);
    feed.ensure_exit();
    assert_eq!(feed.events.len(), 2);
    assert_eq!(feed.events[1]["seq"], 3);
    assert_eq!(feed.events[1]["type"], "exited");
    assert_eq!(feed.events[1]["drain_error"], "event_too_large");
    assert_eq!(feed.events[1]["drain_complete"], false);
    assert_eq!(feed.gaps(1), vec![json!({"first_seq":2,"last_seq":2})]);
}

#[test]
fn pinned_cache_does_not_restamp_or_reserialize_pending_events() {
    for (count, size) in [(32, 1), (1, 200 * 1024)] {
        let mut feed = checking_feed("codex");
        let mut reader = Reader::new("codex", "main", 0);
        for seq in 1..=count {
            reader
                .events
                .push_back(json!({"seq":seq,"text":"a".repeat(size)}));
        }
        reader
            .events
            .push_back(json!({"seq":count+1,"text":"b".repeat(900*1024)}));
        feed.accept(
            Scan {
                reader: Some(reader),
                ..Default::default()
            },
            false,
        );
        assert!(feed.backpressured);
        let mut scan = feed.scan.take().unwrap();
        let pending = &mut scan.reader.as_mut().unwrap().events[0];
        if count == 32 {
            assert!(pending.get("committed_at_ms").is_none());
        }
        pending["committed_at_ms"] = json!(-1);
        for _ in 0..3 {
            feed.accept(scan, false);
            scan = feed.scan.take().unwrap();
            assert_eq!(
                scan.reader.as_ref().unwrap().events[0]["committed_at_ms"],
                -1
            );
        }
        let generation = feed.generation.clone();
        feed.advance_cursor(Some(&generation), Some(count));
        feed.accept(scan, false);
        assert_eq!(feed.through, count + 1);
        assert_ne!(feed.events.back().unwrap()["committed_at_ms"], -1);
    }
}

#[test]
fn pressure_recovers_unchanged_boundary_before_clean_growth() {
    let (mut feed, owner, file, path) = full_codex_feed();
    let tick = |f: &mut Feed| pressure_tick(f, owner, &file, &Sweep::new(Instant::now()));
    let writer = OpenOptions::new().append(true).open(&path).unwrap();
    tick(&mut feed);
    assert_eq!(feed.paused, Some("writer_conflict"));
    drop(writer);
    tick(&mut feed);
    assert!(!feed.scan.as_ref().unwrap().contested);
    append_answer(
        &mut OpenOptions::new().append(true).open(&path).unwrap(),
        "clean",
    );
    fs::remove_file(path).unwrap();
    tick(&mut feed);
    let generation = feed.generation.clone();
    feed.advance_cursor(Some(&generation), Some(32));
    for _ in 0..3 {
        tick(&mut feed);
    }
    assert_eq!(feed.events[30]["text"], "clean");
    assert_eq!(feed.through, 34);
}

#[test]
fn agy_pressure_uses_the_live_lock_without_an_exit_scan() {
    let Some(home) = isolated_home("agy_pressure_uses_the_live_lock_without_an_exit_scan") else {
        return;
    };
    let dir = home.join(".gemini/antigravity-cli/presence");
    fs::create_dir_all(&dir).unwrap();
    let lock = std::fs::File::create(dir.join("main.lock")).unwrap();
    lock.lock().unwrap();
    let (_, owner, file, path, _) = codex_snapshot();
    let feed = checking_feed("agy");
    let rows = candidate_rows("agy");
    fs::write(&path, lines(&rows)).unwrap();
    fs::remove_file(path).unwrap();
    let end = file.metadata().unwrap().len();
    assert_eq!(Scan::recheck(&feed.binding, owner), Err("writer_conflict"));
    // Inject an already verified live descriptor. Only exit uses the process index.
    let mut scan = Scan {
        cache_full: true,
        ..Default::default()
    };
    scan.read_verified(
        &feed.binding,
        owner,
        (file, end),
        false,
        false,
        &Sweep::new(Instant::now()),
    );
    assert_eq!(scan.error, None);
    assert_eq!(scan.verified_end, Some(end));
    assert!(scan.reader.is_none());
}
