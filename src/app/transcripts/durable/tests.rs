use super::*;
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
            for field in ["seq", "observed_at_ms", "committed_at_ms"] {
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
        assert_eq!(db.read(&log, "reader", None).unwrap()["last_seq"], 400);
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
        assert_eq!(page["last_seq"], 401);
        while page["events"].as_array().unwrap().last().unwrap()["seq"] != 401 {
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
