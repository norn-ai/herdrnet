# Linux transcript reader acceptance

Run from the checkout with inherited HERDR_* variables unset.

```sh
cargo nextest run --locked --bin herdr --no-capture measure_missing_rollout_inventory
cargo nextest run --locked --bin herdr --no-capture measure_transcript_owner_checks
cargo nextest run --locked --bin herdr -E 'test(transcript) | test(agent_replies_clear_when_the_session_changes)'
```

## Linux prerequisites

Codex requires a readable `ino:` line in `/proc/<pid>/fdinfo/<fd>` on the running kernel. Without that evidence a writable rollout descriptor cannot authorize a read. An existing rollout then reports `ownership_unverified` in the Codex failures returned by `agent.events.info`. A genuinely absent first rollout can still be idle. The kernel version alone does not establish this prerequisite.

## Missing Codex rollout

The debug fixture creates 2,297 synthetic names across 31 day directories and checks one missing ID over 80 simulated 250 ms ticks. Rebuilding every tick took 1.085 ms per tick on cpu2. Sharing names for eight ticks took 0.161 ms per tick, including the suffix lookup. The test asserts 80 versus 10 inventories and imposes no timing threshold. These measurements isolate name discovery and exclude descriptor and writer checks.

## Ownership cost per poll

### Current measurements

The debug test averages 80 sequential polls with real descriptors, locks, processes and 692-byte synthetic Claude registrations. It supplies the writer PID in place of a foreground PTY lookup. Interval 1 forces all checks every poll. Interval 8 checks local ownership on every poll and consults the shared writer indexes once per eight polls. Each poll gets a fresh lazy index. Timings cover all writers together and exclude parsing transcript records, scheduling workers and serving the API. There is no timing threshold.

| Writers | Full poll ms | Interval 8 mean ms | Interval 8 thread CPU ms |
| --- | ---: | ---: | ---: |
| Claude 1 | 0.153 | 0.099 | 0.099 |
| Claude 15 | 2.124 | 1.440 | 1.435 |
| Claude 40 | 5.725 | 4.041 | 4.023 |
| Codex 1 | 7.158 | 0.944 | 0.926 |
| Codex 15 | 6.462 | 2.023 | 1.992 |
| Codex 40 | 8.912 | 3.333 | 3.293 |
| agy 1 | 0.077 | 0.072 | 0.072 |
| agy 15 | 1.073 | 1.063 | 1.055 |
| agy 40 | 2.867 | 2.944 | 2.914 |
| Codex 2, Claude 3, agy 5 | 5.511 | 1.388 | 1.366 |

A separate read-only run used ten live foreground processes in that same mix, including two agy processes with automatic permission approval, one also using `--conversation=ID`. All ten passed. The probe called `owned_transcript` and `WriterChecks::verify` without reading transcript bodies. Both builds used the corrected agy mode check and canonical home directory so both measured all ten owners and all three Claude registrations. Each row averages 80 sequential polls. CPU share is thread CPU time divided by the 250 ms poll interval.

| Live mix | Local ms | Claude index ms | Codex index ms | Wall ms | CPU ms | One core |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Unbuffered, full checks | 2.220 | 0.635 | 3.931 | 6.801 | 6.712 | 2.68% |
| Buffered, full checks | 1.780 | 0.217 | 3.958 | 5.970 | 5.884 | 2.35% |
| Buffered, local only | 1.629 | 0 | 0 | 1.630 | 1.623 | 0.65% |
| Buffered, interval 8 | 1.701 | 0.026 | 0.498 | 2.227 | 2.209 | 0.88% |

The earlier 6.430 ms result below used short registrations. Repeating the unbuffered test on `a1d8a19e` with 692 bytes and 15 Claude writers took 7.274 ms with one shared index (3.284 ms for conflicts). Moving `WriterChecks::default()` inside the pane loop took 53.505 ms (49.323 ms for conflicts). That reproduces quadratic growth under separate indexes. Production shares one index across the poll. The external 41 ms observation lacks an identical harness for comparison. The unbuffered synthetic mixed run took 8.648 ms. Visible descriptor counts change the Codex scan time even at fixed pane counts.

Both registration paths now buffer reads under the same 64 KiB bound. A 692-byte fixture takes two underlying reads including EOF, down from 693. Resolve HOME before indexing, as in local ownership validation. Otherwise an aliased home makes every registration fail the canonical file check. The shared-index test uses an aliased home and two live owners of one session.

### Sampling and publication

The normal 250 ms poll revalidates foreground identity and file ownership. A live agy process holds an exclusive presence lock and needs no global scan during ordinary polling. Claude and Codex use a common monotonic two-second interval, cutting steady-state global scans by a factor of eight. Persistent writers remain visible at the next sample. A worker that missed a deadline checks on its next available poll. First binding, recovery after losing ownership and exit drains also check immediately. Writer indexes expire at the end of the poll. After a conflict the existing turn isolation rules apply.

New Claude and Codex bytes and held replies wait for a fresh conflict check. This can add up to about two seconds before the next read under normal polling, plus worker and publication time. A writer entirely between samples can escape detection. The wider window is the cost of scanning less often.

### Publication after the shared index

The shared index can predate a writer that appears during the same sweep. Freeze the file length at the open, before the second foreground identity observation. Stage reads up to that length. For a changed nonempty Claude or Codex snapshot, check writers again using a fresh index after parsing, before handing any event to the feed. A conflict rolls back the entire batch including parser state and sequence numbers. Already published events cannot be recalled. A writer present only between samples can still go undetected. These bounds assume append-only records. A length cannot protect against an in-place rewrite.

The two-second cadence controls scheduled checks. Changed snapshots pay for a separate post-read scan per affected pane. In another 80-poll probe of the same live mix, ownership and scheduled checks averaged 2.716 ms of thread CPU per poll. Simulating the extra check on every Claude and Codex pane every scheduled round raised this to 4.092 ms (1.64% of one core). This measures check cost only. It excludes parsing and staging.

### Live recovery after a writer conflict

A rejected batch restores the complete reader. The first clean sample defines the far end of the disputed interval. Process any unread complete records up to the last verified length, preserve the publication queue, and skip records overlapping the disputed interval. A partial line cannot lend its prefix to a competing writer. The next turn needs a clean start. Separate pending conflict intervals preserve verified turns between them. A reader retains at most 32 pending intervals. If the cursor falls more than 32 intervals behind, the last interval expands to cover the excess. This can exclude intervening unread records, but preserves already parsed events and prevents reading a disputed interval.

A verified final and its completion can wait in the parser or in the event queue. Both survive the conflict and are released once when pending requests and background work clear. If only the final item is verified, release its text as progress at the boundary, as at exit. Never infer completion from a competing writer. A contested first scan without any verified length cannot drain even with an open file and initialized reader.

### agy launch modes

The foreground process must hold the session presence lock. Reject single-shot output (p, print, prompt), the web UI (hub) and remote execution (remote-agent). Go accepts one or two dashes. Only inline values 0, f, F, false, False and FALSE disable the two boolean modes. For example, `-hub=false` disables the web UI while `-hub false` enables it. The print aliases take strings, so `-p=false`, `--print=0` and `--prompt=False` still request single-shot output. The interactive prompt flags i and prompt-interactive and the conversation flags r, resume and conversation remain eligible.

Allow `--remote-control` because the owner can still interact with this pane's own session from a remote client. The standalone `remote-control` subcommand manages connections and stays excluded.

Scan **every** argument after argv[0] for an exact subcommand name, including separate option values, inline values after the first equals sign and words after `--`. For example, `--future value acp`, `--model=acp` and `-i agentview` all fail with `agy_launch_excluded`. A coincidental match can suppress a legitimate conversation. This prevents attributing protocol, management or multi-session output to one pane. A substring such as `acp-plus` does not match. A new value-taking option requires no table change. Its value cannot hide a later known command. If a value itself equals a command, the reader conservatively excludes the pane. The same ambiguity applies to a flag-like value. Reject both `--model --conversation acp` and `-i -p`, even if the CLI consumes `-p` as literal prompt text. An ordinary value beginning with a dash remains eligible.

Go may consume a literal `--` as an option value. Continue checking p, print, prompt, hub and remote-agent after every `--`, with the same inline boolean rules. Reject `--log-file -- --print hello`, `-i -- --remote-agent` and `--model -- -p x`. A literal prompt such as `-- --print` can consequently suppress an interactive pane. So can command-like values in `-i help`, `--project server` and `--add-dir plugins`. Each reports `agy_launch_excluded`. This conservative exclusion avoids attributing noninteractive traffic to the pane.

The cpu2 agy 1.1.19 capture in `/tmp/agy-flags.txt` matched both live `agy -h` and `agy --help` byte for byte (SHA-256 `97d8c3d63b8c343abf34e9c1ba1ccc610f2b88c1713327f9d3ac4c38e48c7b4b`). It lists 32 options and 19 subcommands, including aliases. The previous implementation listed 18 of the 21 value-taking options and excluded the three print aliases directly. It covered all 19 commands but stopped scanning too early.

After each agy upgrade, compare the full `agy -h` output again. Check mode-changing flags and aliases, then compare the subcommands with the initial capability list using

```sh
agy -h 2>&1 | awk '/^Available subcommands:/{section=1;next} section && NF {print $1}' | diff -u src/platform/agy-subcommands.txt -
```

On Linux a blocking worker runs the server's installed `agy --help` after confirming the lock. It looks in `$HOME/.local/bin` then absolute server PATH directories. It never executes a pane-supplied command. A change in the launcher or foreground executable's device, inode or change time triggers a refresh. The worker checks the lock again after the probe. New names join `excluded_launch_modes` automatically. Keep previously learned names until server exit to cover processes still running older builds. The initial list also protects older builds before the first query. Refresh that file and the regression cases when updating the reference capture so pre-registration declarations stay current.

A failed probe, timeout (2 seconds), malformed stderr, output over 64 KiB or a union over 256 commands yields `agy_help_unavailable` and blocks reading. Failed probes retry after at least two seconds. Keep the server launcher aligned with pane installations. A hidden command, a command missing from the server's help or a new mode-changing flag can otherwise let noninteractive traffic through. Review those changes on upgrades. The fixture replaces the launcher, changes the foreground executable and verifies both new and previously learned commands remain excluded. A read-only blocking-worker probe on cpu2 checked six live lock holders through the same agy path and argument checks. All six passed. The probe did not read message bodies.

### Historical baseline

The original Linux test averages 100 sequential sweeps in a debug build for each CLI and writer count. Each synthetic pane has its own writer process, session and default file layout. The fixture supplies a known PID in place of the foreground PTY lookup. It uses real process start ticks, files, locks and descriptors. Each sweep starts with a fresh writer snapshot. Timings exclude transcript parsing, worker scheduling and API serialization. There is no timing threshold.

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

The first Claude worker builds the index lazily. Live reads and exit drains launched in the same poll share it. The next scheduled sample observes registrations again, including after a failed scan. The test `claude_snapshot_is_shared_across_workers_and_refreshed_next_poll` checks one initialization across simultaneous readers, conflicts for both owners, unrelated sessions and recovery after one writer exits.

Codex shares a lazy index of visible regular file descriptors within each sweep. Cost depends on host process and descriptor counts. Linux permissions can hide descriptors. A writer active entirely between samples can escape detection. On detected contention, discard the disputed batch and skip the disputed range through the first clean snapshot if live reading resumes. Require a new explicit input or verified task start before resuming.

## Checking apparent writer conflicts

The descriptor index is a candidate list. An fd number may have changed owners since the directory walk. For Codex, require write access and a matching `ino:` from the same `fdinfo` read. Check the current device and inode again through `/proc/PID/fd/N`. The foreground writer also needs an inode match between `fdinfo` and the opened transcript. Missing inode evidence cannot authorize a read.

