//! The script runs the same test in the pre-upgrade writer and in the new binary.
//! It never edits SQLite or synthesizes a receipt or checkpoint.
use super::*;

fn error(id: &str) -> Value {
    json!({"type":"assistant","uuid":id,"isSidechain":false,"sessionId":"main",
        "entrypoint":"cli","madeBy":"model","isApiErrorMessage":true,"error":"rate_limit",
        "timestamp":"2026-01-01T00:00:02Z","message":{"type":"message","role":"assistant",
        "id":id,"model":"<synthetic>","stop_reason":"stop_sequence",
        "content":[{"type":"text","text":"Quota exhausted"}]}})
}

fn save(mut lab: Lab, dest: &std::path::Path) {
    let events = lab.events();
    fs::write(lab.root.join("events"), json!(events).to_string()).unwrap();
    fs::write(lab.root.join("log"), &lab.log).unwrap();
    fs::rename(&lab.root, dest).unwrap();
    fs::create_dir(&lab.root).unwrap();
}

fn reopen(root: std::path::PathBuf, cli: &str) -> Lab {
    let log = fs::read_to_string(root.join("log")).unwrap();
    let mut db = Store::open(&root).unwrap();
    let lane = Lane::load(&db, &log).unwrap();
    let file = fs::OpenOptions::new()
        .append(true)
        .open(root.join("transcript"))
        .unwrap();
    let expected: Value =
        serde_json::from_str(&fs::read_to_string(root.join("events")).unwrap()).unwrap();
    assert_eq!(db.read(&log, "reader", None).unwrap()["events"], expected);
    Lab {
        root,
        db,
        log,
        lane,
        b: binding(cli),
        file,
    }
}

fn restart(l: &mut Lab) {
    l.db = Store::open(&l.root.join("spare")).unwrap();
    l.db = Store::open(&l.root).unwrap();
    l.resume();
}

#[test]
#[ignore = "run scripts/test-turn-error-upgrade.sh with the pre-upgrade writer"]
fn claude_replays_queued_input_before_the_first_safe_checkpoint() {
    let root =
        std::path::PathBuf::from(std::env::var_os("HERDR_UPGRADE_LAB").unwrap()).join("claude");
    let r = candidate_rows("claude");
    if std::env::var_os("HERDR_UPGRADE_WRITE").is_some() {
        let mut l = Lab::new("claude");
        request_turn_starts(&mut l);
        let mut queued = r[0].clone();
        queued["uuid"] = json!("joined");
        queued["promptSource"] = json!("queued");
        l.add(&[
            r[0].clone(),
            error("failed"),
            queued,
            r[5].clone(),
            r[1].clone(),
        ]);
        l.twice(idle(1));
        assert!(l.db.checkpoint(&l.log).unwrap().1["parsed"].is_null());
        assert_eq!(l.events()[1]["event"]["inputs"], json!(["input", "joined"]));
        save(l, &root);
        return;
    }
    let mut l = reopen(root, "claude");
    let original = l.events();
    l.twice(idle(2));
    assert_eq!(l.events(), original);
    restart(&mut l);
    l.add(&[r[2].clone(), r[6].clone(), summary("r4")]);
    l.twice(idle(3));
    let events = l.events();
    let end = &events.last().unwrap()["event"];
    assert_eq!(end["inputs"], json!(["input", "joined"]));
    assert_eq!(end["turn_id"], "input");
    assert!(end["final"].is_array());
    let mut next = r[0].clone();
    next["uuid"] = json!("fresh");
    let mut fresh_error = error("new-error");
    fresh_error["parentUuid"] = json!("fresh");
    l.add(&[next, fresh_error]);
    l.poll(idle(4), false).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    l.poll(idle(4), false).unwrap();
    let events = l.events();
    assert_eq!(
        events.last().unwrap()["event"]["error"]["message"],
        "Quota exhausted"
    );
    restart(&mut l);
    l.twice(idle(5));
    assert_eq!(events, l.events());
}

