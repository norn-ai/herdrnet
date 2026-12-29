use super::*;
mod store;
use store::{Fact, Failure, Store};
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Failure>;
use crate::api::schema::{AgentIngestParams as Ingest, JournalAction};
use crate::transcript::features::Features;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
type Snapshot = (TranscriptOwner, std::fs::File, u64);

fn facts(b: &Binding, reader: &mut Reader) -> Vec<Fact> {
    reader
        .events
        .drain(..)
        .map(|mut event| {
            let key = crate::transcript::source_id(&b.cli, &b.session, &event);
            if let Some(map) = event.as_object_mut() {
                for k in ["seq", "committed_at_ms"] {
                    map.remove(k);
                }
            }
            Fact::new(key, event)
        })
        .collect()
}

// Check the last committed record boundary on every reopen, including copy-truncate.
fn anchor(file: &std::fs::File, end: u64) -> Result<Value> {
    use std::os::unix::fs::FileExt;
    let start = end.saturating_sub(4096);
    let mut buf = vec![0; (end - start) as usize];
    file.read_exact_at(&mut buf, start)
        .map_err(|_| Failure("read_failed"))?;
    Ok(json!(format!("{:x}", Sha256::digest(&buf))))
}

#[derive(Clone, Copy, Default)]
struct Status {
    idle: Option<u64>,
    /// The agent reads working only because of background work; see
    /// `claude_waits_on_background_work` in the worker.
    background: bool,
    agy: crate::terminal::state::AgyProof,
}

/// Whether a takeover still keeps prompts from the agent. Only the pane can
/// lift it: the transcript ends turns and starts others while the agent works.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Guard {
    /// The pane has not read idle in two samples since the takeover.
    #[default]
    Waiting,
    /// It has. The prompt is open for as long as the pane stays idle.
    Idle,
    /// A turn began after that, or the stream failed. Nothing is left to guard.
    Over,
}

/// Where a takeover began. It is stored next to the log, so it outlives the
/// log's own reader and also bounds the streams that replace this one.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Takeover {
    session: String,
    /// Length of the transcript at that time.
    end: u64,
    /// Digest of the bytes just before `end`. An older server stored none.
    anchor: Value,
    at_ms: i64,
    /// The agent's own turn was not running.
    idle: bool,
    /// Work that it had left in the background still ran.
    background: bool,
    guard: Guard,
}

impl Takeover {
    fn new(b: &Binding, file: &std::fs::File, end: u64, status: Status) -> Result<Self> {
        Ok(Self {
            anchor: anchor(file, end)?,
            idle: status.idle.is_some(),
            background: status.background || status.agy.background.is_some(),
            ..Self::unverified(b, end)
        })
    }
    /// The takeover of an older server. What the agent was doing is unknown,
    /// and that stream never followed its turn.
    fn unverified(b: &Binding, end: u64) -> Self {
        Self {
            session: b.session.clone(),
            end,
            anchor: Value::Null,
            at_ms: crate::wall_clock::now_unix_ms(),
            idle: true,
            background: false,
            guard: Guard::default(),
        }
    }
    /// Whether the file still has the bytes before `end`, so that the takeover
    /// is where it was. A copy of the transcript qualifies too.
    fn holds(&self, file: &std::fs::File) -> Result<bool> {
        let length = file.metadata().map_err(|_| Failure("read_failed"))?.len();
        Ok(length >= self.end && self.anchor == anchor(file, self.end)?)
    }
    /// The first whole second after the takeover, for a transcript that it
    /// did not measure.
    fn since(&self) -> u64 {
        u64::try_from(self.at_ms).unwrap_or_default() / 1000 + 1
    }
    /// The reader of the first checkpoint. It skips every older record, which
    /// is what a server that does not follow the running turn makes of it, and
    /// what stays if the older records cannot be read.
    fn reader(&self, b: &Binding, owner: TranscriptOwner) -> Reader {
        let mut reader = Reader::new(&b.cli, &b.session, owner.since);
        reader.resume_after_conflict(0, self.end);
        reader
    }
}

