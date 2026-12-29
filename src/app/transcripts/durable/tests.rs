use super::*;
use crate::events::AppEvent;
use crate::transcript::tests::{candidate_rows, lines};
use std::{fs, io::Write, os::unix::fs::MetadataExt};

#[test]
fn gap_waits_for_two_free_codex_slots() {
    use crate::transcript::tests::{codex, message};
    let mut rows = codex();
    for n in 0..31 {
        rows.push(message("one", &format!("msg{n}"), "commentary", "ready"));
    }
    rows.push(message("one", "candidate", "final_answer", "tentative"));
    let mut r = Reader::new("codex", "main", 0);
    r.decisions = Some(Vec::new());
    r.poll(std::io::Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 31);
    r.resume_after_conflict(r.offset, r.offset);
    r.poll(std::io::Cursor::new(lines(&rows)), false, false);
    assert!(r.backpressured);
    assert_eq!(r.events.len(), 31);
    r.events.clear();
    r.poll(std::io::Cursor::new(lines(&rows)), false, false);
    assert_eq!(r.events.len(), 2);
    assert_eq!(r.events[1]["type"], "turn.ended");
}
#[test]
fn codex_isolation_terminates_the_open_turn_only_once() {
    use crate::transcript::tests::{codex, message, start};
    for trigger in ["bad_phase", "next", "gap"] {
        let mut rows = codex();
        let mut r = Reader::new("codex", "main", 0);
        r.decisions = Some(Vec::new());
        r.poll(std::io::Cursor::new(lines(&rows)), false, false);
        match trigger {
            "bad_phase" => rows.push(message("one", "id", "hidden", "private")),
            "next" => rows.extend(start("two")),
            _ => r.resume_after_conflict(r.offset, r.offset),
        }
        for _ in 0..2 {
            r.poll(std::io::Cursor::new(lines(&rows)), false, false);
        }
        assert_eq!(r.events.len(), 1, "{trigger}");
        let e = &r.events[0];
        assert_eq!(e["type"], "turn.ended");
        assert_eq!(e["reason"], "unconfirmed");
        assert_eq!(e["evidence"], "isolated");
        assert_eq!(e["turn_id"], "one");
        assert_eq!(e["inputs"], json!(["input-one"]));
    }
}

#[test]
fn restored_isolation_stays_visible_without_diagnostic_history() {
    for cli in ["agy", "claude", "codex"] {
        let mut r = Reader::new(cli, "main", 0);
        let bytes = if cli == "codex" {
            lines(&crate::transcript::tests::codex())
        } else {
            lines(&candidate_rows(cli))
        };
        r.resume_after_conflict(0, bytes.len() as u64);
        r.poll(std::io::Cursor::new(&bytes), false, false);
        assert_eq!(r.readiness(), Some("waiting_for_clean_turn"));
        let mut restored: Reader = serde_json::from_value(json!(r)).unwrap();
        restored.poll(std::io::Cursor::new(&bytes), false, false);
        assert_eq!(
            restored.readiness(),
            Some("waiting_for_clean_turn"),
            "{cli}"
        );
    }
}

