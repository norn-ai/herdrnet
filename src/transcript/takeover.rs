//! A takeover opens a stream on an agent that may already be working. The
//! stream publishes what the agent writes from then on. To tie that to its
//! turn, the reader first goes through the older records and publishes none
//! of them: it learns the open turn, its inputs, unfinished tool calls and
//! background tasks the same way it does in a stream from the process start.
use super::*;

impl Reader {
    /// A reader for the records before a takeover.
    pub(crate) fn before_takeover(cli: &str, session: &str, since: u64) -> Self {
        Self {
            published_from: u64::MAX,
            decisions: Some(Vec::new()),
            ..Self::new(cli, session, since)
        }
    }

    /// Reads records before `end`, at most one scan budget. Returns whether
    /// all of them were read. A line that is still incomplete at `end` is
    /// left to the stream, which publishes it once it is complete.
    pub(crate) fn read_before_takeover(
        &mut self,
        file: &std::fs::File,
        end: u64,
    ) -> Result<bool, &'static str> {
        let begin = self.offset;
        loop {
            let before = self.offset;
            self.decisions = Some(Vec::new());
            self.poll_snapshot(file, end, false, false);
            match self.paused {
                Some("read_failed") => return Err("read_failed"),
                Some(reason) if recovery(reason) == "new_binding" => {
                    // Skipping did not help: a rollout without accepted
                    // metadata, or a record beyond the size limit.
                    if self.offset < self.skip_before {
                        return Err(reason);
                    }
                    // In a stream such a record is fatal, since a reply could
                    // hide behind it. Here nothing is published, so give up
                    // the turn that contains it and go on behind it.
                    self.paused = None;
                    self.resume_after_conflict(self.offset, self.offset + 1);
                }
                _ if self.offset == before || self.offset == end => return Ok(true),
                _ => {}
            }
            if self.offset - begin >= MAX_LINE {
                return Ok(false);
            }
        }
    }

    /// Ends the silent part. `idle` says that the pane showed no turn of its
    /// own running at the takeover, and `background` that work of an earlier
    /// turn was. The transcripts of Claude and agy do not always tell that a
    /// turn is over, and Codex records it.
    pub(crate) fn take_over(&mut self, idle: bool, background: bool) {
        self.finish();
        // With background work left, Claude reads working and only its open
        // prompt speaks for idle. As in a settlement, that needs a Stop or a
        // cancellation in the transcript. Without one the turn goes on.
        let over = idle && (self.cli != "claude" || !background || self.settlement.concluded());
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
        self.taken_over.clone_from(&self.turn);
        // The consumer needs the start to know that a turn is running, or
        // which one a continuation continues. It is the event that a stream
        // from the process start publishes, with its original time.
        if let Some(event) = started.filter(|e| e["turn_id"] == json!(self.turn)) {
            self.append(event);
        }
    }

    /// Whether the turn that was running at the takeover has not ended yet.
    pub(crate) fn finishing_taken_over_turn(&self) -> bool {
        self.taken_over.is_some() && self.taken_over == self.turn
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