#[derive(Default)]
struct Lane {
    // The last verified prefix can extend beyond the safe reader checkpoint.
    // Reparse the entire prefix with the turn boundaries of its original writer.
    turn_errors_from: u64,
    first_settled: Option<u64>,
    status: Status,
    // This observation is intentionally local to the current writer. An
    // imported status sequence can never confirm a pre-handoff observation.
    observed: Option<(u64, u64, Instant)>,
    scan: Scan,
    rev: u64,
    saved: Value,
    closed: bool,
    retiring: Option<u64>,
    rotation: Option<u64>,
    features: Features,
    takeover: Option<Takeover>,
    /// Goes through the records from before the takeover, over several
    /// samples if there are many. It is never stored.
    replay: Option<Reader>,
}
impl Lane {
    fn load(db: &Store, log: &str) -> Result<Self> {
        let (rev, saved) = db.checkpoint(log)?;
        if (rev == 0 && !saved.is_null() && saved != json!({"suspended":true}))
            || (rev > 0 && !saved.is_object())
        {
            return Err(Failure("journal_invalid"));
        }
        let features = db.features(log)?;
        let mut scan = Scan::default();
        if rev != 0 {
            scan.owner = serde_json::from_value(saved["owner"].clone())
                .map_err(|_| Failure("journal_invalid"))?;
            scan.reader = db.restore_reader(log, saved["reader"].clone())?;
            scan.verified_end = saved["verified_end"].as_u64();
            scan.contested = saved["contested"] == true;
        }
        let turn_errors_from = saved["turn_errors_from"]
            .as_u64()
            .or(scan.verified_end)
            .unwrap_or_default();
        if let Some(reader) = scan.reader.as_mut() {
            reader.turn_errors_from = turn_errors_from;
            reader.features = features.clone();
        }
        Ok(Self {
            scan,
            turn_errors_from,
            rev,
            rotation: saved["rotation"].as_u64(),
            retiring: saved["retiring"].as_u64(),
            closed: saved["closed"] == true,
            saved,
            status: Status::default(),
            observed: None,
            first_settled: None,
            features,
            takeover: db.takeover(log)?,
            replay: None,
        })
    }
    /// The latest open decides which opt-in events later records produce.
    /// A newly requested event starts after everything read so far. Those
    /// records already have their events committed, and adding to them
    /// now would publish out of order.
    fn request_features(&mut self, db: &Store, log: &str, mut next: Features) -> Result<()> {
        if next.names() == self.features.names() {
            return Ok(());
        }
        next.since = if self.features.lacks_any_of(&next) {
            let parsed = self.scan.reader.as_ref().map_or(0, |r| r.offset);
            self.scan.verified_end.unwrap_or(0).max(parsed)
        } else {
            self.features.since
        };
        db.set_features(log, &next)?;
        if let Some(reader) = self.scan.reader.as_mut() {
            reader.features = next.clone();
        }
        self.features = next;
        Ok(())
    }
    fn persist(&mut self, db: &mut Store, log: &str, b: &Binding) -> Result<()> {
        let reader = self
            .scan
            .reader
            .as_mut()
            .ok_or(Failure("ownership_unverified"))?;
        let pending = reader.unresolved();
        let records = reader.decisions.take();

        let file = self
            .scan
            .file
            .as_ref()
            .ok_or(Failure("ownership_unverified"))?;
        let boundary = anchor(file, reader.offset)?;
        let events = facts(b, reader);
        let rewind = pending.is_some() && !self.closed && b.cli == "claude";
        let (snapshot, ids) = if rewind || self.closed {
            (Value::Null, Vec::new())
        } else if b.cli == "claude" {
            reader.claude_checkpoint(!self.saved["reader"]["seen"].is_number())
        } else {
            (json!(reader), Vec::new())
        };
        let mut state = json!({"turn_errors_from":self.turn_errors_from,"owner":self.scan.owner,"verified_end":self.scan.verified_end,
            "rotation":self.rotation,"retiring":self.retiring,"closed":self.closed,"contested":self.scan.contested,"records":records,
            "pending":pending,"position":pending.unwrap_or(reader.offset),"reader":snapshot,
            "parsed":reader.offset,"anchor":boundary});
        for flag in ["suspended", "resumed"] {
            if self.saved[flag] == true && !self.closed {
                state[flag] = json!(true);
            }
        }
        if let Some(gap) = events
            .last()
            .and_then(|fact| fact.event["gap_from_byte"].as_u64())
        {
            state["gap_from_byte"] = json!(gap);
        }
        // Unclassified candidates are never serialized. Reparse the unresolved
        // suffix from the preceding safe checkpoint on restart.
        if rewind {
            // Replaying needs the old parser. Closing without a file needs the
            // input identities committed with this page, even before tool proof.
            state["open_inputs"] = reader.open_inputs();
            for key in ["reader", "anchor", "position", "parsed"] {
                state[key] = self.saved[key].clone();
            }
        }
        let seqs = db.save_with_ids(log, self.rev, &state, &events, &ids)?;
        if self.first_settled.is_none() {
            self.first_settled = events
                .iter()
                .zip(seqs)
                .filter(|(_, n)| *n != 0)
                .find(|(e, _)| e.event["type"] == "turn.ended" && e.event["reason"] == "completed")
                .map(|(_, n)| n);
        }
        self.saved = state;
        self.rev += 1;
        Ok(())
    }
    fn page(
        &mut self,
        db: &mut Store,
        log: &str,
        b: &Binding,
        (owner, file, end): Snapshot,
        confirmed: bool,
        held: bool,
        sweep: &Sweep,
    ) -> Result<()> {
        let previous = self.observed.take();
        let meta = file.metadata().map_err(|_| Failure("read_failed"))?;
        if (meta.dev(), meta.ino()) != (owner.device, owner.inode)
            || self.scan.owner.is_some_and(|o| o != owner)
        {
            return Err(Failure("source_changed"));
        }
        if self.scan.verified_end.is_some_and(|n| end < n) || end > meta.len() {
            return Err(Failure("file_truncated"));
        }
        self.verify_parsed(&file)?;
        self.complete_takeover(db, log, &file)?;
        if !confirmed {
            if self.rev == 0 {
                let state = json!({"owner":owner,"reader":null,"pending":0,"candidate_end":end});
                db.save(log, 0, &state, &[])?;
                self.saved = state;
                self.rev = 1;
                self.scan.owner = Some(owner);
            }
            return Ok(());
        }
        // The replay ends with a reader that stands at the takeover. Store it
        // even if the transcript has not grown since.
        let before = self.scan.reader.as_ref().map_or(0, |r| r.offset);
        if !self.read_before_takeover(db, log, b, (owner, &file, end))? {
            return Ok(());
        }
        // A pending settlement needs a fresh writer check on the next
        // sample, even within the ordinary two-second conflict interval.
        if previous.is_some() {
            self.scan.checked_round = None;
        }
        let reader = self
            .scan
            .reader
            .get_or_insert_with(|| Reader::new(&b.cli, &b.session, owner.since));
        reader.features = self.features.clone();
        reader.turn_errors_from = self.turn_errors_from;
        let changed = self.scan.verified_end != Some(end) || self.scan.contested;
        if reader.offset == before {
            reader.decisions = Some(Vec::new());
        }
        // A growing log needs a fresh writer check even within the same
        // conflict sweep. A process may exit before the next sweep.
        // Keep partial records deferred until their newline or the next sweep.
        if self.scan.checked_round == Some(sweep.round)
            && self.scan.verified_end != Some(end)
            && end > 0
        {
            use std::os::unix::fs::FileExt;
            let mut last = [0];
            file.read_exact_at(&mut last, end - 1)
                .map_err(|_| Failure("read_failed"))?;
            if last[0] == b'\n' {
                self.scan.checked_round = None;
            }
        }
        self.scan
            .read_verified(b, owner, (file, end), held, false, sweep);
        if self.scan.deferred {
            return self
                .scan
                .error
                .map_or(Ok(()), |reason| Err(Failure(reason)));
        }
        let reason = self.scan.error;
        if reason == Some("history_conflict") {
            return Err(Failure("history_conflict"));
        }
        if let Some(reader) = self.scan.reader.as_mut() {
            let mut proof = false;
            if reason.is_none()
                && !self.scan.contested
                && reader.offset == end
                && self.scan.verified_end == Some(end)
                && !held
                && b.cli != "codex"
                && self
                    .scan
                    .file
                    .as_ref()
                    .ok_or(Failure("read_failed"))?
                    .metadata()
                    .map_err(|_| Failure("read_failed"))?
                    .len()
                    == end
            {
                proof = reader.confirm_agy(self.status.agy);
                if let Some(seq) = self.status.idle.filter(|_| reader.can_settle()) {
                    // A retry can briefly leave Claude's input open. Require
                    // stable idle at the same verified tail only for its errors.
                    match previous {
                        Some((state, tail, since)) if (state, tail) == (seq, end) => {
                            if reader.claude_failed() && since.elapsed() < Duration::from_secs(2) {
                                self.observed = previous;
                            } else {
                                reader.settle(self.status.background);
                            }
                        }
                        _ => self.observed = Some((seq, end, Instant::now())),
                    }
                }
            }
            if changed
                || proof
                || reader.offset != before
                || !reader.events.is_empty()
                || self.scan.contested
            {
                self.persist(db, log, b)?;
            }
        }
        if let Some(e) = reason {
            return Err(Failure(e));
        }
        Ok(())
    }
}