fn fixture() -> (std::path::PathBuf, Store, String) {
    let path = std::env::temp_dir().join(generation());
    let mut db = Store::open(&path).unwrap();
    let log = db.register("instance", "reader", &json!({})).unwrap()["log_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (path, db, log)
}
#[test]
fn restored_first_turn_survives_two_missing_reports_and_every_commit_boundary() {
    for cut in 0..=6 {
        let (root, mut db, log) = fixture();
        let path = root.join("source");
        let mut rows = candidate_rows("agy");
        rows.truncate(2);
        fs::write(&path, lines(&rows)).unwrap();
        let file = fs::File::open(&path).unwrap();
        let meta = file.metadata().unwrap();
        let owner = TranscriptOwner {
            pid: 1,
            born: 2,
            device: meta.dev(),
            inode: meta.ino(),
            since: 0,
        };
        let mut lane = Lane::load(&db, &log).unwrap();
        let b = Binding {
            cli: "agy".into(),
            child: 1,
            session: "main".into(),
            epoch: 1,
        };
        let poll = |lane: &mut Lane, db: &mut Store, confirmed| {
            lane.page(
                db,
                &log,
                &b,
                (
                    owner,
                    file.try_clone().unwrap(),
                    file.metadata().unwrap().len(),
                ),
                confirmed,
                false,
                &Sweep::new(Instant::now()),
            )
        };
        for phase in 0..=6 {
            if phase == cut {
                drop(db);
                db = Store::open(&root).unwrap();
                lane = Lane::load(&db, &log).unwrap();
            }
            match phase {
                0 | 1 => {
                    poll(&mut lane, &mut db, false).unwrap();
                    assert_eq!(lane.rev, 1);
                    assert_eq!(db.checkpoint(&log).unwrap().1["pending"], 0);
                    assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 0);
                }
                2 => {
                    poll(&mut lane, &mut db, true).unwrap();
                }
                3 => {
                    assert_eq!(
                        db.read(&log, "reader", None).unwrap()["events"][0]["event"]["text"],
                        "waiting"
                    );
                }
                4 => {
                    db.ack(&log, "reader", 1).unwrap();
                }
                5 => {
                    rows[0]["step_index"] = json!(2);
                    rows[1]["step_index"] = json!(3);
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap()
                        .write_all(lines(&rows).as_bytes())
                        .unwrap();
                }
                _ => {
                    poll(&mut lane, &mut db, true).unwrap();
                }
            }
        }
        let result = db.read(&log, "reader", None).unwrap();
        assert_eq!(result["last_seq"], 2);
        assert_eq!(result["events"][0]["event"]["step_index"], 3);
        assert_eq!(
            db.read(&log, "reader", Some(0)).unwrap()["events"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(!fs::read(root.join("events.db"))
            .unwrap()
            .windows(7)
            .any(|w| w == b"private"));
        let old = lane.rev;
        assert!(lane
            .page(
                &mut db,
                &log,
                &b,
                (
                    TranscriptOwner { inode: 0, ..owner },
                    file.try_clone().unwrap(),
                    meta.len()
                ),
                true,
                false,
                &Sweep::new(Instant::now())
            )
            .is_err());
        assert_eq!(lane.rev, old);
        fs::remove_dir_all(root).unwrap();
    }
}
#[test]
fn typed_ingress_rejects_free_text_and_cannot_resurrect_a_request() {
    let (root, mut db, log) = fixture();
    let mut v = json!({"version":1,"log_id":log,"session_id":"main","turn_id":"a","id":"call","action":"request_open","request_id":5});
    let send = |db: &mut Store, v: Value, waiting| {
        ingest(db, serde_json::from_value(v).unwrap(), "main", waiting)
    };
    assert_eq!(send(&mut db, v.clone(), true).unwrap()["seq"], 1);
    assert_eq!(send(&mut db, v.clone(), true).unwrap()["seq"], 1);
    assert_eq!(send(&mut db, v.clone(), false).unwrap()["seq"], 2);
    assert_eq!(send(&mut db, v.clone(), false).unwrap()["seq"], 2);
    assert_eq!(
        db.read(&log, "reader", None).unwrap()["events"][1]["event"]["action"],
        "request_withdraw"
    );
    assert_eq!(send(&mut db, v.clone(), true).unwrap()["seq"], 2);
    for (k, bad) in [
        ("id", json!("")),
        ("id", json!("x".repeat(257))),
        ("turn_id", json!("private content")),
        ("request_id", Value::Null),
    ] {
        let mut invalid = v.clone();
        invalid[k] = bad;
        assert_eq!(
            send(&mut db, invalid, true),
            Err(Failure(if k == "request_id" {
                "invalid_fact"
            } else {
                "invalid_source"
            }))
        );
    }
    v["text"] = json!("private");
    assert!(serde_json::from_value::<Ingest>(v.clone()).is_err());
    v.as_object_mut().unwrap().remove("text");
    v["action"] = json!("reply");
    assert!(serde_json::from_value::<Ingest>(v.clone()).is_err());
    v["action"] = json!("completed");
    v["session_id"] = json!("other");
    assert!(send(&mut db, v.clone(), true).is_err());
    v["session_id"] = json!("main");
    v["version"] = json!(0);
    assert!(send(&mut db, v, true).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn durable_methods_negotiate_separately_from_legacy_reports() {
    use crate::api::schema::Request;
    for (method, params) in [
        (
            "agent.events.open",
            json!({"target":"w1:p1","instance":"a","session_id":"session","reader":"r","start":"process"}),
        ),
        ("agent.events", json!({"log_id":"log","reader":"r"})),
        (
            "agent.ack",
            json!({"log_id":"log","reader":"r","through":1}),
        ),
        (
            "agent.ingest",
            json!({"version":1,"log_id":"log","session_id":"s","turn_id":"t","action":"tool_start","id":"call"}),
        ),
    ] {
        let req: Request =
            serde_json::from_value(json!({"id":"test","method":method,"params":params})).unwrap();
        assert_eq!(serde_json::to_value(req).unwrap()["method"], method);
    }
}

fn synthetic_owner(file: &fs::File) -> TranscriptOwner {
    let m = file.metadata().unwrap();
    TranscriptOwner {
        pid: 1,
        born: 2,
        device: m.dev(),
        inode: m.ino(),
        since: 0,
    }
}
fn binding(cli: &str) -> Binding {
    Binding {
        cli: cli.into(),
        session: "main".into(),
        child: 1,
        epoch: 1,
    }
}
#[test]
fn checkpoint_detects_rewrite_truncation_and_foreign_owners() {
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    let rows = candidate_rows("agy");
    let text = lines(&rows);
    fs::write(&path, &text).unwrap();
    let f = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&f);
    let len = text.len() as u64;
    let b = binding("agy");
    let mut lane = Lane::default();
    let call = |l: &mut Lane, db: &mut Store, o, end| {
        l.page(
            db,
            &log,
            &b,
            (o, f.try_clone().unwrap(), end),
            true,
            false,
            &Sweep::new(Instant::now()),
        )
    };
    assert_eq!(
        call(
            &mut lane,
            &mut db,
            TranscriptOwner { device: 0, ..owner },
            len
        ),
        Err(Failure("source_changed"))
    );
    assert_eq!(
        call(&mut lane, &mut db, owner, len + 1),
        Err(Failure("file_truncated"))
    );
    call(&mut lane, &mut db, owner, len).unwrap();
    let mut lane = Lane::load(&db, &log).unwrap();
    assert_eq!(
        call(&mut lane, &mut db, TranscriptOwner { pid: 9, ..owner }, len),
        Err(Failure("source_changed"))
    );
    assert_eq!(
        call(&mut lane, &mut db, owner, len - 1),
        Err(Failure("file_truncated"))
    );
    fs::write(&path, text.replace("waiting", "changed")).unwrap();
    assert_eq!(
        call(&mut lane, &mut db, owner, len),
        Err(Failure("source_changed"))
    );
    assert_eq!(lane.rev, 1);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn pending_claude_block_is_only_a_position_until_tool_proof() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    let mut rows = candidate_rows("claude");
    rows[1]["message"]["content"][0]["text"] = json!("candidate-secret");
    fs::write(&path, lines(&rows[..2])).unwrap();
    let file = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&file);
    let b = binding("claude");
    let read = |l: &mut Lane, db: &mut Store| {
        l.page(
            db,
            &log,
            &b,
            (
                owner,
                file.try_clone().unwrap(),
                file.metadata().unwrap().len(),
            ),
            true,
            false,
            &Sweep::new(Instant::now()),
        )
        .unwrap()
    };
    read(&mut Lane::default(), &mut db);
    let (_, state) = db.checkpoint(&log).unwrap();
    assert!(state["pending"].is_number());
    assert!(state["position"].is_null());
    assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 0);
    assert!(!fs::read(root.join("events.db"))
        .unwrap()
        .windows(16)
        .any(|v| v == b"candidate-secret"));
    fs::write(&path, lines(&rows[..3])).unwrap();
    let mut l = Lane::load(&db, &log).unwrap();
    read(&mut l, &mut db);
    assert_eq!(
        db.read(&log, "reader", None).unwrap()["events"][0]["event"]["text"],
        "candidate-secret"
    );
    // A rewind must leave the ID history at the same boundary as the
    // reader. Even a subsequent reopen must see exactly one copy of each ID.
    let mut l = Lane::load(&db, &log).unwrap();
    let safe = l.saved["position"].clone();
    fs::write(&path, lines(&rows[..4])).unwrap();
    read(&mut l, &mut db);
    let mut l = Lane::load(&db, &log).unwrap();
    assert_eq!(l.saved["position"], safe);
    assert!(l.saved["pending"].is_number());
    fs::write(&path, lines(&rows[..5])).unwrap();
    read(&mut l, &mut db);
    let _ = Lane::load(&db, &log).unwrap();
    assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 2);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn retirement_pages_a_frozen_tail_before_exit_and_never_appends_later_bytes() {
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    use crate::transcript::tests::{codex, message};
    let mut all = codex();
    for n in 1..=95 {
        all.push(message("one", &n.to_string(), "commentary", "public"));
    }
    fs::write(&path, lines(&all[..1])).unwrap();
    let file = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&file);
    let mut lane = Lane::default();
    let b = binding("codex");
    lane.page(
        &mut db,
        &log,
        &b,
        (owner, file, lines(&all[..1]).len() as u64),
        true,
        false,
        &Sweep::new(Instant::now()),
    )
    .unwrap();
    fs::write(&path, lines(&all)).unwrap();
    // Verify the backlog while the original writer still owns the file.
    lane.page(
        &mut db,
        &log,
        &b,
        (
            owner,
            fs::File::open(&path).unwrap(),
            path.metadata().unwrap().len(),
        ),
        true,
        false,
        &Sweep::new(Instant::now()),
    )
    .unwrap();
    let sweep = Sweep::new(Instant::now());
    lane.retire(&mut db, &log, &b, &sweep).unwrap();
    let late = message("one", "1000", "commentary", "foreign");
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(lines(&[late]).as_bytes())
        .unwrap();
    for _ in 0..5 {
        if !lane.closed {
            lane.retire(&mut db, &log, &b, &sweep).unwrap()
        }
    }
    assert!(lane.closed);
    let mut after = 0;
    while after < 96 {
        let response = db.read(&log, "reader", Some(after)).unwrap();
        assert_eq!(response["last_seq"], 96);
        for item in response["events"].as_array().unwrap() {
            after += 1;
            if after == 96 {
                assert_eq!(item["event"]["type"], "exited")
            } else {
                assert_eq!(item["event"]["id"], after.to_string())
            }
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn durable_exit_rechecks_stale_writers_and_preserves_the_verified_half_line() {
    use crate::transcript::tests::{codex, message};
    for scenario in ["clean", "pre", "post", "contested"] {
        let (root, mut db, log) = fixture();
        let path = root.join("source");
        let mut rows = codex();
        rows.push(message("one", "first", "final_answer", "clean"));
        let text = lines(&rows) + "{";
        fs::write(&path, &text).unwrap();
        let file = fs::File::open(&path).unwrap();
        let owner = synthetic_owner(&file);
        let b = binding("codex");
        let initial = Sweep::new(Instant::now());
        let mut lane = Lane::default();
        lane.page(
            &mut db,
            &log,
            &b,
            (owner, file.try_clone().unwrap(), text.len() as u64),
            true,
            false,
            &initial,
        )
        .unwrap();
        assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 0);
        let sweep = Sweep::new(Instant::now());
        if scenario == "post" {
            sweep.writers.verify("codex", "main", owner).unwrap();
        }
        let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
        if scenario != "clean" {
            writer.write_all(b"}\n").unwrap();
        }
        let writer = matches!(scenario, "post" | "pre").then_some(writer);
        if scenario == "contested" {
            lane.scan.contested = true;
        }
        if scenario == "post" {
            assert_eq!(
                lane.retire(&mut db, &log, &b, &sweep),
                Err(Failure("writer_conflict"))
            );
            assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 0);
            assert!(lane.scan.contested);
        }
        lane.retire(&mut db, &log, &b, &sweep).unwrap();
        drop(writer);
        let result = db.read(&log, "reader", None).unwrap();
        let first = &result["events"][0]["event"];
        assert_eq!(first["text"], "clean", "{scenario}: {result}");
        assert_eq!(first["phase"], "progress");
        let exit = &result["events"][1]["event"];
        assert_eq!(exit["type"], "exited");
        assert_eq!(exit["drain_error"], "incomplete_exit");
        if scenario != "clean" {
            assert_eq!(exit["writer_issue"], "writer_conflict");
            assert_eq!(exit["tail_excluded"], true);
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn deferred_checks_keep_the_last_pause() {
    let (root, mut db, log) = fixture();
    let path = root.join("bad");
    fs::write(&path, b"not-json\n").unwrap();
    let f = fs::File::open(path).unwrap();
    let owner = synthetic_owner(&f);
    let sweep = Sweep::new(Instant::now());
    let mut lane = Lane::default();
    for _ in 0..2 {
        assert_eq!(
            lane.page(
                &mut db,
                &log,
                &binding("codex"),
                (owner, f.try_clone().unwrap(), f.metadata().unwrap().len()),
                true,
                false,
                &sweep
            ),
            Err(Failure("invalid_record"))
        );
    }
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn deferred_growth_never_commits_and_reopen_retains_a_verified_codex_answer() {
    use crate::transcript::tests::{codex, message};
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    let mut rows = codex();
    rows.push(message("one", "first", "final_answer", "verified"));
    fs::write(&path, lines(&rows)).unwrap();
    let f = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&f);
    let b = binding("codex");
    let sweep = Sweep::new(Instant::now());
    let mut lane = Lane::default();
    for _ in 0..2 {
        lane.page(
            &mut db,
            &log,
            &b,
            (owner, f.try_clone().unwrap(), f.metadata().unwrap().len()),
            true,
            true,
            &sweep,
        )
        .unwrap();
        assert_eq!(lane.rev, 1);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{")
            .unwrap();
    }
    let mut lane = Lane::load(&db, &log).unwrap();
    assert!(
        lane.saved["position"].as_u64().unwrap() < lane.saved["verified_end"].as_u64().unwrap()
    );
    lane.retire(&mut db, &log, &b, &sweep).unwrap();
    let page = db.read(&log, "reader", None).unwrap();
    assert_eq!(page["events"][0]["event"]["text"], "verified");
    assert_eq!(page["events"][1]["event"]["drain_complete"], false);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn claude_rewind_after_conflict_never_replays_the_disputed_range() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    let mut rows = candidate_rows("claude");
    let mut disputed = rows[1].clone();
    disputed["message"]["stop_reason"] = json!("end_turn");
    disputed["message"]["content"][0]["text"] = json!("disputed");
    let prefix = lines(&[rows[0].clone(), disputed]);
    rows[0]["uuid"] = json!("next");
    fs::write(&path, &prefix).unwrap();
    let f = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&f);
    let b = binding("claude");
    let mut lane = Lane::default();
    lane.scan.contested = true;
    let mut read = |l: &mut Lane| {
        l.page(
            &mut db,
            &log,
            &b,
            (owner, f.try_clone().unwrap(), f.metadata().unwrap().len()),
            true,
            false,
            &Sweep::new(Instant::now()),
        )
    };
    let _ = read(&mut lane);
    fs::write(&path, format!("{prefix}{}", lines(&rows[..2]))).unwrap();
    read(&mut lane).unwrap();
    let mut lane = Lane::load(&db, &log).unwrap();
    fs::write(&path, format!("{prefix}{}", lines(&rows[..3]))).unwrap();
    lane.page(
        &mut db,
        &log,
        &b,
        (owner, f.try_clone().unwrap(), f.metadata().unwrap().len()),
        true,
        false,
        &Sweep::new(Instant::now()),
    )
    .unwrap();
    let page = db.read(&log, "reader", None).unwrap();
    assert_eq!(page["last_seq"], 1);
    assert_eq!(page["events"][0]["event"]["text"], "waiting");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn restored_exit_preserves_verified_claude_overflow_without_a_descriptor() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    let sample = candidate_rows("claude");
    let mut rows = vec![sample[0].clone()];
    for i in 0..96 {
        let mut row = sample[1].clone();
        row["uuid"] = json!(format!("block-{i}"));
        row["apiBlockIndex"] = json!(i);
        rows.push(row);
    }
    let mut tool = sample[2].clone();
    tool["apiBlockIndex"] = json!(96);
    rows.push(tool);
    fs::write(&path, lines(&rows)).unwrap();
    let f = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&f);
    let b = binding("claude");
    let sweep = Sweep::new(Instant::now());
    let mut lane = Lane::default();
    lane.page(
        &mut db,
        &log,
        &b,
        (owner, f.try_clone().unwrap(), f.metadata().unwrap().len()),
        true,
        false,
        &sweep,
    )
    .unwrap();
    assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 32);
    let mut lane = Lane::load(&db, &log).unwrap();
    lane.retire(&mut db, &log, &b, &sweep).unwrap();
    let page = db.read(&log, "reader", Some(32)).unwrap();
    assert_eq!(page["last_seq"], 97);
    assert_eq!(page["events"][63]["event"]["apiBlockIndex"], 95);
    let page = db.read(&log, "reader", Some(96)).unwrap();
    assert_eq!(page["events"][0]["event"]["drain_complete"], false);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn file_keys_follow_native_identity_and_reject_reattribution() {
    for cli in ["claude", "agy", "codex"] {
        let b = binding(cli);
        let mut reader = Reader::new(cli, "main", 0);
        let mut key = |turn: &str, id: &str, block: u64| {
            reader.events.push_back(
                json!({"type":"reply","turn_id":turn,"id":id,"apiBlockIndex":block,
                 "seq":5,"observed_at_ms":12,"committed_at_ms":13}),
            );
            let fact = facts(&b, &mut reader).pop().unwrap();
            assert_eq!(fact.event["observed_at_ms"], 12);
            for field in ["seq", "committed_at_ms"] {
                assert!(fact.event.get(field).is_none());
            }
            fact.key
        };
        let first = key("turn", "item", 0);
        assert_eq!(first == key("different", "item", 0), cli != "codex");
        assert_ne!(first, key("turn", "other", 0));
        if cli == "claude" {
            assert_ne!(first, key("turn", "item", 1));
        }
    }
}

#[test]
fn malformed_checkpoint_is_rejected_before_poll_and_on_exit() {
    let (root, mut db, log) = fixture();
    for bad in [json!(1), json!([]), json!("broken"), Value::Null] {
        let (rev, _) = db.checkpoint(&log).unwrap();
        db.save(&log, rev, &bad, &[]).unwrap();
        assert!(matches!(
            Lane::load(&db, &log),
            Err(Failure("journal_invalid"))
        ));
        let mut lane = Lane {
            saved: bad,
            rev: rev + 1,
            ..Default::default()
        };
        assert_eq!(
            lane.retire(&mut db, &log, &binding("agy"), &Sweep::new(Instant::now())),
            Err(Failure("journal_invalid"))
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn checkpoint_size_at_observed_codex_volumes() {
    use crate::transcript::tests::{codex, complete, message, start};
    let mut samples = vec![("smoke", 90usize, 2, 2, 10, 6, 300)];
    if std::env::var_os("HERDR_MEASURE_GROWTH").is_some() {
        samples = vec![
            ("day", 13214, 42, 41, 1519, 260, 133226),
            ("week", 14805, 33, 33, 1885, 256, 176343),
            ("codex_week_pooled", 56732, 288, 287, 7548, 1237, 731606),
            (
                "seven_busy_days",
                13214 * 7,
                42 * 7,
                41 * 7,
                1519 * 7,
                260 * 7,
                133226 * 7,
            ),
        ];
    }
    for (label, total, turns, ends, tools, replies, bytes) in samples {
        let (root, mut db, log) = fixture();
        let path = root.join("source");
        let mut rows = codex();
        rows.truncate(1);
        let excluded = total - 1 - 2 * turns - ends - tools - replies;
        let group = |i: usize, n: usize| i * n / turns..(i + 1) * n / turns;
        for i in 0..turns {
            let turn = format!("{i:036}");
            rows.extend(start(&turn));
            for _ in group(i, excluded) {
                rows.push(json!({"type":"response_item"}));
            }
            for n in group(i, tools) {
                rows.push(json!({"timestamp":"2026-01-01T00:00:00Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"main","turn_id":turn,"completed_at_ms":1100,"item":{"type":"CommandExecution","id":format!("c{n:035}"),"status":"completed","exit_code":0}}}));
            }
            for n in group(i, replies) {
                let body = "x".repeat(bytes / replies + usize::from(n < bytes % replies));
                rows.push(message(&turn, &format!("m{n:035}"), "commentary", &body));
            }
            if i < ends {
                let mut end = complete(&turn, "");
                end["payload"]["last_agent_message"] = Value::Null;
                rows.push(end);
            }
        }
        assert_eq!(rows.len(), total);
        fs::write(&path, lines(&rows)).unwrap();
        let f = fs::File::open(path).unwrap();
        let end = f.metadata().unwrap().len();
        let mut lane = Lane::default();
        lane.scan.owner = Some(synthetic_owner(&f));
        lane.scan.file = Some(f.try_clone().unwrap());
        lane.scan.verified_end = Some(end);
        lane.scan.reader = Some(Reader::new("codex", "main", 0));
        let mut sizes = Vec::new();
        loop {
            let r = lane.scan.reader.as_mut().unwrap();
            let before = r.offset;
            r.decisions = Some(Vec::new());
            r.poll_snapshot(&f, end, false, false);
            assert!(r.offset > before, "{:?}", r.paused);
            let done = r.offset == end;
            lane.persist(&mut db, &log, &binding("codex")).unwrap();
            sizes.push(lane.saved.to_string().len());
            if done {
                break;
            }
        }
        let file = root.join("events.db");
        let high = (ends + tools + replies) as u64;
        let mut cursor = 0;
        while cursor < high {
            let page = db.read(&log, "reader", Some(cursor)).unwrap();
            assert_eq!(page["last_seq"], high);
            cursor = page["events"].as_array().unwrap().last().unwrap()["seq"]
                .as_u64()
                .unwrap();
        }
        let before = fs::metadata(&file).unwrap().len();
        db.ack(&log, "reader", high).unwrap();
        drop(db);
        let conn = rusqlite::Connection::open(&file).unwrap();
        let free: u64 = conn
            .query_row(
                "SELECT page_size*freelist_count FROM pragma_page_size,pragma_freelist_count",
                [],
                |row| row.get(0),
            )
            .unwrap();
        println!("{label} high={high} before={before} after={} free={free} checkpoints={} first={} avg={} peak={} last={} total={}",fs::metadata(file).unwrap().len(),sizes.len(),sizes[0],sizes.iter().sum::<usize>()/sizes.len(),sizes.iter().max().unwrap(),sizes.last().unwrap(),sizes.iter().sum::<usize>());
        drop(conn);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn claude_history_survives_compact_checkpoints_and_repeated_old_rows() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for pinned in [true, false] {
        let (root, mut db, log) = fixture();
        let path = root.join("source");
        let sample = candidate_rows("claude");
        let mut rows = Vec::new();
        for i in 0..400 {
            let mut input = sample[0].clone();
            input["uuid"] = json!(format!("i{i:035}"));
            let mut reply = sample[5].clone();
            reply["uuid"] = json!(format!("r{i:035}"));
            rows.extend([input, reply]);
        }
        fs::write(&path, lines(&rows)).unwrap();
        let file = fs::File::open(&path).unwrap();
        let owner = synthetic_owner(&file);
        let b = binding("claude");
        let mut lane = Lane::default();
        let read = |lane: &mut Lane, db: &mut Store| {
            let end = file.metadata().unwrap().len();
            loop {
                lane.page(
                    db,
                    &log,
                    &b,
                    (owner, file.try_clone().unwrap(), end),
                    true,
                    false,
                    &Sweep::new(Instant::now()),
                )
                .unwrap();
                let r = lane.scan.reader.as_ref().unwrap();
                assert!(r.paused.is_none());
                if r.offset == end {
                    break;
                }
            }
        };
        read(&mut lane, &mut db);
        assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 799);
        assert!(db.checkpoint(&log).unwrap().1.to_string().len() < 8192);
        let restored = Lane::load(&db, &log).unwrap();
        assert_eq!(
            json!(restored.scan.reader)["seen"]
                .as_array()
                .unwrap()
                .len(),
            400
        );
        assert_eq!(
            json!(restored.scan.reader)["evidence"]["blocks"]
                .as_array()
                .unwrap()
                .len(),
            400
        );
        // Reopening an inline version-2 checkpoint must seed the new table
        // before a later compact checkpoint replaces the old copy.
        let mut inline = lane.saved.clone();
        inline["reader"] = json!(lane.scan.reader);
        let old = rusqlite::Connection::open(root.join("events.db")).unwrap();
        old.execute_batch("DROP TABLE claude_ids; PRAGMA user_version=2;")
            .unwrap();
        old.execute("UPDATE streams SET checkpoint=?", [inline.to_string()])
            .unwrap();
        drop(old);
        drop(db);
        let mut db = Store::open(&root).unwrap();
        let mut lane = Lane::load(&db, &log).unwrap();
        let mut next = sample[5].clone();
        next["uuid"] = json!("fresh");
        let extra = lines(&[rows[0].clone(), rows[1].clone(), next]);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(extra.as_bytes())
            .unwrap();
        read(&mut lane, &mut db);
        let mut recovered = Lane::load(&db, &log).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(extra.as_bytes())
            .unwrap();
        read(&mut recovered, &mut db);
        let mut page = db.read(&log, "reader", None).unwrap();
        assert_eq!(page["last_seq"], 800);
        while page["events"].as_array().unwrap().last().unwrap()["seq"] != 800 {
            let cursor = page["events"].as_array().unwrap().last().unwrap()["seq"].as_u64();
            page = db.read(&log, "reader", cursor).unwrap();
        }
        assert_eq!(
            page["events"].as_array().unwrap().last().unwrap()["event"]["turn_id"],
            rows[798]["uuid"]
        );
        let mut last = if pinned {
            recovered
        } else {
            Lane::load(&db, &log).unwrap()
        };
        last.retire(&mut db, &log, &b, &Sweep::new(Instant::now()))
            .unwrap();
        assert!(last.closed);
        assert!(db.checkpoint(&log).unwrap().1["reader"].is_null());
        fs::remove_dir_all(root).unwrap();
    }
}

#[path = "growth.rs"]
mod growth;

fn summary(parent: &str) -> Value {
    json!({"type":"system","subtype":"stop_hook_summary","isSidechain":false,"sessionId":"main","parentUuid":parent,"preventedContinuation":false})
}

struct Lab {
    root: std::path::PathBuf,
    db: Store,
    log: String,
    lane: Lane,
    b: Binding,
    file: fs::File,
}
impl Lab {
    fn new(cli: &str) -> Self {
        let (root, db, log) = fixture();
        let file = fs::File::create_new(root.join("transcript")).unwrap();
        Self {
            root,
            db,
            log,
            lane: Lane::default(),
            b: binding(cli),
            file,
        }
    }
    fn add(&mut self, rows: &[Value]) {
        self.file.write_all(lines(rows).as_bytes()).unwrap();
    }
    fn poll(&mut self, signal: Status, held: bool) -> Result<()> {
        let len = self.file.metadata().unwrap().len();
        self.page(signal, held, len)
    }
    fn page(&mut self, signal: Status, held: bool, len: u64) -> Result<()> {
        self.lane.status = signal;
        self.lane.page(
            &mut self.db,
            &self.log,
            &self.b,
            (
                synthetic_owner(&self.file),
                fs::File::open(self.root.join("transcript")).unwrap(),
                len,
            ),
            true,
            held,
            &Sweep::new(Instant::now()),
        )
    }
    fn events(&mut self) -> Vec<Value> {
        self.db.read(&self.log, "reader", None).unwrap()["events"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn twice(&mut self, s: Status) {
        for _ in 0..2 {
            self.poll(s, false).unwrap()
        }
    }
    fn resume(&mut self) {
        self.lane = Lane::load(&self.db, &self.log).unwrap();
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn idle(n: u64) -> Status {
    Status {
        idle: Some(n),
        ..Default::default()
    }
}
fn stopped(text: &str) -> Status {
    Status {
        agy: {
            let mut proof = crate::terminal::state::AgyProof::default();
            proof.reply(1_800_000_000_000_000_000, text);
            proof
        },
        ..idle(1)
    }
}

#[test]
fn status_claude_orders_progress_join_and_one_end_across_restart() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    l.add(&r[..6]);
    l.twice(idle(1));
    assert_eq!(l.events().len(), 3);
    l.add(&[summary("wrong")]);
    l.twice(idle(2));
    assert_eq!(l.events().len(), 3);
    l.add(&[summary("r3")]);
    l.poll(idle(3), false).unwrap();
    l.poll(Status::default(), false).unwrap();
    l.poll(idle(3), false).unwrap();
    assert_eq!(l.events().len(), 3);
    l.resume();
    l.poll(idle(4), false).unwrap();
    assert_eq!(l.events().len(), 3);
    // The tool resumes work after the confirmed reply. The shared
    // fixture otherwise gives every record the same timestamp.
    let mut r = r;
    for index in [2, 0, 6] {
        r[index]["timestamp"] = json!("2026-01-01T00:00:01Z");
    }
    let mut tool = r[2].clone();
    tool["uuid"] = json!("later");
    l.add(&[tool]);
    l.twice(idle(5));
    assert_eq!(l.events().len(), 3);
    let mut join = r[0].clone();
    join["uuid"] = json!("join");
    join["promptSource"] = json!("queued");
    let snapshot = json!({"type":"attachment","isSidechain":false,"sessionId":"main",
        "uuid":"snap","parentUuid":"r4","attachment":{"type":"prompt_snapshot"}});
    l.add(&[join, r[6].clone(), snapshot, summary("snap")]);
    l.poll(idle(6), true).unwrap();
    l.poll(idle(6), true).unwrap();
    assert_eq!(l.events().len(), 4);
    l.twice(idle(6));
    l.resume();
    l.add(&[summary("r4"), r[0].clone(), r[6].clone(), summary("r4")]);
    l.twice(idle(7));
    let e = l.events();
    assert_eq!(e.len(), 5);
    assert!(e[..4].iter().all(|v| v["event"]["phase"] == "progress"));
    assert_eq!(e[2]["event"]["inputs"], json!(["input"]));
    assert_eq!(e[3]["event"]["inputs"], json!(["input", "join"]));
    assert_eq!(e[4]["event"]["type"], "turn.ended");
    assert_eq!(e[4]["event"]["final"], e[3]["source_id"]);
    assert_eq!(e[4]["event"]["inputs"], json!(["input", "join"]));
    assert_eq!(e[4]["event"]["evidence"], "status_idle");
    let mut next = r[0].clone();
    next["uuid"] = json!("new");
    let mut answer = r[6].clone();
    answer["uuid"] = json!("last");
    let mut queued = r[0].clone();
    queued["uuid"] = json!("after-stop");
    queued["promptSource"] = json!("queued");
    l.add(&[next, answer, summary("last"), queued]);
    l.twice(idle(8));
    let e = l.events();
    assert_eq!(e.len(), 7);
    assert_eq!(e[6]["event"]["inputs"], json!(["new"]));
    assert_eq!(e[6]["event"]["final"], e[5]["source_id"]);
}

#[test]
fn status_agy_requires_fresh_stop_and_verified_tail() {
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    l.add(&r[..4]);
    l.twice(idle(1));
    assert_eq!(l.events().len(), 3);
    let stop = stopped("waiting");
    for _ in 0..2 {
        l.poll(stop, true).unwrap();
    }
    l.twice(stopped("wrong"));
    assert_eq!(l.events().len(), 3);
    let old = l.file.metadata().unwrap().len();
    l.add(&r[4..]);
    for _ in 0..2 {
        l.page(stop, false, old).unwrap();
    }
    assert_eq!(l.events().len(), 3);
    l.file.write_all(b"{").unwrap();
    let s = stopped("Choose?");
    l.twice(s);
    assert_eq!(l.events().len(), 4);
    l.file
        .write_all(b"\"type\":\"SYSTEM_MESSAGE\",\"status\":\"DONE\"}\n")
        .unwrap();
    l.twice(s);
    assert_eq!(l.events().len(), 5);
    assert_eq!(l.events()[4]["event"]["final"], l.events()[3]["source_id"]);
    let mut last = r[4].clone();
    last["step_index"] = json!(6);
    l.add(&[last]);
    l.twice(s);
    assert_eq!(l.events().len(), 7);
    let mut fresh = s;
    fresh.agy.stop.as_mut().unwrap().0 += 1;
    l.poll(fresh, false).unwrap();
    l.resume();
    l.twice(idle(9));
    let e = l.events();
    assert_eq!(e.len(), 8);
    assert_eq!(e[7]["event"]["final"], e[6]["source_id"]);
    assert_eq!(e[7]["event"]["reason"], "completed");
}

#[test]
fn status_cancel_needs_stopped_turn_and_exit_is_separate() {
    for cli in ["agy", "claude"] {
        if cli == "claude" && crate::app::transcripts::tests::isolated_home().is_none() {
            return;
        }
        let r = candidate_rows(cli);
        let mut l = Lab::new(cli);
        l.add(&r[..3]);
        if cli == "agy" {
            l.add(&[json!({"type":"PLANNER_RESPONSE","status":"CANCELED","source":"MODEL","step_index":3})]);
        } else {
            let mut u = r[0].clone();
            u["uuid"] = json!("cancel");
            u.as_object_mut().unwrap().remove("promptSource");
            u["message"]["content"] = json!("[Request interrupted by user]");
            l.add(std::slice::from_ref(&u));
            l.twice(idle(1));
            assert_eq!(l.events().len(), 1);
            u["rowSource"] = json!("harness");
            u["interruptedMessageId"] = json!("m1");
            l.add(&[u]);
        }
        l.twice(Status::default());
        let n = l.events().len();
        assert_eq!(n, if cli == "agy" { 2 } else { 1 });
        l.twice(idle(2));
        let e = l.events();
        assert_eq!(e.len(), n + 1);
        assert_eq!(e[n]["event"]["reason"], "cancelled");
        assert_eq!(e[n]["event"].get("final"), Some(&Value::Null));
        let mut exit = Lab::new(cli);
        exit.add(&r[..3]);
        exit.poll(idle(1), false).unwrap();
        exit.lane
            .retire(
                &mut exit.db,
                &exit.log,
                &exit.b,
                &Sweep::new(Instant::now()),
            )
            .unwrap();
        let e = exit.events();
        assert_eq!(e.last().unwrap()["event"]["type"], "exited");
        assert!(e.iter().all(|v| v["event"]["type"] != "turn.ended"));
    }
}

#[test]
fn status_io_failure_and_backpressure_require_another_verified_page() {
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    l.add(&r[..1]);
    let mut answer = r[4].clone();
    for step in 1..=MAX_EVENTS + 1 {
        answer["step_index"] = json!(step);
        l.add(&[answer.clone()]);
    }
    let signal = stopped("Choose?");
    l.poll(signal, false).unwrap();
    assert_eq!(l.events().len(), MAX_EVENTS);
    assert!(l.lane.observed.is_none());
    l.poll(signal, false).unwrap();
    assert_eq!(l.events().len(), MAX_EVENTS + 1);
    // A write-only descriptor has the right identity but cannot verify the anchor.
    let f = fs::OpenOptions::new()
        .write(true)
        .open(l.root.join("transcript"))
        .unwrap();
    let n = f.metadata().unwrap().len();
    assert_eq!(
        l.lane.page(
            &mut l.db,
            &l.log,
            &l.b,
            (synthetic_owner(&f), f, n),
            true,
            false,
            &Sweep::new(Instant::now())
        ),
        Err(Failure("read_failed"))
    );
    l.poll(signal, false).unwrap();
    assert_eq!(l.events().len(), MAX_EVENTS + 1);
    l.poll(signal, false).unwrap();
    let events = l.events();
    assert_eq!(events.len(), MAX_EVENTS + 2);
    assert_eq!(
        events[MAX_EVENTS + 1]["event"]["final"],
        events[MAX_EVENTS]["source_id"]
    );
}

#[test]
fn status_new_input_preserves_confirmed_candidate_and_rejects_stale_stop() {
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    l.add(&[r[0].clone(), r[3].clone()]);
    let s = stopped("waiting");
    l.poll(s, false).unwrap();
    let mut join = r[0].clone();
    join["step_index"] = json!(4);
    l.add(&[join]);
    l.twice(s);
    assert_eq!(l.events().len(), 2);
    let mut new = r[3].clone();
    new["step_index"] = json!(5);
    l.add(&[new]);
    l.twice(s);
    assert_eq!(l.events().len(), 3);
    let mut fresh = s;
    fresh.agy.stop.as_mut().unwrap().0 += 1;
    l.twice(fresh);
    let e = l.events();
    assert_eq!(e.len(), 4);
    assert_eq!(e[0]["event"]["inputs"], json!(["0"]));
    assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
    assert_eq!(e[2]["event"]["inputs"], json!(["4"]));
    assert_eq!(e[3]["event"]["final"], e[2]["source_id"]);
}

#[test]
fn status_claude_empty_end_checks_summary_and_rejects_foreign_stop() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let mut r = candidate_rows("claude");
    r[5]["message"]["content"][0]["text"] = json!("(no content)");
    l.add(&r[..6]);
    for (key, value) in [
        ("preventedContinuation", json!(true)),
        ("sessionId", json!("foreign")),
        ("isSidechain", json!(true)),
    ] {
        let mut stop = summary("r3");
        stop[key] = value;
        l.add(&[stop]);
        l.twice(idle(1));
        assert_eq!(l.events().len(), 2);
    }
    l.add(&[summary("r3")]);
    l.poll(idle(1), false).unwrap();
    l.poll(idle(2), false).unwrap();
    assert_eq!(l.events().len(), 2);
    l.poll(idle(2), false).unwrap();
    let e = l.events();
    assert_eq!(e.len(), 3);
    assert_eq!(e[2]["event"]["reason"], "completed");
    assert_eq!(e[2]["event"].get("final"), Some(&Value::Null));
}

#[test]
fn status_agy_tool_or_resumed_cancel_is_not_terminal() {
    let r = candidate_rows("agy");
    let mut l = Lab::new("agy");
    l.add(&r[..2]);
    l.twice(stopped("waiting"));
    assert_eq!(l.events().len(), 1);
    l.add(&[json!({"type":"GENERIC","step_index":2,"source":"MODEL","status":"CANCELED"})]);
    l.poll(idle(2), false).unwrap();
    l.add(&r[3..4]);
    l.twice(idle(2));
    assert_eq!(l.events().len(), 2);
    l.twice(stopped("waiting"));
    let e = l.events();
    assert_eq!(e.len(), 3);
    assert_eq!(e[2]["event"]["reason"], "completed");
    assert_eq!(e[2]["event"]["final"], e[1]["source_id"]);
}

#[test]
fn status_continuation_survives_replay_and_closes_in_order() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        let mut l = Lab::new(cli);
        let r = candidate_rows(cli);
        let mut first = vec![r[0].clone()];
        if cli == "claude" {
            let mut tool = r[2].clone();
            tool["message"]["content"][0] =
                json!({"type":"tool_use","name":"Bash","input":{"run_in_background":true}});
            first.extend([tool, r[5].clone(), summary("r3")]);
        } else {
            first.push(r[3].clone())
        }
        l.add(&first);
        l.twice(stopped("waiting"));
        let e = l.events();
        assert_eq!(e.len(), 2);
        assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
        if cli == "claude" {
            assert_eq!(e[1]["event"]["background_pending"], true)
        }
        l.resume();
        let mut system = r[0].clone();
        system["uuid"] = json!("wake");
        system["promptSource"] = json!("system");
        if cli == "claude" {
            l.add(&[system.clone(), r[6].clone(), summary("r4")])
        } else {
            l.add(&[r[4].clone()])
        }
        let mut signal = stopped("Choose?");
        signal.agy.stop.as_mut().unwrap().0 += 1;
        l.twice(signal);
        l.resume();
        if cli == "claude" {
            l.add(&[system, r[6].clone(), summary("r4")])
        } else {
            l.add(&r[4..])
        }
        l.twice(signal);
        let e = l.events();
        assert_eq!(e.len(), 5, "{e:?}");
        assert_eq!(e[2]["event"]["type"], "turn.started");
        assert_eq!(e[2]["event"]["continues_turn_id"], e[1]["event"]["turn_id"]);
        assert_ne!(e[2]["event"]["turn_id"], e[1]["event"]["turn_id"]);
        assert_eq!(e[3]["event"]["text"], "Choose?");
        for event in &e[2..] {
            assert_eq!(event["event"]["inputs"], json!([]));
            assert_eq!(event["event"]["turn_id"], e[2]["event"]["turn_id"]);
        }
        assert_eq!(e[4]["event"]["final"], e[3]["source_id"]);
        assert_eq!(e[4]["event"]["reason"], "completed");
    }
}

#[test]
fn status_next_input_preserves_unproven_and_confirmed_turns() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        let mut l = Lab::new(cli);
        let r = candidate_rows(cli);
        l.add(&r[..1]);
        l.twice(idle(1));
        l.resume();
        let mut next = r[0].clone();
        next["uuid"] = json!("second");
        next["step_index"] = json!(2);
        l.add(&[next, r.last().unwrap().clone()]);
        if cli == "claude" {
            l.add(&[summary("r4")])
        }
        l.twice(stopped("Choose?"));
        let e = l.events();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0]["event"]["reason"], "unconfirmed");
        assert_eq!(e[0]["event"]["final"], Value::Null);
        assert_eq!(
            e[0]["event"]["inputs"],
            if cli == "claude" {
                json!(["input"])
            } else {
                json!(["0"])
            }
        );
        assert_eq!(
            e[2]["event"]["inputs"],
            if cli == "claude" {
                json!(["second"])
            } else {
                json!(["2"])
            }
        );
        assert_eq!(e[2]["event"]["final"], e[1]["source_id"]);
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut q = r[0].clone();
    q["uuid"] = json!("q");
    q["promptSource"] = json!("queued");
    l.add(&[
        r[0].clone(),
        r[5].clone(),
        summary("r3"),
        q,
        r[6].clone(),
        summary("r4"),
    ]);
    l.twice(idle(1));
    l.resume();
    l.twice(idle(1));
    let e = l.events();
    assert_eq!(e.len(), 4);
    for (index, input) in [(0, "input"), (2, "q")] {
        assert_eq!(e[index + 1]["event"]["inputs"], json!([input]));
        assert_eq!(e[index + 1]["event"]["final"], e[index]["source_id"]);
    }
}

#[tokio::test]
async fn status_sampled_idle_requests_system_and_interrupts() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    use crate::detect::{Agent, AgentState};
    use crate::terminal::agent_requests::AgentRequestReport;
    let (mut app, id, _) = crate::app::transcripts::tests::bound_app();
    let t = app.state.terminals.get_mut(&id).unwrap();
    *t = crate::terminal::TerminalState::new(id.clone(), "/tmp".into());
    t.set_detected_state(Some(Agent::Claude), AgentState::Working);
    t.set_agent_session_ref(
        "herdr:claude".into(),
        "claude".into(),
        crate::agent_resume::AgentSessionRef::id("main"),
        Some(20),
    )
    .unwrap();
    let sample = |app: &App, l: &mut Lab| {
        for _ in 0..2 {
            let (signal, held) = app.sample_status_for_test(&id);
            l.poll(signal, held).unwrap();
        }
    };
    let r = candidate_rows("claude");
    let mut l = Lab::new("claude");
    l.add(&[r[0].clone(), r[5].clone(), summary("r3")]);
    sample(&app, &mut l);
    assert_eq!(l.events().len(), 1);
    let t = app.state.terminals.get_mut(&id).unwrap();
    t.set_detected_state(Some(Agent::Claude), AgentState::Idle);
    assert!(t.enable_remote_answers());
    let content = serde_json::from_value(json!({
        "kind":"permission","tool_name":"Bash","input_preview":"sleep","decisions":["allow"]
    }))
    .unwrap();
    let n = t
        .record_agent_request(
            AgentRequestReport {
                source: "herdr:claude".into(),
                agent_label: "claude".into(),
                agent_session_id: Some("main".into()),
                content,
            },
            &mut 0,
        )
        .unwrap();
    sample(&app, &mut l);
    assert_eq!(l.events().len(), 1);
    app.state
        .terminals
        .get_mut(&id)
        .unwrap()
        .remove_agent_request(n);
    // A system prompt after the Stop is new work: it ends the turn and
    // continues it.
    let mut sys = r[0].clone();
    sys["promptSource"] = json!("system");
    sys["uuid"] = json!("wake");
    l.add(&[sys.clone()]);
    sample(&app, &mut l);
    let e = l.events();
    assert_eq!(e.len(), 3);
    assert_eq!(e[1]["event"]["type"], "turn.ended");
    assert_eq!(e[1]["event"]["evidence"], "next_input");
    assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
    assert_eq!(e[2]["event"]["continues_turn_id"], "input");
    // Before the Stop of an answer, a system prompt drops its completion
    // proof: the Stop linked to the answer no longer ends the turn.
    sys["uuid"] = json!("again");
    l.add(&[r[6].clone(), sys, summary("r4")]);
    sample(&app, &mut l);
    assert_eq!(l.events().len(), 4);
    let mut answer = r[6].clone();
    answer["uuid"] = json!("r5");
    answer["message"]["id"] = json!("m5");
    l.add(&[answer, summary("r5")]);
    sample(&app, &mut l);
    let e = l.events();
    assert_eq!(e.len(), 6);
    assert_eq!(e[5]["event"]["continues_turn_id"], "input");
    assert_eq!(e[5]["event"]["final"], e[4]["source_id"]);
    for shape in ["tool", "stream", "old", "null"] {
        let mut l = Lab::new("claude");
        let mut block = if shape == "tool" {
            r[2].clone()
        } else {
            r[5].clone()
        };
        let mid = block["message"]["id"].clone();
        if shape != "tool" {
            block["message"]["stop_reason"] = Value::Null;
        }
        if shape == "stream" {
            block["isAbortedMidStream"] = json!(true);
        }
        let mut u = r[0].clone();
        u["uuid"] = json!("interrupt");
        u.as_object_mut().unwrap().remove("promptSource");
        if shape != "old" {
            u["rowSource"] = json!("harness");
        }
        let text = if shape == "tool" {
            "[Request interrupted by user for tool use]"
        } else {
            "[Request interrupted by user]"
        };
        u["message"]["content"] = json!([{"type":"text","text":text}]);
        let mut bad = u.clone();
        bad["interruptedMessageId"] = json!("foreign");
        l.add(&[r[0].clone(), block, bad]);
        sample(&app, &mut l);
        assert!(l.events().is_empty(), "{shape}");
        if shape != "tool" {
            u["interruptedMessageId"] = mid;
        }
        let mut spoof = u.clone();
        spoof["rowSource"] = json!("other");
        l.add(&[spoof]);
        sample(&app, &mut l);
        assert!(l.events().is_empty());
        l.add(std::slice::from_ref(&u));
        sample(&app, &mut l);
        l.resume();
        l.add(&[u]);
        sample(&app, &mut l);
        let e = l.events();
        assert_eq!(e.len(), 1, "{shape}");
        assert_eq!(e[0]["event"]["reason"], "cancelled");
        assert_eq!(e[0]["event"]["final"], Value::Null);
    }
}

#[test]
fn status_isolation_ends_once_before_clean_input() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut bad = r[5].clone();
    bad["message"]["stop_reason"] = json!("invalid");
    l.add(&[r[0].clone(), bad, r[6].clone()]);
    assert!(l.poll(idle(1), false).is_err());
    let mut next = r[0].clone();
    next["uuid"] = json!("later");
    l.resume();
    l.add(&[next, r[6].clone(), summary("r4")]);
    l.twice(idle(1));
    let e = l.events();
    assert_eq!(e.len(), 3);
    assert_eq!(e[0]["event"]["reason"], "unconfirmed");
    assert_eq!(e[0]["event"]["inputs"], json!(["input"]));
    assert!(e[0]["event"]["final"].is_null());
    assert_eq!(e[2]["event"]["final"], e[1]["source_id"]);
}

#[test]
fn status_agy_clipping_requires_marker_and_matching_edges() {
    let r = candidate_rows("agy");
    let full = format!("{}{}{}", "a".repeat(2048), "x".repeat(56), "z".repeat(2048));
    for marked in [true, false] {
        let mut l = Lab::new("agy");
        let mut answer = r[4].clone();
        answer["content"] = json!(format!(
            "{}\n<truncated 56 bytes>\n{}",
            "a".repeat(2048),
            "z".repeat(2048)
        ));
        if marked {
            answer["truncated_fields"] = json!(["content"])
        }
        l.add(&[
            r[0].clone(),
            answer,
            json!({"type":"SYSTEM_MESSAGE","status":"DONE"}),
        ]);
        l.twice(stopped(&(full.clone() + "z")));
        l.twice(stopped(&full.replace('z', "y")));
        assert_eq!(l.events().len(), 1);
        l.twice(stopped(&full));
        assert_eq!(l.events().len(), if marked { 2 } else { 1 });
    }
}

#[tokio::test]
async fn status_sampled_agy_stop_survives_manifest_for_same_session() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    use crate::{
        detect::{Agent, AgentState},
        handoff_runtime::HandoffRuntimeState,
        terminal::{agent_replies::AgentReplyReport, TerminalState},
    };
    let (mut app, id, _) = crate::app::transcripts::tests::bound_app();
    let source = "herdr:antigravity_cli";
    let seq = 1_800_000_000_000_000_000;
    for pending in [false, true] {
        let t = app.state.terminals.get_mut(&id).unwrap();
        *t = TerminalState::new(id.clone(), "/tmp".into());
        t.set_detected_state(Some(Agent::Antigravity), AgentState::Idle);
        t.set_agent_session_ref_with_background_work(
            source.into(),
            "agy".into(),
            crate::agent_resume::AgentSessionRef::id("main"),
            Some(seq),
            None,
            crate::events::SessionStop {
                background_work_pending: Some(pending),
                error_step: None,
            },
        )
        .unwrap();
        if !pending {
            t.record_agent_reply(
                AgentReplyReport {
                    source: source.into(),
                    agent_label: "agy".into(),
                    seq: Some(seq + 1),
                    agent_session_id: Some("main".into()),
                    text: "Choose?".into(),
                    truncated: false,
                },
                &mut 0,
            );
            let mut state:HandoffRuntimeState=serde_json::from_value(json!({"pane_id":1,"child_pid":2,"rows":24,"cols":80,"cell_width_px":8,"cell_height_px":16})).unwrap();
            state.capture_agy_proof(t);
            let state: HandoffRuntimeState = serde_json::from_value(json!(state)).unwrap();
            t.agy_proof = Default::default();
            t.restore_agy_proof(Some(("foreign".into(), state.agy_proof.clone().unwrap().1)));
            assert_eq!(t.agy_proof, Default::default());
            t.restore_agy_proof(state.agy_proof);
        }
        let mut l = Lab::new("agy");
        let r = candidate_rows("agy");
        l.add(&[r[0].clone(), r[4].clone()]);
        for i in 1..=2 {
            let (s, held) = app.sample_status_for_test(&id);
            l.poll(s, held).unwrap();
            assert_eq!(l.events().len(), i, "{pending}");
        }
        let e = l.events();
        assert_eq!(e[1]["event"]["background_pending"], pending);
        assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
    }
}

#[test]
fn status_task_notifications_retain_original_turn_across_other_inputs() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    let mut result = r[0].clone();
    result.as_object_mut().unwrap().remove("promptSource");
    result["toolUseResult"] = json!({"backgroundTaskId":"bg"});
    let mut other = r[0].clone();
    other["uuid"] = json!("other");
    l.add(&[
        r[0].clone(),
        r[2].clone(),
        result,
        r[5].clone(),
        summary("r3"),
        other,
        r[6].clone(),
        summary("r4"),
    ]);
    l.twice(idle(1));
    l.resume();
    for id in ["one", "two"] {
        let mut system = r[0].clone();
        system["promptSource"] = json!("system");
        system["uuid"] = json!(id);
        system["message"]["content"] = json!("<task-notification>\n<task-id>bg</task-id>");
        let mut answer = r[5].clone();
        answer["uuid"] = json!(format!("answer-{id}"));
        l.add(&[system, answer, summary(&format!("answer-{id}"))]);
        l.twice(idle(2));
    }
    let e = l.events();
    assert_eq!(e.len(), 10);
    assert_eq!(e[1]["event"]["background_pending"], true);
    assert_eq!(e[4]["event"]["continues_turn_id"], "input");
    assert_eq!(e[6]["event"]["continues_turn_id"], "input");
    assert_eq!(e[6]["event"]["background_pending"], false);
    assert_eq!(e[7]["event"]["continues_turn_id"], e[6]["event"]["turn_id"]);
    assert_ne!(e[4]["source_id"], e[7]["source_id"]);
}

#[test]
fn exit_only_terminates_inputs_not_already_settled() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for reopen in [false, true] {
        let mut l = Lab::new("claude");
        let r = candidate_rows("claude");
        let mut queued = r[0].clone();
        queued["promptSource"] = json!("queued");
        queued["uuid"] = json!("next");
        let mut joined = queued.clone();
        joined["uuid"] = json!("joined");
        l.add(&[r[0].clone(), r[5].clone(), summary("r3"), queued, joined]);
        l.poll(idle(1), false).unwrap();
        if reopen {
            l.resume();
        }
        l.lane
            .retire(&mut l.db, &l.log, &l.b, &Sweep::new(Instant::now()))
            .unwrap();
        let e = l.events();
        assert_eq!(e.len(), 3);
        assert_eq!(e[1]["event"]["inputs"], json!(["input"]));
        assert_eq!(e[1]["event"]["final"], e[0]["source_id"]);
        assert_eq!(e[2]["event"]["type"], "exited");
        assert_eq!(e[2]["event"]["turn_id"], "next");
        assert_eq!(e[2]["event"]["inputs"], json!(["next", "joined"]));
        assert_eq!(e[2]["event"]["drain_complete"], !reopen);
    }
}

#[test]
fn continuation_settles_inputs_joined_after_its_start() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        let mut lab = Lab::new(cli);
        let r = candidate_rows(cli);
        let mut joined = r[0].clone();
        if cli == "claude" {
            lab.add(&[r[0].clone(), r[5].clone(), summary("r3")]);
            lab.twice(idle(1));
            let mut wake = r[0].clone();
            wake["uuid"] = json!("wake");
            wake["promptSource"] = json!("system");
            joined["uuid"] = json!("joined");
            joined["promptSource"] = json!("queued");
            lab.add(&[wake, joined, r[6].clone(), summary("r4")]);
            lab.twice(idle(2));
        } else {
            lab.add(&[r[0].clone(), r[3].clone()]);
            lab.twice(stopped("waiting"));
            let mut tool = r[1].clone();
            tool["step_index"] = json!(4);
            joined["step_index"] = json!(5);
            let mut answer = r[4].clone();
            answer["step_index"] = json!(6);
            lab.add(&[tool, joined, answer]);
            let mut signal = stopped("Choose?");
            signal.agy.stop.as_mut().unwrap().0 += 1;
            lab.twice(signal);
        }
        let events = lab.events();
        let end = &events.last().unwrap()["event"];
        let reply = &events[events.len() - 2]["event"];
        assert_eq!(events[2]["event"]["inputs"], json!([]), "{events:?}");
        assert_eq!(end["type"], "turn.ended", "{events:?}");
        assert_eq!(
            end["continues_turn_id"], events[1]["event"]["turn_id"],
            "{events:?}"
        );
        assert_eq!(
            end["inputs"],
            json!([if cli == "agy" { "5" } else { "joined" }])
        );
        assert_eq!(reply["inputs"], end["inputs"]);
        assert_eq!(reply["turn_id"], end["turn_id"]);
    }
}