#[test]
#[ignore = "run scripts/test-turn-error-upgrade.sh with the pre-upgrade writer"]
fn agy_keeps_the_old_open_turn_across_two_restarts() {
    let root = std::path::PathBuf::from(std::env::var_os("HERDR_UPGRADE_LAB").unwrap()).join("agy");
    let r = candidate_rows("agy");
    if std::env::var_os("HERDR_UPGRADE_WRITE").is_some() {
        let mut l = Lab::new("agy");
        request_turn_starts(&mut l);
        l.add(&r[..2]);
        l.twice(idle(1));
        assert_eq!(l.events().len(), 2);
        save(l, &root);
        return;
    }
    let mut l = reopen(root, "agy");
    let original = l.events();
    l.add(&[
        json!({"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","step_index":2,
        "created_at":"2026-01-01T00:00:02Z","error":"Model unavailable"}),
    ]);
    l.twice(idle(2));
    assert!(l.db.checkpoint(&l.log).unwrap().1["reader"]["settlement"]["error"].is_null());
    assert_eq!(original, l.events());
    restart(&mut l);
    l.add(&r[4..]);
    l.twice(stopped("Choose?"));
    let events = l.events();
    assert_eq!(
        events.last().unwrap()["event"]["final"],
        events[2]["source_id"]
    );
    assert_eq!(events.last().unwrap()["event"]["turn_id"], "0");
    restart(&mut l);
    l.twice(idle(4));
    assert_eq!(l.events(), events);
}

#[test]
#[ignore = "run scripts/test-turn-error-upgrade.sh with the pre-upgrade writer"]
fn claude_old_error_and_stop_cannot_replace_a_new_answer() {
    let root =
        std::path::PathBuf::from(std::env::var_os("HERDR_UPGRADE_LAB").unwrap()).join("duplicate");
    let r = candidate_rows("claude");
    let mut err = error("err1");
    err["parentUuid"] = json!("input");
    let mut stop = summary("err1");
    stop["uuid"] = json!("old-stop");
    stop["timestamp"] = json!("2026-01-01T00:00:02.500Z");
    if std::env::var_os("HERDR_UPGRADE_WRITE").is_some() {
        let mut l = Lab::new("claude");
        request_turn_starts(&mut l);
        let mut next = r[0].clone();
        next["uuid"] = json!("next");
        next["timestamp"] = json!("2026-01-01T00:00:03Z");
        l.add(&[r[0].clone(), err, stop, next]);
        l.twice(idle(1));
        assert_eq!(l.events().last().unwrap()["event"]["turn_id"], "next");
        save(l, &root);
        return;
    }
    let mut l = reopen(root, "claude");
    let original = l.events();
    l.twice(idle(2));
    restart(&mut l);
    let mut answer = r[5].clone();
    answer["timestamp"] = json!("2026-01-01T00:00:04Z");
    l.add(&[answer, summary("r3"), err.clone(), stop.clone()]);
    l.twice(idle(3));
    let next = l.events();
    assert_eq!(
        next.last().unwrap()["event"]["final"],
        next[original.len()]["source_id"]
    );
    let mut fresh = r[0].clone();
    fresh["uuid"] = json!("fresh");
    fresh["timestamp"] = json!("2026-01-01T00:00:05Z");
    let mut reply = r[6].clone();
    reply["timestamp"] = json!("2026-01-01T00:00:06Z");
    l.add(&[fresh, reply, summary("r4")]);
    l.poll(Status::default(), false).unwrap();
    restart(&mut l);
    l.add(&[err, stop]);
    l.twice(idle(4));
    let events = l.events();
    assert!(events.starts_with(&original));
    let end = &events.last().unwrap()["event"];
    assert_eq!(end["turn_id"], "fresh");
    assert_eq!(end["final"], events[events.len() - 2]["source_id"], "{end}");
    assert!(end.get("error").is_none());
    restart(&mut l);
    l.twice(idle(5));
    assert_eq!(events, l.events());
}

