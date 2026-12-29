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
            summary("failed"),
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
    l.add(&[next, error("new-error"), summary("new-error")]);
    l.twice(idle(4));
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