#[test]
fn exit_uses_evidence_before_idle() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    for cli in ["claude", "agy"] {
        for cancelled in [false, true] {
            let mut l = Lab::new(cli);
            let r = candidate_rows(cli);
            l.add(&[r[0].clone(), r.last().unwrap().clone()]);
            if cancelled {
                if cli == "agy" {
                    l.add(&[json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":7,"status":"CANCELED"})]);
                } else {
                    let mut u = r[0].clone();
                    u.as_object_mut().unwrap().remove("promptSource");
                    u["uuid"] = json!("cancel");
                    u["rowSource"] = json!("harness");
                    u["message"]["content"] = json!("[Request interrupted by user]");
                    u["interruptedMessageId"] = json!("m4");
                    l.add(&[u]);
                }
            } else if cli == "claude" {
                l.add(&[summary("r4")]);
            }
            l.poll(stopped("Choose?"), false).unwrap();
            l.lane
                .retire(&mut l.db, &l.log, &l.b, &Sweep::new(Instant::now()))
                .unwrap();
            let e = l.events();
            assert_eq!(
                e[1]["event"]["reason"],
                if cancelled { "cancelled" } else { "completed" },
                "{e:?}"
            );
            assert_eq!(e[2]["event"]["type"], "exited");
            assert!(e[2]["event"]["inputs"].is_null());
        }
    }
}

#[test]
fn rewind_retains_latest_unsettled_inputs() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    let r = candidate_rows("claude");
    l.add(&r[..1]);
    l.poll(idle(1), false).unwrap();
    let mut b = r[0].clone();
    b["uuid"] = json!("B");
    l.add(&[b, r[1].clone()]);
    l.poll(idle(2), false).unwrap();
    assert_eq!(l.events()[0]["event"]["inputs"], json!(["input"]));
    l.resume();
    l.lane
        .retire(&mut l.db, &l.log, &l.b, &Sweep::new(Instant::now()))
        .unwrap();
    let e = l.events();
    assert_eq!(e[1]["event"]["inputs"], json!(["B"]), "{e:?}");
}

