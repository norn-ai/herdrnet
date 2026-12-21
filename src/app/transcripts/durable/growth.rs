use super::*;

#[test]
fn synthetic_fleet_storage() {
    use crate::transcript::tests::{codex, complete, message, start};
    for cli in ["codex", "claude", "agy"] {
        let path = format!(
            "{}/tests/fixtures/journal-growth/{cli}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let samples: Vec<Value> = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let root = std::env::temp_dir().join(generation());
        let mut db = Store::open(&root).unwrap();
        let size = || fs::metadata(root.join("events.db")).unwrap().len();
        let baseline = size();
        let mut logs = vec![];
        let mut total = 0;
        let mut cp = 0;
        let mut peak = 0;
        for (n, s) in samples.iter().enumerate() {
            let num = |name: &str| s[name].as_u64().unwrap_or_default() as usize;
            let (cmd, msg, ends, bytes) = (num("tools"), num("replies"), num("ends"), num("bytes"));
            let turns = num("inputs").max(ends).max(1);
            let session = format!("{n:036}");
            let log = db
                .register(
                    &session,
                    "reader",
                    &json!({"cli":cli,"session":session,"epoch":1,"child":n}),
                )
                .unwrap()["log_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let mut rows = Vec::new();
            let sample = candidate_rows(cli);
            if cli == "codex" {
                rows.push(codex()[0].clone());
            }
            let group = |i: usize, v: usize| i * v / turns..(i + 1) * v / turns;
            for i in 0..turns {
                let turn = format!("i{i:035}");
                if cli == "codex" {
                    rows.extend(start(&turn));
                } else {
                    let mut input = sample[0].clone();
                    if cli == "claude" {
                        input["uuid"] = json!(turn);
                    } else {
                        input["step_index"] = json!(rows.len());
                    }
                    rows.push(input);
                }
                for j in group(i, cmd) {
                    if cli == "claude" {
                        let mut tool = sample[2].clone();
                        tool["uuid"] = json!(format!("t{j:035}"));
                        rows.push(tool);
                    } else if cli == "codex" {
                        rows.push(json!({"timestamp":"2026-01-01T00:00:00Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"main","turn_id":turn,"completed_at_ms":1100,"item":{"type":"CommandExecution","id":format!("c{j:035}"),"status":"completed","exit_code":0}}}));
                    }
                }
                for j in group(i, msg) {
                    let body = "x".repeat(bytes / msg + usize::from(j < bytes % msg));
                    let id = format!("m{j:035}");
                    if cli == "codex" {
                        rows.push(message(&turn, &id, "commentary", &body));
                    } else if cli == "claude" {
                        let mut v = sample[5].clone();
                        v["uuid"] = json!(id);
                        v["message"]["id"] = json!(id);
                        v["message"]["content"][0]["text"] = json!(body);
                        rows.push(v);
                    } else {
                        let mut v = sample[3].clone();
                        v["step_index"] = json!(rows.len());
                        v["content"] = json!(body);
                        rows.push(v);
                    }
                }
                if i < ends {
                    let mut v = complete(&turn, "");
                    v["payload"]["last_agent_message"] = Value::Null;
                    rows.push(v);
                }
            }
            rows.resize_with(num("rows").max(rows.len()), || json!({"type":"other"}));
            let input = lines(&rows).replace("\"main\"", &format!("\"{session}\""));
            fs::write(root.join("source"), input).unwrap();
            let f = fs::File::open(root.join("source")).unwrap();
            let end = f.metadata().unwrap().len();
            let mut lane = Lane::default();
            lane.scan.owner = Some(synthetic_owner(&f));
            lane.scan.file = Some(f.try_clone().unwrap());
            lane.scan.verified_end = Some(end);
            lane.scan.reader = Some(Reader::new(cli, &session, 0));
            let mut b = binding(cli);
            b.session = session;
            loop {
                let r = lane.scan.reader.as_mut().unwrap();
                let before = r.offset;
                r.decisions = Some(Vec::new());
                r.poll_snapshot(&f, end, false, false);
                assert!(r.offset > before, "{:?}", r.paused);
                let done = r.offset == end;
                lane.persist(&mut db, &log, &b).unwrap();
                if done {
                    break;
                }
            }
            let sz = lane.saved.to_string().len();
            cp += sz;
            peak = peak.max(sz);
            let high = (ends + msg + if cli == "codex" { cmd } else { turns - 1 }) as u64;
            total += high;
            logs.push((log, high));
        }
        let before = size();
        for (log, high) in logs {
            let mut c = 0;
            loop {
                let page = db.read(&log, "reader", Some(c)).unwrap();
                assert_eq!(page["last_seq"], high);
                if high == 0 {
                    break;
                }
                c = page["events"].as_array().unwrap().last().unwrap()["seq"]
                    .as_u64()
                    .unwrap();
                if c == high {
                    break;
                }
            }
            db.ack(&log, "reader", high).unwrap();
        }
        let after = size();
        drop(db);
        let conn = rusqlite::Connection::open(root.join("events.db")).unwrap();
        let free: u64 = conn
            .query_row(
                "SELECT page_size*freelist_count FROM pragma_page_size,pragma_freelist_count",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let receipts: u64 = conn
            .query_row(
                "SELECT sum(length(log)+length(source)+length(digest)+8) FROM receipts",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            total,
            match cli {
                "codex" => 9196,
                "claude" => 1497 + 836,
                _ => 809 + 266,
            }
        );
        println!("FLEET {cli} files={} events={total} empty={baseline} before={before} after={after} free={free} retained={} receipts={receipts} checkpoints={cp} largest={peak}",samples.len(),after-free);
        drop(conn);
        fs::remove_dir_all(root).unwrap();
    }
}