#[test]
#[ignore = "run scripts/test-turn-error-upgrade.sh with the pre-upgrade writer"]
fn agy_upgrade_between_background_stop_and_settlement_keeps_the_continuation() {
    let root =
        std::path::PathBuf::from(std::env::var_os("HERDR_UPGRADE_LAB").unwrap()).join("background");
    let r = candidate_rows("agy");
    if std::env::var_os("HERDR_UPGRADE_WRITE").is_some() {
        let mut l = Lab::new("agy");
        l.lane
            .request_features(
                &l.db,
                &l.log,
                Features {
                    tool_calls: true,
                    turn_started: true,
                    since: 0,
                },
            )
            .unwrap();
        l.add(&[r[0].clone(), r[3].clone()]);
        let mut first = idle(1);
        first.agy.background = Some(1_790_000_000_000_000_000);
        l.poll(first, false).unwrap();
        assert_eq!(l.events().len(), 2);
        let state = &l.db.checkpoint(&l.log).unwrap().1["reader"];
        assert_eq!(state["settlement"]["confirmed"], true);
        assert_eq!(state["settlement"]["background"], true);
        assert!(state.get("agy_step_index").is_none());
        save(l, &root);
        return;
    }
    let mut l = reopen(root, "agy");
    let original = l.events();
    let mut answer = r[4].clone();
    answer["step_index"] = json!(6);
    l.add(&[
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":4,
            "created_at":"2026-01-01T00:00:00Z","tool_calls":[{"name":"run_command"}]}),
        json!({"type":"GENERIC","step_index":5,"source":"MODEL","status":"DONE"}),
        answer,
    ]);
    l.twice(stopped("Choose?"));
    let e = l.events();
    assert!(e.starts_with(&original));
    assert_eq!(e.len(), 8, "{e:?}");
    assert_eq!(e[2]["event"]["final"], e[1]["source_id"]);
    assert_eq!(e[3]["event"]["continues_turn_id"], "0");
    assert_eq!(e[4]["event"]["id"], "4.0");
    assert_eq!(e[5]["event"]["id"], "4.0");
    assert_eq!(e[5]["event"]["result"], "success");
    assert_eq!(e[6]["event"]["text"], "Choose?");
    assert_eq!(e[7]["event"]["final"], e[6]["source_id"]);
    for row in &e[3..] {
        assert_eq!(row["event"]["turn_id"], "continuation:4");
    }
    restart(&mut l);
    l.twice(idle(2));
    assert_eq!(l.events(), e);
}

#[test]
#[ignore = "run scripts/test-turn-error-upgrade.sh with the pre-upgrade writer"]
fn agy_upgrade_with_an_open_tool_keeps_the_first_result() {
    let root =
        std::path::PathBuf::from(std::env::var_os("HERDR_UPGRADE_LAB").unwrap()).join("tool");
    let r = candidate_rows("agy");
    if std::env::var_os("HERDR_UPGRADE_WRITE").is_some() {
        let mut l = Lab::new("agy");
        l.lane
            .request_features(
                &l.db,
                &l.log,
                Features {
                    tool_calls: true,
                    ..Features::default()
                },
            )
            .unwrap();
        l.add(&r[..2]);
        l.twice(idle(1));
        assert_eq!(l.events().last().unwrap()["event"]["id"], "1.0");
        save(l, &root);
        return;
    }
    let mut l = reopen(root, "agy");
    l.add(&[
        json!({"type":"GENERIC","step_index":2,"source":"MODEL","status":"ERROR","error":"Tool failed"}),
        json!({"type":"GENERIC","step_index":3,"source":"MODEL","status":"DONE"}),
        r[4].clone()
    ]);
    l.twice(stopped("Choose?"));
    let e = l.events();
    assert_eq!(e[2]["event"]["id"], "1.0");
    assert_eq!(e[2]["event"]["result"], "failed");
    assert_eq!(e[4]["event"]["final"], e[3]["source_id"]);
    restart(&mut l);
    l.twice(idle(2));
    assert_eq!(l.events(), e);
}
