# Linux transcript reader acceptance

Run from the checkout with inherited HERDR_* variables unset.

```sh
cargo test --locked --bin herdr measure_transcript_owner_checks -- --nocapture
cargo test --locked --bin herdr -- transcript agent_replies_clear_when_the_session_changes
```

The Linux test averages 100 sequential ownership sweeps in a debug build. Each synthetic pane uses an independent writer, a known PID in place of the foreground PTY lookup, real start ticks and a default session layout. The test opens each transcript, rechecks the process and verifies the write lock, live registrations or writable file descriptors. Timings exclude transcript parsing, worker scheduling and API serialization. There is no timing threshold.

| CLI | 1 writer | 15 writers | Increase |
| --- | ---: | ---: | ---: |
| agy | 0.075 ms | 1.067 ms | 0.992 ms |
| Claude | 0.114 ms | 12.868 ms | 12.754 ms |
| Codex | 4.450 ms | 5.593 ms | 1.143 ms |

Codex shares a lazy index of visible regular file descriptors within each sweep. Cost depends on host process and descriptor counts. Claude scans live session registrations for each writer. These are point-in-time checks. Linux permissions can hide descriptors and a writer that opens and closes between samples can escape observation. On detected contention, discard staged output and skip the disputed range through the first clean snapshot. Require a new explicit input or verified task start before resuming.

The lifecycle tests cover default isolation, opt-in, revocation with a pending worker, generation mismatch after rebinding, eviction by count and bytes, and exit while a read is pending. The exit cases unlink the source while holding its descriptor. Both a late completion and a held completion must yield an ordered final reply, turn end and process exit.

Removing the non-Text check and the thread identity check separately caused the corresponding regression tests to fail on private text reaching the event queue. Both guards were restored before validation.

## Ownership and privacy regression checks

For each guard that selects a process, session or file, or excludes internal content, start with an accepted control and change one fact. Test the result and the expected pause or skip behavior. Remove the guard in isolation and verify that the named regression test fails. Restore the guard and repeat the test. Record new or changed cases in the [guard audit](transcript-guard-audit.md).
