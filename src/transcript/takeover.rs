//! A takeover opens a stream on an agent that may already be working. The
//! stream publishes what the agent writes from then on. To tie that to its
//! turn, the reader first goes through the older records and publishes none
//! of them: it learns the open turn, its inputs, unfinished tool calls and
//! background tasks the same way it does in a stream from the process start.
use super::*;

/// What `published_from` says until the takeover itself has been reached.
const NOTHING: u64 = u64::MAX;

impl Reader {
    /// A reader for the records before a takeover.
    pub(crate) fn before_takeover(cli: &str, session: &str, since: u64) -> Self {
        Self {
            published_from: NOTHING,
            decisions: Some(Vec::new()),
            ..Self::new(cli, session, since)
        }
    }

    pub(super) fn reads_before_takeover(&self) -> bool {
        self.published_from == NOTHING
    }

    /// Reads records before `end`, at most one scan budget. Returns whether
    /// all of them were read. A line that is still incomplete at `end` is
    /// left to the stream, which publishes it once it is complete.
    ///
    /// This is one scan and no loop of its own. A scan goes past every record
    /// that it cannot use, so its only errors are those of the file and of a
    /// rollout that does not identify itself. The caller must not go on then.
    pub(crate) fn read_before_takeover(
        &mut self,
        file: &std::fs::File,
        end: u64,
    ) -> Result<bool, &'static str> {
        let begin = self.offset;
        self.decisions = Some(Vec::new());
        self.poll_snapshot(file, end, false, false);
        if let Some(reason) = self.paused.filter(|r| recovery(r) != "next_turn") {
            return Err(reason);
        }
        // The scan does not see a file that ends before the takeover: to it
        // the rest is a line that is still being written.
        if file.metadata().map_err(|_| "read_failed")?.len() < end {
            return Err("file_truncated");
        }
        Ok(self.offset == end || self.offset - begin < MAX_LINE)
    }

    /// Ends the silent part. `idle` says that the pane showed no turn of its
    /// own running at the takeover, and `background` that work of an earlier
    /// turn was. The transcripts of Claude and agy do not always tell that a
    /// turn is over, and Codex records it.
    pub(crate) fn take_over(&mut self, idle: bool, background: bool) {
        self.finish();
        // The pane can lag behind a Stop or a cancellation in the transcript.
        // With background work left, Claude reads working and only its open
        // prompt speaks for idle. That is not enough without such a record.
        let over = self.settlement.concluded() || idle && (self.cli != "claude" || !background);
        if over && self.status_journal() {
            self.close_status("status_idle", false);
            if background && self.cli == "agy" {
                self.continuation
                    .agy_parent
                    .clone_from(&self.continuation.previous);
            }
        }
        self.published_from = self.offset;
        self.decisions = Some(vec![(0, self.offset, "before_takeover")]);
        self.issues = Default::default();
        let started = self.withheld_start.take();
        // Without a running turn, wait for new work. An agent that goes on by
        // itself continues the turn that the transcript ended with.
        self.isolating = self.turn.is_none();
        self.resting = self.isolating;
        self.taken_over.clone_from(&self.turn);
        // The consumer needs the start to know that a turn is running, or
        // which one a continuation continues. It is the event that a stream
        // from the process start publishes, with its original time.
        if let Some(event) = started.filter(|e| e["turn_id"] == json!(self.turn)) {
            self.append(event);
        }
    }

    /// Whether this reader only waits for the first turn after a takeover.
    /// That is no pause: nothing was lost, and any new work ends it.
    pub(crate) fn resting(&self) -> bool {
        self.isolating && self.resting
    }

    /// Whether a turn has begun since the takeover, so that this stream now
    /// is like one from the process start.
    pub(crate) fn left_takeover(&self) -> bool {
        let finishing = self.taken_over.is_some() && self.taken_over == self.turn;
        !self.awaiting_clean_input() && !finishing
    }

    /// Whether this reader has yet to begin and will skip the records before
    /// `end`, as the first checkpoint of a takeover says. It stays there while
    /// the transcript cannot be read.
    pub(crate) fn at_takeover(&self, end: u64) -> bool {
        self.offset == 0 && end > 0 && self.skipped_through() == end
    }

    /// The end of the last interval that this reader skipped or will skip.
    pub(crate) fn skipped_through(&self) -> u64 {
        self.gaps
            .back()
            .map_or(self.skip_before, |&(_, end)| end.max(self.skip_before))
    }
}
