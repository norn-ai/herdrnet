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

## Lifecycle

The lifecycle tests cover default isolation, opt-in, revocation with a pending worker, generation mismatch after rebinding, eviction by count and bytes, and exit while a read is pending. The exit cases unlink the source while holding its descriptor. Both a late completion and a held completion must yield an ordered final reply, turn end and process exit.

Removing the non-Text check and the thread identity check separately caused the corresponding regression tests to fail on private text reaching the event queue. Both guards were restored before validation.

## Ownership and privacy regression checks

For each guard that selects a process, session or file, or excludes internal content, start with an accepted control and change one fact. Test the result and the expected pause or skip behavior. Remove the guard in isolation and verify that the named regression test fails. Restore the guard and repeat the test. Record new or changed cases in the [guard audit](transcript-guard-audit.md).