#[test]
fn agy_background_report_before_second_stop_is_progress() {
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    let mut busy = Status::default();
    busy.agy.background = Some(1_800_000_000_000_000_000);
    l.add(&[r[0].clone(), r[3].clone()]);
    l.poll(busy, false).unwrap();
    let mut input = r[0].clone();
    input["step_index"] = json!(5);
    let mut answer = r[4].clone();
    answer["step_index"] = json!(6);
    l.add(&[input, answer]);
    l.poll(busy, false).unwrap();
    l.resume();
    let mut report = r[3].clone();
    report["step_index"] = json!(7);
    l.add(&[report]);
    busy.agy.background = Some(1_800_000_000_000_000_001);
    busy.idle = Some(2);
    l.twice(busy);
    let e = l.events();
    assert_eq!(e[2]["event"]["text"], "Choose?");
    assert_eq!(e[4]["event"]["final"], e[2]["source_id"], "{e:?}");
}

#[test]
fn agy_background_report_cannot_replace_foreground_final() {
    let mut l = Lab::new("agy");
    let r = candidate_rows("agy");
    let mut busy = Status::default();
    busy.agy.background = Some(1_800_000_000_000_000_000);
    l.add(&[r[0].clone(), r[3].clone()]);
    l.poll(busy, false).unwrap();
    let mut b = r[0].clone();
    b["step_index"] = json!(5);
    let mut answer = r[4].clone();
    answer["step_index"] = json!(6);
    busy.agy.background = Some(1_800_000_000_000_000_001);
    l.add(&[b, answer]);
    l.poll(busy, false).unwrap();
    l.resume();
    let mut report = r[3].clone();
    report["step_index"] = json!(7);
    l.add(&[report]);
    let mut stop = stopped("waiting");
    stop.agy.stop.as_mut().unwrap().0 += 2;
    l.twice(stop);
    let e = l.events();
    assert_eq!(e[3]["event"]["final"], e[2]["source_id"], "{e:?}");
    assert_eq!(e[4]["event"]["inputs"], json!([]));
    assert_eq!(e[4]["event"]["continues_turn_id"], "0");
}

