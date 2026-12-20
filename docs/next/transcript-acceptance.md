# Linux transcript reader acceptance

Run from the checkout with inherited HERDR_* variables unset.

```sh
cargo test --locked --bin herdr measure_transcript_owner_checks -- --nocapture
cargo test --locked --bin herdr -- transcript agent_replies_clear_when_the_session_changes
```

The Linux test opens synthetic Codex session files for one and then fifteen independent writer processes. It averages 100 sequential sweeps of process-group and birth checks, writable descriptor and inode validation, and the boot-time lookup. On the review machine the debug build took 0.101 ms and 1.432 ms per sweep respectively. At four sweeps per second these times occupy approximately 0.04% and 0.57% of the polling interval. The figures measure elapsed time for ownership checks only. They exclude PTY setup, transcript parsing, worker scheduling and API serialization. The test checks descriptor ownership on every iteration and has no timing threshold.

The lifecycle tests cover default isolation, opt-in, revocation with a pending worker, generation mismatch after rebinding, eviction by count and bytes, and exit while a read is pending. The exit cases unlink the source while holding its descriptor. Both a late completion and a held completion must yield an ordered final reply, turn end and process exit.

Removing the non-Text check and the thread identity check separately caused the corresponding regression tests to fail on private text reaching the event queue. Both guards were restored before validation.

## Ownership and privacy regression checks

For each guard that selects a process, session or file, or excludes internal content, start with an accepted control and change one fact. Test the result and the expected pause or skip behavior. Remove the guard in isolation and verify that the named regression test fails. Restore the guard and repeat the test. Record new or changed cases in the [guard audit](transcript-guard-audit.md).