Linux exposes the [parent PID and task flags](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html) in fields 4 and 9 of `/proc/PID/stat`. While [PF_FORKNOEXEC](https://github.com/torvalds/linux/blob/v5.15/include/linux/sched.h) is set, exclude a direct child only when its verified parent has the same descriptor number on the same device and inode, and the parent's start ticks still match. This assumes the command launcher leaves the inherited transcript untouched before exec. An independently opened slot and a writer after exec are still eligible for conflict detection. The test holds a real child at a socket barrier before exec, then deliberately keeps the descriptor open across exec. The same PID, slot and inode must change from exempt to conflicting without a timer.

In an isolated Claude Code 2.1.352 TUI, a single process kept its PID and start ticks through `/clear` (A to B) and `/resume` (B to A). The live registration followed both changes. A second TUI resumed B while the first remained on A. Both registrations matched the sessions displayed in their respective panes. The test used temporary configuration and fictional prompts with no remote model connection. Both panes exited and their registrations disappeared.

A session can change after the shared index was built. Before reporting a Claude conflict, recheck the potential competitor's registration, process identity and current session ID. This targets only competing entries and keeps the single directory scan per poll. The regression test switches sessions twice without restarting the process and checks the result against an already populated snapshot and the next fresh snapshot.

The [redacted print registration sample](claude-print-registration.types.json) was collected from Claude Code 2.1.352 in a temporary home directory. It preserves the observed values of `kind` and `entrypoint`. All other values are replaced by JSON type names. A temporary Claude print process launched with `-p --input-format stream-json --output-format stream-json --verbose` registered as `kind=interactive` and `entrypoint=sdk-cli` while waiting for input. No prompt was sent. Only an interactive `cli` registration can establish reader ownership. A live claimant for the same session can still write in print mode. Any nonblank string kind on a matching competitor counts as contention. A missing, blank or non-string kind on that claim gives `writer_check_failed` and a retry. Other sessions remain readable.

If a Codex candidate exits after indexing, a missing `fdinfo` or descriptor removes that candidate only. The test keeps another writer in the same snapshot and checks that it still blocks publication.

## Metadata readiness in preflight

Query `agent.events.info` and inspect the target terminal in `integrations[cli].failures`. A static capability describes the parser, while readiness depends on the live stream. The server evaluates elapsed time at query time using a monotonic clock, even if a worker has returned no result. Repeated queries leave the timer unchanged.

Determine idleness from file evidence. A confirmed missing first file, an empty file or an unfinished first JSONL line yields `awaiting_records` with no failure, however long the wait. The first complete record advances the cursor. An unresolved record remains visible even when later polls find no new bytes. Verification and explicit errors take precedence over the cursor check.

For Claude and agy, verify the live registry or presence lock first. Only a missing path qualifies as absent. A rejected link or a broken directory remains an ownership failure. Codex has no descriptor to locate a missing file. If the foreground check finds no verified writable transcript, workers share one lazy inventory of rollout names under the default year/month/day layout per two-second conflict round. A newly created file without a verified descriptor can take until the next round to change the diagnostic. Every tick still checks for a writable descriptor before consulting names. Neither writer index is cached across ticks. It can establish absence only. A matching name never grants read access. Losing a previously bound path reports a failure.

On Claude resume, a historical typed or queued input can establish the format if it has a valid timestamp, matching session, explicit main chain, user role, CLI entrypoint and nonempty UUID, and passes the normal exclusions. A historical input cannot start a turn, populate the deduplication set or release replies. The idle reader remains verified at unchanged EOF and exits with a complete drain. A historical user-role row with no `promptSource` field can establish idleness only. The role alone does not identify a human prompt. Apply the same identity, time and exclusion checks. Report `awaiting_records` at unchanged EOF and allow a complete exit drain, leaving the format unverified. A current or undated main-chain user or assistant record prevents that exemption even if older inputs follow. An unknown explicit source cannot establish idleness. Current input still requires typed or queued to open a turn.

Among 76 local Claude session files, 68 contained typed or queued main-chain CLI input, one had only unmarked qualifying user-role rows and seven had neither. The two rows in the exceptional file were a local slash command name and its output. Both came from 2.1.323. In other files the same release supplied `promptSource` on 92 inputs. Replaying the exceptional file's three user and assistant records with identifiers replaced and bodies removed produced `awaiting_records`, zero events and no turn. The regression fixture also checks complete exit and recovery on a fresh typed input.

The most common unmarked user-role content was `tool_result`. Local slash commands and compaction summaries can also have this shape. A row explicitly marked `isCompactSummary`, `isMeta`, `isAbortedMidStream` or `isApiErrorMessage`, or carrying a string `interruptedMessageId`, cannot establish idleness or verify the format. Review found 52 unmarked plain-text user rows in versions 2.1.284 through 2.1.311. Claude recorded them as the last prompt and none received a reply. All occurred in files that also contained typed input. None could start a turn or account for the unmarked-only file. Missing `promptSource` therefore cannot identify an older CLI version.

A stalled initial check and a pending metadata verification share a 10 second deadline (40 nominal polling intervals). Idle time is excluded. Four direct transitions between the two states trigger an earlier alert. Other errors are immediately visible. Tests cover one hour without records, the 9,999 ms and 10,000 ms boundaries, a loop at four transitions, an intervening read error, a partial first line, an unchanged unverified record and successful verification on the same reader. Alerts leave retries, the cursor and pending output intact.

## Lifecycle

The lifecycle tests cover default isolation, opt-in, revocation with a pending worker, generation mismatch after rebinding, backpressure by count and bytes, and exit while a read is pending. The exit cases unlink the source while holding its descriptor. Both a late completion and a held completion must yield an ordered final reply, turn end and process exit.

The generation 1 exit code pinned a descriptor while the process was alive and measured its length only at retirement. The new reader also retains the last length observed before the live identity recheck and confirmed by conflict checks. Local-only ticks never advance this limit. On clean retirement the worker freezes the current length before checking writers. It stages additional bytes for all three integrations and verifies writers again before publication. For agy, inspect the session presence lock at retirement. A different process with a writable descriptor and an exclusive lock on the same device and inode can now write the transcript. A writable descriptor alone does not establish an agy conflict. The transcript itself is still read only through the pinned descriptor. If contention is detected, drain only the last verified live prefix, including previously held final replies. Without a trusted prefix, a conflict still prevents reading. A final written after the last verified sample cannot be attributed safely during contention.

The agy lock checks are samples. A second process can acquire the lock after owner exit, append and release it before the first drain check. In that case both checks can miss the writer and the new tail can be attributed to the retiring pane. On cpu2 the review estimated a typical gap of 0.5–0.8 seconds and a worst observed range of 2–3 seconds. These timings provide no hard bound. Starting agy and completing a model reply within the typical gap is unlikely, so the remaining risk is low. The precheck also runs at unchanged length, where no post-read check occurs.

On a bounded drain `exited.writer_issue` records the conflict or check failure, `drain_limit_bytes` is the selected length, and `tail_excluded` reports whether the pinned file was longer. `drain_complete` and `drain_error` refer to the selected prefix. Regression tests cover a later competing append, an already populated index and an unresolved live conflict. The Linux regression test `reparented_pre_exec_writer_keeps_the_verified_exit_sequence` uses a Python 3 subreaper and pipe synchronization. It holds a child before exec, reaps its parent after verifying a held final and confirms the changed parent PID with PF_FORKNOEXEC still set. The inherited writable descriptor triggered a conflict. The final, turn end and successful bounded exit arrived in order. A new writer cannot erase a verified held reply.

A replacement at the old pathname cannot change the exit snapshot. If a malformed tail follows a verified final held for delivery, publish that final and its turn end before the single incomplete exit event. If an isolated turn spans the 16 MiB scan budget, continue draining up to the pinned length. Only a verified new turn can resume publication.

All four `agent.events.*` methods stay local even with a machine-qualified target. A conversation clear invalidates the old binding before the next poll. The tracing test records the actual structured events for idle, pause, isolation and recovery. It checks the complete field sets and values, including fixed messages, terminal ID, CLI label, reason codes, recovery policy, byte offset and isolated turn count. Session IDs, turn IDs and text must stay out of diagnostics.

Removing the non-Text check and the thread identity check separately caused the corresponding regression tests to fail on private text reaching the event queue. Both guards were restored before validation.

### Bounded delivery and exit

The live reader stops before another record when its 32-event queue lacks room. A final and its turn end need two slots. One Claude tool record can confirm up to 128 pending text blocks. The reader moves those blocks into a FIFO and pages them before advancing again. It defers a blocked notification if the queue is full.

The feed retains up to 32 events and 1 MiB before hook enrichment. If the next event does not fit, the reader keeps it and stops scanning. Identity and writer checks continue. Read the stream and send the last processed sequence as `after_seq` with the same generation. Only this prefix can be reclaimed live. A stale generation, a cursor beyond the published sequence or a lower cursor cannot advance or reverse that position. Only one consumer should advance the cursor. The fastest reader can release events before another reader consumes them. The position disappears with the stream. Durable acknowledgement remains unavailable.

A target-only read returns a snapshot and `cursor_status=after_seq_required`. Continued delivery requires one consumer to send the generation and the last processed sequence. A matching cursor within the published range returns `accepted`. A future cursor returns `ahead_of_stream` without releasing capacity.

While the feed is blocked, the parser cursor stays fixed. Keep sampling writers on schedule. A change in length or recovery from contention requires an independent writer check before advancing the verified boundary. After a conflict, record the excluded range from the old boundary through the first clean sample before moving that boundary. Clean appends verified before the conflict and after recovery survive. Unverified bytes between the last clean sample and the first clean recovery sample remain disputed. Exclusion precedes numbering and therefore cannot create sequence gaps. The existing sampling limitation still applies.

For a full cache, check for an evictable prefix before stamping or serializing the next payload. A pending event whose size exceeded the remaining byte budget needs one size calculation. Retry only when a cursor releases space or retirement starts. A debug microbenchmark replayed 25 blocked calls to `Feed::accept` with the same 900 KiB event, excluding writer checks, file access and the initial admission attempt. With 32 small cached events, the median changed from 23.29 ms on `9902e064` to 115 ns. With one 200 KiB cached event, it changed from 23.53 ms to 107 ns. These isolated measurements use a fixed clock. The regression test checks that the pending timestamp stays untouched on blocked retries.

Check `backpressured` and `gaps` even on an empty read. Each gap is an inclusive sequence range after the requested cursor (zero by default). Status in `agent.events.info` uses the shared consumed position. A lagging reader can see an evicted prefix. A single event larger than the byte budget can leave an internal or trailing gap. Stream `last_seq` includes those events. A forced drain must still deliver `exited`. Its bounded suffix can displace unread events, even on a successful file drain. Releasing 17 held Codex turns live delivers sequences 1–32 and then 33–34. Immediate retirement without a consumer keeps 4–35 including exit and reports 1–3 missing.

Sequence gaps describe known positions only. A worker that fails before returning its batch can leave `gaps` empty alongside `drain_complete=false` and `drain_error=reader_failed`. Its unpublished sequences are unknown. A binding change without retirement discards the old generation entirely. Handle a generation reset independently. When a known oversized event was skipped, a synthetic exit must follow the skipped sequence so the gap stays visible.

If the verified prefix ends inside a record, ignore that partial record on both live conflict recovery and exit. Preserve complete earlier public text as progress unless a complete end was also verified. In that case preserve the final and end in order. The exit event still reports `drain_complete=false` and `drain_error=incomplete_exit`.

### Sequence assignment and failure containment

Every generation starts with a fresh feed. The reader starts at zero. Only `Reader::publish` increments the reader counter and writes `seq`, immediately before enqueueing. Parser staging and retries allocate no sequence.

| Source | Publication point |
| --- | --- |
| Codex progress, asynchronous replies and command ends | Eligible completed item |
| Codex pending final without settlement | Joined input, cancellation, conflict boundary or exit releases it as progress |
| Codex final and `turn.ended` | `finish` on a new start, verified EOF or release of a verified prefix. Cancellation publishes its end after any progress. |
| Claude text | Eligible end-turn text immediately, tool-confirmed blocks one per scan iteration from the FIFO |
| agy text | Accepted planner response |
| `stuck` (live feed only) | Main loop confirms blocked state and queue space |
| `exited` | Reader exit after drain, including an incomplete drain. If no exit was retained, `Feed::ensure_exit` assigns the next sequence after the feed's accepted prefix. |

Only the first conflict interval crossing a split record can release a held pair. It consumes the pending reply and end, then isolates the turn. Further intervals on that record cannot release them again. The record itself is skipped. Test with both 30 and 31 occupied slots and three intervals in one line.

Rollback restores the counter and unpublished events together. A clean retry of an initial rejected batch can start at one because nothing was accepted. A process replacement retires the old generation. Rebinding creates a new feed. Cache retries reuse the original sequence. Hook enrichment changes no cursor.

A live feed requires the next contiguous positive integer. Retirement may deliver a strictly increasing suffix with explicit gaps. An oversized event advances the published position with a gap. Missing, malformed, repeated or regressing sequences pause that generation with `invalid_event_sequence` and `recovery=new_binding`. Its cached prefix stays readable. A clean ownership sample cannot repair the numbering. Retirement emits an incomplete exit using the accepted prefix. Never invent a numeric gap for an unnumbered record.

### Shared agy help state

Production workers and capability queries use one process-wide instance. Tests inject an instance per fixture and share it across threads. Two distinct foreground PIDs using the same executable and launcher must issue one help probe. The second worker waits while the first holds the probe lock. Capability queries can read the previous command set during the probe and observe the added exclusions after it succeeds.

The production entry points are also tested together. An isolated test process owns a foreground PTY and a writable presence lock under a temporary HOME. Two successive workers call `owned_transcript` for that process. After each call, `Feeds::info` must report the new subcommand absent from the seed list. The fake launcher must record exactly one invocation. The parent never refreshes its global registry.

A launcher that prints valid help and then stalls must be killed at timeout. Its command must remain absent. The fixture would succeed on any subsequent execution, so both the immediate failure and the unchanged invocation count demonstrate suppression. Polling must discover the command after the two-second retry delay without changing the launcher. Invalid help must also suppress repeated execution, and a nonzero exit must leave the advertised commands unchanged.

The focused test filter above includes `agent_replies_clear_when_the_session_changes` from the actions module in addition to tests whose names contain `transcript`. Use both filters when comparing counts across runners.

## Ownership and privacy regression checks

For each guard that selects a process, session or file, or excludes internal content, start with an accepted control and change one fact. Test the result and the expected pause or skip behavior. Remove the guard in isolation and verify that the named regression test fails. Restore the guard and repeat the test. Record new or changed cases in the [guard audit](transcript-guard-audit.md).

## Generation 2 on Linux

The four live methods above retain their generation 1 semantics. The local journal uses a separate registration and cursor. A successful capability check covers the journal protocol, including writer transfer between compatible servers. Check the selected log, current ownership failures and sender support individually. Legacy hook success and the old volatile feed provide no replay guarantee. See the per-integration readiness requirements below.

### Storage and boundaries

Each session uses `agent-events/events.db` under its session data directory. The directory is private (0700), the database is a regular file (0600), and a single worker holds the writer lock. A SQLite transaction with `journal_mode=DELETE` and `synchronous=EXTRA` appends facts and source receipts, updates the parser checkpoint, records byte ranges and advances the high-water mark. An integration transaction also updates outstanding requests. Replaying an identical source returns the original sequence. A different body under the same source pauses ingestion. File keys include the CLI, native session and event type. Codex uses the native turn and item, Claude uses the UUID and block index, and agy uses the step index. Local observation times and volatile queue numbers are excluded.

Register before the first managed input. The process mode uses the verified process start and native session. It requires a known expected session even if the official report has yet to arrive. A missing report holds the first boundary and discloses no text. agy is the exception: its foreground process must hold the exclusive presence lock of the expected session for every read, and agy takes that lock only for its main conversation, from startup when it resumes one. The lock proves the session, so an agy stream reads without the report. A resumed agy can finish its first turn before its hooks report the conversation, so waiting for the report would hold that whole turn. Claude and Codex still wait for the report. Takeover pins the existing length and publishes nothing written before it, but it follows a turn that is still running (see [Takeover of a running turn](#takeover-of-a-running-turn)). The adapter must retain its instance identifier. Persist the stream ID and event cursor atomically with downstream effects before acknowledging.

The stored continuous position stops at an unresolved candidate. A classified Codex answer may wait for completion in the private checkpoint. Unverified Claude tool candidates are reparsed from a prior safe point. Raw excluded lines never enter the journal. The recorded classification for ordinary control and excluded rows is `control_or_excluded`. Disputed ranges and parser errors carry separate codes. A pinned device and inode plus the last 4096 bytes' digest guard reopening. This assumes append-only sources and cannot detect every in-place rewrite. When the name rotates, reconcile the pinned tail if available, then report `source_changed` with the uncertain lower bound. Without proof of continuity a new inode cannot inherit the cursor. A missing original descriptor after restart leaves exit incomplete even if verified queued events were recoverable. A writer active entirely between checks can escape sampling.

The local sender is opt-in. A cooperating Linux integration runs `python3 scripts/agent_event_sender.py --socket PATH --outbox DIRECTORY` with the minimal ingestion fields on stdin, omitting the version supplied by the sender. Give each integration a private spool under a trusted existing parent. Run with `--resume` on startup. A publication lock serializes cleanup of abandoned stages, file and directory synchronization, queue snapshots and the final empty check. Socket I/O happens outside that lock. A separate nonblocking lock elects one sender.

**Hook exit 0 guarantees durable enqueue only.** Exit 75 can also mean storage failed before publication. Verify the original operation and resubmit missing input with the same identifiers. A drain cannot recover unpublished input. A different process can own the sender lock and subsequently exit 75 with these same facts pending. A matching `saved` receipt authorizes removal. A connection, write and complete newline-terminated reply share one monotonic deadline per RPC. A synchronous hook allows 250 ms per RPC even when it wins the sender lock. Only `--resume` selects the drain path `Outbox.deliver(resume=True)` in the reference CLI. This gives each request 5 seconds, about four times the review's 1.217 second peak on a loaded server. Only one process holds the sender lock. The command drains and exits, so schedule another drain after exit 75 or a nonempty `--status`. Exit 73 from `--resume` means another process owns the lock. Check again later. Exit 0 from `--resume` means the pending queue was empty at the final check under lock. New arrivals and quarantines still require monitoring. A synchronous hook returns 75 on the first transient failure without sleeping. The next invocation or startup replay retries the same identity. Startup replay stops after three transient failures with delays of one and two seconds. Successful passes continue until the queue is empty under the publication lock. New arrivals during a healthy pass do not consume the retry budget. With sustained arrivals one elected sender can stay busy while concurrent hooks exit after enqueueing. A long healthy backlog, scheduling and disk synchronization can extend the total hook duration. The short deadline trades more deferred delivery during overload for bounded waits on a silent server. A local silent Unix socket took 12.05 seconds with the old sender and a median of 0.293 seconds over 20 new hook processes (maximum 1.166 seconds). Every timeout left the original file pending.

In a repeat of the review workload, ten rounds of 20 simultaneous hook processes used a local Unix socket that replied after a random 150–350 ms. After the hook rounds 187 files remained. A single `--resume` drained them in 48.86 seconds. The server recorded 210 requests, 200 distinct sequence numbers, ten deduplicated retries, zero conflicts and zero losses. A second run on the final sender left 183 pending after the hook rounds. One drain took 51.62 seconds with the same final counts. Short hook exchanges alone cannot guarantee timely draining under load.

A concurrent run with the original three-pass limit left 3 of 20 operations pending even though all replies arrived on time. The regression test adds another file during each of five successful requests. After separating failures from new work, 20 rounds each of 3 and 20 simultaneous hook subprocesses sent all 460 unique facts exactly once to a private test socket returning matching saved receipts. All processes exited 0 and no pending files remained. Real retry behavior still depends on server-side deduplication.

A busy worker returns `retry` and an invalid journal returns `unavailable`. Both retain the JSON file. A permanent refusal moves only that operation to `<digest>.<disposition>.<reason>.quarantine` in the same private directory and synchronizes it. Inspect `review.source_conflict` before resolving a paused stream. For `register.unknown_log` verify the managed instance and restore its registration. Keep `rejected` records for correction. A request needs the original numeric waiter ID. A missing waiter yields a withdrawal. An integration completion cannot advance the file cursor or prove a drained turn. No installed hooks are changed.

Invalid hook input exits 65 before publication. Exit 74 requests outbox review. Damaged or unsafe files stay in place. The sender checks for valid followers and concurrent publications before returning. A complete JSON reply with an invalid or misaddressed receipt defers only its event and normally returns 75. Earlier attempts with invalid receipts sort after fresh work. Each such reply atomically renames the original pending file to `<digest>.badN.json` and flushes the directory. Duplicate publication recognizes the same digest and retains the count. On the eighth invalid receipt the original becomes `<digest>.review.invalid_receipt.quarantine`. Eight attempts allow several restarts with a mismatched peer while bounding repeated work. A duplicate hook cannot restart delivery until this quarantine is reconciled and archived. The server may already have accepted the event. Check its original identity before replay. EOF, incomplete or undecodable JSON, `invalid_request` from a server without ingestion support, `server_unavailable` and explicit retry or unavailable responses use the separate transient budget. None increments the quarantine counter. Repair from a trusted source after reconciling delivery. A duplicate publication verifies that the existing private file contains the exact metadata. If the sender consumed the file during verification, publication links the new copy again and the server deduplicates it. A transport or storage failure still ends the attempt and keeps unacknowledged work.

Run `python3 scripts/agent_event_sender.py --outbox DIRECTORY --status` to count `pending` and `quarantined` files without opening a socket or touching the queue. Counts may change during concurrent sends. Quarantine has no automatic retry, expiry or size limit. Monitor the count and investigate any increase. After reconciling the source, destination and downstream effect, archive each resolved quarantine file in a separate private directory on the same filesystem during a quiet period. Retain the filename with the reason. Delete only reviewed archives according to local retention requirements. Never remove pending JSON files or lock files as part of quarantine cleanup.

### Power loss and writer transfer

Every writer connection requests DELETE mode and checks the effective mode. SQLite [EXTRA synchronization](https://www.sqlite.org/pragma.html#pragma_synchronous) requests a directory flush after deleting the rollback journal. The bundled Unix VFS can return success when reopening that directory fails with `EMFILE`. A retry can also find an existing receipt after an earlier directory flush failed, and a transaction that changes no pages can skip journal creation entirely. After every event or checkpoint transaction commits, the writer calls `sync_all()` on the directory descriptor it already holds. This adds one fsync per transaction, including a whole batch or duplicate retry. A failure withholds the receipt and returns `retry_storage`. The integration keeps its pending operation and a retry can recover the original sequence.

Handoff retains the same database identity and exclusive writer lock protocol. The successor restores the connection settings on open. There is no WAL or shared-memory file to transfer. Both writers use the same private directory. Leave any hot rollback journal in place for SQLite recovery. As with any sync-based guarantee, the local filesystem and storage device must implement file and directory synchronization correctly.

The power-cut test runs in a child process with a transparent wrapper around the SQLite Unix VFS delete operation. It captures the real rollback journal and its hot header before unlink. When deletion lacks a directory sync request, the test restores that journal before reopening and checks the original source, body and position before retrying. On the original DELETE with FULL writer the append returned 1 and recovery produced 0. This fixture tests SQLite’s sync request in isolation. Its injected rollback ignores any separate application barrier, so it cannot measure loss after both barriers. On DELETE with EXTRA both the initial writer and a reopened writer retained their events. An injected directory sync failure returned no receipt. A failed sync on duplicate retry also refused acknowledgment, then a successful retry returned 3 once.

On Linux, run the isolated test binary under `strace -ff -yy -e trace=openat,fsync,fdatasync,unlink,write` with the filter `saved_position_survives_loss_of_unsynced_journal_deletion --nocapture`. In a fresh trace find the test thread’s open of the parent directory immediately after the rollback journal unlink and before the first saved-position marker. Inject `-e inject=openat:error=EMFILE:when=N` using that thread’s openat ordinal. Confirm the path and ordering in the trace. On the previous writer this went straight from EMFILE to the marker. The updated writer called fsync on the pinned directory before the marker. Without a fault both the SQLite directory flush and the pinned flush ran. Injecting EIO at the pinned fsync in the EMFILE run produced `retry_storage` with no saved-position marker. Recompute syscall ordinals after changing faults. These probes use disposable databases and never power-cycle a host.

Measured on cpu2 with the test profile and temporary databases on ext4. Each run opens a fresh log and appends 550 distinct synthetic integration events, one per transaction. Discard 50 warmups. Repeat the order old, new, new, old five times (5,000 timed commits per build). The median of run medians rose from 4.38 to 5.22 ms per commit (+0.84 ms). Median run P95 rose from 7.64 to 9.04 ms. In a separate run using a monotonic timer immediately around the new directory sync, 500 samples gave 0.51 ms median, 0.56 ms mean and 1.47 ms P95. Other builds were running on the host. End-to-end differences include I/O variation. A batch of transcript facts shares one additional sync.

The main loop gives the journal fence 50 ms, one fifth of a sampling interval. It never joins a stalled worker. A timeout, unavailable writer or malformed database transfers the panes with the last trusted identity when known and an error in the manifest. The old server logs the reason. The new server reports the inherited error or `journal_checking` in `agent.events.info` until the background worker can reopen the database. A missing database during recovery cannot be silently replaced. The worker checks a known identity before and after taking the lock. The database and its cursors stay in place. A live worker retries lock acquisition, while a terminated worker reports `journal_failed` and requires a replacement server. Avoid automatic in-process restart after a panic with unknown transaction outcome. Reconcile via the same source IDs after recovery.

A fork probe deliberately stops a child before exec. The inherited lock remained live even with close-on-exec set. The writer now explicitly unlocks after dropping its SQLite connection. The parent can reopen before the child exits and a second writer remains excluded.

### Process identity and interrupted transfer

| Evidence | Scope and limit |
| --- | --- |
| Linux boot ID | Identifies a kernel boot. Many unrelated processes share it. A different value rules out continuity across a reboot. |
| PID and process start ticks | Check both the shell child and foreground group leader within that boot. A PID alone can be reused. Start ticks are boot-relative and do not identify a conversation or file. |
| Conversation epoch | A clear or session replacement can invalidate a binding even if the same process continues. The handoff runtime carries this counter. Ordinary cold session restore does not preserve it. A new counter with the same numeric value cannot establish continuity. |

Cold restart can verify the stored journal, source receipts and committed cursor. It cannot recover an old pinned descriptor, infer the previous conversation epoch from a new pane or prove ownership of an unobserved tail from a path or session name. If the old owner is gone and no pinned file remains, the exit and the replay page persist `gap_from_byte` at the last safe position (zero if none), with no claimed upper bound. The exit records an incomplete drain. Replay verified events and reconcile the uncertain tail separately.

After pane commitment the old worker records `released` while holding the writer lock, closes SQLite and releases the lock. The main loop waits up to 50 ms for its reply. With a pinned ID the manifest advertises an optional one-byte release notice on the private handoff channel. The successor acknowledges pane ownership before its journal worker reads that notice. Only the worker waits for the byte, for at most two seconds. Previous builds can ignore the optional extension.

* `journal.release=confirmed` means the old worker acknowledged release. A queued operation still awaiting a reply after 50 ms gives `pending`. Submission or worker failure gives `failed`. A lost or invalid notice gives `unknown`.
* The new writer must independently take the exclusive lock, recover SQLite and match the pinned ID. Until then durable capabilities stay off. A matching release marker is consumed once and gives `journal.transfer=verified`. A pending request with no marker after a successful locked reopen gives `recovered`. Both are normal. The old process can exit before the marker commits.
* A missing marker without a pending notice gives `release_unconfirmed`. Check the previous writer and stream continuity. A cold opener finding an unclaimed marker logs and persists `handoff_interrupted`. If no release was recorded and neither process remains alive, there may be no durable evidence of an interrupted transfer. Check actual stream errors and gap offsets.

### Admission before SQLite open

Both `Store::inspect` (pre-lock handoff inspection) and the exclusive writer check the existing file before giving its path to SQLite. They read exactly 100 bytes at offset zero and require the SQLite signature, rollback format 1 in **both** bytes 18 and 19 and a big-endian `user_version` of 1 through 3 at offset 60. Any `events.db-wal` or `events.db-shm` also prevents admission. A WAL transaction can contain a version change that the main header does not yet show. Do not remove either file or force a checkpoint to bypass this refusal. Only the creation of a new journal in a newly created private directory skips the header check.

The previous settings check ran too late. On a synthetic WAL database Linux inotify recorded creation of both sidecars, even though a final listing could look clean. The regression tests monitor directory mutations through inspection, cold open and pinned open. They compare the main file bytes, modification time and directory entries for a closed newer WAL store. They also compare all three existing files with a live WAL writer whose main header still reads 3 while SQLite reads 4. An isolated SQLite connection observer checks that even a newer rollback-format database is rejected before SQLite opens it.

A read-only identity query can return `SQLITE_READONLY_ROLLBACK`. Only this error defers identity verification to locked recovery. An interrupted transaction can include a dirty identity page. Under the exclusive writer lock the worker pins the two private files `agent-events/events.db` and `agent-events/events.db-journal`. A private SQLite VFS presents those descriptors as a virtual database and journal. The name `/herdr-preview.db` exists only inside that VFS. No pathname is passed through to the filesystem. SQLite performs rollback playback and checksum checks. The preview compares each restored page to the bytes in the pinned journal and records the offset. Reads of restored pages go back to that journal. Truncation and deletion affect only the view. Unexpected writes and auxiliary files fail closed.

The worker checks the recovered ID when pinned, version and seven base tables. It rechecks both original inodes before allowing normal SQLite recovery. A mismatch leaves the original pair and directory unchanged. The live connection uses the normal SQLite VFS and must pass the same checks again before configuration and migration. A fresh cold start has no externally pinned ID. A compatible store cannot be attributed to a prior session by its header alone.

**SQLite upgrade checks.** `Cargo.lock` pins the bundled SQLite 3.50.2 through `libsqlite3-sys`. Both the Unix and preview VFS advertise `SQLITE_IOCAP_POWERSAFE_OVERWRITE`. The pager therefore starts with a 512-byte sector when checking the first journal header. A 4096-byte threshold can skip a valid short journal. Playback reads a complete page followed by a four-byte checksum, then writes the aligned page. The preview remembers the page offset across that checksum read. The pager can also extend a truncated database by writing a final zero page. Before upgrading, run `rollback_matches_unix_sqlite_byte_for_byte` (9,696 cases, 512 through 65,536-byte pages), `short_hot_identity_rejection_preserves_every_file` and `holes_and_truncated_replay_pages_match_a_real_file`. They compare playback bytes and journal disposition, exercise the locked identity check and verify partial truncation directly.

During playback SQLite checks for a super-journal with `xAccess` after opening the rollback journal for writing. An absent super-journal means the transaction committed. A present one can require rollback. The path comes from untrusted journal bytes and lies outside the two pinned descriptors. The preview refuses the lookup even for a virtual filename. `super_journal_needs_review_before_real_recovery` exercises both Unix outcomes. On `super_journal_requires_review` preserve all files and have an operator reconcile the transaction. `super_journal_backs_off_and_restarts_the_lock_clock` checks the shared retry deadline, cached refusal, a fresh ten-second contention window and automatic polling after repair.

The pager normally replays complete, aligned pages. The view also handles a partial truncate followed by extension. It clips both the main file and each mapped page to the surviving prefix. Holes and the suffix of short reads return zero bytes. A differential test compares a real file with the view through truncation to byte 543 and repeated extensions. Each Rust VFS callback catches unwinding panics. It returns an I/O error where possible and marks the entire preview unusable even when SQLite ignores the return value or the callback reports a device property. The next attempt starts with a fresh view. This cannot recover from a process abort or an allocation abort.

**Storage and cleanup.** Both connections request `secure_delete=ON` and in-memory SQL temporary storage. Secure deletion clears deleted cells in SQLite pages. It cannot securely erase an unlinked backup. The preview creates no backup, even temporarily. Worst-case extra disk space for the preview is **0 bytes**. In addition to SQLite's page cache and a 4 KiB comparison buffer, the index needs two 64-bit offsets and one 64-bit visible length per distinct restored page plus hash table overhead. At 4 KiB per page a 64 MiB journal holds at most 16,384 such pages (384 KiB before overhead). Memory grows with restored pages. The index holds no page data. Normal and error returns close the preview and release the index. On SIGKILL the kernel reclaims both memory and descriptors. There is no recovery copy to identify or delete at startup. The next writer repeats validation on the original pair. Never delete the original rollback journal to clean up a crash. Older development builds could leave a private `/tmp/herdr-recovery-*` directory. Verify ownership, provenance and process exit before removing an old copy. The service never scans or deletes files by that prefix in shared temporary storage.

An I/O failure leaves durable capabilities off and can be retried after storage recovers. The service loop never waits for preview or SQLite recovery to finish. A malformed or torn main header is refused even if a rollback journal exists. Preserve the pair for investigation. All writers must respect the exclusive lock. The checks cannot protect against arbitrary concurrent replacement by another program.

Repeated isolated tests passed 40 real hot-journal recoveries, 20 simulated directory-sync loss cases and 20 WAL refusal runs. Each hot case first attempts an incorrect pinned identity and verifies that both original files remain byte-identical, then restores the committed reply under the right identity. The power-loss cases check exact replay and stable duplicate receipts. The tests inject faults without physically cutting power. Five further runs of each of the four two-server tests passed (20 transfers), including a WAL database with schema 4 on both sides of the handoff.

Run `env -u HERDR_SESSION cargo test --locked --test live_handoff -- live_handoff_reopens_owned` for the isolated two-server path. It registers a nonzero conversation epoch, checks the actual kernel boot ID, retires a spare reader and publishes a reply before transfer. After transfer the successor returns the same first event, reopens the same instance and appends sequence 2 in the same turn. The interrupted-transfer test separately omits the successor and verifies a cold reopen at byte 42.

**Manual replacement hazard.** The reviewer reproduced a failure by replacing only `events.db` after a crash while leaving the original hot rollback journal. SQLite can restore the original identity page into the replacement, pass the ID check and later return `unknown_reader`. This also affects cold opens. The identity check cannot detect every mixture of pages. Keep the entire directory together. Do not swap individual files or delete recovery files. If a known reader disappears, pause consumption, preserve the directory and reconcile against a consistent backup before registering another reader.

### Delayed writer release and capability queries

An independent review of the earlier detached writer reported hot rollback journals in 12 of 40 randomized exits during continuous commits. With 15 continuously committing streams every sampled 50 ms fence window expired. These are stress observations supplied by the reviewer. A missed confirmation by itself cannot establish a deadlock. The 50 ms fence budget and the separate 50 ms release budget protect the pane transfer. Neither waits for thread termination or grants a second writer permission to bypass the lock.

After handoff, `journal.handoff_error` retains the incoming manifest's error when present, even after recovery. Check `journal.error` for the current condition. All streams in the session share one database lock. While acquiring it the worker uses nonblocking file locking and a zero SQLite busy timeout during inspection and writable startup, including cold startup. After validation the worker probes a write reservation with `BEGIN IMMEDIATE` and `ROLLBACK`. This also detects a reserved SQLite writer that permits identity reads and holds no file lock. The ordinary connection timeout applies after initialization. A stalled handoff retains the expected `journal_id` for diagnosis while capabilities stay off. An old writer holding an exclusive SQLite transaction can otherwise block this query before the file lock is attempted. Both forms of contention report `writer_busy` and share a monotonic timer. A different open error replaces the diagnosis and resets the interval.

An absent, unpinned journal still yields an empty handoff fence during first-creation backoff. A retryable failed open schedules one monotonic deadline for the session worker. Inspection, locked rollback preview, writable open and initial stream restoration share it. From the **end** of each failed attempt the delay is 250 ms, 500 ms, 1 s, 2 s, 4 s and then 8 s for further failures, even when the error changes. The worker clips a delay to the ten-second lock escalation boundary to recheck contention there. The cap reduces sustained attempts from four per second to at most one per eight seconds after escalation while keeping unattended recovery within a normal ten-second diagnostic window. This is an attempt count, not a bandwidth estimate. The preview reads journal and referenced database pages and does not scan the whole main file on every attempt.

For a Linux I/O spot check, create a private synthetic SQLite database with 4 KiB pages, schema version 3, one identity row and a separate 135,000,000-byte zero blob. Use the spill child of `killed_preview_leaves_no_plaintext_copy_or_directory_activity` to dirty the identity page and leave an unfinished transaction. Trace the preview child through the end of the identity query with `strace -f -yy -s 0 -e trace=pread64,pwrite64,read,write`. For a 136,138,752-byte main file and a 9,728-byte rollback journal, the trace counted 200 bytes read from the main file and 24,653 bytes read from the journal, including repeated page reads. Neither file received a write. These are syscall byte counts for one preview through identity lookup. They exclude the earlier handoff inspection and do not bound larger rollbacks or physical storage traffic.

While waiting, ticks perform no journal I/O. Calls and fences return the last failure immediately without moving the deadline. The previous worker can still release its connection. The worker never sleeps to implement this policy. The first non-lock opening failure logs a warning with a fixed reason code once per opening episode. Lock contention retains its separate escalation below. No path, identity or conversation data is logged. `agent.events.info` preserves `journal.error`, any expected `journal_id` and the last scheduled interval in `journal.retry_delay_ms`. The interval is a snapshot, not a countdown. Durable capabilities remain false. Once an existing journal is available, a normal worker retries on the first poll at or after the deadline, typically within 8 s plus one 250 ms poll and the time to open, validate and restore. This excludes blocked system calls and queue delays. An earlier eligible request can also trigger recovery. A successful open replaces the error and interval with the live status. First creation still requires an explicit open request.

A release notice interrupts this schedule. On receipt of a confirmed, pending or failed release, or on EOF or a read error, a successor without an open session immediately attempts the normal identity check and exclusive open in the same worker job. No timer, poll or client request intervenes. The notice never grants ownership. If the attempt fails, the next delay starts at 250 ms, preserving the contention timer and warning suppression. An already open session only records the notice. The worker waits at most two seconds for the optional byte. A peer that never sends a byte can therefore delay detection. Unsignalled filesystem changes still rely on polling.

In 100 isolated Linux debug runs of `release_notice_reopens_in_the_same_job_even_at_maximum_backoff`, the retry clock was frozen at the start of an 8 s delay. With the old writer gone, `strace -ttt -f -e trace=sendto,flock` measured 1.195 ms median and 1.580 ms maximum from entry to the confirmed-release send to entry to the successful exclusive flock. In a separate 100 runs without tracing, the time from sending confirmation to observing restored capabilities was 7.465 ms median and 110.608 ms maximum. These measurements include scheduling and the latter also includes opening and restoring the synthetic journal. They are sample maxima, not deadlines. The test also covers a pending notice while the old writer still holds the lock and successful reopens after a pending or failed notice or EOF.

The first unsuccessful poll at or beyond 10 seconds reports `writer_lock_stalled`, `action_required=true`, elapsed milliseconds and one error log per episode. Ten seconds allows about 40 nominal 250 ms polls and 200 fence budgets. The limit applies to observed contention, not to arbitrary kernel I/O that never returns. During takeover, `reason=previous_writer_not_released` directs the operator to inspect the previous process and its storage. A cold open reports `writer_lock_held`. Lock contention alone cannot prove a particular PID or syscall is stuck. Inspect the owner of the session's `events.db` lock and storage health. Never delete the database, rollback journal or lock to bypass a writer. Requests return `unavailable`, retain the outbox operation and the worker keeps polling. A successful exclusive open and identity check clear the current error and restore service automatically.

The worker reads the database outside the status mutex. A capability query uses one nonblocking status snapshot for both diagnostics and generation flags. If a publication is in progress it can momentarily return `journal_busy` with durable capabilities off. Retry the query. This condition is separate from persistent writer contention.

Unset `HERDR_SESSION` before running live tests. Run `env -u HERDR_SESSION cargo test --locked --test live_handoff -- journal --test-threads=1` for the isolated two-process paths. Set `HERDR_TEST_FIRST_ROUND` to the absolute path of a separately built, trusted Linux debug executable at `1cf98a86` to include the historical round trip. Without this variable the default test transfers a real PTY to an isolated Python fixture. It removes the generation-2 journal fields and conversation epoch, holds the PTY while a reply is appended and hands the older manifest and descriptor to the current binary. This covers the old wire format without fetching a binary or adding a test switch to the server. It does not exercise the old server implementation. Both paths wait for `durable_accept=true` and verify the original journal ID before reopening. Four parallel drivers completed 50 historical round trips and 20 fixture runs without retries. The success test `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` entered in `0d3aff7f`. The pending-release test holds a SQLite reserved lock through natural exit of the old server. It requires the pending notice, recovered transfer, original reply and a second reply in the same turn. The degraded test `live_handoff_preserves_journal_error_without_a_known_id` holds the writer lock before startup. It checks that the successor receives the old error independently of its own lock probe. A separate test holds a real writer lock through escalation and observes automatic recovery on ordinary polls after release.

The reviewer observed five `release_unconfirmed` results in 55 earlier trials. After adding the notice, four parallel test processes ran 60 natural transfers and 20 deliberately delayed transfers without a retry or failure. The test waits for the old child to exit before dropping its handle because the harness kills a live child on drop. The delayed path requires `release=pending` and `transfer=recovered`. Neither status by itself authorizes a read. The two historical binary round trips below and the absent-directory check also passed with this extension.

The closing stress run exercised 50 ordinary transfers, ten pending releases and five historical round trips with four parallel fixtures. There were no retries or failures. Removing the release operation produced `release=failed` and `transfer=release_unconfirmed`. A successfully queued but unfinished release instead produced `pending` and `recovered`. Keep the bounded notice exchange. A second join on the service loop would extend the stall without establishing ownership.

### Rolling back after schema 3

Schema 3 is the SQLite format in the session's `agent-events/events.db`. The socket protocol still uses generation 2. This writer upgrades schemas 1 and 2 on open. The header gate precedes SQLite. Under the exclusive lock the worker validates the recovered image again before configuration or migration. An unsupported version reports `journal_invalid`, disables durable capabilities and leaves the committed data in place. Pane handoff proceeds with the error in the manifest. This error alone does not establish corruption.

**Before rolling back to generation 1**, plan to return directly to a build with legacy epoch recovery. The old exporter omits `conversation_epoch`. Earlier generation 2 builds interpreted that omission as zero. A stream with a nonzero epoch could remain paused at `binding_changed` indefinitely. Reopening the instance gave `instance_conflict` and a fresh takeover skipped existing bytes. An already persisted `paused=binding_changed` survives upgrade. Inspect the replay page’s `gap_from_byte` and reconcile the gap. When opening a new instance after reconciliation, `start=process` can repeat the earlier log prefix. Deduplicate by `source_id` across logs. Choosing `start=takeover` skips existing bytes, including the gap.

For a planned rollback, drain and acknowledge only facts the consumer has safely saved. Record the session, journal ID, log IDs, reader names and confirmed positions. Pause generation 2 senders and consumers. Keep the entire private journal directory and any pending outbox files in place. No manual database conversion is needed. Never lower `user_version`, delete the database or remove its rollback journal to make an older build start.

| Destination | While running the older build | On return to the schema 3 writer |
| --- | --- | --- |
| Schema 2 build `b0676837` | The writer refuses schema 3 with `journal.error=journal_invalid`. Durable reads, writes and acknowledgments are unavailable. The server can still hand off panes and forward the pinned journal identity. | In the clean round trip the returning writer reported `journal.transfer=verified` and reopened the original log. |
| First round `1cf98a86` | Generation 1 has no journal writer. It neither creates the directory nor reads or clears the existing database. It ignores the optional journal manifest fields. | The first round cannot return the pinned identity. A remaining release marker yields `journal.transfer=handoff_interrupted`. Inspect identity and stream state before resuming. |

Restore a compatible build using the same session and data directory. Check `agent.events.info` for durable support, the recorded journal ID and any stream errors. If the identity differs, stop and investigate. Read each original log with its registered reader from the last confirmed position. Acknowledge after processing. Resume pending outbox delivery only after verifying its bindings. Check the terminal state of each stream and register a new binding if needed. Already committed, unacknowledged events remain replayable. On return the writer can collect surviving file records from the downgrade if continuity is verified. Hook facts never queued during the downgrade cannot be recreated. An interrupted transfer or an unverifiable process or conversation can leave an unread tail even when the committed prefix replays correctly.

On live import only, an omitted epoch is unknown. The worker samples the foreground process and finds a single distinct epoch among open, healthy database bindings matching boot ID, child PID and birth, foreground PID and birth, CLI and reported native session. It resolves this once for the imported pane before polling or reconciling requests. The normal ownership, inode, length, anchor and writer checks still apply. A subsequent handoff preserves the unknown provenance for revalidation. A known zero, a cold restore or a local conversation clear never substitutes a database epoch. A change and return to identical observable state during the downgrade cannot be detected.

If continuity holds, reuse the original instance and reader. The historical test reads replies with sequences 1, 2 and 3 from before, during and after the downgrade, then verifies another handoff and sequence 4. If the imported binding cannot be reconciled or its original file has changed before reattachment, the old stream ends with an incomplete exit and `gap_from_byte`. Read the committed prefix and reconcile the unknown tail before registering the current conversation under a new instance. Replay pages also expose the byte boundary of persisted binding, rotation and truncation faults, including zero if nothing was verified. File records can only be recovered if still present. Generation 1 cannot recreate hook events never queued.

The Linux rollback probe used isolated debug builds of both older revisions and a schema 3 server. It reused the synthetic PTY fixture from `live_handoff_reopens_owned_journal_before_resuming_the_same_turn`.

1. Publish one reply, read it without acknowledging, then hand off to the older executable using the test server's `import_exe`. Check the pane ID and capabilities. Compare the database bytes on the older server across two seconds of polling.
2. Hand back to the compatible executable. Both runs kept the pane, identical database bytes during polling, the original journal and log IDs, reader position 0 and reply 1 with its original text. The transfer states above describe these runs. The same marker may be absent if the first release was unconfirmed.
3. Repeat with no database. The first-round process served generation 1 without creating `agent-events`. A source search of `1cf98a86` also found no reference to that path under `src`.

The historical probes used temporary test fixtures. The first-round test now lives in `tests/live_handoff.rs`. Permanent tests cover refusal with a synthetic schema 4 in DELETE and WAL modes, preservation of an unacknowledged event, and live pane transfer between two servers that both refuse the newer database.

### Process boundaries in durable streams

The live feed measurements above do not authorize an extra durable read after exit. A pinned inode can be shared with a successor that has already finished. On retirement, drain the original process's verified prefix, including any unread complete records. Never extend that boundary from a later file length or a negative writer check. Run `claude_cost_state_after_unregister_is_not_a_gap` with registry removal before a final cost record and require a complete exit. Only a disposable reader may inspect the unverified bytes. If it finds publishable work or cannot complete the parse, require an incomplete exit with the same gap on the event and replay page. This can exclude the original process's final unobserved append too. Without per-record writer identity those two cases cannot be distinguished.

Run `finished_successor_cannot_extend_retired_stream` and `writer_wait_cannot_extend_retired_stream` for both transcript formats. A second process appends and exits before the old poll or while a SQLite write reservation blocks retirement. Check stopped and resumed states with `stopped_agent_is_not_an_exit` and `foreground_return_continues_the_same_stream`. A terminal observation alone cannot prove death. A missing process, reused PID, different boot or zombie can. Resume requires the same process start, native session and file, with terminal session checks for a resumed background job. Repeat across restart and handoff, and submit a permission request immediately after foreground return. Verify that the new epoch survives reopening and earlier replies remain unique.

The Python sender and Rust journal contract runs over a private Unix socket. A write reservation pauses delivery. A request missing its waiting ID returns `invalid_fact` and `rejected`. A version mismatch returns `unsupported_ingest_version` and `unavailable`. The earlier server's `invalid_request` only isolates a fact with a matching response ID and the exact disposition `rejected`. Six runs of twenty groups of three and twenty concurrent hook processes each delivered 460 distinct facts with no duplicates, pending files or quarantines.

### Reader retirement and startup bounds

During cold start `journal_checking` leaves durable capabilities false until a successful open. With no journal directory `journal_not_open` allows the first explicit `agent.events.open` to create the database. An existing directory without its database reports `journal_missing` and requires investigation. Do not recreate the file on retry. Initial creation builds and closes a complete database in a private sibling directory, synchronizes that directory and atomically publishes it with Linux `RENAME_NOREPLACE`. An interrupted initialization can leave an unreferenced `.journal-init-*` sibling but cannot publish a partial schema. Retry the original open. Every successful open synchronizes the parent before authorizing writes, including a retry after a failed parent sync. A previously published empty directory is indistinguishable from loss of a real database and still requires investigation.

The version 2 database migration builds a partial index on unfinished streams and records when readers first block a complete 256-event segment. This one-time index build visits existing rows. Subsequent opens restore at most 32 indexed streams initially and another 32 per poll while `journal.loading` is true. Closed streams leave memory. Replay and acknowledgment address SQLite directly, and an integration retry loads its own binding on demand. Active work and outstanding requests still cost memory. The startup bound applies to initial stream restoration.

The oldest 64 blockers appear in `journal.blocked_readers`. Elapsed time uses persisted Unix milliseconds and can reflect wall-clock changes. Migrated blockers are timed from migration. An offline consumer retains its claim indefinitely. Stop a retired consumer, reconcile downstream state and explicitly remove it with `agent.events.retire_reader` using its exact log, reader, acknowledged position and `confirm=true`. Missing confirmation is an invalid request. False returns `confirmation_required`. Refuse the final reader to preserve an accountable cursor. Reader removal and reclamation based on the remaining minimum acknowledgment commit atomically. A deliberate abort during floor update must retain the reader.

The local socket still trusts clients of the same user. Explicit confirmation prevents accidental retirement and grants no new authority. The server obtains UID and PID from Linux `SO_PEERCRED` at the connection boundary and refuses retirement without peer information. These identify the connecting process. They cannot identify a human or a later user of a passed socket. The client cannot provide these fields. Each successful removal logs the UID, PID, Unix time in milliseconds, log, reader, confirmed position, new floor and number of events reclaimed. The same transaction stores the latest 32 records across the journal, newest first in `journal.recent_retirements`. An audit insert failure rolls back deletion and reclamation. This bounded history does not replace permanent external audit storage.

### Storage growth and reclamation

#### Host estimate across three CLIs

At 2026-12-20 09:32 UTC the seven-day count covered the owner's local Codex rollout files, top-level Claude project transcripts and agy conversation transcripts with activity in the window. Only per-file counts and byte lengths entered the simulator. The estimate assumes all qualifying sessions are managed. No production journal, installed hooks or other users' home directories were measured.

| CLI | Files | Dated rows | Public text candidates / bytes | File events modeled | DB bytes before ack | Occupied bytes after ack | Daily MiB before / occupied after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Codex | 56 | 57,627 | 1,256 / 744,398 | 9,196 | 14,245,888 | 9,494,528 | 1.94 / 1.29 |
| Claude | 27 | 30,818 | 1,497 / 1,588,044 | 1,497 | 6,488,064 | 5,197,824 | 0.88 / 0.71 |
| agy | 281 | 17,433 | 809 / 740,246 | 809 | 3,448,832 | 3,444,736 | 0.47 / 0.47 |
| Total | 364 | 105,878 | 3,562 / 3,072,688 | 11,502 | 24,182,784 | 18,137,088 | 3.29 / 2.47 |

For this estimate, use one fresh database per CLI (77,824 bytes each included above), one log per file and one reader per log. Count by record timestamp. Model Codex text, 7,650 command completions and 290 terminal events. For Claude count main-chain CLI model text ending a turn or preceding a matching tool and represent 4,690 tool blocks in parser history. For agy count completed model planner text. Tool calls for Claude and agy do not become file events. Exclude hook-only facts, synthetic exit events, and ownership and process-start filtering. Use synthetic identifiers, distribute each file's text bytes over its replies, add control rows to match row totals and use a synthetic input for a window starting mid-turn. Parse in pages through the production writer. Keep streams open, read every log to its own head, then acknowledge each head. Subtract SQLite freelist bytes from the final file size for occupied bytes. Daily values divide by seven and by 1,048,576 bytes per MiB.

Run `cargo test --locked --bin herdr synthetic_fleet_storage -- --nocapture` to replay the three count-only fixtures in `tests/fixtures/journal-growth/`. The simulator in `src/app/transcripts/durable/growth.rs` checks the event count for every log and prints the database size, free pages in bytes and occupied bytes. Generated identifier lengths and SQLite page allocation cause small variations. No live session files are needed.

**Plan for 4.95 MiB/day across the three CLIs before acknowledgment.** The independent review supplied a seven-day host estimate for unacknowledged Codex traffic of 3.60 MiB/day and a separate estimate of roughly 1.43 MiB/day remaining across CLIs after acknowledgment (1,500,000 bytes/day divided by 1,048,576). The review did not supply its per-event size model. Treat both as planning inputs. To reproduce the conservative budget use the larger of 3.60 and the simulated Codex rate, then add the simulated Claude and agy rates, giving `3.60 + (6,488,064 + 3,448,832) / 7 / 1,048,576`. For occupied space use the larger simulated 2.47 MiB/day. Do not add occupied space to the pre-acknowledgment total. Occupied pages cannot establish permanent retention. These include partial 256-event segments, indexes, the latest range summaries, open checkpoints and active Claude ID history as well as durable receipts. The 281 agy streams alone freed only 8,192 bytes of pages after acknowledgment. File length need not shrink. Real-time commit cadence, hook events, the number of open streams and actual message shapes can materially change both columns.

#### Codex single-stream fixtures

The following historical Linux sample on 2026-12-20 covered 55 Codex rollout files with replies. The day and week rows each select the busiest **single** file by combined command completions and text messages. Different windows selected different files. The pooled and repeated rows are synthetic single-stream exercises. None of the rows in these two tables is a host total. Only aggregate counts and byte totals enter the fixture. Synthetic identifiers, text, control rows and turn boundaries exercise the production parser, checkpoint and SQLite writer.

| Codex workload | Rows | Turns started / ended | Commands | Text messages / bytes | Events | DB bytes before and after ack | Reusable bytes after ack |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Busiest single Codex file, 24 h | 13,214 | 42 / 41 | 1,519 | 260 / 133,226 | 1,820 | 2,457,600 | 1,671,168 |
| Busiest single Codex file, 7 d | 14,805 | 33 / 33 | 1,885 | 256 / 176,343 | 2,174 | 2,985,984 | 2,011,136 |
| 55 Codex files pooled into one stream | 56,732 | 288 / 287 | 7,548 | 1,237 / 731,606 | 9,072 | 11,935,744 | 8,396,800 |
| 7 repetitions of the busy day | 92,498 | 294 / 287 | 10,633 | 1,820 / 932,582 | 12,740 | 17,035,264 | 12,066,816 |

| Codex workload | Checkpoints | First / mean / peak / last JSON bytes | Total JSON bytes |
| --- | ---: | ---: | ---: |
| Busiest single Codex file, 24 h | 57 | 12,064 / 10,925 / 14,513 / 4,952 | 622,726 |
| Busiest single Codex file, 7 d | 68 | 15,865 / 10,683 / 18,589 / 2,864 | 726,463 |
| 55 Codex files pooled into one stream | 288 | 13,200 / 15,065 / 20,929 / 13,272 | 4,338,978 |
| 7 repetitions of the busy day | 399 | 12,065 / 16,277 / 25,159 / 14,665 | 6,494,890 |

Run `HERDR_MEASURE_GROWTH=1 cargo test --locked --bin herdr -- checkpoint_size_at_observed_codex_volumes --nocapture`. Checkpoint sizes measure serialized state per commit. Physical I/O also includes page writes, indexes and rollback journals. The streams table replaces the previous checkpoint. The seven-day stress case scales the aggregate workload and uses distinct synthetic turns.

The pooled row models three cancellations as terminal events. One shared checkpoint and one partial segment reduce overhead relative to separate streams.

#### Claude checkpoint writes

Claude inputs and assistant blocks can recur after newer input. Forgetting input UUIDs could reopen a previous turn. Forgetting a UUID and block-index pair could admit a duplicate tool proof or attach a replayed reply to another turn. Acknowledgment alone cannot prove that a source identifier will never recur. Database schema 3 preserves both sets in per-log `claude_ids` batches. Only newly observed keys are inserted in the same transaction as the safe checkpoint, events and receipts. The checkpoint stores the two counts. An unresolved tool candidate keeps the prior safe cursor and its prior key history. On restart, duplicate keys or mismatched totals report `journal_invalid`. Version 2 inline history is imported at the first safe checkpoint. Older writers cannot read schema 3. The protocol remains generation 2.

Closing the stream atomically removes the parser history and reader snapshot. Source receipts survive. Memory and cold restoration still scale with unique IDs in an active stream. Current-turn inputs, ready events and a large single batch of classification ranges can still make a checkpoint large. The largest last Claude checkpoint in the host simulation was 209,046 bytes including such batch data.

With secure deletion enabled, seed 5,950 distinct 36-character UUID and block-index pairs, then add one key per commit for 20 commits without new events. Using the same SQLite writer, the final synthetic reader checkpoint fell from 257,095 to 388 JSON bytes. Median bytes passed to write syscalls per commit fell from 791,580 to 33,324 including the incremental ID insert (Linux `/proc/thread-self/io` field `wchar`). This measures application write traffic. The initial import cost and storage-device write amplification are outside the measurement.

Enable `secure_delete=ON` on each writer. The raw database probe no longer finds the synthetic payload after a complete 256-event segment is reclaimed. This protects reclaimed SQLite content within the database file. Filesystem snapshots, old backups and still-live checkpoints can retain data. SQLite reuses free pages without reducing file length. Avoid automatic vacuum on the writer path. For offline compaction use SQLite `VACUUM` only with the database quiescent, exclusive maintenance access, a verified backup and enough temporary space. Active source receipts and slow readers can still grow without a hard limit. Monitor space and reconcile stalled readers. Retiring receipts would require explicit instance retirement and proof that every reader has acknowledged the end, outstanding requests are resolved and no sender can replay a prior ID. This release never expires receipts by age.

### Reproduction

Use isolated synthetic fixtures. These tests need no installed agents or running server.

```sh
cargo nextest run --locked --bin herdr -E 'test(transcripts::durable)'
python3 -m unittest scripts.test_agent_event_sender
cargo nextest run --locked --bin herdr --no-capture journal_cost_with_one_and_fifteen_owned_rollouts
```

- A foreground PTY with a synthetic agy presence lock produces 300 replies, 300 tool starts and a request. Disconnect the waiter and reopen the journal. The withdrawal is event 602. Paging from zero checks consecutive positions, step numbers, text, call IDs and actions. Replaying the open returns withdrawal 602. Repeating acknowledgment 602 after restart leaves no unread events.
- A separate 600-entry fixture compares every source key and entire body. Two readers pin retained payloads at the lesser acknowledgment rounded down to a complete 256-entry segment. After reclamation, receipts still resolve retries. Unknown readers, expired positions and forward jumps fail.
- Seven reopen points bracket two missing reports, candidate capture, first identification, read, acknowledgment and subsequent growth. The original reply appears once, followed by a distinct reply with identical text. A separate abort probe verifies rollback of events, receipts and checkpoint. Polling rereads file growth without a notification.
- A 96-block verified Claude group survives descriptor loss after 32 entries. Exit is event 97 and reports an incomplete drain. A held Codex answer survives the same failure as progress. Unclassified tool text is absent from the database until proven.
- A pair of worker threads exercises the transfer fence, read-only identity check, exclusive writer lock, reopening and replay before and after acknowledgment. Wrong journal IDs fail before and after lock acquisition. A separate two-process integration test transfers a live synthetic Codex pane and its nonempty journal.
- Payload reclamation preserves receipts. Once all readers reach the high-water mark and no unresolved candidate remains, acknowledgment also removes older classification batches and retains the latest summary. An inactive reader can pin unbounded data. Monitor available disk space. Storage errors suspend progress and transient failures retry after two seconds. A deleted source before collection, a lost database or absence of durable sender evidence cannot be reconstructed from the screen.

### Journal cost

Three debug runs with DELETE and EXTRA on synthetic Codex PTYs on one Linux host produced the following wall times. Each idle average covers 40 worker polls with a conflict sweep every eight polls. The first poll includes ownership, parsing one reply per pane, rechecking and a fully synchronized transaction per log. This excludes PTY setup, registration, client callbacks and rendering. These numbers describe worker latency and cannot be converted directly to CPU utilization.

| PTYs | First poll in ms | Mean idle poll in ms |
| --- | --- | --- |
| 1 | 17.74, 17.09, 16.58 | 0.753, 0.747, 0.765 |
| 15 | 154.89, 158.37, 158.89 | 3.276, 3.474, 3.198 |

## Status settlement in the generation 2 journal

Use a disposable named Linux session with isolated configuration and data paths. Clear inherited socket and pane overrides. Start each interactive CLI with a fresh native session in a temporary directory. Register the process with `agent.events.open` as soon as its native ID is known. For agy the first session report arrived after the first input. The process cutoff admitted that input. Read from sequence zero and compare each reply with its visible marker. The prompt gives the prefix and suffix separately. Compare the entire final reference with the reply envelope's source ID, including null array entries. Repeat after any reader disconnect.

The worker samples the effective idle state (including panes displayed as done). A Claude pane that reads working while screen detection sees its input open also counts as idle: after its Stop only background subagents or shells keep its title and screen busy, and their rules are set aside for the input. Such an end reports `background_pending=true`. A second observation must match both the state change sequence and the verified byte boundary. It rechecks ownership and writers on the confirmation pass. A busy sample, a wait, a partial line, a new length or a new writer invalidates the observation. An elapsed interval cannot establish completion. A transfer preserves the parsed evidence and discards the first observation. The accepted end and cleared turn share one checkpoint transaction. Reply keys remain unchanged. End keys contain the native turn ID or opening input ID.

For a final reply Claude requires a main-chain `end_turn` text block followed by a linked `stop_hook_summary` with `preventedContinuation=false`. The observed chain sometimes included a prompt snapshot attachment. Excluded placeholder text yields a null reference. A linked interruption identifies the current assistant message. A tool refusal without a message ID needs the exact tool interruption marker and an active tool. Accept a missing row source but reject a conflicting one. agy uses the official Stop session report with pending work false and its same-session reply at the next hook sequence. The integration emits this pair for `NO_TOOL_CALL` without pending work. Match a digest of the recorded display text, check the step creation time and reject a previously consumed sequence. Only the file supplies reply text. A canceled model step requires confirmed idle and no intervening work.

### Upstream errors without a final reply

Codex supplies the error on the matching `task_complete`. The turn ID links it to `task_started` and the input items. Completed turn IDs are ignored on replay. When present, the completion time and record timestamp must not predate the input at their respective precision. An intermediate request error never ends a turn. An accepted final item takes precedence even when the completion summary is null.

A Claude synthetic API error supplies its own stop evidence. Neither `stop_hook_summary` nor `turn_duration` is required. The error and any retry must have a valid timestamp at or after the turn started and a UUID the reader has not processed. Prompt attachments and compaction can change the parent chain. A linked interruption takes precedence in either order.

A live retry with a closed prompt blocks settlement. Since a busy title can also accompany an open prompt, the journal requires at least two seconds of continuous idle at the same verified file end before publishing a Claude error on idle. A new input closes the failed turn immediately. Newer model output, tool activity or a retry before settlement clears the error. If the model resumes after the journal has committed the error, its next new output starts a continuation linked to the failed turn. The checkpoint retains the error time to exclude older records.

For an agy model error or system error message, the v6 Unix hook sends the last step index as `error_step` in `pane.report_agent_session` on an ERROR Stop. The reader checks the session, step and Stop sequence. The error step must follow the start of the turn and previously observed steps. A background continuation starts at its own first planner step and creation time. A checkpoint without a previous step accepts the first numbered step after upgrade. Later records use that step for comparison. When present, the error time must not predate the start or a later answer. Earlier hooks, background signals and ordinary reply digests cannot confirm errors. An unconfirmed boundary, cancellation or isolated record supplies no error. The ordinary verified-tail and idle checks still apply.

The generation 2 journal saves the bounded, redacted error with the candidate and with the committed end. Reopening a reader preserves the candidate while requiring fresh idle observations. The first upgraded reader uses the old checkpoint's verified file length as the boundary for new turn rules. The checkpoint retains this boundary even when an unresolved tool requires a rewind to an earlier reader snapshot. A turn started before the boundary or restored open from an old snapshot keeps the old rules until it ends. Receipts still require exact digest agreement. The optional JSON field changes neither the SQLite schema nor the binary client protocol. Tests in `src/app/transcripts/durable/turn_errors.rs` use synthetic records and a temporary journal. Run `scripts/test-turn-error-upgrade.sh` with Git history available to write actual journals with the pre-change binary, open them with the current reader, append records and reopen again.

The reader limits each diagnostic to 500 Unicode characters before scanning it. It masks home directory usernames and hides credential header values through the end of the line. For a URL, it retains only the scheme, host and optional port. It removes user information and replaces the suffix through the next whitespace with an ellipsis. An invalid host or an authority cut short by the limit is masked completely. Treat diagnostics as private even after masking.

### Interactive comparison

Claude Code 2.1.352 and agy 1.6.1 each produced four distinct turns. Both streams had the following identical sequence numbers. Each marker occurred once in terminal output and once in the log. Every reply had phase `progress`. Each end had evidence `status_idle`. The final column names the event whose complete source ID matched the reference.

| Round | Visible markers in order | Reply sequences | End sequence | Reason | Final reply sequence |
| --- | --- | --- | --- | --- | --- |
| Text only | LABFIRST | 1 | 2 | completed | 1 |
| Shell sleep for 18 seconds | LABWAIT, LABDONE | 3, 4 | 5 | completed | 4 |
| Escape during a verified sleep process | LABHALT | 6 | 7 | cancelled | null |
| Next input | LABNEXT | 8 | 9 | completed | 8 |

Both readers returned 3 while the command was running. agy also recorded a running tool, a thinking step and a system notification before the answer. The canceled tool produced a GENERIC CANCELED step. Pane closure and CLI `/exit` are separate cases. After process loss the worker drains only the prefix verified during live ownership before checking a changed live binding. Expect exactly one `exited` after the verified replies, even on repeated polls. Its `turn_id` and `inputs` identify any unresolved Claude or agy turn, including joined inputs. A previously settled input cannot terminate again at exit. The disposable servers were closed. No installed configuration, live handoff or deployment was involved.

### Background work and interrupted input

Use a private Claude home and configuration directory. Disable automatic settings sources and load an explicit settings file containing only the test hooks and permission rules. Never invoke the owner's reporting hooks. The following disposable runs used Claude Code 2.1.352 and agy 1.6.1. Numbers identify journal entries within each stream. Each recorded input occurred in exactly one end. The continuation had no input.

| CLI and observation | Journal result | Final reply |
| --- | --- | --- |
| Claude background sleep, one shell still running | 1 LABSTARTED, 2 completed with `background_pending=true` | 1 |
| Claude task notification | 3 started, 4 LABBGDONE, 5 completed. Both boundaries referenced the turn at 2 | 4 |
| Claude Escape before output, twice | 6 and 7 unconfirmed at the next typed boundaries | null |
| Claude Escape during streaming | 8 cancelled. The aborted fragment remained excluded | null |
| Claude permission denied | 9 cancelled without an interrupted message ID | null |
| Claude input delivered as a tool-time attachment | 10 LABQUEUETWO, 11 completed. No separate queued user row | 10 |
| Claude queued user row 23 ms after Stop | 12 ending LABONEEND, 13 completed, 14 LABSECOND, 15 completed | 12 and 14 respectively |
| agy Escape with only USER_INPUT | 1 unconfirmed at the next input | null |
| agy background command, pane remained working | 2 LABAGYSTART, 3 LABAGYDONE, 4 completed | 3 |
| agy long answer | 5 marked truncated, 4120 stored bytes, 6 completed | 5 |

A verified input boundary (`next_input`) or irreversible isolation (`isolated`) can close an unresolved turn without waiting for another idle sample. Without either proof or a boundary, a lone input remains open. Isolation yields `unconfirmed`. A queued Claude input preceding completion joins the active work. New model work invalidates the open candidate. A Claude system prompt after a confirmed Stop or cancellation first closes the open turn with `next_input`, keeping its outstanding task IDs as background evidence; before either it invalidates the open candidate. After settlement, a system prompt or resumed agy planner response starts a separate turn with `inputs=[]` and `continues_turn_id`. Claude task IDs identify the launching turn across intervening input. Without a task match the reference uses the preceding settled turn.

Background evidence includes Claude background tool calls, Monitor, scheduled wakeups and outstanding task IDs. It signals possible continuation and does not delay idle confirmation. A working Claude with an open input is background evidence as well. For agy a normal Stop reporting background work has no reply pair. Require a fresh report after the tool-free candidate and an idle screen even when the background indicator masks idle. Otherwise verify the paired reply digest, reconstructing the marked native truncation from the two retained edges and omitted byte count. Ignore a trailing SYSTEM_MESSAGE. The handoff manifest preserves session-scoped evidence without reply bodies.

Run `cargo nextest run --locked --bin herdr -E 'test(transcript) | test(agy_status_requires_the_official_stop_pair_for_this_session)'` for focused coverage. The PTY handoff test uses a private presence lock, a real journal transfer marker and a replacement writer without a live service. See the status section of the [mutation audit](transcript-guard-audit.md) for individual checks.

## Takeover of a running turn

A takeover used to exclude the turn that was running until its end. The stream began at a byte offset without the records before it. It knew neither the turn, its inputs, its unfinished tool calls nor its background tasks, so it could not attribute a later reply. The stream now reads those records once for this state and publishes none of them. One sample reads at most 16 MiB of them. The checkpoint keeps the original boundary until the last one is read, so a restart begins again.

| At the takeover | Published |
| --- | --- |
| A turn is running | Its later replies, tool events and end under its own `turn_id`. The event that starts it in a process stream (`turn.started` if requested, always for a continuation) comes first with its original offset and time |
| Only background work is left (Claude, agy) | Nothing of the finished turn. The later report as a continuation, with `continues_turn_id` naming that turn |
| Idle | Nothing until the next turn. If Claude or agy goes on by itself, a continuation as above |

The pane tells whether a Claude or agy turn is over. An open Claude prompt beside background work also needs the linked Stop or a cancellation in the transcript, as in a settlement. Codex records the end of its turns. For agy the transcript does not show where a turn stopped with background work, so a takeover during a later report attributes the rest of the report to the original turn.

A Stop or a cancellation in the transcript ends the turn even if the pane still reads working. Nothing of that turn is published then.

An end whose last reply was written before the takeover has `final=null`. A record that was incomplete at the boundary is published once it is complete.

### The prompt after a takeover

Only the pane opens the prompt. The stream reports `waiting_for_idle`, and `agent.prompt` returns `agent_busy`, until the pane has read idle in two samples in a row with the same state change, file length and parsed length. The end of the turn in the transcript, a Codex `task_complete`, the start of a continuation, or a prompt that the owner types in the terminal do not open it. The first implementation derived the guard from the parser state, so each of these opened it early. The guard is now a state of its own: `waiting`, `idle` after the two samples, and `over` once a turn has begun after that. It is stored with the boundary, survives a restart and a handoff, and passes to the stream that replaces this one in the same conversation.

Nothing but the pane is needed either. The reason for a pause does not matter if its `recovery` is `next_turn`. An unknown record in the running turn or in a later one used to keep a taken over agent closed until the owner typed in the terminal. The same holds for a last line that nobody finishes, for an agent that returned to the foreground without a new session report, and for a session that is reported only with the next prompt. A temporary failure does not count as a sample. A failed stream keeps its `new_binding` reason and refuses prompts until the pane has read idle twice, then refuses none.

In the `idle` state a stream reports `paused=null` whatever its last turn contained, and closes the prompt again while the pane works. In the `over` state it is like a stream from the process start: a later `next_turn` pause is visible and does not close the prompt. Events arrive while the prompt is closed, and permission requests are recorded.

### Older records

The older records are read in one scan per sample without a loop of its own. A scan goes past every record that it cannot use, including one of 16 MiB or more, and gives up the turn that contains it. The errors that remain are those of the file (`read_failed`, `file_truncated`) and of a rollout whose first line does not identify the thread. None of them is passed over: they end the sample. The earlier version treated `file_truncated` as an unusable record. A transcript that was cut while its older records were read, with the process gone, then kept the worker thread, which serves all streams, in an endless loop.

While a stream that no longer guards the prompt reads older records, it reports `not_sampled`.

### Streams that replace a takeover

The boundary is stored next to the log in `stream_takeovers`: session, length, a digest of up to 4 KiB before that length, and the guard. A replacement by the same reader for the same process begins there. It takes the boundary over when its registration is loaded, so a server that stops after the registration does not lose it. Other readers still receive the whole process.

The boundary counts only while the digest matches. A copy of the transcript with the same bytes qualifies. After any other change the older records can stand anywhere, for example behind the old length in the same inode. A replacement that has not sampled the file yet then takes over once more at the current end, with the pane as it is now, and stores that boundary. It can miss replies written before it was opened. A stream that has sampled the file reports `source_changed` or `file_truncated`, as after any such change, and is replaced.

A replacement whose older records cannot be read never falls back to the start of the file. Its first checkpoint skips them, as the one of a takeover does. A rollout whose first line is rejected pauses there. If a later version accepts the line, the stream continues behind the takeover.

In another conversation of the process the boundary does not apply. The stream skips turns that began up to the second of the takeover, and does not guard the prompt: the running turn is not part of that conversation, and its transcript may exist only after the next prompt.

An idle agent has nothing to wait for but the pane. A replacement therefore reports `paused=null` instead of `waiting_for_clean_turn` and records permission requests of background work. If the agent exits then, the exit is complete.

If a replaced log already published the start of a continuation, the end in the new log carries no `continues_turn_id`.

If the transcript is replaced while its older records are read, the stream first reads the old file to its end. Any stream then reports `source_changed`, even if the last turn in the old file contained an unknown record. A stream from the process start used to keep that pause and wait for a next turn, which only the new file could bring. Its prompt was open, and every later reply was missing until the server restarted.

### Other versions

Older servers ignore the table and the added checkpoint fields. After a rollback, a turn that is being followed continues without the prompt guard, and a stream whose older records were not read yet excludes the turn as it used to. An older server can publish a Codex reply that was written just before the takeover once its `task_complete` arrives.

A takeover opened by an older server keeps excluding the turn that ran then. After an upgrade its boundary and digest are recorded for the streams that replace it, and its prompt follows the rules above. Whether the agent was idle is not known for it, so a replacement treats a Claude or agy turn as over and publishes the rest of it as a continuation.

The `takeover_tests` run each case through the journal API with the real ownership checks, for every CLI that it applies to.

## Registration before the first prompt

Open a fresh process before sending any input. Omit `session_id` only for a new conversation. Explicit resume arguments and takeover require a session. A retry must use the original instance and process. Verify the same log ID, child, foreground group, boot, process birth ticks and conversation epoch after reopening. With the session still unknown, the log holds the boundary and no transcript body. The first official session report completes the stored binding with a conditional update. It cannot advance a cursor. Reading still requires matching writer ownership. The first scan starts at byte zero so it includes a turn already finished when the report arrived.

The Linux check relies on append-only native logs, a consistent host clock and filesystem birth times for files discovered later. Unavailable birth evidence prevents publication. An already identified session may have a pinned startup prefix of at most 512 KiB containing only complete metadata records. Recheck its device, inode, length and digest. A pre-existing transcript with conversation data or historical input copied into a new file must pause with `history_conflict` and a gap. Recheck after reopening the database. Native start records have second precision. The file boundary protects that overlapping second. This assumes trustworthy native records and cannot authenticate rewritten or fabricated history.

### Waiting, timing and control

Use one socket per request. Register before checking the reader position. A commit advancing the high-water mark signals all readers of that log after the journal sync. Each socket obtains a new page through the normal cursor checks. A notification carries no event data. A permanent gap also wakes readers. A rollback or duplicate receipt must produce no event. With 17 idle sockets, disconnect one, verify prompt cleanup, commit and check all 16 remaining responses. Cancel during dispatch as well as during the wait. The socket checks for closure and shutdown at intervals of up to 20 ms. The 25 s limit covers the wait for changes. Ordinary dispatch and transport time can add latency.

Store source time, observation time and the writer's transaction timestamp in `event_times` alongside each new event. The last value is sampled while recording the event, before SQLite commit and directory sync. It does not measure sync completion. Missing values read as null. Preserve the first accepted values on retry and reclaim them with the payload. Duplicate comparison excludes all three. Replay uses sequence numbers. Never infer a missing event or completion from elapsed time.

Submit through local `agent.control` using the pane's terminal ID. This ID exists before the CLI reports a session and follows the terminal across pane moves. The application checks it after draining pending changes, before executing the original handler in the same turn. Test a mismatched terminal with a live hook waiter and a channel collecting input. No bytes, answers, closes or changes in remote answer ownership are permitted. A terminal can run a different foreground program without changing its ID. Managed callers should allocate a new terminal for each process. A separate method ensures older servers reject unsupported guarded operations. Never retry a rejected guard as an unconditional operation.

### Readiness

Start with a negative check immediately after worker startup, including after handoff. Each CLI needs a completed turn committed by this worker and read back through `agent.events` on that active stream. Replaying a prior worker's history alone cannot qualify. Run a controlled verification turn before enabling dispatch. Evidence lasts for the worker lifetime. Require generation 2, an available journal and worker, complete restoration, a healthy transfer, no CLI failures and no paused durable stream of that kind. Check `integrations[cli].ready` separately. Global `ready` requires all three. These flags cover settlement and journal readback. They cannot certify a downstream consumer, hook outbox or a future CLI version.

### Interactive results

On a disposable Linux server, submit a synthetic concatenation prompt through the terminal guard, wait with `wait_ms=25000`, then replay from zero. For each CLI the log held exactly one reply at sequence 1 and one completed end at sequence 2. Its final reference matched the reply's source ID. An incorrect terminal ID returned `instance_mismatch` and left each pane open. All three readiness flags and the global flag became true.

| CLI | First session visible in pane state | File observation to waiting reader |
| --- | --- | ---: |
| Claude Code 2.1.352 | Before first input, during startup | 398 ms |
| Codex 0.177.4 | After first submission, about 0.61 s from the prompt call | 1119 ms |
| agy 1.6.1 | After first submission, about 3.25 s from the prompt call | 48 ms |

These are individual samples. Poll for the first complete matching native line at roughly 10 ms intervals, then subtract its observation time from receipt time on the same host. Codex uses the completed item. The estimates include transcript polling and settlement delays. They exclude model generation time and may understate latency by the file sampling interval. agy returned an empty page after the first 25 seconds. Continuing at the same cursor delivered the first reply.

A second disposable server ran the final build alongside the full test suite. Five extra waiting sockets per CLI used the same reader as the timed call. All 15 received committed pages. Three capability samples while the sockets waited each took about 1 ms. The first-turn measurements below include concurrent host load. The second turn used only the three timed sockets. These samples do not isolate the cost of fan-out.

| CLI | First reply with 15 additional waits | Second reply with no additional waits |
| --- | ---: | ---: |
| Claude | 2332 ms | 990 ms |
| Codex | 3894 ms | 1513 ms |
| agy | 4249 ms | 104 ms |

In this run Codex and agy first showed session IDs about 1.92 s and 8.50 s after the prompt call respectively. Both turns replayed exactly once on all three logs with matching final references. Guarded enable and disable succeeded for all three panes. Both disposable sessions were closed after the panes exited.