#[test]
fn terminal_commit_withdraws_pending_requests_atomically_across_restart() {
    let (root, mut db, log) = fixture();
    let ask = |id: u64| Ingest {
        version: 1,
        log_id: log.clone(),
        session_id: "main".into(),
        turn_id: "turn".into(),
        id: format!("ask-{id}"),
        request_id: Some(id),
        action: JournalAction::RequestOpen,
    };
    for id in [1, 2, 3] {
        ingest(&mut db, ask(id), "main", true).unwrap();
    }
    ingest(&mut db, ask(2), "main", false).unwrap();
    let end = Fact::new(
        json!(["exit", "main"]),
        json!({"type":"exited","drain_complete":true}),
    );
    let save = |db: &mut Store, rev| {
        db.save(
            &log,
            rev,
            &json!({"closed":true}),
            std::slice::from_ref(&end),
        )
    };
    assert_eq!(save(&mut db, 9), Err(Failure("checkpoint_changed")));
    assert_eq!(db.pending().unwrap().len(), 2);
    assert_eq!(save(&mut db, 0).unwrap(), vec![7]);
    drop(db);
    let mut db = Store::open(&root).unwrap();
    assert!(db.pending().unwrap().is_empty());
    for id in [1, 2, 3] {
        assert_eq!(
            ingest(&mut db, ask(id), "main", true).unwrap()["action"],
            "request_withdraw"
        );
    }
    assert_eq!(
        ingest(&mut db, ask(4), "main", true),
        Err(Failure("stream_closed"))
    );
    let page = db.read(&log, "reader", None).unwrap();
    assert_eq!(page["last_seq"], 7);
    assert_eq!(page["events"][6]["event"]["type"], "exited");
    for (n, id) in [2, 1, 3].iter().enumerate() {
        let r = &page["events"][n + 3];
        assert_eq!(
            r["source_id"],
            json!([
                "hook",
                "main",
                "turn",
                format!("ask-{id}"),
                "request_withdraw"
            ])
        );
        assert_eq!(r["event"]["request_id"], *id);
    }
    drop(db);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn agy_resume_keeps_a_quoted_title_when_the_step_is_repeated() {
    let mut lab = Lab::new("agy");
    let features = Features {
        tool_calls: true,
        ..Features::default()
    };
    lab.lane
        .request_features(&lab.db, &lab.log, features)
        .unwrap();
    let planner = |step: u64, summary: &str| {
        json!({
            "type": "PLANNER_RESPONSE",
            "step_index": step,
            "source": "MODEL",
            "status": "DONE",
            "tool_calls": [{"name": "run_command", "args": {"toolSummary": summary}}]
        })
    };
    // The first stored title includes literal quotes, as it did before argument decoding.
    let quoted = r#""List files""#;
    lab.add(&[
        candidate_rows("agy")[0].clone(),
        planner(1, &json!(quoted).to_string()),
    ]);
    lab.poll(idle(1), false).unwrap();
    assert_eq!(lab.events()[0]["event"]["title"], quoted);

    lab.resume();
    assert_eq!(
        lab.lane.scan.reader.as_ref().unwrap().offset,
        lab.file.metadata().unwrap().len()
    );
    lab.add(&[
        planner(1, quoted),
        json!({"type":"GENERIC", "step_index":2, "source":"MODEL", "status":"DONE"}),
        planner(3, quoted),
    ]);
    lab.poll(idle(2), false).unwrap();
    let events = lab.events();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["event"]["title"], quoted);
    assert_eq!(events[1]["event"]["title"], quoted);
    assert_eq!(events[2]["event"]["title"], "List files");
}