fn hook_fact(p: &Ingest, action: &JournalAction) -> Fact {
    Fact::new(
        json!(["hook", p.session_id, p.turn_id, p.id, action]),
        json!({"type":"integration","session_id":p.session_id,"turn_id":p.turn_id,"id":p.id,"action":action,"request_id":p.request_id}),
    )
}

fn saved_ingest(db: &Store, p: &Ingest) -> Result<Option<Value>> {
    if p.version != 1 {
        return Ok(None);
    }
    // A request may have been withdrawn after it opened. Return the latest
    // disposition even after event reclamation, but only for an exact fact.
    let saved = |action: &JournalAction| -> Result<Option<Value>> {
        Ok(db
            .receipt(&p.log_id, &hook_fact(p, action))?
            .map(|seq| json!({"status":"saved","log_id":p.log_id,"seq":seq,"action":action})))
    };
    if p.action == JournalAction::RequestOpen {
        if let Some(receipt) = saved(&JournalAction::RequestWithdraw)? {
            return Ok(Some(receipt));
        }
    }
    saved(&p.action)
}

fn ingest(db: &mut Store, p: Ingest, session: &str, waiting: bool) -> Result<Value> {
    if p.version != 1 {
        return Err(Failure("unsupported_ingest_version"));
    }
    if session != p.session_id
        || [&p.id, &p.turn_id].iter().any(|s| {
            s.is_empty()
                || s.len() > 256
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        })
    {
        return Err(Failure("invalid_source"));
    }
    let mut action = p.action.clone();
    if matches!(
        action,
        JournalAction::RequestOpen | JournalAction::RequestWithdraw
    ) && p.request_id.is_none()
    {
        return Err(Failure("invalid_fact"));
    }
    if action == JournalAction::RequestOpen
        && (!waiting
            || db.withdrawn(
                &p.log_id,
                json!(["hook", session, p.turn_id, p.id, "request_withdraw"]),
            )?)
    {
        action = JournalAction::RequestWithdraw
    }
    let mut fact = hook_fact(&p, &action);
    fact.event["observed_at_ms"] = json!(crate::wall_clock::now_unix_ms());
    let seq = db.append(&p.log_id, &fact)?;
    Ok(json!({"status":"saved","log_id":p.log_id,"seq":seq,"action":action}))
}

