# Linux transcript reader acceptance

Run from the checkout with inherited HERDR_* variables unset.

```sh
cargo test --locked --bin herdr measure_transcript_owner_checks -- --nocapture
cargo test --locked --bin herdr -- transcript agent_replies_clear_when_the_session_changes
```

## Ownership cost per poll

The Linux test averages 100 sequential sweeps in a debug build for each CLI and writer count. Each synthetic pane has its own writer process, session and default file layout. The fixture supplies a known PID in place of the foreground PTY lookup. It uses real process start ticks, files, locks and descriptors. Each sweep starts with a fresh writer snapshot. Timings exclude transcript parsing, worker scheduling and API serialization. There is no timing threshold.

Mean elapsed milliseconds for **all writers together** on the review host, with one shared snapshot per poll:

| CLI | 1 writer | 15 writers | 40 writers |
| --- | ---: | ---: | ---: |
| agy | 0.112 | 1.300 | 3.062 |
| Claude | 0.192 | 2.445 | 6.430 |
| Codex | 4.021 | 5.149 | 7.212 |

### Claude registration scans

For the baseline, we ran the same timing loop on `2301e1e4` before changing the reader. The fixture creates one live registration per writer. Local checks validate the pane's registry entry, open its transcript and recheck process identity. Conflict checks include directory enumeration, process liveness, safe registration opens, JSON parsing and comparison with the session owner. Total elapsed time also includes setup and cleanup within each sweep. Thread CPU time uses `CLOCK_THREAD_CPUTIME_ID`. The last column estimates one core's utilization at four full sweeps per second by dividing CPU milliseconds by 250. Actual polling skips unregistered panes and can defer work while a scan is outstanding.

| Snapshot | Writers | Local ms | Conflict ms | Total ms | Thread CPU ms | One core |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Per pane | 1 | 0.102 | 0.013 | 0.116 | 0.114 | 0.05% |
| Per poll | 1 | 0.117 | 0.073 | 0.192 | 0.187 | 0.07% |
| Per pane | 15 | 1.506 | 11.813 | 13.330 | 13.302 | 5.32% |
| Per poll | 15 | 1.536 | 0.898 | 2.445 | 2.436 | 0.97% |
| Per pane | 40 | 3.921 | 83.914 | 87.863 | 87.754 | 35.10% |
| Per poll | 40 | 4.048 | 2.352 | 6.430 | 6.402 | 2.56% |

With P checked panes and R registration entries, the old conflict detector visited P × R entries per sweep. With 40 distinct live sessions it visited 1,600 entries and opened 1,560 other registrations. It skipped the caller's own entry after checking start ticks. The new detector visits 40 entries once, then performs 40 session lookups. Expected work is O(R + P). The single-writer case costs slightly more because the shared index includes the first caller. This lets each worker exclude only its own PID and start ticks. The per-pane ownership check still reads its own registration independently.

The first Claude worker builds the index lazily. Live reads and exit drains launched in the same poll share it. A fresh poll observes registrations again, including after a failed scan. The test `claude_snapshot_is_shared_across_workers_and_refreshed_next_poll` checks one initialization across simultaneous readers, conflicts for both owners, unrelated sessions and recovery after one writer exits.

Codex shares a lazy index of visible regular file descriptors within each sweep. Cost depends on host process and descriptor counts. Linux permissions can hide descriptors. A writer active entirely between samples can escape detection. On detected contention, discard staged output and skip the disputed range through the first clean snapshot. Require a new explicit input or verified task start before resuming.

## Checking apparent writer conflicts

The descriptor index is a candidate list. An fd number may have changed owners since the directory walk. For Codex, require write access and a matching `ino:` from the same `fdinfo` read. Check the current device and inode again through `/proc/PID/fd/N`. The foreground writer also needs an inode match between `fdinfo` and the opened transcript. Missing inode evidence cannot authorize a read.

Linux exposes the [parent PID and task flags](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html) in fields 4 and 9 of `/proc/PID/stat`. While [PF_FORKNOEXEC](https://github.com/torvalds/linux/blob/v5.15/include/linux/sched.h) is set, exclude a direct child only when its verified parent has the same descriptor number on the same device and inode, and the parent's start ticks still match. This assumes the command launcher leaves the inherited transcript untouched before exec. An independently opened slot and a writer after exec are still eligible for conflict detection. The test holds a real child at a socket barrier before exec, then deliberately keeps the descriptor open across exec. The same PID, slot and inode must change from exempt to conflicting without a timer.

In an isolated Claude Code 2.1.352 TUI, a single process kept its PID and start ticks through `/clear` (A to B) and `/resume` (B to A). The live registration followed both changes. A second TUI resumed B while the first remained on A. Both registrations matched the sessions displayed in their respective panes. The test used temporary configuration and fictional prompts with no remote model connection. Both panes exited and their registrations disappeared.

A session can change after the shared index was built. Before reporting a Claude conflict, recheck the potential competitor's registration, process identity and current session ID. This targets only competing entries and keeps the single directory scan per poll. The regression test switches sessions twice without restarting the process and checks the result against an already populated snapshot and the next fresh snapshot.

## Metadata readiness in preflight

Query `agent.events.info` and inspect the target terminal in `integrations[cli].failures`. A static capability describes the parser, while readiness depends on the live stream. The server evaluates elapsed time at query time using a monotonic clock, even if a worker has returned no result. Repeated queries leave the timer unchanged.

Determine idleness from file evidence. A confirmed missing first file, an empty file or an unfinished first JSONL line yields `awaiting_records` with no failure, however long the wait. The first complete record advances the cursor. An unresolved record remains visible even when later polls find no new bytes. Verification and explicit errors take precedence over the cursor check.

For Claude and agy, verify the live registry or presence lock first. Only a missing path qualifies as absent. A rejected link or a broken directory remains an ownership failure. Codex has no descriptor to locate a missing file. If the foreground check finds no verified writable transcript, workers share one lazy inventory of rollout names under the default year/month/day layout per poll. It can establish absence only. A matching name never grants read access. Losing a previously bound path reports a failure.

A stalled initial check and a pending metadata verification share a 10 second deadline (40 nominal polling intervals). Idle time is excluded. Four direct transitions between the two states trigger an earlier alert. Other errors are immediately visible. Tests cover one hour without records, the 9,999 ms and 10,000 ms boundaries, a loop at four transitions, an intervening read error, a partial first line, an unchanged unverified record and successful verification on the same reader. Alerts leave retries, the cursor and pending output intact.

## Lifecycle

The lifecycle tests cover default isolation, opt-in, revocation with a pending worker, generation mismatch after rebinding, eviction by count and bytes, and exit while a read is pending. The exit cases unlink the source while holding its descriptor. Both a late completion and a held completion must yield an ordered final reply, turn end and process exit.

Removing the non-Text check and the thread identity check separately caused the corresponding regression tests to fail on private text reaching the event queue. Both guards were restored before validation.

## Ownership and privacy regression checks

For each guard that selects a process, session or file, or excludes internal content, start with an accepted control and change one fact. Test the result and the expected pause or skip behavior. Remove the guard in isolation and verify that the named regression test fails. Restore the guard and repeat the test. Record new or changed cases in the [guard audit](transcript-guard-audit.md).