#[test]
fn replaying_a_tool_with_a_new_title_matches_its_untitled_receipt() {
    let (root, mut db, log) = fixture();
    let key = json!(["file", "claude", "main", "tool", null, "call1", "start"]);
    let mut event = json!({
        "type":"tool", "source":"claude", "id":"call1", "name":"Bash", "phase":"start"
    });
    let append =
        |db: &mut Store, event: &Value| db.append(&log, &Fact::new(key.clone(), event.clone()));
    assert_eq!(append(&mut db, &event), Ok(1));
    event["title"] = json!("Run tests");
    assert_eq!(append(&mut db, &event), Ok(1));
    let page = db.read(&log, "reader", None).unwrap();
    assert_eq!(page["last_seq"], 1);
    assert!(page["events"][0]["event"].get("title").is_none());

    event["name"] = json!("Read");
    assert_eq!(append(&mut db, &event), Err(Failure("source_conflict")));
    drop(db);
    fs::remove_dir_all(root).unwrap();
}

// A Claude text block waiting for its tool keeps the previous safe checkpoint.
// A restart reparses the prompt; its turn.started must not be committed twice.
#[test]
fn stored_features_survive_restart_and_replay_once_from_a_rewound_checkpoint() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    use crate::transcript::features::Features;
    let (root, mut db, log) = fixture();
    let path = root.join("source");
    let claude = |mut row: Value| {
        row["sessionId"] = json!("main");
        row["isSidechain"] = json!(false);
        row["timestamp"] = json!("2026-01-01T00:00:00.123Z");
        row["version"] = json!("2.1.352");
        row["entrypoint"] = json!("cli");
        if row["type"] == "assistant" {
            row["madeBy"] = json!("model");
            row["message"]["type"] = json!("message");
            row["message"]["model"] = json!("sample");
            row["message"]["role"] = json!("assistant");
        } else {
            row["message"]["role"] = json!("user");
        }
        row
    };
    let rows = [
        claude(
            json!({"type":"user","uuid":"input","promptSource":"typed","message":{"content":"private"}}),
        ),
        claude(
            json!({"type":"assistant","uuid":"text","apiBlockIndex":0,"message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"text","text":"checking"}]}}),
        ),
        claude(
            json!({"type":"assistant","uuid":"tool","apiBlockIndex":1,"message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"call1","name":"Bash","input":{"description":"Run tests","command":"private"}}]}}),
        ),
        claude(
            json!({"type":"user","uuid":"result","message":{"content":[{"type":"tool_result","tool_use_id":"call1","content":"private","is_error":false}]}}),
        ),
    ];
    db.set_features(
        &log,
        &Features {
            turn_started: true,
            tool_calls: true,
            since: 0,
        },
    )
    .unwrap();
    fs::write(&path, lines(&rows[..2])).unwrap();
    let file = fs::File::open(&path).unwrap();
    let owner = synthetic_owner(&file);
    let b = binding("claude");
    let page = |lane: &mut Lane, db: &mut Store| {
        lane.page(
            db,
            &log,
            &b,
            (
                owner,
                file.try_clone().unwrap(),
                file.metadata().unwrap().len(),
            ),
            true,
            false,
            &Sweep::new(Instant::now()),
        )
        .unwrap();
    };
    let mut lane = Lane::load(&db, &log).unwrap();
    page(&mut lane, &mut db);
    let first = db.read(&log, "reader", None).unwrap();
    assert_eq!(first["last_seq"], 1, "{first}");
    assert_eq!(first["events"][0]["event"]["type"], "turn.started");
    assert_eq!(first["events"][0]["event"]["turn_id"], "input");

    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(lines(&rows[2..]).as_bytes())
        .unwrap();
    drop(lane);
    drop(db);
    let mut db = Store::open(&root).unwrap();
    let mut lane = Lane::load(&db, &log).unwrap();
    page(&mut lane, &mut db);
    page(&mut lane, &mut db);
    let all = db.read(&log, "reader", None).unwrap();
    let shape: Vec<_> = all["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["event"]["type"].clone(), e["event"]["phase"].clone()))
        .collect();
    assert_eq!(
        shape,
        [
            (json!("turn.started"), Value::Null),
            (json!("reply"), json!("progress")),
            (json!("tool"), json!("start")),
            (json!("tool"), json!("end")),
        ],
        "{all}"
    );
    assert_eq!(
        all["events"][3]["source_id"],
        json!(["file", "claude", "main", "tool", null, "call1", "end"])
    );
    assert!(!fs::read(root.join("events.db"))
        .unwrap()
        .windows(7)
        .any(|w| w == b"private"));

    // Clearing the features is stored too. A fresh lane reads them back.
    db.set_features(&log, &Features::default()).unwrap();
    assert_eq!(Lane::load(&db, &log).unwrap().features, Features::default());
    fs::remove_dir_all(root).unwrap();
}

/// What screen detection reports for a Claude pane that reads working: its
/// own turn (input closed) or only background work behind an open prompt.
fn claude_working_screen(pane_id: crate::layout::PaneId, input_open: bool) -> AppEvent {
    AppEvent::StateChanged {
        pane_id,
        agent: Some(crate::detect::Agent::Claude),
        state: crate::detect::AgentState::Working,
        visible_blocker: false,
        visible_working: false,
        input_open,
        process_exited: false,
        observed_at: Instant::now(),
    }
}

// The journal reads a stopped Claude with background work from the open
// prompt. That signal is gone while a hook decides the state, so check that
// none of the official Claude reports, including the state reports of its
// removed legacy hooks, takes the decision away from the screen.
#[tokio::test]
async fn claude_hook_reports_leave_the_open_prompt_to_the_screen() {
    use crate::agent_resume::AgentSessionRef;
    use crate::detect::AgentState;
    use crate::terminal::agent_replies::AgentReplyReport;
    let (mut app, id, _) = crate::app::transcripts::tests::bound_app();
    let pane_id = app.state.workspaces[0].tabs[0].root_pane;
    *app.state.terminals.get_mut(&id).unwrap() =
        crate::terminal::TerminalState::new(id.clone(), "/tmp".into());
    app.handle_internal_event(claude_working_screen(pane_id, true));
    let opened_at = app.state.terminals[&id].input_open_since();
    assert!(opened_at.is_some());
    for (seq, state) in [(21, AgentState::Idle), (22, AgentState::Working)] {
        app.handle_internal_event(AppEvent::HookStateReported {
            pane_id,
            source: "herdr:claude".into(),
            agent_label: "claude".into(),
            state,
            message: None,
            seq: Some(seq),
            session_ref: AgentSessionRef::id("main"),
        });
    }
    app.handle_internal_event(AppEvent::AgentSessionReported {
        pane_id,
        source: "herdr:claude".into(),
        agent_label: "claude".into(),
        seq: Some(23),
        session_ref: AgentSessionRef::id("main"),
        session_start_source: None,
        stop: Default::default(),
    });
    let t = app.state.terminals.get_mut(&id).unwrap();
    t.record_agent_reply(
        AgentReplyReport {
            source: "herdr:claude".into(),
            agent_label: "claude".into(),
            seq: Some(24),
            agent_session_id: Some("main".into()),
            text: "done".into(),
            truncated: false,
        },
        &mut 0,
    );
    app.handle_internal_event(claude_working_screen(pane_id, true));
    let t = &app.state.terminals[&id];
    assert!(t.hook_authority.is_none());
    assert_eq!(t.state, AgentState::Working);
    assert_eq!(t.input_open_since(), opened_at);
}

// Claude stops with background subagents or shells still running: the Stop
// is in the transcript and the prompt is open, but the title and the
// background rules keep the pane working until the last task ends. The turn
// is over at the Stop, so it ends then and says that background work may
// continue it. A Claude whose own turn runs (input closed) keeps its turn.
#[tokio::test]
async fn status_claude_stopped_with_background_work_ends_the_turn_at_once() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let (mut app, id, _) = crate::app::transcripts::tests::bound_app();
    let pane_id = app.state.workspaces[0].tabs[0].root_pane;
    *app.state.terminals.get_mut(&id).unwrap() =
        crate::terminal::TerminalState::new(id.clone(), "/tmp".into());
    app.handle_internal_event(claude_working_screen(pane_id, false));
    app.state
        .terminals
        .get_mut(&id)
        .unwrap()
        .set_agent_session_ref(
            "herdr:claude".into(),
            "claude".into(),
            crate::agent_resume::AgentSessionRef::id("main"),
            Some(20),
        )
        .unwrap();
    let sample = |app: &App, l: &mut Lab| {
        for _ in 0..2 {
            let (signal, held) = app.sample_status_for_test(&id);
            l.poll(signal, held).unwrap();
        }
    };
    let r = candidate_rows("claude");
    let mut l = Lab::new("claude");

    // An open prompt without the Stop in the transcript is no end.
    l.add(&r[..3]);
    app.handle_internal_event(claude_working_screen(pane_id, true));
    sample(&app, &mut l);
    assert_eq!(l.events().len(), 1);

    // The Stop is written while the screen still shows the turn running.
    app.handle_internal_event(claude_working_screen(pane_id, false));
    l.add(&[r[5].clone(), summary("r3")]);
    sample(&app, &mut l);
    assert_eq!(l.events().len(), 2);

    // The prompt opens while background work keeps the pane working.
    app.handle_internal_event(claude_working_screen(pane_id, true));
    sample(&app, &mut l);
    let e = l.events();
    assert_eq!(e.len(), 3, "{e:?}");
    let end = &e[2]["event"];
    assert_eq!(end["type"], "turn.ended");
    assert_eq!(end["turn_id"], "input");
    assert_eq!(end["reason"], "completed");
    assert_eq!(end["evidence"], "status_idle");
    assert_eq!(end["background_pending"], true);
    assert_eq!(end["final"], e[1]["source_id"]);
}

// Only Claude keeps its prompt open while background work keeps it working.
// For other agents a working pane is never idle to the journal, whatever
// the screen reports about the input.
#[tokio::test]
async fn status_open_prompt_of_other_working_agents_is_not_idle() {
    use crate::detect::{Agent, AgentState};
    let (mut app, id, _) = crate::app::transcripts::tests::bound_app();
    let pane_id = app.state.workspaces[0].tabs[0].root_pane;
    for agent in [Agent::Codex, Agent::Antigravity] {
        *app.state.terminals.get_mut(&id).unwrap() =
            crate::terminal::TerminalState::new(id.clone(), "/tmp".into());
        app.handle_internal_event(AppEvent::StateChanged {
            pane_id,
            agent: Some(agent),
            state: AgentState::Working,
            visible_blocker: false,
            visible_working: false,
            input_open: true,
            process_exited: false,
            observed_at: Instant::now(),
        });
        let t = &app.state.terminals[&id];
        assert_eq!(t.state, AgentState::Working, "{agent:?}");
        assert!(t.input_open_since().is_some(), "{agent:?}");
        assert_eq!(app.sample_status_for_test(&id).0.idle, None, "{agent:?}");
    }
}

// A finished background task starts a Claude turn by itself with a system
// prompt (a task notification). After the Stop, or after the owner
// cancelled the turn, that is new work: the open turn ends first and the
// notification continues it, even when no idle sample ended it before.
#[test]
fn status_claude_task_notification_after_a_settled_turn_continues_it() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let r = candidate_rows("claude");
    for settled in ["stop", "cancel"] {
        let mut l = Lab::new("claude");
        if settled == "stop" {
            let mut result = r[0].clone();
            result["uuid"] = json!("result");
            result.as_object_mut().unwrap().remove("promptSource");
            result["toolUseResult"] = json!({"backgroundTaskId":"bg"});
            l.add(&[
                r[0].clone(),
                r[2].clone(),
                result,
                r[5].clone(),
                summary("r3"),
            ]);
        } else {
            let mut interrupt = r[0].clone();
            interrupt["uuid"] = json!("interrupt");
            interrupt.as_object_mut().unwrap().remove("promptSource");
            interrupt["rowSource"] = json!("harness");
            interrupt["message"]["content"] =
                json!([{"type":"text","text":"[Request interrupted by user for tool use]"}]);
            l.add(&[r[0].clone(), r[2].clone(), interrupt]);
        }
        // The screen never read idle, so no sample ended the turn.
        l.twice(Status::default());
        let before = l.events().len();
        assert_eq!(before, usize::from(settled == "stop"), "{settled}");

        let mut wake = r[0].clone();
        wake["uuid"] = json!("wake");
        wake["promptSource"] = json!("system");
        wake["message"]["content"] = json!("<task-notification>\n<task-id>bg</task-id>");
        l.add(&[wake, r[6].clone(), summary("r4")]);
        l.twice(Status::default());
        l.resume();
        l.twice(idle(2));
        let e = l.events();
        let e = &e[before..];
        assert_eq!(e.len(), 4, "{settled}: {e:?}");
        let ended = &e[0]["event"];
        assert_eq!(ended["type"], "turn.ended", "{settled}");
        assert_eq!(ended["turn_id"], "input");
        assert_eq!(ended["inputs"], json!(["input"]));
        assert_eq!(ended["evidence"], "next_input");
        if settled == "stop" {
            assert_eq!(ended["reason"], "completed");
            assert_eq!(ended["background_pending"], true);
            assert_eq!(ended["final"], l.events()[0]["source_id"]);
        } else {
            assert_eq!(ended["reason"], "cancelled");
            assert_eq!(ended["final"], Value::Null);
        }
        let started = &e[1]["event"];
        assert_eq!(started["type"], "turn.started");
        assert_eq!(started["turn_id"], "continuation:wake");
        assert_eq!(started["continues_turn_id"], "input");
        assert_eq!(started["inputs"], json!([]));
        assert_eq!(e[2]["event"]["text"], "Choose?");
        assert_eq!(e[2]["event"]["turn_id"], "continuation:wake");
        let last = &e[3]["event"];
        assert_eq!(last["type"], "turn.ended");
        assert_eq!(last["turn_id"], "continuation:wake");
        assert_eq!(last["continues_turn_id"], "input");
        assert_eq!(last["reason"], "completed");
        assert_eq!(last["final"], e[2]["source_id"]);
    }
}

/// Rewrite a committed boundary the way a server that marked prompts stored
/// it: with a `prompt_ids` list inside the body its receipt digests.
fn store_boundaries_with_prompt_ids(root: &std::path::Path, digest: &str) {
    let conn = rusqlite::Connection::open(root.join("events.db")).unwrap();
    let rows: Vec<(u64, String)> = conn
        .prepare("SELECT seq,body FROM events")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for (seq, body) in rows {
        let mut event: Value = serde_json::from_str(&body).unwrap();
        let Some(n) = event["inputs"].as_array().map(Vec::len) else {
            continue;
        };
        if !matches!(
            event["type"].as_str(),
            Some("turn.started" | "turn.ended" | "exited")
        ) {
            continue;
        }
        event["prompt_ids"] = json!(vec![digest; n]);
        let body = event.to_string();
        let sum = <sha2::Sha256 as sha2::Digest>::digest(body.as_bytes()).to_vec();
        conn.execute(
            "UPDATE events SET body=? WHERE seq=?",
            rusqlite::params![body, seq],
        )
        .unwrap();
        conn.execute(
            "UPDATE receipts SET digest=? WHERE seq=? AND source=(SELECT source FROM events WHERE seq=?)",
            rusqlite::params![sum, seq, seq],
        )
        .unwrap();
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS plain_boundaries;
         CREATE TABLE prompt_tokens(token INTEGER PRIMARY KEY AUTOINCREMENT,digest TEXT NOT NULL);
         INSERT INTO prompt_tokens VALUES(287,'digest');",
    )
    .unwrap();
}

fn marked_claude_row(mut row: Value) -> Value {
    row["sessionId"] = json!("main");
    row["isSidechain"] = json!(false);
    row["timestamp"] = json!("2026-01-01T00:00:00.123Z");
    row["version"] = json!("2.1.352");
    row["entrypoint"] = json!("cli");
    if row["type"] == "assistant" {
        row["madeBy"] = json!("model");
        row["message"]["type"] = json!("message");
        row["message"]["model"] = json!("sample");
        row["message"]["role"] = json!("assistant");
    } else if row["type"] == "user" {
        row["message"]["role"] = json!("user");
    }
    row
}

fn marked_prompt(id: &str) -> Value {
    marked_claude_row(
        json!({"type":"user","uuid":id,"promptSource":"typed","message":{"content":"[h:000000011f] private"}}),
    )
}

fn request_turn_starts(l: &mut Lab) {
    let features = crate::transcript::features::Features {
        turn_started: true,
        tool_calls: false,
        since: 0,
    };
    l.db.set_features(&l.log, &features).unwrap();
    l.resume();
}

// A server that marked prompts committed boundaries with `prompt_ids`. Its
// successor reparses them from a rewound Claude checkpoint without that list.
#[test]
fn boundaries_committed_with_prompt_ids_replay_once_from_a_rewound_checkpoint() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    request_turn_starts(&mut l);
    let answer = |uuid: &str, stop: &str| {
        marked_claude_row(
            json!({"type":"assistant","uuid":uuid,"apiBlockIndex":0,"message":{"id":uuid,"stop_reason":stop,"content":[{"type":"text","text":uuid}]}}),
        )
    };
    l.add(&[
        marked_prompt("input"),
        answer("done", "end_turn"),
        summary("done"),
        marked_prompt("next"),
        answer("checking", "tool_use"),
    ]);
    l.twice(idle(1));
    let types = |events: &[Value]| -> Vec<String> {
        events
            .iter()
            .map(|e| e["event"]["type"].as_str().unwrap().to_owned())
            .collect()
    };
    let before = l.events();
    assert_eq!(
        types(&before),
        ["turn.started", "reply", "turn.ended", "turn.started"],
        "{before:?}"
    );
    assert_eq!(
        l.db.checkpoint(&l.log).unwrap().1["parsed"],
        Value::Null,
        "the checkpoint must be rewound behind the committed boundaries"
    );
    store_boundaries_with_prompt_ids(&l.root, "digest");
    let before = l.events();

    l.resume();
    l.poll(idle(2), false).unwrap();
    l.add(&[marked_claude_row(
        json!({"type":"assistant","uuid":"tool","apiBlockIndex":1,"message":{"id":"checking","stop_reason":"tool_use","content":[{"type":"tool_use","id":"call","name":"Read","input":{}}]}}),
    )]);
    l.poll(idle(2), false).unwrap();
    let page = l.db.read(&l.log, "reader", None).unwrap();
    assert!(page["paused"].is_null(), "{page}");
    let after = l.events();
    assert_eq!(after[..before.len()], before[..]);
    assert_eq!(types(&after[before.len()..]), ["reply"], "{after:?}");
}

#[test]
fn restored_unpublished_boundary_is_published_without_prompt_ids() {
    if crate::app::transcripts::tests::isolated_home().is_none() {
        return;
    }
    let mut l = Lab::new("claude");
    request_turn_starts(&mut l);
    l.add(&[marked_prompt("input")]);
    l.poll(idle(1), false).unwrap();
    let queued = json!({"type":"turn.started","source":"claude","turn_id":"queued",
        "inputs":["queued"],"prompt_ids":["000000011f"],"offset":1});
    rusqlite::Connection::open(l.root.join("events.db"))
        .unwrap()
        .execute(
            "UPDATE streams SET checkpoint=json_set(checkpoint,'$.reader.ready',json(?)) WHERE log=?",
            rusqlite::params![json!([queued]).to_string(), l.log],
        )
        .unwrap();
    l.resume();
    l.poll(idle(2), false).unwrap();
    let events = l.events();
    let last = &events.last().unwrap()["event"];
    assert_eq!(last["turn_id"], "queued", "{events:?}");
    assert!(last.get("prompt_ids").is_none(), "{last}");
}

#[path = "turn_errors.rs"]
mod turn_errors;

#[path = "turn_error_upgrade.rs"]
mod turn_error_upgrade;