mod worker;
pub(super) use worker::Journal;

impl Lane {
    /// The bytes before the stored position are the ones that were parsed.
    fn verify_parsed(&self, file: &std::fs::File) -> Result<()> {
        match self.saved["parsed"].as_u64() {
            Some(at) if self.saved["anchor"] != anchor(file, at)? => Err(Failure("source_changed")),
            _ => Ok(()),
        }
    }
    /// Adds the digest that an older server did not store. Only the stream
    /// that it opened can do that: it has just found its file unchanged.
    fn complete_takeover(&mut self, db: &Store, log: &str, file: &std::fs::File) -> Result<()> {
        let verified = self.scan.verified_end;
        match &mut self.takeover {
            Some(takeover) if takeover.anchor.is_null() && verified >= Some(takeover.end) => {
                takeover.anchor = anchor(file, takeover.end)?;
                db.set_takeover(log, takeover)
            }
            _ => Ok(()),
        }
    }
    /// Reads the records from before a takeover, one scan budget per sample.
    /// The checkpoint keeps the boundary until all of them are read, so a
    /// restart begins again. Returns whether the stream itself can go on.
    fn read_before_takeover(
        &mut self,
        db: &Store,
        log: &str,
        b: &Binding,
        (owner, file, end): (TranscriptOwner, &std::fs::File, u64),
    ) -> Result<bool> {
        let Some(mut takeover) = self.takeover.clone() else {
            return Ok(true);
        };
        if (self.scan.reader.as_ref()).is_some_and(|r| !r.at_takeover(takeover.end)) {
            return Ok(true);
        }
        if takeover.session != b.session {
            // A replacement can read another conversation of this process.
            let since = owner.since.max(takeover.since());
            self.scan.reader = Some(Reader::new(&b.cli, &b.session, since));
            return Ok(true);
        }
        if !takeover.holds(file)? {
            // The older records may now stand anywhere in the file. A stream
            // that has sampled it fails, as after any such change. A new one
            // takes over once more where the file ends now.
            self.replay = None;
            if self.scan.verified_end.is_some() {
                return Err(Failure("source_changed"));
            }
            takeover = Takeover {
                guard: takeover.guard,
                ..Takeover::new(b, file, end, self.status)?
            };
            db.set_takeover(log, &takeover)?;
            self.takeover = Some(takeover.clone());
            self.scan.reader = None;
        }
        self.scan
            .reader
            .get_or_insert_with(|| takeover.reader(b, owner));
        let mut reader = self.replay.take().unwrap_or_else(|| {
            let mut reader = Reader::before_takeover(&b.cli, &b.session, owner.since);
            reader.features = self.features.clone();
            reader.turn_errors_from = self.turn_errors_from;
            reader
        });
        match reader.read_before_takeover(file, takeover.end) {
            Ok(true) => {
                reader.take_over(takeover.idle, takeover.background);
                self.scan.reader = Some(reader);
                Ok(true)
            }
            Ok(false) => {
                self.replay = Some(reader);
                Ok(false)
            }
            Err(reason @ ("read_failed" | "file_truncated")) => Err(Failure(reason)),
            // The rollout does not identify its thread. The stream's own reader
            // stops at the same line and reports it, still at the takeover.
            Err(_) => Ok(true),
        }
    }
    /// The boundary of a takeover that a server opened without storing one.
    /// Its reader still names the interval that it skipped.
    fn unrecorded_takeover(&self, b: &Binding) -> Option<Takeover> {
        let reader = self.scan.reader.as_ref()?;
        let guard = if reader.left_takeover() {
            Guard::Over
        } else {
            Guard::Waiting
        };
        Some(Takeover {
            guard,
            ..Takeover::unverified(b, reader.skipped_through())
        })
    }
    fn takeover(
        &mut self,
        db: &mut Store,
        log: &str,
        b: &Binding,
        (pid, born): (u32, u64),
        status: Status,
    ) -> Result<()> {
        let writers = platform::WriterChecks::default();
        let (owner, file, end) =
            platform::owned_transcript(b.child, &b.cli, &b.session, &writers).map_err(Failure)?;
        if (owner.pid, owner.born) != (pid, born) {
            return Err(Failure("ownership_unverified"));
        }
        self.scan
            .check_writer(b, owner, &writers)
            .map_err(Failure)?;
        let takeover = Takeover::new(b, &file, end, status)?;
        db.set_takeover(log, &takeover)?;
        self.scan.reader = Some(takeover.reader(b, owner));
        self.takeover = Some(takeover);
        self.scan.owner = Some(owner);
        self.scan.file = Some(file);
        self.scan.verified_end = Some(end);
        self.persist(db, log, b)
    }
    fn retire(&mut self, db: &mut Store, log: &str, b: &Binding, sweep: &Sweep) -> Result<()> {
        let (Some(file), Some(owner)) = (self.scan.file.as_ref(), self.scan.owner) else {
            return self.close_unread(db, log, b, "ownership_unverified");
        };
        let file = &file.try_clone().map_err(|_| Failure("read_failed"))?;
        let current = file.metadata().map_err(|_| Failure("read_failed"))?.len();
        let end = *self.retiring.get_or_insert(current);
        if current < end
            || self
                .scan
                .verified_end
                .is_some_and(|verified| verified > end)
        {
            return Err(Failure("file_truncated"));
        }
        self.verify_parsed(file)?;
        // The agent can exit before the records from before a takeover are
        // read. Only they name the turn that was running.
        if !self.read_before_takeover(db, log, b, (owner, file, end))? {
            return Ok(());
        }
        let Some(reader) = &mut self.scan.reader else {
            return self.close_unread(db, log, b, "ownership_unverified");
        };
        let conflict =
            self.scan.contested || sweep.writers.verify(&b.cli, &b.session, owner).is_err();
        // A resumed writer can append and exit between polls. Neither
        // the pinned inode nor an empty writer index proves ownership
        // beyond the last length sampled with the original process alive.
        let limit = self.scan.verified_end.unwrap_or(0);
        let growth = current > limit;
        let before = reader.offset;
        let mut candidate = reader.clone();
        candidate.decisions = Some(Vec::new());
        candidate.poll_snapshot(file, limit, false, false);
        if !conflict && self.scan.verified_end != Some(end) && Scan::recheck(b, owner).is_err() {
            self.scan.contested = true;
            return Err(Failure("writer_conflict"));
        }
        *reader = candidate;
        self.scan.verified_end = Some(limit);
        if reader.events.len() > MAX_EVENTS - 3 || (reader.offset < limit && reader.offset > before)
        {
            return self.persist(db, log, b);
        }
        // A shutdown record may follow registry removal. Probe a copy;
        // neither the cursor nor any unowned event can reach the journal.
        let excluded = growth && (reader.offset != limit || !reader.silent_tail(file, current));
        // Nothing is missing if no turn has begun since the takeover.
        let paused = reader.paused.filter(|_| !reader.resting());
        let reason = paused.or_else(|| {
            if reader.offset != limit {
                Some("incomplete_exit")
            } else if excluded {
                Some("ownership_unverified")
            } else if !reader.format_verified && !reader.idle_claude_history() {
                Some("missing_metadata")
            } else {
                None
            }
        });
        reader.release_verified_prefix();
        reader.exit_journal(reason);
        if let Some(e) = reader.events.back_mut() {
            if conflict {
                e["writer_issue"] = json!("writer_conflict");
            }
            if excluded {
                e["tail_excluded"] = json!(true);
                e["gap_from_byte"] = json!(reader.offset.min(limit));
            }
        }
        self.closed = true;
        self.persist(db, log, b)
    }
    fn close_unread(
        &mut self,
        db: &mut Store,
        log: &str,
        b: &Binding,
        reason: &'static str,
    ) -> Result<()> {
        let mut exit = None;
        if let Some(open) = self.saved.get("open_inputs") {
            let mut event = crate::transcript::exit_event(open["turn_id"].as_str(), Some(reason));
            event["session_id"] = json!(b.session);
            event["inputs"] = open["inputs"].clone();
            exit = Some(vec![Fact::new(
                crate::transcript::source_id(&b.cli, &b.session, &event),
                event,
            )]);
        } else if let Some(reader) = self.scan.reader.as_mut() {
            let mut batch = Vec::new();
            reader.flush_verified(|r| batch.extend(facts(b, r)));
            reader.exit_journal(Some(reason));
            batch.extend(facts(b, reader));
            exit = Some(batch);
        }
        let mut facts = exit.unwrap_or_else(|| {
            vec![Fact::new(
                json!(["exit", b.session]),
                crate::transcript::exit_event(None, Some(reason)),
            )]
        });
        let gap = self.saved["position"].as_u64().unwrap_or(0);
        if let Some(fact) = facts.last_mut() {
            fact.event["gap_from_byte"] = json!(gap);
            if matches!(reason, "binding_changed" | "detached") {
                fact.event["reason"] = json!(reason);
            }
        }
        let mut state = self.saved.clone();
        if self.rev == 0 && state.is_null() {
            state = json!({})
        }
        state
            .as_object_mut()
            .ok_or(Failure("journal_invalid"))?
            .insert("closed".into(), json!(true));
        state["gap_from_byte"] = json!(gap);
        state["reader"] = Value::Null;
        if reason == "binding_changed" {
            state["binding_changed"] = json!(true);
        }
        db.save(log, self.rev, &state, &facts)?;
        self.closed = true;
        Ok(())
    }
}
