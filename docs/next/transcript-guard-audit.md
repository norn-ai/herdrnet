# Transcript privacy and ownership mutation audit

The original Linux audit covered 342 single changes. Follow-up experiments are listed separately below. Each row names one change and one test that failed with that change. All listed tests passed on the unchanged implementation. Multiple changes probe some of the same checks, so this is a count of experiments.

Run the baseline with inherited HERDR_* variables unset.

```sh
cargo nextest run --locked --bin herdr -E 'test(transcript) | test(agent_replies_clear_when_the_session_changes)'
```

For each row, remove the indicated predicate or bypass only its rejection path in an isolated copy. Run the named test with `cargo nextest run --locked --bin herdr TEST_NAME` and restore the predicate before the next run. For a projection, substitute the indicated field or include the raw record. Require an assertion failure. Compilation errors and timeouts do not count.

The audit compiled the Linux and parser variants separately using the production modules and their focused tests. The application variants used copies of the affected functions in a separate test binary, selecting one changed body per process. The final suite ran against the normal checkout. An initial malformed JSON substitution produced the same invalid-record error via the object check. M17 instead skipped the invalid line to exercise the actual failure boundary.

For A67–A70 the guard is the absence of a forwarding rule. Add one forbidden rule per run. For A78 replace the pinned handle with a fresh open of the fixture pathname, which now names a different file. A80–A84 substitute sensitive fields or remove required diagnostics in the real tracing calls. A tracing subscriber checks every emitted field and value.

The ownership fixtures use a real foreground PTY, real descriptors and Linux locks. A supplied expected UID avoids requiring a privileged ownership change. Controlled observations simulate PID reuse and foreground replacement between checks. The conflict tests use concurrent Linux processes and synthetic Claude registrations. They cover other writers visible at the time of inspection. They cannot prove absence of an unobservable writer or one active only between conflict samples.

A skipped internal block must leave the reader usable. The tests check pause reasons as well as event contents. C24–C26 distinguish an intentional skip from a parser error. C41 additionally tests accidental publication. C06 and C07 use a well-formed interruption between pending text and matching tool evidence.

## Application binding, publication, cached history and readiness

| Case | Check removed or change made | Failing test |
| --- | --- | --- |
| A01 | Native ID reference required | `transcript_binding_requires_official_id_matching_supported_pane` |
| A02 | Official integration source | `transcript_binding_requires_official_id_matching_supported_pane` |
| A03 | Pane label matches integration | `transcript_binding_requires_official_id_matching_supported_pane` |
| A04 | Supported CLI kind | `transcript_binding_requires_official_id_matching_supported_pane` |
| A05 | Process ID changes invalidate the scan | `transcript_scan_rechecks_process_and_file_before_consuming_any_bytes` |
| A06 | Process start ticks change invalidates the scan | `transcript_scan_rechecks_process_and_file_before_consuming_any_bytes` |
| A07 | Stable file identity within one process | `transcript_scan_rechecks_process_and_file_before_consuming_any_bytes` |
| A08 | Recheck binding on API read | `read_checks_the_current_binding_before_the_next_scan` |
| A09 | Only registered terminals enter polling | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A10 | Recheck binding before accepting pending work | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A11 | Revoke registration | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A12 | Revoke live stream | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A13 | Revoke retiring stream | `transcript_revocation_discards_retiring_streams_and_previous_generations` |
| A14 | Revoke cached closed stream | `transcript_revocation_discards_retiring_streams_and_previous_generations` |
| A15 | Match exact closed generation | `transcript_revocation_discards_retiring_streams_and_previous_generations` |
| A16 | Retire a replaced process before creating the next feed | `foreground_replacement_retires_before_rebinding_the_same_session` |
| A17 | Allocate a fresh generation in the feed constructor | `foreground_replacement_retires_before_rebinding_the_same_session` |
| A18 | First reply integration source | `transcript_reply_requires_both_source_and_native_id` |
| A19 | First reply session ID | `transcript_reply_requires_both_source_and_native_id` |
| A20 | Hook evidence session | `transcript_hook_evidence_excludes_synthetic_starts_and_unrelated_ids` |
| A21 | Hook evidence call ID | `transcript_hook_evidence_excludes_synthetic_starts_and_unrelated_ids` |
| A22 | Require generation with a sequence | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A23 | Reject a mismatched generation | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A24 | Check current child process on retirement | `exit_drains_pinned_file_after_in_flight_scan_before_reporting_exit` |
| A25 | Require owner information for a retained first reply | `transcript_reply_requires_both_source_and_native_id` |
| A26 | Verify writers during live reads | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A27 | Remember contested ownership | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A28 | Discard unverified staged events on conflict | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A29 | Refuse an unresolved conflict without a verified prefix | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A30 | Refuse exit reads after process replacement | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A31 | Repeat the writer check at exit | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A32 | Report exit even without a reader | `failed_worker_still_reports_exit_once` |
| A33 | Set the recovery boundary on the first clean snapshot | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A34 | Clear conflict status after setting that boundary | `writer_conflict_blocks_live_and_exit_reads_and_clears_staged_events` |
| A35 | Suppress expiration of a continuous metadata wait | `retry_errors_are_immediate_and_do_not_renew_metadata_grace` |
| A36 | Remove the initial waiting grace period | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A37 | Delay timeout beyond the 10,000 ms boundary | `metadata_deadline_is_shared_and_visible_without_another_worker_result` |
| A38 | Ignore repeated checking and metadata wait cycles | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A39 | Stop counting transitions between the two wait states | `retry_errors_are_immediate_and_do_not_renew_metadata_grace` |
| A40 | Keep the old deadline after successful recovery | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A41 | Keep the old loop count after successful recovery | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A42 | Restart grace on every state change | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A43 | Omit elapsed milliseconds from readiness failures | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A44 | Replace the state change count with zero | `retry_errors_are_immediate_and_do_not_renew_metadata_grace` |
| A45 | Confuse a stuck check with missing metadata | `metadata_deadline_is_shared_and_visible_without_another_worker_result` |
| A46 | Filter both waiting states out of capability failures | `metadata_deadline_is_shared_and_visible_without_another_worker_result` |
| A47 | Report the metadata wait as an immediate error | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A48 | Report the initial check as an immediate error | `metadata_loop_counts_only_changes_and_resets_after_success` |
| A49 | Omit the affected generation from the failure | `metadata_deadline_is_shared_and_visible_without_another_worker_result` |
| A50 | Omit the current wait state from the failure | `metadata_deadline_is_shared_and_visible_without_another_worker_result` |
| A51 | Report an idle stream as a failure | `idle_stream_is_visible_without_a_failure_and_starts_grace_on_first_record` |
| A52 | Include idle time in the metadata deadline | `idle_stream_is_visible_without_a_failure_and_starts_grace_on_first_record` |
| A53 | Hide disappearance of a previously bound transcript | `idle_stream_is_visible_without_a_failure_and_starts_grace_on_first_record` |
| A54 | Report a missing first file as a lost source | `idle_stream_is_visible_without_a_failure_and_starts_grace_on_first_record` |
| A55 | Remove the reader readiness classification from the poll | `empty_file_then_unverified_record_then_valid_input_keeps_one_reader` |
| A56 | Relabel failed ownership as a missing source | `idle_stream_is_visible_without_a_failure_and_starts_grace_on_first_record` |
| A57 | Start a new conflict round every tick | `conflict_rounds_share_deadline_and_rollout_names_only` |
| A58 | Never renew the conflict round | `conflict_rounds_share_deadline_and_rollout_names_only` |
| A59 | Defer agy despite its exclusive lock | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A60 | Read again in the same round | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A61 | Forget the last checked round | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A62 | Reuse a previous round after ownership loss | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A63 | Release a held final on an ownership-only tick | `ownership_only_tick_keeps_final_staged` |
| A64 | Omit the deferred publication marker | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A65 | Skip all subsequent rounds after the first check | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A66 | Reuse the old round after a different inode appeared | `only_fresh_conflict_checks_admit_reads_but_identity_is_always_checked` |
| A67 | Forward agent.events.read by target | `transcript_event_methods_never_leave_the_local_server` |
| A68 | Forward agent.events.register by target | `transcript_event_methods_never_leave_the_local_server` |
| A69 | Forward agent.events.unregister by terminal ID | `transcript_event_methods_never_leave_the_local_server` |
| A70 | Route agent.events.info to the network | `transcript_event_methods_never_leave_the_local_server` |
| A71 | Preserve replies when a prior session identity exists | `agent_replies_clear_when_the_session_changes` |
| A72 | Permit first-session retention on agent acquisition alone | `transcript_first_session_exception_requires_a_new_identity_and_no_departure` |
| A73 | Permit first-session retention when the agent leaves | `transcript_first_session_exception_requires_a_new_identity_and_no_departure` |
| A74 | Clear matching early replies on first recognition | `transcript_first_session_keeps_matching_first_reply_only` |
| A75 | Remove session conflict check from hook admission | `transcript_conflicting_reply_never_consumes_the_hook_sequence` |
| A76 | Ignore a mismatch with the current native session ID | `transcript_conflicting_reply_never_consumes_the_hook_sequence` |
| A77 | Omit the conversation epoch from binding identity | `registration_rebuild_and_revocation_fence_old_cursors_and_workers` |
| A78 | Reopen the old pathname during exit instead of using the pinned descriptor | `exit_uses_the_pinned_inode_and_releases_held_final_even_on_error` |
| A79 | Block a verified final and exit behind a failed drain | `exit_uses_the_pinned_inode_and_releases_held_final_even_on_error` |
| A80 | Log the reader event queue as the isolation reason | `transcript_tracing_exposes_only_fixed_diagnostics` |
| A81 | Include the session ID on pause | `transcript_tracing_exposes_only_fixed_diagnostics` |
| A82 | Replace the previous reason with the session ID on resume | `transcript_tracing_exposes_only_fixed_diagnostics` |
| A83 | Add the session ID to the idle event | `transcript_tracing_exposes_only_fixed_diagnostics` |
| A84 | Remove the isolation byte offset | `transcript_tracing_exposes_only_fixed_diagnostics` |
| A85 | Leave the epoch unchanged when clearing a conversation | `read_checks_the_current_binding_before_the_next_scan` |
| A86 | Bypass the current agent check when recording a reply | `transcript_conflicting_reply_never_consumes_the_hook_sequence` |
| A87 | Bypass the fresh post-read writer check | `new_writer_after_index_cannot_reach_cache_or_advance_the_safe_limit` |
| A88 | Retain a disputed parser and its tentative events | `new_writer_after_index_cannot_reach_cache_or_advance_the_safe_limit` |
| A89 | Forget a post-read conflict before retirement | `new_writer_after_index_cannot_reach_cache_or_advance_the_safe_limit` |
| A90 | Omit the verified live boundary | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A91 | Advance the verified limit on a rejected batch | `new_writer_after_index_cannot_reach_cache_or_advance_the_safe_limit` |
| A92 | Drain the full current length despite contention | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A93 | Use only the original exit index after reading new bytes | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A94 | Omit the concurrent writer diagnostic | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A95 | Omit the excluded tail flag | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A96 | Omit the trusted byte limit | `exit_conflict_keeps_verified_final_and_excludes_later_tail` |
| A97 | Erase already verified events on a later conflict | `conflict_after_held_publication_preserves_verified_events_at_exit` |
| A98 | Reject the verified prefix on a previously observed conflict | `conflict_after_held_publication_preserves_verified_events_at_exit` |
| A99 | Drop the successfully rechecked exit batch | `exit_drains_pinned_file_after_in_flight_scan_before_reporting_exit` |

## Linux process and file ownership

| Case | Check removed or change made | Failing test |
| --- | --- | --- |
| L01 | Nonempty session ID | `verified_file_requires_stable_process_and_session` |
| L02 | Restrict session path characters | `verified_file_requires_stable_process_and_session` |
| L03 | Recheck start ticks after open | `verified_file_requires_stable_process_and_session` |
| L04 | Recheck foreground PID after open | `verified_file_requires_stable_process_and_session` |
| L05 | Remove the entire second observation | `verified_file_requires_stable_process_and_session` |
| L06 | Claude registry PID | `claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files` |
| L07 | Claude registry start ticks | `claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files` |
| L08 | Claude registry session ID | `claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files` |
| L09 | Claude CLI entry point | `claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files` |
| L10 | Claude interactive session kind | `claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files` |
| L11 | Claude absolute working directory | `claude_registry_rejects_reused_pids_wrong_sessions_and_replaced_files` |
| L12 | Canonical path including parents | `regular_file_rejects_each_alias_and_wrong_uid` |
| L13 | No final symlink on open | `regular_file_rejects_each_alias_and_wrong_uid` |
| L14 | Regular file, tested with a FIFO | `regular_file_rejects_each_alias_and_wrong_uid` |
| L15 | Single hard link | `regular_file_rejects_each_alias_and_wrong_uid` |
| L16 | Expected user ID | `regular_file_rejects_each_alias_and_wrong_uid` |
| L17 | Check agy interactive launch at the call site | `agy_path_checks_real_process_descriptor_and_lock` |
| L18 | Match the exact agy session lock path | `agy_path_checks_real_process_descriptor_and_lock` |
| L19 | Writable lock descriptor | `agy_path_checks_real_process_descriptor_and_lock` |
| L20 | Lock owner PID | `lock_requires_writable_exclusive_whole_file_and_exact_owner` |
| L21 | Lock record prefix | `lock_requires_writable_exclusive_whole_file_and_exact_owner` |
| L22 | FLOCK mechanism | `lock_requires_writable_exclusive_whole_file_and_exact_owner` |
| L23 | Advisory lock | `lock_requires_writable_exclusive_whole_file_and_exact_owner` |
| L24 | Exclusive write lock | `agy_path_checks_real_process_descriptor_and_lock` |
| L25 | Start at byte zero | `lock_requires_writable_exclusive_whole_file_and_exact_owner` |
| L26 | Range covers EOF | `lock_requires_writable_exclusive_whole_file_and_exact_owner` |
| L27 | Remove the complete lock predicate at the call site | `agy_path_checks_real_process_descriptor_and_lock` |
| L28 | Reject noninteractive -p | `agy_mode_must_be_a_verified_interactive_launch` |
| L29 | Reject --print | `agy_mode_must_be_a_verified_interactive_launch` |
| L30 | Reject --prompt | `agy_mode_must_be_a_verified_interactive_launch` |
| L31 | Nonempty argv[0] | `agy_mode_must_be_a_verified_interactive_launch` |
| L32 | Codex session directory and filename | `owned_transcript_reads_foreground_writer` |
| L33 | Codex writable descriptor | `writable_file_only_and_never_follow_a_replaced_path` |
| L34 | Codex regular target | `descriptor_must_still_match_a_canonical_regular_file` |
| L35 | Codex canonical target | `descriptor_must_still_match_a_canonical_regular_file` |
| L36 | Device number | `codex_file_identity_and_path_are_independent` |
| L37 | Inode number | `codex_file_identity_and_path_are_independent` |
| L38 | Remove the complete descriptor identity comparison | `descriptor_must_still_match_a_canonical_regular_file` |
| L39 | Codex rollout prefix | `codex_file_identity_and_path_are_independent` |
| L40 | Codex exact native ID and suffix | `codex_file_identity_and_path_are_independent` |
| L41 | NUL-terminated agy argv | `agy_mode_must_be_a_verified_interactive_launch` |
| L42 | Reject web server mode --hub | `agy_mode_must_be_a_verified_interactive_launch` |
| L43 | Substitute the current process for foreground lookup | `owned_transcript_reads_foreground_writer` |
| L44 | Bypass Claude concurrent writer check | `claude_conflict_needs_another_live_registration_for_same_session` |
| L45 | Match registry PID to filename | `claude_conflict_needs_another_live_registration_for_same_session` |
| L46 | Match concurrent Claude session ID | `claude_conflict_needs_another_live_registration_for_same_session` |
| L47 | Validate start ticks in concurrent registry | `claude_conflict_needs_another_live_registration_for_same_session` |
| L48 | Keep a claimant with the same PID and different start ticks | `claude_conflict_needs_another_live_registration_for_same_session` |
| L49 | Bypass Codex concurrent writer check | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L50 | Exclude only the same Codex process instance | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L51 | Ignore writable descriptors | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L52 | Treat read-only descriptors as writers | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L53 | Drop inode identity from the conflict lookup | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L54 | Drop device identity from the conflict lookup | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L55 | Accept a detected conflict | `claude_conflict_needs_another_live_registration_for_same_session` |
| L56 | Accept unavailable writer evidence | `claude_conflict_needs_another_live_registration_for_same_session` |
| L57 | Omit regular files from the descriptor index | `codex_conflict_uses_writable_inode_even_through_an_alias` |
| L58 | Keep a claimant with the same start ticks and different PID | `claude_conflict_needs_another_live_registration_for_same_session` |
| L59 | Check only the first claimant for a shared session | `claude_snapshot_is_shared_across_workers_and_refreshed_next_poll` |
| L60 | Rebuild the Claude registration index on every lookup | `claude_snapshot_is_shared_across_workers_and_refreshed_next_poll` |
| L61 | Match the opened Codex transcript to the foreground fdinfo inode | `descriptor_must_still_match_a_canonical_regular_file` |
| L62 | Match the competing writable fdinfo inode to the rollout | `codex_reused_descriptor_must_match_flags_inode_and_current_file` |
| L63 | Recheck device and inode after reading competing fdinfo | `codex_reused_descriptor_must_match_flags_inode_and_current_file` |
| L64 | Recognize a descriptor inherited before exec | `codex_fork_exemption_is_used_by_writer_check` |
| L65 | Require PF_FORKNOEXEC for the child exemption | `codex_fork_window_ends_at_exec_even_for_the_same_child_and_slot` |
| L66 | Require the actual parent PID to match the owner | `codex_fork_requires_actual_parent` |
| L67 | Recheck the parent start ticks | `codex_fork_requires_same_parent_start` |
| L68 | Require the matching slot to belong to the owner | `codex_fork_requires_parent_slot` |
| L69 | Require matching descriptor numbers on the indexed inode | `codex_fork_requires_same_descriptor_number` |
| L70 | Reopen a competing Claude registration after indexing | `claude_switch_releases_old_session_even_with_an_existing_snapshot` |
| L71 | Compare the refreshed session ID after a TUI switch | `claude_switch_releases_old_session_even_with_an_existing_snapshot` |
| L72 | Replace the complete competing descriptor check with write access alone | `codex_reused_descriptor_must_match_flags_inode_and_current_file` |
| L73 | Treat every path lookup error as an absent file | `missing_transcripts_are_distinct_from_unverified_sources` |
| L74 | Follow dangling links when checking for a missing file | `missing_transcripts_are_distinct_from_unverified_sources` |
| L75 | Hide an existing Codex rollout without a verified writer | `missing_rollout_never_authorizes_or_hides_an_existing_unowned_file` |
| L76 | Reject an absent Codex rollout as an ownership failure | `missing_rollout_never_authorizes_or_hides_an_existing_unowned_file` |
| L77 | Ignore symlinked rollout directories during absence checks | `missing_rollout_never_authorizes_or_hides_an_existing_unowned_file` |
| L78 | Treat unrelated filenames as rollout candidates | `missing_rollout_never_authorizes_or_hides_an_existing_unowned_file` |
| L79 | Use any rollout as evidence for this session | `missing_rollout_never_authorizes_or_hides_an_existing_unowned_file` |
| L80 | Rebuild the absence index for every pane in the same poll | `missing_rollout_never_authorizes_or_hides_an_existing_unowned_file` |
| L81 | Reject --remote-agent | `agy_mode_must_be_a_verified_interactive_launch` |
| L82 | Reject acp protocol sessions | `agy_mode_must_be_a_verified_interactive_launch` |
| L83 | Reject the multi-conversation agentview | `agy_mode_must_be_a_verified_interactive_launch` |
| L84 | Recognize noninteractive modes with equals syntax | `agy_mode_must_be_a_verified_interactive_launch` |
| L85 | Buffer Claude registrations | `claude_registration_buffers_small_reads` |
| L86 | Misinterpret an option value as a subcommand | `agy_mode_must_be_a_verified_interactive_launch` |
| L87 | Parse literal arguments beyond -- as flags | `agy_mode_must_be_a_verified_interactive_launch` |
| L88 | Treat disabled web or remote modes as enabled | `agy_mode_must_be_a_verified_interactive_launch` |
| L89 | Skip resolving the home alias before indexing Claude registrations | `claude_snapshot_is_shared_across_workers_and_refreshed_next_poll` |
| L90 | Ignore a missing or malformed kind on a matching claimant | `claude_print_writers_contend_and_malformed_kinds_cannot_authorize_reads` |
| L91 | Accept blank claimant kinds as valid evidence | `claude_print_writers_contend_and_malformed_kinds_cannot_authorize_reads` |
| L92 | Exclude noninteractive kinds from writer detection | `claude_print_writers_contend_and_malformed_kinds_cannot_authorize_reads` |
| L93 | Exclude sdk-cli registrations from writer detection | `claude_print_writers_contend_and_malformed_kinds_cannot_authorize_reads` |
| L94 | Treat a vanished fdinfo entry as a failed check | `codex_snapshot_skips_departed_process_and_still_checks_remaining_writers` |
| L95 | Stop checking remaining writers after a missing fdinfo entry | `codex_snapshot_skips_departed_process_and_still_checks_remaining_writers` |
| L96 | Treat a vanished descriptor after fdinfo as a failed check | `codex_snapshot_skips_departed_process_and_still_checks_remaining_writers` |
| L97 | Lose the length measured before the final identity observation | `owner_snapshot_excludes_growth_during_identity_recheck` |

## Claude and shared explicit input handling

| Case | Check removed or change made | Failing test |
| --- | --- | --- |
| C01 | Accept only user and assistant records | `claude_exclusions_are_independent_of_stop_and_shape` |
| C02 | Exclude sidechains without pausing | `claude_exclusions_are_independent_of_stop_and_shape` |
| C03 | Require explicit main-chain identity | `claude_exclusions_are_independent_of_stop_and_shape` |
| C04 | Native session ID | `claude_exclusions_are_independent_of_stop_and_shape` |
| C05 | User message role | `claude_exclusions_are_independent_of_stop_and_shape` |
| C06 | Ignore user interruption marker | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C07 | Remove pending-text invalidation on interruption | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C08 | Typed or queued prompt source | `claude_exclusions_are_independent_of_stop_and_shape` |
| C09 | Require a current turn for assistant text | `claude_exclusions_are_independent_of_stop_and_shape` |
| C10 | Require assistant records for non-input text | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C11 | Exclude metadata | `claude_exclusions_are_independent_of_stop_and_shape` |
| C12 | Exclude compact summaries | `claude_exclusions_are_independent_of_stop_and_shape` |
| C13 | Exclude midstream aborts | `claude_exclusions_are_independent_of_stop_and_shape` |
| C14 | Exclude API errors | `claude_exclusions_are_independent_of_stop_and_shape` |
| C15 | Clear pending text on an excluded message | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C16 | Reject pre-process records | `process_cutoff_rejects_old_input_and_old_reply_separately` |
| C17 | Require CLI entry point | `claude_exclusions_are_independent_of_stop_and_shape` |
| C18 | Exclude synthetic model | `claude_exclusions_are_independent_of_stop_and_shape` |
| C19 | Require model authorship | `claude_exclusions_are_independent_of_stop_and_shape` |
| C20 | Require message envelope | `claude_exclusions_are_independent_of_stop_and_shape` |
| C21 | Require assistant role | `claude_exclusions_are_independent_of_stop_and_shape` |
| C22 | Require nonempty model | `claude_exclusions_are_independent_of_stop_and_shape` |
| C23 | Exactly one content block | `claude_exclusions_are_independent_of_stop_and_shape` |
| C24 | Delete the explicit thinking skip arm | `claude_exclusions_are_independent_of_stop_and_shape` |
| C25 | Delete only the thinking variant | `claude_exclusions_are_independent_of_stop_and_shape` |
| C26 | Delete only the redacted thinking variant | `claude_exclusions_are_independent_of_stop_and_shape` |
| C27 | Allow unknown block types to fall through | `claude_exclusions_are_independent_of_stop_and_shape` |
| C28 | Require block index | `claude_exclusions_are_independent_of_stop_and_shape` |
| C29 | Require message ID | `claude_exclusions_are_independent_of_stop_and_shape` |
| C30 | Require assistant UUID | `claude_exclusions_are_independent_of_stop_and_shape` |
| C31 | Deduplicate UUID and block index | `progress_excludes_old_turns_and_replays_but_retains_equal_bodies` |
| C32 | Exclude tool blocks from the text path | `claude_exclusions_are_independent_of_stop_and_shape` |
| C33 | Require tool stop evidence | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C34 | Match pending message ID | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C35 | Require a later tool block index | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C36 | Suppress blank text | `claude_exclusions_are_independent_of_stop_and_shape` |
| C37 | Suppress exact CLI placeholder | `claude_only_suppresses_the_exact_placeholder` |
| C38 | Allow an unclassified stop to publish | `claude_exclusions_are_independent_of_stop_and_shape` |
| C39 | Publish pending text before its matching tool | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C40 | Clear pending text at a new input | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| C41 | Let thinking blocks continue as text | `claude_exclusions_are_independent_of_stop_and_shape` |
| C42 | Require a string text field | `claude_exclusions_are_independent_of_stop_and_shape` |
| C43 | Reject old explicit inputs | `invalid_record_and_missing_identity_never_cross_a_boundary` |
| C44 | Require user UUID | `claude_input_identity_and_isolation_clear_unpublished_blocks` |
| C45 | Deduplicate explicit inputs | `claude_input_identity_and_isolation_clear_unpublished_blocks` |
| C46 | Require user record kind for input | `claude_exclusions_are_independent_of_stop_and_shape` |
| C47 | Require an input timestamp | `invalid_record_and_missing_identity_never_cross_a_boundary` |
| C48 | Attach raw Claude record to progress | `diagnostics_and_public_events_never_copy_untrusted_sibling_fields` |

## agy conversation and public steps

| Case | Check removed or change made | Failing test |
| --- | --- | --- |
| G01 | Require user input step kind | `agy_requires_explicit_input_and_completed_model_text` |
| G02 | Require explicit input source | `agy_requires_explicit_input_and_completed_model_text` |
| G03 | Require completed input | `agy_requires_explicit_input_and_completed_model_text` |
| G04 | Verify the initial conversation step | `agy_requires_explicit_input_and_completed_model_text` |
| G05 | Reject malformed subsequent inputs | `agy_requires_explicit_input_and_completed_model_text` |
| G06 | Require input step index | `agy_requires_explicit_input_and_completed_model_text` |
| G07 | Require planner status field | `agy_requires_explicit_input_and_completed_model_text` |
| G08 | Require planner source field | `agy_requires_explicit_input_and_completed_model_text` |
| G09 | Require current turn | `agy_requires_explicit_input_and_completed_model_text` |
| G10 | Exclude pre-process planner steps | `process_cutoff_rejects_old_input_and_old_reply_separately` |
| G11 | Require planner response kind | `agy_requires_explicit_input_and_completed_model_text` |
| G12 | Require completed response | `agy_requires_explicit_input_and_completed_model_text` |
| G13 | Require model source | `agy_requires_explicit_input_and_completed_model_text` |
| G14 | Exclude blank content | `agy_requires_explicit_input_and_completed_model_text` |
| G15 | Require response step index | `agy_requires_explicit_input_and_completed_model_text` |
| G16 | Deduplicate steps within the native session | `progress_excludes_old_turns_and_replays_but_retains_equal_bodies` |
| G17 | Report malformed text instead of ignoring it | `agy_requires_explicit_input_and_completed_model_text` |
| G18 | Substitute thinking for public content | `agy_requires_explicit_input_and_completed_model_text` |
| G19 | Attach raw planner record to progress | `agy_requires_explicit_input_and_completed_model_text` |
| G20 | Ignore content in truncated_fields | `agy_distinguishes_source_and_display_truncation` |
| G21 | Ignore source truncation in combined flag | `agy_distinguishes_source_and_display_truncation` |
| G22 | Suppress source flag | `agy_distinguishes_source_and_display_truncation` |
| G23 | Suppress display flag | `agy_distinguishes_source_and_display_truncation` |
| G24 | Allow non-string field names | `agy_distinguishes_source_and_display_truncation` |
| G25 | Allow malformed truncation metadata | `agy_distinguishes_source_and_display_truncation` |

## Codex user thread and public messages

The first line of a rollout records how the thread was created. Codex does not rewrite it when another process continues the thread. A thread created through a shared app server has the source `vscode` and the originator of that client. Resuming it in a standalone TUI keeps both values. Forking it there writes the source `cli` but copies the originator. Both are the user's main thread, so X03 accepts `cli` and `vscode`. X05 originally required the originator `codex-tui`. That check is gone, and the row now guards against its return. X44 was added with the change.

Neither field identifies the process that writes the file now. L39, L62 and the other Linux ownership rows cover that proof: the foreground process holds the rollout named after this session open for writing, and no other process does. A01 and the durable binding cover the session ID reported by the hook. `exec`, MCP, custom and subagent sources, other thread sources and a different `id` or `session_id` still pause the stream with `unverified_thread`.

A stream paused this way keeps its checkpoint at offset 0. `stream_paused_on_an_unverified_thread_continues_once_it_is_accepted` reopens such a journal after the first line becomes acceptable. The same log then publishes the turns that ended during the pause. A stream opened with `takeover` publishes nothing from before that point and follows the turn that was open then.

| Case | Check removed or change made | Failing test |
| --- | --- | --- |
| X01 | Metadata ID | `codex_requires_main_thread_completed_public_items` |
| X02 | Metadata session ID | `codex_requires_main_thread_completed_public_items` |
| X03 | `cli` or `vscode` source | `codex_requires_main_thread_completed_public_items` |
| X04 | User thread source | `codex_requires_main_thread_completed_public_items` |
| X05 | Require the TUI originator again | `codex_reads_user_threads_first_created_by_an_app_server` |
| X06 | Require verified metadata before records | `codex_requires_main_thread_completed_public_items` |
| X07 | Require event envelope | `codex_requires_main_thread_completed_public_items` |
| X08 | Reject pre-process turns | `codex_requires_main_thread_completed_public_items` |
| X09 | Require completed item or terminal event | `codex_requires_main_thread_completed_public_items` |
| X10 | Check completed item thread ID | `codex_requires_main_thread_completed_public_items` |
| X11 | Ignore events from an isolated turn | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X12 | Match the active turn | `codex_requires_main_thread_completed_public_items` |
| X13 | Skip unstarted history | `codex_requires_main_thread_completed_public_items` |
| X14 | Require an input before terminal evidence | `codex_requires_main_thread_completed_public_items` |
| X15 | Restrict accepted item kinds | `codex_requires_main_thread_completed_public_items` |
| X16 | Exclude late messages from prior turns | `codex_requires_main_thread_completed_public_items` |
| X17 | Deduplicate completed item IDs | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X18 | Keep user input out of reply text | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X19 | Require input before output | `codex_requires_main_thread_completed_public_items` |
| X20 | Keep command items out of reply text | `codex_requires_main_thread_completed_public_items` |
| X21 | Reject continuation after pending final or end | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X22 | Require Text for every content part | `codex_requires_main_thread_completed_public_items` |
| X23 | Suppress blank messages | `codex_requires_main_thread_completed_public_items` |
| X24 | Match supplied completion summary | `codex_requires_main_thread_completed_public_items` |
| X25 | Reject unknown phase or delivery | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X26 | Require item ID | `codex_requires_main_thread_completed_public_items` |
| X27 | Prevent reopening finished turns | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X28 | Do not restart on a duplicate turn start | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X29 | Isolate an unsettled predecessor | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X30 | Withhold candidate final until evidence | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X31 | Require string text | `codex_requires_main_thread_completed_public_items` |
| X32 | Require content array | `changed_public_formats_are_not_silently_accepted` |
| X33 | Reject input after completion | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X34 | Ignore late terminal evidence | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X35 | Ignore a second terminal event | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X36 | Require turn ID on start | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X37 | Require turn ID on completed records | `codex_never_attributes_replays_or_continuations_to_a_different_turn` |
| X38 | Require start timestamp | `invalid_record_and_missing_identity_never_cross_a_boundary` |
| X39 | Require event type | `invalid_record_and_missing_identity_never_cross_a_boundary` |
| X40 | Require item type | `invalid_record_and_missing_identity_never_cross_a_boundary` |
| X41 | Copy raw command into tool event | `codex_requires_main_thread_completed_public_items` |
| X42 | Copy raw message into reply event | `diagnostics_and_public_events_never_copy_untrusted_sibling_fields` |
| X43 | Omit display limit when releasing pending progress | `pending_progress_obeys_display_limit_on_every_release_path` |
| X44 | Reject the `vscode` source again | `codex_reads_user_threads_first_created_by_an_app_server` |

## Shared reader boundaries and diagnostics

| Case | Check removed or change made | Failing test |
| --- | --- | --- |
| M01 | Require typed Claude input after isolation | `local_block_errors_wait_for_fresh_main_input` |
| M02 | Detect file truncation | `mismatch_truncation_and_missing_location_pause_without_inventing_a_final` |
| M03 | Require complete JSONL line | `check_full_text_before_truncating_unicode_and_wait_for_newline` |
| M04 | Require JSON object | `records_and_exit_snapshot_have_explicit_boundaries` |
| M05 | Require nonempty record type | `records_and_exit_snapshot_have_explicit_boundaries` |
| M06 | Clear pending final on isolation | `bad_turn_never_publishes_its_final_and_recovers_at_the_next_start` |
| M07 | Clear pending Claude blocks on isolation | `claude_input_identity_and_isolation_clear_unpublished_blocks` |
| M08 | Clear active non-Codex turn on isolation | `agy_requires_explicit_input_and_completed_model_text` |
| M09 | Bound exit scan to captured file length | `records_and_exit_snapshot_have_explicit_boundaries` |
| M10 | Require complete exit drain | `exit_requires_an_intact_tail_and_never_invents_completion` |
| M11 | Prevent reads after exit | `rejected_source_stays_closed_after_rewrite_and_after_exit` |
| M12 | Keep a rejected source closed until rebinding | `rejected_source_stays_closed_after_rewrite_and_after_exit` |
| M13 | Exclude empty diagnostic version | `diagnostics_and_public_events_never_copy_untrusted_sibling_fields` |
| M14 | Bound diagnostic version length | `diagnostics_and_public_events_never_copy_untrusted_sibling_fields` |
| M15 | Exclude arbitrary strings from version metadata | `diagnostics_and_public_events_never_copy_untrusted_sibling_fields` |
| M16 | Reject oversized records | `invalid_record_and_missing_identity_never_cross_a_boundary` |
| M17 | Skip malformed JSON instead of stopping | `rejected_source_stays_closed_after_rewrite_and_after_exit` |
| M18 | Require nonempty identity strings | `codex_requires_main_thread_completed_public_items` |
| M19 | Discard shared bytes through first clean EOF | `overlapping_writes_are_not_replayed_when_ownership_recovers` |
| M20 | Require Codex metadata before skipping disputed bytes | `conflict_does_not_bypass_codex_metadata_or_preserve_an_open_turn` |
| M21 | Invalidate the previous turn on writer conflict | `conflict_does_not_bypass_codex_metadata_or_preserve_an_open_turn` |
| M22 | Publish exit on failed drain | `exit_requires_an_intact_tail_and_never_invents_completion` |
| M23 | Report incomplete drain accurately | `exit_requires_an_intact_tail_and_never_invents_completion` |
| M24 | Retain drain failure reason | `exit_requires_an_intact_tail_and_never_invents_completion` |
| M25 | Report a zero complete-record cursor as missing metadata | `only_absence_of_complete_records_is_idle` |
| M26 | Hide parser errors behind the idle state | `only_absence_of_complete_records_is_idle` |
| M27 | Keep a verified reader in the metadata wait | `only_absence_of_complete_records_is_idle` |
| M28 | Stop the exit drain at a scan boundary while a turn is isolated | `exit_continues_past_isolated_scan_budget_to_a_clean_turn` |
| M29 | Ignore the exit read limit when the descriptor has grown | `live_and_exit_reads_cannot_cross_the_supplied_length` |
| M30 | Ignore the live read limit when the descriptor has grown | `live_and_exit_reads_cannot_cross_the_supplied_length` |

## Follow-up deletion checks

Each experiment used an isolated copy of the production condition and the named regression test. All unmodified baselines passed. Each changed implementation compiled and failed an assertion. Counts include repeated checks of older guards in the new context.

### Claude resume

All nine changes failed `resumed_claude_verifies_history_without_starting_or_replaying_a_turn`.

| ID | Single change |
| --- | --- |
| R01 | Remove historical format verification |
| R02 | Accept a non-CLI historical entrypoint |
| R03 | Accept an empty historical UUID |
| R04 | Skip the session match |
| R05 | Ignore the user role |
| R06 | Allow arbitrary prompt sources |
| R07 | Drop the metadata exclusion |
| R08 | Start a turn from history |
| R09 | Treat an invalid timestamp as historical |

### agy launch arguments (historical)

The all-argument check below supersedes L86 and the positional and arity assumptions in R40–R64. A value matching a command now excludes the pane.

All 56 changes failed `agy_go_flags_distinguish_modes_values_and_subcommands`. Each value in a range was removed independently, in the listed order.

| IDs | Single changes |
| --- | --- |
| R10–R28 | Remove acp, agent, agents, agentview, changelog, conversations, help, install, login, logout, mcp, mic-serve, models, plugin, plugins, remote-control, server, update, usage |
| R29–R33 | Remove p, print, prompt, hub, remote-agent |
| R34–R39 | Remove 0, f, F, false, False, FALSE as disabled values |
| R40–R57 | Drop separate-value handling for add-dir, agent, conversation, effort, hub-port, i, input-format, json-schema, log-file, mode, model, output-format, print-timeout, project, prompt-interactive, r, resume, settings |
| R58–R59 | Drop one-dash or two-dash handling |
| R60 | Disable equals splitting |
| R61 | Ignore a command after the argument terminator |
| R62 | Ignore the first positional command |
| R63 | Stop consuming separate values |
| R64 | Consume another word after an inline value |
| R65 | Invert the boolean mode guard |

### Codex missing-file inventory

All three changes failed `rollout_inventory_reuse_never_reuses_writer_evidence`. Together the three follow-up groups caught 68 of 68 mutations.

| ID | Single change |
| --- | --- |
| R66 | Discard the inventory between ticks of the same round |
| R67 | Carry forward the Codex writer descriptor index |
| R68 | Carry forward the Claude registration index |

### Conflict recovery and retirement

All 23 changes below compiled and caused assertion failures in isolated copies of the production reader, Linux ownership checks and scan logic. The unmodified copy passed. For each of B01–B06 all three tests failed independently. Each compares the entire reader with a clone saved before the disputed read, including Claude tool evidence, Codex held state, cursor and sequence.

- `claude_rolls_back_text_and_tool_evidence_after_a_late_claim`
- `live_recovery_preserves_pending_final_and_end`
- `live_recovery_preserves_events_held_by_accept`

| ID | Single change | Failing test |
| --- | --- | --- |
| B01 | Skip post-read validation | All three above |
| B02 | Retain the parsed candidate | All three above |
| B03 | Reset the reader instead of restoring it | All three above |
| B04 | Omit the contested flag after rollback | All three above |
| B05 | Advance the verified length despite rollback | All three above |
| B06 | Suppress the validation error | All three above |
| B07 (X4b) | Drain to EOF when contested without a verified length, with file and reader present | `contested_first_batch_with_file_and_reader_cannot_drain` |
| B08 | Clear queued events during recovery | `live_recovery_preserves_events_held_by_accept` |
| B09 | Drop the pending final | `live_recovery_preserves_pending_final_and_end` |
| B10 | Drop the pending end | `live_recovery_preserves_pending_final_and_end` |
| B11 | Skip the unread verified prefix | `recovery_reads_the_unconsumed_verified_prefix_before_the_gap` |
| B12 | Consume the disputed tail | `live_recovery_preserves_pending_final_and_end` |
| B13 | Parse a complete line crossing the trust boundary | `split_row_at_the_verified_boundary_cannot_hide_a_complete_final` |
| B14 | Wait indefinitely on a partial line at the boundary | `split_row_at_the_verified_boundary_cannot_hide_a_complete_final` |
| B15 | Omit the agy post-read check | `agy_exit_rechecks_presence_after_reading_a_new_tail` |
| B16 | Treat an unlocked writable descriptor as contention | `agy_exit_rechecks_presence_after_reading_a_new_tail` |
| B17 | Look for the presence lock on the transcript inode | `agy_exit_rechecks_presence_after_reading_a_new_tail` |
| B18 | Treat agy as uncontested after exit | `agy_exit_rechecks_presence_after_reading_a_new_tail` |
| B19 | Skip the first retirement check with unchanged length | `reparented_pre_exec_writer_keeps_the_verified_exit_sequence` |
| B20 | Merge disjoint conflict intervals despite available capacity | `repeated_conflicts_keep_disjoint_verified_turns_and_skip_split_records` |
| B21 | Forget a previously excluded partial record on the next conflict | `repeated_conflicts_keep_disjoint_verified_turns_and_skip_split_records` |
| B22 | Remove the per-reader conflict interval bound | `repeated_conflicts_keep_disjoint_verified_turns_and_skip_split_records` |
| B23 | Discard an excess interval instead of extending quarantine | `repeated_conflicts_keep_disjoint_verified_turns_and_skip_split_records` |

## All-argument agy exclusions and markerless Claude history

All 67 changes below failed a regression test. Run the unchanged tests first, then mutate one condition at a time in isolated Rust test builds using the same reader, Linux ownership implementation and test bodies. Require an assertion failure in a named test. Compiler errors do not count. The live help comparison is a separate baseline check. The mutation runs use local fixtures, including a real child holding a presence lock.

### Claude history

| Local IDs | Independent changes in order | Failing test |
| --- | --- | --- |
| C1–C2 | Remove the idle exception from readiness, then from exit drain | `markerless_claude_history_is_idle_but_cannot_open_a_turn` |
| C3–C6 | Ignore current or undated evidence, let later history override it, accept an explicit unknown source, accept an assistant as input | `markerless_idle_requires_valid_history_and_no_current_evidence` |
| C7 | Mark untagged history verified | `markerless_claude_history_is_idle_but_cannot_open_a_turn` |
| C8–C10 | Remove CLI entrypoint, remove UUID, include the process start second in history | `markerless_idle_requires_valid_history_and_no_current_evidence` |
| C11–C12 | Skip unmarked input, bypass the historical branch | `markerless_claude_history_is_idle_but_cannot_open_a_turn` |

### agy command detection and refresh

A5 records a former expectation. The double-dash checks below supersede it because a value-taking flag can consume `--`.

| Local IDs | Independent changes in order | Failing test |
| --- | --- | --- |
| A1–A5 | Skip bare names, skip inline values, stop at the terminator, stop on a positional word, treat literal flags after the terminator as modes | `agy_go_flags_distinguish_modes_values_and_subcommands` |
| A6–A7 | Bypass argv check, omit lock revalidation after the help subprocess replaces the lock | `agy_path_checks_real_process_descriptor_and_lock` |
| A8–A12 | Ignore new names, replace previous names, ignore launcher change, ignore foreground change, rerun on a cache hit | `agy_help_tracks_launcher_and_process_updates` |
| A13 | Continue reading on missing help evidence | `agy_path_checks_real_process_descriptor_and_lock` |
| A14–A16 | Accept unsuccessful exit, oversized but syntactically valid help, too many commands | `agy_help_rejects_failed_or_oversized_probes` |
| A17–A22 | Remove final newline, indentation, description, name length, character set and nonempty list checks | `reject_incomplete_or_unrecognized_help` |
| A23–A25 | Drop two dashes, one dash, equals splitting | `agy_go_flags_distinguish_modes_values_and_subcommands` |
| A26–A30 | Remove p, print, prompt, hub, remote-agent individually | `agy_go_flags_distinguish_modes_values_and_subcommands` |
| A31–A36 | Remove 0, f, F, false, False, FALSE individually | `agy_go_flags_distinguish_modes_values_and_subcommands` |
| A37–A55 | Omit each of the 19 initial names individually in R10–R28 order | `agy_go_flags_distinguish_modes_values_and_subcommands` |

The first oversized example also cut off a line, so the newline check masked a missing size check. A valid list padded with blank lines isolates A15.

### agy flag value boundaries

All 11 additional mutations failed `agy_ambiguous_values_cannot_hide_launch_modes`. The unchanged reader passed. B11 reintroduced the earlier parser in an isolated build to reproduce the original condition after removal of the value table.

| Local IDs | Independent changes in order |
| --- | --- |
| B1–B2 | Treat a separate false word as disabling hub or remote-agent |
| B3–B5 | Accept boolean false spellings as disabling p, print or prompt |
| B6 | Reinterpret a dash-prefixed model value as a conversation flag and consume the following acp |
| B7 | Consume the ambiguous -p after -i without checking it |
| B8–B10 | Reject --remote-control, allow the standalone remote-control command, reject --remote-control=true |
| B11 | Restore the old arity parser and refuse dash-prefixed values. The assertion for `--model --conversation acp` fails |

### Claude history exclusions and same-process agy tests

All 22 single changes below compiled and failed assertions. H1–H18 bypassed just one check for just one source at a time. A missing UUID was tested by removing the field entirely. H19–H20 also check the diagnostic version because the live input handler independently rejects old timestamps and can mask an incorrect route.

| Local IDs | Independent changes in order | Failing test |
| --- | --- | --- |
| H1–H6 | For an unmarked historical row, allow isMeta, isCompactSummary, isAbortedMidStream, isApiErrorMessage, absent UUID or interruptedMessageId | `historical_claude_rows_require_uuid_and_all_exclusions` |
| H7–H12 | Repeat H1–H6 for typed history | `historical_claude_rows_require_uuid_and_all_exclusions` |
| H13–H18 | Repeat H1–H6 for queued history | `historical_claude_rows_require_uuid_and_all_exclusions` |
| H19–H20 | Route historical typed or queued input through the live branch | `historical_claude_rows_require_uuid_and_all_exclusions` |
| H21–H22 (superseded) | Historical test-thread isolation, replaced by D24–D28 | `agy_help_tracks_launcher_and_process_updates` |

The historical H21–H22 assertions contradicted production sharing. Fixtures now isolate independent registries and share each registry across workers and capability queries. The registration test still compares the entire capability response before registration and after removal.

The prior same-process parallel run failed five times in six attempts when the agy fixture changed the registration response. After isolation, all six runs passed all 142 selected tests. A separate 12-thread stress run of 11 tests covering agy help, path checks, registration and concurrent forks passed 30 consecutive times. The nextest commands above also passed.

### agy double dash, help timeout and exit precheck

The original parser failed both the corrected literal `-- --print` assertion and the new `--log-file -- --print hello` case. The updated baseline passed. Each mutation below compiled and failed a test assertion.

| Local IDs | Independent changes | Failing test |
| --- | --- | --- |
| D1 | Skip the agy precheck on retirement. With a competing presence lock and unchanged length, the exit loses `writer_issue` | `agy_exit_rechecks_presence_after_reading_a_new_tail` |
| D2 | Remove `kill_on_drop`. A timed-out launcher keeps its exclusive lock | `agy_help_timeout_kills_the_stalled_launcher` |
| D3 | Remove the two-second timeout. The stalled launcher eventually returns valid help | `agy_help_timeout_kills_the_stalled_launcher` |
| D4–D8 | Ignore a following --p, --print, --prompt, --hub or --remote-agent after a literal double dash, one at a time | `agy_double_dash_cannot_hide_noninteractive_modes` |

The Linux timeout fixture uses `flock` on a private file and replaces the launcher with a six-second sleep after emitting valid help. Verify the timeout and then allow one second for the killed process to release the lock. A successful early return, a stalled probe without cancellation and a surviving child have separate observable outcomes.

## Bounded delivery, verified prefixes and shared help

All 30 independent changes below caused test failures in isolated Linux builds. The unchanged focused suite passed. D1, D3 and D4 also failed with debug assertions disabled. The full application test `feed_waits_for_matching_cursor_at_count_and_byte_limits` exercises the socket handler at both limits.

| IDs | One change per ID, in order | Failing test |
| --- | --- | --- |
| D1–D2 | Remove the reader capacity check, advance to EOF when full | `held_turn_burst_stops_at_record_boundary_and_resumes_in_order` |
| D3–D4 | Reserve only one slot for a final pair, emit stuck into a full queue | `page_reserves_final_pair_and_defers_stuck_until_space_returns` |
| D5–D6 | Drop confirmed Claude blocks, reverse their publication order | `claude_single_tool_record_can_release_more_than_one_page` |
| D7–D8 | Read through a full feed, omit the exact capacity check after transfer | `held_burst_survives_both_queues_or_reports_the_exit_gap` |
| D9–D10 | Remove the byte limit, discard an event that cannot fit | `byte_pressure_preserves_pending_event_until_cursor_moves` |
| D11–D15 | Ignore generation, accept a future cursor, allow cursor regression, evict unread events, forget the sequence of an oversized event | `cursor_only_releases_its_own_consumed_prefix` |
| D16–D17 | Suppress prefix gaps, suppress internal gaps | `exit_overflow_and_oversized_events_report_exact_gaps` |
| D18–D19 | Omit trailing gaps, ignore the requested cursor | `cursor_only_releases_its_own_consumed_prefix` |
| D20–D23 | Skip incomplete-tail release, omit verified settlement, omit progress release, report successful drain | `split_exit_and_live_conflict_release_the_same_verified_content` |
| D24–D25 | Fail immediately on contention, allocate a probe cache per call | `agy_concurrent_panes_wait_for_one_probe` |
| D26–D27 | Discard discovered commands, bypass the injected registry in capability queries | `capability_query_observes_worker_refresh_only_in_its_own_registry` |
| D28 | Probe again after a successful cache hit | `agy_concurrent_panes_wait_for_one_probe` |
| D29–D30 | Evict the oldest disputed interval on overflow, retain its bounds but bypass its exclusion while scanning | `repeated_conflicts_keep_disjoint_verified_turns_and_skip_split_records` |

## Sequence validation and split conflict intervals

The unchanged isolated Linux suite passed. Each of the following 14 changes independently failed a named test with debug assertions disabled. S12 targets only scans with pending conflict intervals. The general one-slot change is already counted as D3.

| IDs | One change per ID, in order | Failing test |
| --- | --- | --- |
| S1 | Restore the unchecked sequence expectation | `invalid_event_sequence_only_pauses_its_generation` |
| S2–S3 | Accept a duplicate on drain, accept a regression on drain | `invalid_exit_sequence_cannot_rewind_the_cache_or_hide_exit` |
| S4 | Permit forward jumps during live delivery | `invalid_event_sequence_only_pauses_its_generation` |
| S5 | Reject a forced drain's retained suffix after eviction | `held_burst_survives_both_queues_or_reports_the_exit_gap` |
| S6 | Silently discard invalid sequences and continue | `replacing_a_reader_cannot_reuse_a_consumed_sequence_in_place` |
| S7–S8 | Classify a broken cursor as backpressure, start a drain on that broken cursor | `invalid_event_sequence_only_pauses_its_generation` |
| S9–S10 | Let a reply consume the last sequence, let an uncacheable exit consume it | `last_sequence_is_reserved_for_a_cacheable_exit` |
| S11 | Wrap the reader counter on a blocked notification | `blocked_notification_cannot_wrap_the_reader_sequence` |
| S12–S13 | Reserve one slot with pending conflicts, omit settlement at a gap | `full_page_at_split_conflicts_settles_only_once_before_clean_input` |
| S14 | Skip a sequence when numbering the fallback exit | `invalid_exit_sequence_cannot_rewind_the_cache_or_hide_exit` |

## Production agy registry and retry behavior

The isolated Linux baseline passed. The previous focused suite also passed G1–G3. With the new assertions all six independent variants failed. G1 and G2 each failed the capability assertion in the PTY child. G3 also failed the malformed-help call count in `agy_help_tracks_launcher_and_process_updates`.

| IDs | One change per ID, in order | Failing test |
| --- | --- | --- |
| G1–G2 | Create a fresh registry in `Feeds::info`, create one in `owned_transcript` | `owned_agy_refresh_reaches_production_info` |
| G3–G5 | Ignore the retry deadline, reduce the delay to one second, increase it to twenty seconds | `agy_help_timeout_kills_the_stalled_launcher` |
| G6 | Publish valid-looking command names from a launcher that exits unsuccessfully while still returning failure | `agy_help_rejects_failed_or_oversized_probes` |

## Writer checks and delivery under backpressure

All 11 individual changes below failed in isolated Linux tests. The unchanged focused suite passed. The socket test `feed_waits_for_matching_cursor_at_count_and_byte_limits` also failed against the old response without `cursor_status`. It checks target-only reads, a cursor ahead of the stream and an accepted cursor.

| IDs | One change per ID, in order | Failing test |
| --- | --- | --- |
| P1–P2 | Bypass scheduled writer checks while full, omit the independent recheck on growth | `pressure_detects_a_writer_before_it_appends_and_after_a_stale_index` |
| P3–P4 | Forget a failed recheck, advance the boundary despite a failed recheck | `pressure_detects_a_writer_before_it_appends_and_after_a_stale_index` |
| P5 | Advance past a conflict without recording the disputed range | `pressure_preserves_clean_turns_on_both_sides_of_a_conflict` |
| P6 | Keep marking subsequent clean growth as contested after recovery | `pressure_preserves_clean_turns_on_both_sides_of_a_conflict` |
| P7 | Freeze the verified length together with the parser | `pressure_exit_during_conflict_drains_through_the_last_clean_sample` and `pressure_preserves_clean_turns_on_both_sides_of_a_conflict` |
| P8–P9 | Remove the count check before stamping, forget the previous byte-budget rejection on each tick | `pinned_cache_does_not_restamp_or_reserialize_pending_events` |
| P10 | Number the synthetic exit from the last cached event after an oversized event | `synthetic_exit_does_not_fill_an_oversized_trailing_gap` |
| P11 | Continue parsing while the cache is full | `held_burst_survives_both_queues_or_reports_the_exit_gap` |

## Sequence failures during a hold and on exit

Both focused tests passed with the production code. Run them with `cargo nextest run --locked --bin herdr -E 'test(held_final_cannot_clear) | test(synthetic_exit_does)'`. Apply each change separately and restore it before the next run.

| ID | Change | Observed failure |
| --- | --- | --- |
| S15 | Remove the early return for an invalid sequence in `Feed::accept` | `held_final_cannot_clear_an_invalid_sequence_failure_on_a_clean_scan` saw a null pause in the capability response while the malformed final was held. |
| P10 (repeat) | Use the last cached sequence plus one for the fallback exit | `synthetic_exit_does_not_fill_an_oversized_trailing_gap` retained only event 1. Oversized event 2 had advanced the sequence, so reusing 2 lost the exit. The test requires exit 3, an incomplete drain with `event_too_large` and the gap [2, 2]. |

## Live ownership under pressure

The Linux baseline passed. Apply each mutation alone and run `cargo nextest run --bin herdr -E 'test(pressure_recovers_unchanged) | test(agy_pressure_uses)'`.

| ID | Deleted protection | Failing test |
| --- | --- | --- |
| K1 | Drop the contested alternative when the verified length is unchanged | `pressure_recovers_unchanged_boundary_before_clean_growth` |
| K2 | Bypass the live agy exemption and use exit verification on growth | `agy_pressure_uses_the_live_lock_without_an_exit_scan` |

## Durable journal and sender

The Linux baseline passed. The following 122 independent changes each failed at least one named test. Including K1 and K2 above gives 124 checks for this round. Numbers with no row are omitted deliberately. Duplicate probes and a redundant SQL conflict policy after exact receipt lookup do not count.

The original screening builds extracted Rust modules and replaced dependencies including the clock, terminal ID, parts of the platform layer, API types and response encoding. They omitted application wiring and some tests. The Python screen evaluated edited source in fresh modules. These builds can find useful counterexamples but cannot establish equivalence to the repository targets. A passing unmodified repository suite alone does not validate the mutations.

### Direct verification at `10501bd0`

The repeat audit covers K1–K2, the 122 rows below and DC1–DC7. Each run starts from an archive of this commit. Verify the original file against the commit, change one production operation on disk, run the witness, then restore the file before the next change. Independent copies can run concurrently. Keep the original test code, platform modules, dependencies, features and response encoders. Do not count build failures, timeouts, empty selections or unrelated test failures as detections.

For Rust use the repository's full `herdr` binary test target with the named test filter. This compiles the normal unit-test configuration, including its existing test fixtures and conditional compilation. It does not exercise a deployed service. For Python start a new interpreter per variant with bytecode caching disabled in a fresh source tree. Run these commands with inherited `HERDR_*` variables unset. The debug information setting reduces artifact size while retaining debug assertions.

```sh
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=1 CARGO_BUILD_JOBS=4
cargo test --locked --bin herdr -- app::transcripts::durable pressure_recovers_unchanged agy_pressure_uses --test-threads=1
python3 -B -m unittest -v scripts.test_agent_event_sender
```

Use the commands above on clean sources before and after each batch. For each Rust mutation replace the three filters with the witness name. For W22 run both `typed_ingress_rejects_free_text` and `managed_pty_recovers_offline`. Each Python mutation runs all four sender tests. The unmodified suite and the targeted mutation runs are separate checks.

All 108 Rust mutations and 23 Python mutations were detected. Each of nine independent Rust copies passed 29 clean tests before and after the batch. The four sender tests also passed before and after mutation.

For each of the six disputed rows, run both candidate witnesses in the same full test binary with one mutation. All nine distinct tests passed on unmodified sources before and after this repeat. The table retains the original detecting tests for D19, D21 and N3. Only W22, D22 and D30 needed replacement witnesses. Additional detections below count once per mutation.

In D22 replace `AND reader=?` in the cursor lookup with `AND ? IS NOT NULL`. In D30 replace `WHERE e.log=?` in the event query with `WHERE ? IS NOT NULL`. Keeping the parameter bound makes both mutations reach the read. D22 allows an unknown reader and D30 returns foreign events in an otherwise empty log. The old tests (`out_of_order_and_cross_log_cursors_never_allow_reclamation` for D22 and `only_whole_segments_can_be_reclaimed` for D30) pass with these omissions. Earlier probes used inequality in place of equality. Those substitutions instead rejected the current reader with `unknown_reader` or hid the current log with `journal_gap`. They do not demonstrate detection of a missing isolation check.

Both original witnesses also detected D19 and D21 on the full target. The two runs for each ID used byte-identical production changes at `10501bd0`. The additional tests localize the cause. In D19 replace the final `tx.commit()?;` in `Store::commit` with `drop(tx);`. The original tamper test updates zero rows and fails at `store_tests.rs:244` because the empty stream produces no gap. The replay test fails earlier in the logical sequence at line 53 with checkpoint `(0, null)` instead of revision 1 and offset 999. In D21 change only `WHERE log=?` to `WHERE log!=?` in the high-water update. The original abort test fails at line 125 after deleting sequence 2 because the high-water mark stayed zero. The replay test observes 0 instead of 600 at line 55. Both original failures follow from the respective mutation. Neither is an unrelated SQL execution error.

For N3 replace only the native item ID in the file key with JSON null. The original `checkpoint_detects_rewrite_truncation_and_foreign_owners` fails on its first valid agy batch at `tests.rs:252`. Distinct facts now share a key and yield `source_conflict`. The additional `file_keys_follow_native_identity_and_reject_reattribution` fails directly on equal keys at line 584. Both detect the same omission.

W22 illustrates a separate mutation error. The original probe substituted a row-returning `SELECT` in `execute`. This produced `journal_invalid` during request creation and failed the typed ingress test for an unrelated reason. For W22 remove the complete `tx.execute("INSERT INTO pending VALUES(?,?,?)", params![log, id, body])?;` statement. Leave the event, receipt and withdrawal paths unchanged. The typed ingress test supplies the disconnect explicitly. The PTY test requires the worker to discover the pending request after reopening and append its withdrawal. With the insertion removed, the typed test passed and the PTY test read 601 instead of 602 at `worker.rs:764`.

A detection identifies a test that distinguishes a mutation. Its failure mode matters. W23 exposed 64 events before confirmation, where the test requires zero. W10 and W11 instead reached `ownership_unverified` in place of `binding_changed`. W17 reached `checkpoint_changed` in place of `ownership_unverified`. These tests protect the rejection point even when another guard still blocks the operation. X3 triggered the reader's debug assertion on a full queue. S8 reached a directory read and raised `IsADirectoryError` instead of the expected validation error. Count S8 as a test error, separately from assertion failures. None of these observations establish how often the fault occurs in use.

| ID | Mutation | Witness |
| --- | --- | --- |
| D1 | Allow group or other permissions | `private_files_and_missing_or_changed_databases_fail_closed` |
| D2 | Accept multiple hard links | `private_files_and_missing_or_changed_databases_fail_closed` |
| D3 | Skip directory type | `private_files_and_missing_or_changed_databases_fail_closed` |
| D4 | Remove exclusive writer lock | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D5 | Accept foreign schema | `private_files_and_missing_or_changed_databases_fail_closed` |
| D6 | Ignore changed instance binding | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D7 | Allow empty identity | `out_of_order_and_cross_log_cursors_never_allow_reclamation` |
| D8 | Write through a source conflict | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D9 | Ignore digest mismatch | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D10 | Return high water instead of original sequence | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D11 | Read below floor | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D12 | Read past offered position | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D13 | Accept a sequence jump | `out_of_order_and_cross_log_cursors_never_allow_reclamation` |
| D14 | Accept missing tail | `transaction_abort_never_advances_checkpoint_or_receipt` |
| D15 | Acknowledge unseen events | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D16 | Allow acknowledgment regression | `out_of_order_and_cross_log_cursors_never_allow_reclamation` |
| D17 | Use fastest reader for reclamation | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D18 | Permit future checkpoint revision | `wrong_future_revision_cannot_skip_a_page` |
| D19 | Drop transaction instead of committing | `missing_database_or_a_modified_record_is_never_served` |
| D20 | Forget delivered high water | `only_whole_segments_can_be_reclaimed` |
| D21 | Update the wrong stream head | `transaction_abort_never_advances_checkpoint_or_receipt` |
| D22 | Remove reader isolation in the cursor lookup | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D23 | Replace existing binding | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D25 | Ignore effective uid | `foreign_owner_is_rejected_even_with_private_modes` |
| D26 | Allow a non-regular database | `only_whole_segments_can_be_reclaimed` |
| D27 | Allow stale checkpoint revision | `transaction_abort_never_advances_checkpoint_or_receipt` |
| D28 | Return success on conflicting source | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| D29 | Reclaim partial segments | `only_whole_segments_can_be_reclaimed` |
| D30 | Remove log isolation in the event query | `out_of_order_and_cross_log_cursors_never_allow_reclamation` |
| D31 | Skip body versus receipt digest | `missing_database_or_a_modified_record_is_never_served` |
| D32 | Ignore pinned device and inode | `home_alias_works_but_a_replaced_database_does_not` |
| D33 | Skip database check on registration | `home_alias_works_but_a_replaced_database_does_not` |
| D34 | Skip database check on append | `home_alias_works_but_a_replaced_database_does_not` |
| D35 | Skip database check on replay | `home_alias_works_but_a_replaced_database_does_not` |
| D36 | Skip database check on acknowledgment | `home_alias_works_but_a_replaced_database_does_not` |
| D37 | Pass an unresolved home alias to SQLite | `home_alias_works_but_a_replaced_database_does_not` |
| L1 | Bypass the unconfirmed-session branch during file ingestion | `restored_first_turn_survives_two_missing_reports_and_every_commit_boundary` |
| L2 | Ignore open descriptor device and inode | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L3 | Allow replacement owner | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L4 | Permit shrink below verified end | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L5 | Allow limit past EOF | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L6 | Skip anchor comparison | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L7 | Skip unresolved Claude rewind | `claude_rewind_after_conflict_never_replays_the_disputed_range` |
| L8 | Omit the initial unconfirmed checkpoint | `restored_first_turn_survives_two_missing_reports_and_every_commit_boundary` |
| L9 | Accept another session | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L10 | Accept another ingress version | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L11 | Ignore disconnected waiter | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L12 | Omit request ID | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L13 | Refreeze retirement on every page | `retirement_pages_a_frozen_tail_before_exit_and_never_appends_later_bytes` |
| L14 | Discard held verified prefix after descriptor loss | `deferred_growth_never_commits_and_reopen_retains_a_verified_codex_answer` |
| L15 | Skip the saved parser boundary on a live page | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L16 | Read conflicted tail past verified end | `durable_exit_rechecks_stale_writers_and_preserves_the_verified_half_line` |
| L17 | Skip post-read writer verification during retirement | `durable_exit_rechecks_stale_writers_and_preserves_the_verified_half_line` |
| L18 | Commit growth in deferred sweep | `deferred_growth_never_commits_and_reopen_retains_a_verified_codex_answer` |
| L19 | Report a partial drain as complete | `durable_exit_rechecks_stale_writers_and_preserves_the_verified_half_line` |
| L20 | Drop verified pending answer at exit | `durable_exit_rechecks_stale_writers_and_preserves_the_verified_half_line` |
| L21 | Omit the exit conflict fields while keeping the verified byte limit | `durable_exit_rechecks_stale_writers_and_preserves_the_verified_half_line` |
| L23 | Allow unrestricted identifier bytes | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L24 | Reopen withdrawn request | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L25 | Allow empty or oversized IDs | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| L26 | Forget parser on reopen | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| L27 | Rewind a verified Codex answer as unclassified | `deferred_growth_never_commits_and_reopen_retains_a_verified_codex_answer` |
| L28 | Drop ready Claude blocks on descriptor loss | `restored_exit_preserves_verified_claude_overflow_without_a_descriptor` |
| W1 | Register exited pane | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W2 | Register unsupported CLI | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W3 | Allow empty session | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W4 | Allow unsafe session characters | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W5 | Allow a known different session | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W6 | Ignore child on match | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W7 | Ignore conversation epoch on match | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W8 | Ignore agent kind on match | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W9 | Ignore known native session on match | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W10 | Ignore clear during poll | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W11 | Ignore session change during poll | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W12 | Ignore boot change | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W13 | Ignore child birth | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W14 | Ignore foreground birth | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W15 | Skip pre-transfer journal identity | `replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event` |
| W16 | Skip journal identity after lock acquisition | `replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event` |
| W17 | Ignore takeover owner | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W18 | Include history before takeover | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W19 | Ignore waiter liveness | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W20 | Bypass open reconciliation | `typed_ingress_rejects_free_text_and_cannot_resurrect_a_request` |
| W21 | Skip automatic withdrawal | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W22 | Omit pending-request insertion | `managed_pty_recovers_offline_and_reopens_exclusively` |
| W23 | Authorize files on missing session report | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X3 | Lose a full verified block page on retirement | `restored_exit_preserves_verified_claude_overflow_without_a_descriptor` |
| X4 | Skip rotation reconciliation | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X5 | Forget durable source gap | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X8 | Forget pause on reopen | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X9 | Reuse in-memory progress on uncertain storage result | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X10 | Suppress metadata timeout | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X11 | Ignore resolved foreground identity | `managed_pty_recovers_offline_and_reopens_exclusively` |
| X12 | Consume before takeover baseline | `managed_pty_recovers_offline_and_reopens_exclusively` |
| N1 | Add mutable turn to non-Codex source identity | `file_keys_follow_native_identity_and_reject_reattribution` |
| N2 | Drop Codex turn ID | `file_keys_follow_native_identity_and_reject_reattribution` |
| N3 | Drop native item ID | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| N4 | Drop Claude block index | `file_keys_follow_native_identity_and_reject_reattribution` |
| N5 | Keep volatile fields in the canonical record | `file_keys_follow_native_identity_and_reject_reattribution` |
| S1 | Accept unsupported action | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S2 | Allow nonpositive request ID | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S3 | Allow extra fields | `test_lost_response_legacy_ok_and_replay` |
| S4 | Allow unbounded free text in IDs | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S5 | Skip directory type | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S6 | Ignore directory owner | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S7 | Ignore directory mode | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S8 | Skip pending file type validation and reach `read_bytes` on a directory | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S9 | Ignore file owner | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S10 | Ignore file mode | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S11 | Skip spool content check | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S12 | Treat rejection as retry | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| S13 | Accept legacy status | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| S14 | Accept other log | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| S15 | Accept other phase | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| S16 | Accept boolean position | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| S17 | Accept zero position | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| S18 | Ignore RPC correlation | `test_receipt_cannot_cross_calls_and_spool_is_synced_first` |
| S19 | Omit parent directory sync | `test_receipt_cannot_cross_calls_and_spool_is_synced_first` |
| S20 | Omit file sync | `test_receipt_cannot_cross_calls_and_spool_is_synced_first` |
| S21 | Omit publication directory sync | `test_receipt_cannot_cross_calls_and_spool_is_synced_first` |
| S22 | Trust pending bytes without revalidation | `test_private_spool_and_metadata_are_checked_on_reopen` |
| S23 | Omit validation before spooling | `test_lost_response_legacy_ok_and_replay` |

### Power-loss durability

The clean store tests passed. Apply each change alone and run `cargo nextest run --locked --bin herdr -E 'test(transcripts::durable::store::tests)'`. All seven variants failed. See the acceptance notes for the separate syscall trace and EIO injection.

| ID | Mutation | Witness |
| --- | --- | --- |
| DC1 | Restore synchronous FULL on the DELETE writer | `saved_position_survives_loss_of_unsynced_journal_deletion` recovered 0 after returning 1 |
| DC2 | Query the current journal mode without setting DELETE | `configuration_restores_delete_on_a_private_connection` |
| DC3 | Omit the explicit directory barrier for duplicate-only retries | `saved_position_survives_loss_of_unsynced_journal_deletion` returned 3 despite a failed flush |
| DC4 | Ignore the commit error after journal deletion | `saved_position_survives_loss_of_unsynced_journal_deletion` required a retry |
| DC5 | Omit the synchronous setting | `saved_position_survives_loss_of_unsynced_journal_deletion` lost the event on recovery |
| DC6 | Request WAL with the existing single-database transfer contract | `configuration_restores_delete_on_a_private_connection` |
| DC7 | Accept SQLite declining the requested mode | `refused_journal_mode_cannot_authorize_a_writer` |

## Journal availability, retention and outbox isolation

The following probes edit production files on disk using the direct verification procedure above. Rust builds use separate full repository copies with the changes under review applied to `10501bd0`. Python runs use clean copies of the sender and its test module in a separate scripts directory. Compare each clean source file against the working tree before editing. Run one mutation at a time and restore the original bytes after each run. The Rust command uses a single witness filter per probe and the Python command runs all nine tests. Run the clean selections before and after each batch. The two lock checks use a second file descriptor and the writer-release check holds a real forked child before exec. The sender tests check the archived operation as well as continued delivery. Timeouts during compilation or ordinary test execution do not count as detections. JF16 specifically checks that an unresponsive channel cannot spend four seconds on the main loop.

All 33 Rust and 17 Python mutations were detected. The clean Rust selection ran 39 tests per copy. The production edits were independent. JF3 changes the whole unavailable group. JF50 removes only `journal_invalid` from that group. JF8 causes an indexing panic and JF9 makes reopening fail with `writer_busy`. JF27 and JF29 leave the sampled terminal missing. JF20 and JF23 reach `writer_busy` instead of rejecting a mismatched identity before opening. JF24 exercises the second check directly with an incompatible ID. The initial application test used a five-second reply timeout. A parallel baseline under load exceeded it during the request path, so the fixture now waits for a response or channel closure. The separate bounded fence test remains in place. Repeated probes of the same change count once.

| ID | Mutation | Failing test |
| --- | --- | --- |
| JF1 | Send source conflicts to generic rejection | `ingestion_errors_distinguish_repair_registration_review_and_retry` |
| JF2 | Treat an unknown log as generic rejection | `ingestion_errors_distinguish_repair_registration_review_and_retry` |
| JF3 | Treat journal faults as permanent refusals | `ingestion_errors_distinguish_repair_registration_review_and_retry` |
| JF4 | Treat transient failures as permanent refusals | `ingestion_errors_distinguish_repair_registration_review_and_retry` |
| JF5 | Load a non-null checkpoint at revision zero | `zero_revision_cannot_restore_a_forged_checkpoint` |
| JF6 | Allow malformed nonzero checkpoints | `malformed_checkpoint_is_rejected_before_poll_and_on_exit` |
| JF7 | Accept null as an initial state during retirement at any revision | `malformed_checkpoint_is_rejected_before_poll_and_on_exit` |
| JF8 | Index an arbitrary checkpoint on exit | `malformed_checkpoint_is_rejected_before_poll_and_on_exit` |
| JF9 | Rely on descriptor close alone to unlock | `forked_descriptor_cannot_hold_a_closed_writer_hostage` |
| JF10 | Disable SQLite secure deletion | `acknowledged_payloads_are_scrubbed_and_the_latest_range_summary_survives` |
| JF11 | Reclaim the latest range summary too | `acknowledged_payloads_are_scrubbed_and_the_latest_range_summary_survives` |
| JF12 | Ignore the slowest reader when reclaiming ranges | `retain_decisions_until_all_readers_and_candidates_are_resolved` |
| JF13 | Ignore the unresolved checkpoint suffix during reclamation | `retain_decisions_until_all_readers_and_candidates_are_resolved` |
| JF14 | Hide thread termination in capability queries | `disconnected_worker_is_not_a_busy_worker` |
| JF15 | Report a disconnected work queue as busy | `disconnected_worker_is_not_a_busy_worker` |
| JF16 | Restore a four-second main-loop wait | `handoff_survives_contention_corruption_worker_exit_and_timeout` |
| JF17 | Skip checking the pinned file at the fence | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF18 | Forget the last successfully opened journal ID | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF19 | Forget the inherited ID when reopening fails | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF20 | Drop the incoming ID | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF21 | Drop the incoming recovery error when there is no ID | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF22 | Create a missing journal during degraded transfer | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF23 | Skip the identity check before acquiring the lock | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF24 | Skip checking the identity after acquisition | `replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event` |
| JF25 | Leave the worker queue open on release | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF26 | Leave the worker handle attached on release | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF27 | Remove journal polling from transcript polling | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF28 | Keep the public target instead of resolving the terminal | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF29 | Omit the pane snapshot for a polling tick | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF30 | Disconnect application startup from the worker | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF31 | Hide the initial transfer error or checking state | `app_drives_durable_sampling_dispatch_fence_and_release` |
| JF32 | Drop the fence error from the outgoing transfer | `handoff_survives_contention_corruption_worker_exit_and_timeout` |
| JF33 | Leave abandoned staging files in place | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF34 | Ignore abandoned default temporary names | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF35 | Remove the publication lock | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF36 | Remove sender exclusion | `test_single_sender_stops_with_pending_work_and_reclaims_abandoned_stage` |
| JF37 | Run a fourth retry pass | `test_single_sender_stops_with_pending_work_and_reclaims_abandoned_stage` |
| JF38 | Exit successfully with pending work after exhaustion | `test_single_sender_stops_with_pending_work_and_reclaims_abandoned_stage` |
| JF39 | Ignore concurrent publication at sender shutdown | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF40 | Quarantine a service outage as a permanent refusal | `test_single_sender_stops_with_pending_work_and_reclaims_abandoned_stage` |
| JF41 | Accept arbitrary rejection text in archive names | `test_quarantine_sync_and_invalid_reason` |
| JF42 | Delete a refused operation instead of archiving it | `test_failed_quarantine_never_discards_the_pending_fact` |
| JF43 | Skip directory synchronization after quarantine | `test_quarantine_sync_and_invalid_reason` |
| JF44 | Stop at the first refused event | `test_permanent_errors_are_isolated_with_reason_and_do_not_block_followers` |
| JF45 | Take an unlocked queue snapshot | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF46 | Publish without the staging lock | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF47 | Clean up without the staging lock | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF48 | Skip the final publication barrier | `test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue` |
| JF49 | Omit the reason from the archived filename | `test_permanent_errors_are_isolated_with_reason_and_do_not_block_followers` |
| JF50 | Treat only `journal_invalid` as permanent rejection | `ingestion_errors_distinguish_repair_registration_review_and_retry` |

## Transfer, cold recovery and reader retirement

Apply each change alone to production files on top of the changes following `95806007`. Use the full repository, the normal binaries and the existing Linux fixtures. The first seven probes use `env -u HERDR_SESSION cargo test --locked --test live_handoff -- live_handoff_reopens_owned --test-threads=1`. The other probes use `cargo test --locked --bin herdr -- <witness> --test-threads=1`. The live test launches private servers with temporary home, state and runtime directories. It transfers a real PTY and a nonempty database. Verify clean runs before and after mutation. A syntax error, compilation failure or unrelated timeout does not count.

The export and restore mutations each produce `instance_conflict` when reopening. Skipping importer verification loses verified transfer status. The original JT4 witness relied on `release_unconfirmed`, which could also occur on a slow clean run. The release evidence section below supersedes that criterion. The boot probe compares the binding against the host kernel's boot ID. The rollback fixture exits a child with dirty pages and checks the actual hot journal header before reopening. In JT8 the worker returns `rollback_required` and in JT37 it returns `journal_invalid` instead of recovering. JT38 injects an SQLite abort during reclamation, which must roll back the removal. The first pass of JT18, JT22, JT28 and JT30 failed early on writer contention. Discard those runs. The cold-start fixture now waits for ownership before the first tick because the main loop intentionally detaches after a slow release. Repeating each change then failed on the transfer status or the exact gap offset. JT31 and JT34 reach a different SQLite error instead of rejecting a moved database at the pinned-file check. All 38 changes were detected, including seven on the two-server path.

| ID | Mutation | Failing test |
| --- | --- | --- |
| JT1 | Omit conversation epoch export | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT2 | Omit epoch restoration | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT3 | Skip the importer call to expect_journal | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT4 | Skip release_journal after commitment | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT5 | Drop journal_id from the manifest | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT6 | Replace the kernel boot identity with a constant | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT7 | Remove reader retirement from headless dispatch | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| JT8 | Refuse to defer a read-only rollback to the locked opener | `successor_recovers_hot_rollback_before_identity_check` |
| JT9 | Skip identity verification after acquiring the lock | `replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event` |
| JT10 | Create an empty database when the expected one disappeared | `release_and_reader_operations_reject_unpinned_files` |
| JT11 | Allow retirement with a stale acknowledgment | `retire_only_the_named_reader_at_its_known_ack` |
| JT12 | Remove the last-reader guard | `retire_only_the_named_reader_at_its_known_ack` |
| JT13 | Delete matching reader names in every log | `retire_only_the_named_reader_at_its_known_ack` |
| JT14 | Delete the other reader instead of the requested one | `retire_only_the_named_reader_at_its_known_ack` |
| JT15 | Skip reclamation on retirement | `retire_only_the_named_reader_at_its_known_ack` |
| JT16 | Reset blocker age on every update | `retire_only_the_named_reader_at_its_known_ack` |
| JT17 | Skip blocker discovery when a complete segment appears | `retire_only_the_named_reader_at_its_known_ack` |
| JT18 | Consume a release as verified without an expected ID | `lost_successor_reports_interrupted_transfer_and_unread_tail` |
| JT19 | Leave release proof reusable | `transfer_proof_is_consumed_once_and_interruption_remains_visible` |
| JT20 | Fail to persist an interruption on cold open | `transfer_proof_is_consumed_once_and_interruption_remains_visible` |
| JT21 | Skip writing the release marker | `lost_successor_reports_interrupted_transfer_and_unread_tail` |
| JT22 | Skip checking the marker on reopen | `lost_successor_reports_interrupted_transfer_and_unread_tail` |
| JT23 | Skip subsequent restoration pages | `history_is_lazy_and_open_streams_resume_in_bounded_pages` |
| JT24 | Omit on-demand loading for a late integration retry | `history_is_lazy_and_open_streams_resume_in_bounded_pages` |
| JT25 | Remove the startup page limit | `history_is_lazy_and_open_streams_resume_in_bounded_pages` |
| JT26 | Load closed streams in startup pages | `history_is_lazy_and_open_streams_resume_in_bounded_pages` |
| JT27 | Retain closed streams after polling | `history_is_lazy_and_open_streams_resume_in_bounded_pages` |
| JT28 | Drop the persistent gap from replay | `lost_successor_reports_interrupted_transfer_and_unread_tail` |
| JT29 | Drop the gap from the exit event | `lost_successor_reports_interrupted_transfer_and_unread_tail` |
| JT30 | Replace the verified gap boundary with zero | `lost_successor_reports_interrupted_transfer_and_unread_tail` |
| JT31 | Skip pinned-file validation on release | `release_and_reader_operations_reject_unpinned_files` |
| JT32 | Skip pinned-file validation on claim | `release_and_reader_operations_reject_unpinned_files` |
| JT33 | Skip pinned-file validation on lazy binding lookup | `release_and_reader_operations_reject_unpinned_files` |
| JT34 | Skip pinned-file validation on reader retirement | `release_and_reader_operations_reject_unpinned_files` |
| JT35 | Skip checking reader existence on retirement | `retire_only_the_named_reader_at_its_known_ack` |
| JT36 | Use the first available binding for every lazy lookup | `on_demand_binding_cannot_use_another_stream_or_receipt` |
| JT37 | Disable recognition of SQLITE_READONLY_ROLLBACK | `successor_recovers_hot_rollback_before_identity_check` |
| JT38 | Commit reader removal before updating the retained floor | `retirement_and_reclamation_rollback_together` |

## Pinned directory synchronization after event commit

Use `cargo test --locked --bin herdr -- fresh_receipts_require_the_pinned_directory_after_commit saved_position_survives_loss_of_unsynced_journal_deletion --test-threads=1`. The fresh-receipt test failed on the original writer at `1a371669`. With an invalid sync target, the transaction must be visible locally and the caller must get `retry_storage`. Restoring the descriptor and retrying returns the original positions. Checking visibility separates a misplaced pre-commit barrier from the required post-commit barrier. The existing DC3 test still covers duplicate-only retries. See the acceptance notes for the separate syscall injection that reproduces SQLite's silent skip.

Each of the following changes to `Store::commit` was tested alone on the full binary target. All five failed in `fresh_receipts_require_the_pinned_directory_after_commit`.

| ID | Change | Observed failure |
| --- | --- | --- |
| DS1 | Restore the previous duplicate-only condition | Fresh append returned 1 |
| DS2 | Sync only transactions with a checkpoint | Fresh append returned 1 |
| DS3 | Sync only transactions without a checkpoint | Batch returned positions 2 and 3 |
| DS4 | Discard the sync error | Fresh append returned 1 |
| DS5 | Move the barrier before SQLite commit | Visible head remained 0 instead of 1 |

## Claude checkpoint history and hook deadlines

Starting at `cde49d82` plus this change, run each modification alone on disk in the full repository. Run `cargo test --locked --bin herdr -- claude_ids_are_atomic claude_history_survives pending_claude_block_is_only --test-threads=1` before and after, and the individual witness for each change. For the sender use `python3 -B -m unittest scripts.test_agent_event_sender` on every change. The six earlier witness checks are separate from this count. All 20 Rust and 14 sender changes below were detected. SG14 repeats the earlier JF37 failure limit against the revised loop.

The storage test aborts both insertion and deletion with a stale revision, checks log isolation, and corrupts counts and keys separately. The history test reopens 400 input/reply pairs, seeds an inline schema-2 checkpoint, writes more records, reopens again and replays old IDs. Only one fresh reply can follow sequence 400. Exercise both kinds of exit. The pending test reopens before and after matching tool proof with and without a previous safe checkpoint. Deadline tests fragment a matching receipt and advance a controlled clock. The hook entry test inspects actual sleep calls for both entry modes. A process timeout alone does not count.

| ID | Mutation | Failing test |
| --- | --- | --- |
| CG1 | Drop new input UUIDs | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG2 | Drop new block keys | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG3 | Skip the initial inline-key import | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG4 | Discard in-memory input IDs after serialization | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG5 | Discard in-memory block keys after serialization | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG6 | Remove log isolation when restoring IDs | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG7 | Ignore duplicate ID history entries | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG8 | Skip input count verification | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG9 | Skip block count verification | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG10 | Delete every stream's keys when one closes | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG11 | Retain all keys on close | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG12 | Skip inserting ID batches | `claude_ids_are_atomic_scoped_validated_and_removed_only_at_close` |
| CG13 | Omit reader restoration | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG14 | Omit IDs from the checkpoint commit | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG15 | Persist candidate IDs past an unresolved boundary | `pending_claude_block_is_only_a_position_until_tool_proof` |
| CG16 | Do not rewind the pending reader to its safe checkpoint | `pending_claude_block_is_only_a_position_until_tool_proof` |
| CG17 | Retain the reader after descriptor loss | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG18 | Keep already committed keys in the next delta | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG19 | Skip version-2 table migration | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| CG20 | Retain the reader after a pinned drain | `claude_history_survives_compact_checkpoints_and_repeated_old_rows` |
| SG1 | Skip the connect budget | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| SG2 | Skip the send budget | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| SG3 | Skip the receive budget | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| SG4 | Accept a zero remaining budget | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| SG5 | Restart the timeout on each fragment | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| SG6 | Accept an unterminated receipt on EOF | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| SG7 | Sleep and retry on synchronous hook failure | `test_hook_entry_defers_retry_to_resume` |
| SG8 | Report success on the sender's transient failure | `test_hook_entry_defers_retry_to_resume` |
| SG9 | Count pending files as quarantined | `test_quarantine_status_does_not_consume_files` |
| SG10 | Run stage cleanup in status mode | `test_quarantine_status_does_not_consume_files` |
| SG11 | Route every hook through startup retry | `test_hook_entry_defers_retry_to_resume` |
| SG12 | Disable retry on explicit startup replay | `test_hook_entry_defers_retry_to_resume` |
| SG13 | Charge successful snapshots with concurrent arrivals against the retry limit | `test_successful_snapshots_do_not_exhaust_retry_budget` |
| SG14 | Allow four transient failures on startup | `test_hook_entry_defers_retry_to_resume` |

### Writer lock escalation and handoff diagnostics

Each probe changed one production site in an isolated copy of `42b254eb` plus this patch. The complete Cargo targets used the same production wiring as the controls. For LW1, LW2 and LW17 run `env -u HERDR_SESSION cargo test --locked --test live_handoff -- <witness> --test-threads=1`. For the rest use `cargo test --locked --bin herdr -- <witness> --test-threads=1`. Each group passed before mutation and after restoration. All 19 changes failed at the intended assertion. Build failures and harness timeouts do not count.

The degraded transfer checks the received error separately from the local lock error. The release and fence fixtures retain their reply channels with an independent two-second cutoff. An unbounded wait therefore fails an assertion within the test. SQLite's close callback checks the lock through a second descriptor. The escalation test holds a real lock and drives ordinary polls through failure and recovery without a triggering RPC.

| ID | Production change | Failing test |
| --- | --- | --- |
| LW1 | Omit journal_error from the outgoing manifest | `live_handoff_preserves_journal_error_without_a_known_id` |
| LW2 | Discard journal_error at successor bootstrap | `live_handoff_preserves_journal_error_without_a_known_id` |
| LW3 | Join the writer after requesting release | `release_does_not_join_a_stalled_writer` |
| LW4 | Drop the writer lock before closing SQLite | `connection_close_still_owns_the_writer_lock` |
| LW5 | Wait indefinitely for a fence reply | `handoff_survives_contention_corruption_worker_exit_and_timeout` |
| LW6 | Block on the status mutex in the capability query | `journal_info_never_waits_for_the_status_publisher` |
| LW7 | Wait indefinitely for release confirmation | `release_does_not_join_a_stalled_writer` |
| LW8 | Keep SQLite’s default busy timeout during read-only inspection | `inspect_does_not_wait_for_a_stalled_exclusive_transaction` |
| LW9 | Do not classify SQLITE_BUSY during inspection as writer contention | `inspect_does_not_wait_for_a_stalled_exclusive_transaction` |
| LW10 | Exclude exactly 10 seconds from the escalation boundary | `writer_wait_resets_on_a_different_failure_and_preserves_the_grace_period` |
| LW11 | Carry contention across a different open error | `writer_wait_resets_on_a_different_failure_and_preserves_the_grace_period` |
| LW12 | Omit escalation details | `writer_wait_resets_on_a_different_failure_and_preserves_the_grace_period` |
| LW13 | Use the cold-open diagnosis on takeover | `stalled_predecessor_escalates_then_recovers_without_stealing_the_lock` |
| LW14 | Omit action_required | `stalled_predecessor_escalates_then_recovers_without_stealing_the_lock` |
| LW15 | Restart the wait clock on every open attempt | `stalled_predecessor_escalates_then_recovers_without_stealing_the_lock` |
| LW16 | Remove the unavailable disposition for writer_lock_stalled | `ingestion_errors_distinguish_repair_registration_review_and_retry` |
| LW17 | Discard handoff_error in the capability response | `live_handoff_preserves_journal_error_without_a_known_id` |
| LW18 | Omit the reason for escalation | `writer_wait_resets_on_a_different_failure_and_preserves_the_grace_period` |
| LW19 | Remove the once-per-episode warning latch | `writer_wait_resets_on_a_different_failure_and_preserves_the_grace_period` |

### Refusing a newer database

Run `cargo test --locked --bin herdr future_schema`. Each change below was applied alone in the production `Store::open_expected` and reverted. The unmodified control passed before and after the probes. All three failed in `future_schema_is_rejected_before_journal_configuration` on the full binary test target.

| ID | Change | Observed failure |
| --- | --- | --- |
| SC1 | Delete the version check | Opening schema 4 succeeded instead of returning `journal_invalid`. |
| SC2 | Move journal configuration before the check | SQLite rewrote the WAL database despite the eventual refusal. The byte comparison failed. |
| SC3 | Return `retry_storage` for an unsupported version | The explicit `journal_invalid` assertion failed. |

The test uses a committed reply with reader acknowledgment 0 under both DELETE and WAL, checks ordinary and identity-pinned opens and reads the preserved event through a read-only connection. Run `env -u HERDR_SESSION cargo test --locked --test live_handoff -- journal --test-threads=1` for the separate process boundary. `live_handoff_rejects_future_journal_without_losing_the_pane` previously observed the outgoing error and the successor's manifest-seeded status. That alone could not prove a second probe. The current fixture also issues a journal read against each server, checks the transferred diagnostic independently and compares the pane ID, bytes, mtime and directory listing. The exclusive-lock companion distinguishes raw version rejection from an attempted SQLite identity read. The worker test `replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event` distinguishes preliminary inspection from the locked identity check using an unrelated pinned ID while the original writer still holds the file lock. `pending_release_requires_exclusive_reopen_and_matching_identity` guards missing release evidence at the worker boundary. The acceptance guide records the historical binary round trips separately.

### Release evidence, readiness and reader retirement

Each variant below changed one production behavior in the full tree based on `06039302` plus this patch. The unmodified controls ran before and after every group. Use `env -u HERDR_SESSION cargo test --locked --test live_handoff -- <witness> --test-threads=1` for HR1–HR6 and HR24 and `cargo test --locked --bin herdr -- <witness> --test-threads=1` for the remaining rows. Each failure was checked at its assertion. Four entries repeat existing probes after the change to handoff diagnostics.

JT4 now checks the source notice separately from the transfer result. The fixture waits for natural exit before dropping the server handle. The companion test `live_handoff_recovers_pending_journal_release_after_old_process_exits` holds a reserved SQLite lock until that exit. It must see `pending`, then `recovered`, and must deliver both replies. HR17 supplies a valid peer with false confirmation. Removing the guard advances the floor from 0 to 256. Discard the earlier weaker run that failed on a missing peer. HR24 sees an unknown notice instead of a queued or confirmed request. The cold-open test inspects flags before any worker job. The migration test compares the entire foreign schema 1 file and independently opens it for a valid migration afterward.

| ID | Change | Failing test |
| --- | --- | --- |
| HR1 | Drop journal_error at export (LW1) | `live_handoff_preserves_journal_error_without_a_known_id` |
| HR2 | Ignore journal_error at import (LW2) | `live_handoff_preserves_journal_error_without_a_known_id` |
| HR3 | Replace release_journal with an explicit failure byte | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| HR4 | Do not announce a release notice for a known ID | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| HR5 | Skip delivery of the notice to the successor worker | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| HR6 | Replace kernel peer attribution with zeroes | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| HR7 | Join the writer on the main loop (LW3) | `release_does_not_join_a_stalled_writer` |
| HR8 | Treat a release timeout as failure | `release_does_not_join_a_stalled_writer` |
| HR9 | Allow a missing or failed notice to count as pending | `pending_release_requires_exclusive_reopen_and_matching_identity` |
| HR10 | Report recovery before obtaining the lock and checking the ID | `pending_release_requires_exclusive_reopen_and_matching_identity` |
| HR11 | Do not classify a pending release after locked recovery | `pending_release_requires_exclusive_reopen_and_matching_identity` |
| HR12 | Hide the cold checking state | `journal_capabilities_require_a_successful_open` |
| HR13 | Allow durable flags without an opened journal ID | `journal_capabilities_require_a_successful_open` |
| HR14 | Map a missing file during inspection to retry_storage | `inspection_reports_a_missing_database_in_an_existing_directory` |
| HR15 | Remove the locked identity check | `foreign_v1_is_rejected_before_any_migration` |
| HR16 | Move the locked identity check after migration | `foreign_v1_is_rejected_before_any_migration` |
| HR17 | Allow confirm=false | `retire_only_the_named_reader_at_its_known_ack` |
| HR18 | Invent a caller when peer credentials are unavailable | `retire_only_the_named_reader_at_its_known_ack` |
| HR19 | Remove the persistent history bound | `retirement_audit_is_atomic_and_bounded` |
| HR20 | Skip the retirement audit insert | `retirement_audit_is_atomic_and_bounded` |
| HR21 | Report zero events reclaimed after advancing the floor | `retire_only_the_named_reader_at_its_known_ack` |
| HR22 | Forget retirement history when reopening | `retire_only_the_named_reader_at_its_known_ack` |
| HR23 | Commit deletion and reclamation before audit insertion | `retirement_audit_is_atomic_and_bounded` |
| HR24 | Delete the entire source release and notification block (JT4) | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |

### Header admission, recovery rehearsal and outbox isolation

Run the named tests on the complete repository targets. Use `cargo test --locked --bin herdr -- <witness> --test-threads=1` and `python3 -B -m unittest scripts.test_agent_event_sender.Sender.<witness>`. These probes used independent copies of the production files based on `6c61b69e` plus this patch, changing one behavior per run. All controls passed before and after their groups. Test assertions detected all 26 Rust and 13 Python variants. These counts include repeats of earlier controls.

The old WAL-to-DELETE reopening expectation contradicted the refusal contract. DC2 now exercises mode configuration on a private connection set to MEMORY. DC6 detects an incompatible writer mode on creation. The earlier SC2 order probe is historical. Moving the second check can no longer reach a WAL database because the raw gate runs first. The isolated observer counts actual SQLite opens (zero required on unsupported headers). The inotify assertions include transient sidecar creation and removal. Dropping the locked recovery rehearsal or ignoring its verdict altered the original database despite a final identity rejection. The power-cut fixture restores the captured sidecar with mode 0600 so that it reaches SQLite recovery. Its simulated loss isolates the SQLite unlink barrier. A separate probe checks the additional application directory sync.

The initial outbox digest mutation survived because the corrupted sample also failed metadata validation. The corrected sample is an otherwise valid event with the wrong digest. The tests also deliver an event published during a damaged snapshot and retain the exact bad bytes.

| ID | Change | Failing test |
| --- | --- | --- |
| PF1 | Skip the raw check before read-only inspection | `wal_and_wal_sidecars_are_rejected_without_transient_files` |
| PF2 | Skip the raw check after acquiring the writer lock | `wal_and_wal_sidecars_are_rejected_without_transient_files` |
| PF3 | Ignore the SQLite signature | `preflight_checks_each_header_field_before_sqlite` |
| PF4 | Ignore the format write byte at offset 18 | `preflight_checks_each_header_field_before_sqlite` |
| PF5 | Ignore the format read byte at offset 19 | `preflight_checks_each_header_field_before_sqlite` |
| PF6 | Ignore the big-endian header schema version | `preflight_checks_each_header_field_before_sqlite` |
| PF7 | Accept a 99-byte header | `preflight_checks_each_header_field_before_sqlite` |
| PF8 | Accept a stray WAL file | `wal_and_wal_sidecars_are_rejected_without_transient_files` |
| PF9 | Accept a stray shared memory file | `wal_and_wal_sidecars_are_rejected_without_transient_files` |
| PF10 | Ignore a substituted database inode during preflight | `preflight_checks_each_header_field_before_sqlite` |
| PF11 | Open the original without rehearsing recovery | `successor_recovers_hot_rollback_before_identity_check` |
| PF12 | Skip validating the recovered view | `successor_recovers_hot_rollback_before_identity_check` |
| PF13 | Skip pinned ID comparison on the opened database | `foreign_v1_is_rejected_before_any_migration` |
| PF14 | Accept schema 4 after recovery | `recovered_image_is_validated_even_when_the_header_passed` |
| PF15 | Skip the base table check before migration | `cold_open_never_migrates_an_unrelated_version_one_database` |
| PF16 | Skip the second main inode check after recovery rehearsal | `rollback_probe_rejects_a_substituted_main_or_journal` |
| PF17 | Skip private file checks on the rollback journal | `rollback_probe_rejects_a_substituted_main_or_journal` |
| PF18 | Only query journal mode (DC2) | `configuration_restores_delete_on_a_private_connection` |
| PF19 | Request WAL on configuration (DC6) | `configuration_restores_delete_on_a_private_connection` |
| PF20 | Skip exclusive writer acquisition | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| PF21 | Hide the rollback journal during preview | `successor_recovers_hot_rollback_before_identity_check` |
| PF22 | Skip the rollback inode recheck after preview | `rejected_header_never_opens_sqlite_and_recovery_rechecks_sidecar_identity` |
| PF23 | Move the inspection gate after SQLite open | `rejected_header_never_opens_sqlite_and_recovery_rechecks_sidecar_identity` |
| PF24 | Move the writer gate after SQLite open | `rejected_header_never_opens_sqlite_and_recovery_rechecks_sidecar_identity` |
| PF25 | Restore FULL instead of EXTRA in the VFS deletion model (DC1) | `saved_position_survives_loss_of_unsynced_journal_deletion` |
| PF26 | Remove the pinned directory sync before returning event positions | `fresh_receipts_require_the_pinned_directory_after_commit` |
| PB1 | Abort the snapshot at the first invalid file | `test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals` |
| PB2 | Skip the final check for concurrent arrivals after a damaged snapshot | `test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals` |
| PB3 | Hide local file errors from the caller | `test_private_spool_and_metadata_are_checked_on_reopen` |
| PB4 | Parse local files without ownership and digest validation | `test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals` |
| PB5 | Ignore the pending file digest | `test_private_spool_and_metadata_are_checked_on_reopen` |
| PB6 | Trust an existing name without checking its contents | `test_existing_damaged_file_cannot_count_as_durable_publication` |
| PB7 | Skip republication if the duplicate disappeared | `test_disappearing_duplicate_is_published_again` |
| PB8 | Accept request IDs outside the receiver's u64 range | `test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals` |
| PB9 | Delete damaged pending facts | `test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals` |
| PB10 | Accept a status other than saved | `test_only_a_matching_positive_commit_receipt_releases_the_event` |
| PB11 | Stop after quarantining one permanent error | `test_permanent_errors_are_isolated_with_reason_and_do_not_block_followers` |
| PB12 | Skip file type, owner and access checks | `test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals` |
| PB13 | Skip validation of parsed pending metadata | `test_private_spool_and_metadata_are_checked_on_reopen` |

### Legacy import, journal publication and sender recovery

This pass applied 49 individual perturbations to production code based on `83161790` plus the corresponding fixes. Each isolated source tree used the full unmodified Cargo target or Python test module with one mutation at a time and passing controls before and after each group. The counts include repeat probes of existing defenses. The Rust tests failed on assertions and the Python tests failed or raised errors. Compilation failures and generic timeouts do not count.

Unset `HERDR_SESSION`. For the historical executable tests, set `HERDR_TEST_FIRST_ROUND` to a trusted debug build of `1cf98a86`. Use `env -u HERDR_SESSION cargo test --locked --test live_handoff -- <name> --test-threads=1` for live tests, `cargo test --locked --bin herdr -- <name> --test-threads=1` for the other Rust tests and `python3 -B -m unittest scripts.test_agent_event_sender` for the sender.

The exclusive-lock test originally read the database after taking the POSIX lock. Closing that extra descriptor unlocked the file. Take the snapshot first. Without the version gate or writer preflight, the real server now returns `writer_busy` where the test requires `journal_invalid`. The WAL case independently checks bytes, mtime and directory entries. PF tests monitor even transient sidecars. The receipt fixture now supplies a valid saved result with only the correlation ID wrong. The stall test counts actual tracing events. The first-round test checks original-instance reuse, an intervening reply and a second transfer back to the same build.

| ID | Change | Failing witness |
| --- | --- | --- |
| RC1 | Ignore child PID in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC2 | Ignore child birth in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC3 | Ignore boot ID in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC4 | Ignore foreground PID in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC5 | Ignore foreground birth in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC6 | Ignore CLI in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC7 | Ignore native session in imported epoch lookup | `imported_epoch_requires_one_exact_live_binding` |
| RC8 | Choose an epoch despite conflicting candidates | `imported_epoch_requires_one_exact_live_binding` |
| RC9 | Include a faulted binding | `imported_epoch_requires_one_exact_live_binding` |
| RC10 | Include a closed binding | `imported_epoch_requires_one_exact_live_binding` |
| RC11 | Leave a failed import paused instead of closing it with a gap | `imported_epoch_requires_one_exact_live_binding` |
| RC12 | Recover a known zero as though it were omitted | `managed_pty_recovers_offline_and_reopens_exclusively` |
| RC13 | Discard the recovered epoch | `managed_pty_recovers_offline_and_reopens_exclusively` |
| RC14 | Leave a changed inode paused without a pinned descriptor on import | `managed_pty_recovers_offline_and_reopens_exclusively` |
| RC15 | Hide the byte boundary of permanent source faults on replay | `permanent_source_fault_exposes_gap_on_every_replay` |
| RC16 | Keep the SQLite busy timeout during cold open | `cold_sqlite_contention_is_bounded_and_classified` |
| RC17 | Skip the reservation probe for a SQLite-only writer | `cold_sqlite_contention_is_bounded_and_classified` |
| RC18 | Treat SQLite lock contention as a storage error | `cold_sqlite_contention_is_bounded_and_classified` |
| RC19 | Log every stalled retry (LW19b) | `one_actual_alarm_per_lock_episode` |
| RC20 | Hide the expected journal ID during a stall | `stalled_predecessor_escalates_then_recovers_without_stealing_the_lock` |
| RC21 | Allow replacement in directory publication | `initialization_cannot_replace_an_existing_empty_directory` |
| RC22 | Publish the directory before opening SQLite | `interrupted_first_schema_never_publishes_an_empty_journal` |
| RC23 | Retain unknown provenance across a conversation clear | `agent_conversation_clears_replies_and_requests` |
| RC24 | Ignore the missing epoch during pane import | `live_handoff_first_round_returns_to_original_journal` |
| RC25 | Omit raw schema version validation | `live_handoff_checks_future_journal_before_sqlite_even_if_exclusively_locked` |
| RC26 | Remove writer preflight before SQLite | `live_handoff_checks_future_journal_before_sqlite_even_if_exclusively_locked` |
| RC27 | Skip release and report a failed notice (JT4) | `live_handoff_reopens_owned_journal_before_resuming_the_same_turn` |
| RC28 | Report verified when release evidence is missing | `pending_release_requires_exclusive_reopen_and_matching_identity` |
| RC29 | Remove preflight from read-only inspection | `wal_and_wal_sidecars_are_rejected_without_transient_files` |
| RC30 | Skip epoch resolution in the worker | `live_handoff_first_round_returns_to_original_journal` |
| RC31 | Omit staging directory sync | `initialization_sync_failure_never_authorizes_an_unsynced_retry` |
| RC32 | Omit parent directory sync | `initialization_sync_failure_never_authorizes_an_unsynced_retry` |
| RC33 | Disregard failed parent directory sync | `initialization_sync_failure_never_authorizes_an_unsynced_retry` |
| RC34 | Skip preliminary identity inspection at the worker call site | `replacement_reopens_the_checked_log_and_replays_an_unacknowledged_event` |
| RC35 | Forward the provisional local epoch on the next handoff | `live_handoff_first_round_returns_to_original_journal` |
| RC36 | Initialize an absent journal despite a pinned ID | `pinned_does_not_create_after_loss_of_the_directory` |
| RS1 | Use the hook timeout on resume | `test_resume_allows_slow_complete_receipt` |
| RS2 | Use the drain timeout on synchronous hooks | `test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact` |
| RS3 | Propagate receipt parse or correlation errors | `test_bad_wire_receipt_is_retained_without_blocking_the_next_fact` |
| RS4 | Accept a non-object top-level response | `test_bad_wire_receipt_is_retained_without_blocking_the_next_fact` |
| RS5 | Assume error is an object | `test_bad_wire_receipt_is_retained_without_blocking_the_next_fact` |
| RS6 | Assume result is an object | `test_bad_wire_receipt_is_retained_without_blocking_the_next_fact` |
| RS7 | Accept unvalidated quarantine reasons | `test_bad_wire_receipt_is_retained_without_blocking_the_next_fact` |
| RS8 | Act on an error alongside a result | `test_ambiguous_and_out_of_range_receipts_cannot_consume_pending` |
| RS9 | Accept a sequence beyond u64 | `test_ambiguous_and_out_of_range_receipts_cannot_consume_pending` |
| RS10 | Skip checking the action type | `test_ambiguous_and_out_of_range_receipts_cannot_consume_pending` |
| RS11 | Release the sender lock with a concurrent arrival stranded | `test_wrong_receipt_does_not_strand_a_concurrent_hook` |
| RS12 | Let damaged pending data escape the CLI error handler | `test_damaged_hook_reports_review_without_traceback` |
| RS13 | Ignore the response correlation ID | `test_receipt_cannot_cross_calls_and_spool_is_synced_first` |

## Rollback preview without a plaintext copy

The view replaces the temporary directory used when PF11, PF12, PF21 and PF22 were first audited. The full `herdr` binary test target includes the production VFS, writer and application. Each mutation changes a single production site in a separate checkout of the same source. Run `unset HERDR_SESSION` and `cargo nextest run --locked --bin herdr -E 'test(killed_preview) | test(successor_recovers_hot_rollback) | test(playback_requires_exact) | test(preview_is_thread_private)'` for the controls. Count only failures in the named witness after successful compilation.

A child spills a transaction with a dirty identity page. A second child receives SIGKILL on completion of the preview identity query. The parent watches for transient directory activity, checks both original files byte for byte after rejection and then reopens with the correct identity. The old disk-copy implementation fails the observer check. In a separate syscall trace the child opened the original pair and took the exclusive lock without creating a file. The concurrent callback test covers four independent views. The real recovery test checks the committed reply after takeover.

| ID | Mutation | Witness |
| --- | --- | --- |
| RV1 | Skip rollback preview before opening the live store | `killed_preview_leaves_no_plaintext_copy_or_directory_activity` |
| RV2 | Drop the expected identity during preview | `successor_recovers_hot_rollback_before_identity_check` |
| RV3 | Hide the journal from the preview pager | `successor_recovers_hot_rollback_before_identity_check` |
| RV4 | Discard the restored page mapping | `successor_recovers_hot_rollback_before_identity_check` |
| RV5 | Trust the last journal read without matching the actual playback bytes | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV6 | Accept a page prefix as a complete replay | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV7 | Accept an unaligned destination | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV8 | Accept a non-power-of-two page | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV9 | Mix page sizes within one preview | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV10 | Reuse a consumed journal read | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV11 | Allow a nested preview to replace the active view | `preview_is_thread_private_and_rejects_other_files` |
| RV12 | Accept a different main database name | `preview_is_thread_private_and_rejects_other_files` |
| RV13 | Allow an unknown auxiliary file in the access callback | `preview_is_thread_private_and_rejects_other_files` |
| RV14 | Report success deleting an unrelated file | `preview_is_thread_private_and_rejects_other_files` |
| RV15 | Accept a write to the journal handle | `preview_is_thread_private_and_rejects_other_files` |
| RV16 | Truncate through the journal handle | `preview_is_thread_private_and_rejects_other_files` |
| RV17 | Keep a virtually deleted journal visible | `preview_is_thread_private_and_rejects_other_files` |
| RV18 | Ignore a virtual database truncation | `preview_is_thread_private_and_rejects_other_files` |
| RV19 | Initialize the C buffer to 0xaa and omit the view zero fill together | `preview_is_thread_private_and_rejects_other_files` |
| RV20 | Remove the lower and upper bounds on page size | `playback_requires_exact_journal_bytes_and_complete_pages` |
| RV21 | Install the preview VFS as SQLite's default | `successor_recovers_hot_rollback_before_identity_check` |

The first RV8 probe also mismatched the preceding read length. Removing the power-of-two test survived because the length check rejected the write. The corrected witness reads exactly 513 bytes before offering all 513 bytes for playback. RV20 uses aligned, all-zero extension pages so that an unrelated journal read cannot reject them.

## Journal open retry scheduling

Run `unset HERDR_SESSION` and `cargo nextest run --locked --bin herdr -E 'test(preview_failure_throttles) | test(reserved_writer_backoff) | test(opening_errors_log)'`. The tests use the worker's monotonic clock parameter to exercise exact deadlines without waiting for wall time. The first test spills a real transaction in a child and verifies that read-only inspection requests rollback. The second holds a SQLite write reservation without taking the writer file lock. The last captures tracing fields. Each mutation changes one production site on the full binary test target.

| ID | Mutation | Witness |
| --- | --- | --- |
| OR1 | Let ticks, requests and fences bypass the retry deadline | `preview_failure_throttles_ticks_calls_and_fences` |
| OR2 | Let the backoff skip the ten-second contention probe | `reserved_writer_backoff_preserves_the_ten_second_alarm_and_poll_recovery` |
| OR3 | Block the first eligible attempt at the exact deadline | `reserved_writer_backoff_preserves_the_ten_second_alarm_and_poll_recovery` |
| OR4 | Raise the delay cap to sixteen seconds | `opening_errors_log_one_reason_and_back_off_even_when_the_cause_changes` |
| OR5 | Warn on every failed attempt | `opening_errors_log_one_reason_and_back_off_even_when_the_cause_changes` |
| OR6 | Omit the structured reason field | `opening_errors_log_one_reason_and_back_off_even_when_the_cause_changes` |
| OR7 | Keep the initial delay on repeated failures | `opening_errors_log_one_reason_and_back_off_even_when_the_cause_changes` |
| OR8 | Leave the pending deadline in effect on release | `release_notice_reopens_in_the_same_job_even_at_maximum_backoff` |
| OR9 | Carry the eight-second delay across a pending release with the lock still held | `release_notice_reopens_in_the_same_job_even_at_maximum_backoff` |

Run `unset HERDR_SESSION` and `cargo nextest run --locked --bin herdr -E 'test(release_notice_reopens)'`. The clock stops at the ten-second escalation. With the lock available the test only observes cached status after sending the byte or EOF. A second open must then fail with `writer_busy`. With the old lock held the test checks that the alarm survives and probes at 249 and 250 ms.

## Rollback boundaries, legacy manifests and sender retries

Each row changes one production site. The Rust cases use the full binary or live integration test target, the sender cases use the repository script and unittest suite. The unmodified controls passed before and after each group. For the manifest probes unset both `HERDR_SESSION` and `HERDR_TEST_FIRST_ROUND` so the test must use the built-in older-format fixture. Run `cargo nextest run --locked --test live_handoff -E 'test(first_round_returns)'`, `cargo nextest run --locked --bin herdr -E 'test(holes_and_truncated) | test(sqlite_callback_catches) | test(ignored_callback_error)'` and `python3 -m unittest scripts.test_agent_event_sender`.

| ID | Mutation | Witness |
| --- | --- | --- |
| VB1 | Omit zero initialization in the view | `holes_and_truncated_replay_pages_match_a_real_file` |
| VB2 | Forget the original-file length limit on truncation | `holes_and_truncated_replay_pages_match_a_real_file` |
| VB3 | Preserve a mapped page's discarded suffix | `holes_and_truncated_replay_pages_match_a_real_file` |
| VB4 | Accept an otherwise valid preview after an ignored callback panic | `ignored_callback_error_still_prevents_authorizing_recovery` |
| VB5 | Skip setting the callback panic flag | `sqlite_callback_catches_panic_and_marks_preview_unusable` |
| VB6 | Remove the unwind guard from the C read callback | `sqlite_callback_catches_panic_and_marks_preview_unusable` |
| LEG1 | Export a temporary epoch on the second transfer | `live_handoff_first_round_returns_to_original_journal` |
| LEG2 | Ignore the missing epoch on import | `live_handoff_first_round_returns_to_original_journal` |
| Sender M10 | Keep deferred receipts after a transport error | `test_deferred_receipt_and_transport_failure_consume_resume_budget` |
| Sender M11 | Omit damaged paths from the deferred set | `test_deferred_and_damaged_pending_do_not_spin` |
| OB1 | Let a busy resume report an empty queue | `test_resume_distinguishes_busy_and_damage_from_bad_stdin` |
| OB2 | Classify invalid input as outbox damage | `test_resume_distinguishes_busy_and_damage_from_bad_stdin` |
| OB3 | Classify outbox damage as invalid input | `test_damaged_hook_reports_review_without_traceback` |
| OB4 | Ignore the invalid receipt limit | `test_malformed_receipt_budget_survives_reopen_and_duplicate_publish` |
| OB5 | Publish a new pending file beside an existing retry | `test_malformed_receipt_budget_survives_reopen_and_duplicate_publish` |
| OB6 | Let duplicate publication restart a quarantined operation | `test_retry_yields_first_slot_and_quarantine_stops_republication` |
| OB7 | Restore first-slot priority to old invalid receipts | `test_retry_yields_first_slot_and_quarantine_stops_republication` |
| OB8 | Omit directory sync after updating the retry count | `test_receipt_counter_rename_is_durable_and_preserves_bytes_on_failure` |
| OB9 | Remove digest verification from the new filename parser | `test_private_spool_and_metadata_are_checked_on_reopen` |
| OB10 | Reset the count on every invalid receipt | `test_malformed_receipt_budget_survives_reopen_and_duplicate_publish` |

VB1, VB2 and VB3 first differed from the reference file at offsets 1536, 1024 and 543 respectively. RV19 now needs both substitutions because either zero fill masks the other. The nonzero initializer keeps the Rust slice initialized. The short read left five bytes of 0xaa. VB1 separately exercises direct view reads with a nonzero buffer. VB6 aborted only the isolated test process with SIGABRT. VB4 returned success after a caught fault. LEG1 produced `instance_conflict` on the original instance. M10 checks the actual deferred set before another pass. M11 checks membership directly so the mutation cannot strand the test in a loop.

## Process ownership, outbox and recovery follow-up

The Linux audit on the durable branch ran 39 single changes. All controls passed and all 39 changes failed. A separate source tree selected one change per process. Bypassing the callback wrapper also skips its fault injector. The direct callback test detects each bypass by assertion failure. The shared no-op implementation covers sync, lock and unlock. The production binary had no fault injection symbol. Four Python changes used private module copies and temporary outboxes.

| ID | Removed or changed guard | Failing test |
| --- | --- | --- |
| FU1 | Read the current file length at retirement | `finished_successor_cannot_extend_retired_stream` |
| FU2 | Ignore growth during a failed retirement transaction | `writer_wait_cannot_extend_retired_stream` |
| FU3–4 | Omit the replay gap or the exit gap | `finished_successor_cannot_extend_retired_stream` |
| FU5 | Treat a pane exit notification as proof of death | `stopped_agent_is_not_an_exit` |
| FU6 | Ignore the zombie state | `slash_exit_and_pane_close_drain_before_binding_changes` |
| FU7–8 | Forget the stopped state or skip updating the in-memory epoch | `foreground_return_continues_the_same_stream` |
| FU9–14 | Preserve an earlier lock clock, omit action required, stop polling, bypass the deadline, ignore a cached refusal or omit its storage | `super_journal_backs_off_and_restarts_the_lock_clock` |
| FU15–17 | Return a protocol code for a rejected fact, reject an unsupported version as a fact, or treat a busy journal as rejection | `python_sender_distinguishes_a_rejected_fact_from_a_busy_journal` |
| FU18–20 | Accept changed receipt bytes, allow an unoffered acknowledgment or bypass the writer lock | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| FU21 | Skip persisting the resumed epoch | `foreground_return_continues_the_same_stream` |
| FU22–35 | Bypass panic containment in full, open, access, delete, read, write, truncate, size, close, noop, reserved, control, sector and device respectively | `all_fourteen_preview_callbacks_contain_panics` |
| FU36–37 | Ignore the response ID or the disposition on a legacy invalid request | `test_only_correlated_ingest_rejection_can_quarantine` |
| FU38 | Retry a correlated rejection indefinitely | `test_rejected_ingest_does_not_block_thirteen_later_events` |
| FU39 | Charge a server outage to one receipt | `test_incomplete_or_unavailable_reply_never_spends_receipt_budget` |
| FU40 (6B) | Keep the original epoch when a suspended process returns before its first session binding | `fresh_binding_preserves_boundary_across_restart` |

On 6B, FU40 also reproduced a missing first binding before the epoch adjustment. The stored session was null instead of `main`.

The CF rows below describe the earlier revision. FU9–14 supersede the manual polling policy of CF11–12. The callback test in FU22–35 replaces the narrower CF15–18 fixture. CF22–29 now require actual process loss or a zombie. The old exit fixture verifies replies during live ownership and FU1–4 check the separate case of unverified growth. Earlier live feed checks remain independent of the durable stream.

## Rollback, handoff and outbox closing checks

The following 21 Linux mutations exclude the corrected RV19 experiment. Each row was exercised separately on the binary, CLI or sender tests. The original failing fixtures also serve as witnesses for restoring the old behavior. The callback tests injected a panic inside the function called through the SQLite method table and bypassed the unwind guard on one call per process. Each of the four processes terminated with SIGABRT.

| ID | Mutation | Witness |
| --- | --- | --- |
| CF1 | Remove POWERSAFE_OVERWRITE from the preview | `rollback_matches_unix_sqlite_byte_for_byte` |
| CF2 | Apply backoff before the absent first-creation fence | `failed_first_create_does_not_pin_an_absent_journal_at_handoff` |
| CF3 | Return an empty object on EOF | `test_incomplete_or_unavailable_reply_never_spends_receipt_budget` |
| CF4 | Charge an undecodable frame to the receipt budget | `test_incomplete_or_unavailable_reply_never_spends_receipt_budget` |
| CF5 | Drop the transient classification of `invalid_request` | `test_incomplete_or_unavailable_reply_never_spends_receipt_budget` |
| CF6 | Drop the transient classification of `server_unavailable` | `test_incomplete_or_unavailable_reply_never_spends_receipt_budget` |
| CF7 | Keep deferred paths after a retry or unavailable response | `test_deferred_then_unavailable_bounds_request_count` |
| CF8 | Resolve a super-journal alias through the virtual WAL lookup | `super_journal_suspends_polling_until_manual_repair` |
| CF9 | Omit the super-journal marker on refused access | `super_journal_needs_review_before_real_recovery` |
| CF10 | Leave playback active after virtual journal deletion | `preview_is_thread_private_and_rejects_other_files` |
| CF11 | Route manual review through ordinary open retry | `super_journal_suspends_polling_until_manual_repair` |
| CF12 | Leave worker polling enabled during review | `super_journal_suspends_polling_until_manual_repair` |
| CF13 | Clear the required-action flag during review | `super_journal_suspends_polling_until_manual_repair` |
| CF14 | Drop the unavailable disposition for super-journal review | `ingestion_errors_distinguish_repair_registration_review_and_retry` |
| CF15 | Bypass panic containment on xWrite | `write_truncate_sync_and_lock_contain_panics` |
| CF16 | Bypass panic containment on xTruncate | `write_truncate_sync_and_lock_contain_panics` |
| CF17 | Bypass panic containment on xSync | `write_truncate_sync_and_lock_contain_panics` |
| CF18 | Bypass panic containment on xLock | `write_truncate_sync_and_lock_contain_panics` |
| CF19 | Inherit HOME in the Antigravity launcher | `antigravity_session_hook_reports_the_main_conversation` |
| CF20 | Inherit HOME in the permission launcher | `claude_permission_hook_reports_the_request_and_prints_the_allow_decision` |
| CF21 | Request write access on the existing lock descriptor | `forked_descriptor_cannot_hold_a_closed_writer_hostage` |

CF1 produced 2,870 differences in 9,696 comparisons. The fixed preview matched the Unix pager on every case. The matrix crosses eight page sizes, four initial lengths, three record sequences and 101 cuts of the last record. It includes a main file ending 17 bytes into a page, torn pages and repeated page numbers. SQLite issues page-aligned truncations during this playback. The arbitrary byte boundary inside a replayed page is exercised directly through xTruncate and View reads by `holes_and_truncated_replay_pages_match_a_real_file`. The production-path test `short_hot_identity_rejection_preserves_every_file` also lost the journal under CF1. Two additional super-journal cases verify the different Unix decisions and the preview's refusal to follow either external path.

CF2 returned `journal_missing` to the successor. With the guard present a real foreground PTY binding receives a log ID. CF3 through CF6 reached quarantine on attempt eight. CF7 exhausted a four-response fixture on the fifth RPC, before any real sleep. The intact sender spends one request on an invalid receipt and three on transient failures with one- and two-second delays.

## Exit and binding changes in the same poll

A foreground agent can exit while its shell remains open. The same pane sample can report process exit, a new conversation epoch and a cleared session. The worker drains the original pinned descriptor before applying the live binding check. An already retiring stream continues its frozen drain. A changed binding on a live process still records a gap. Existing persisted gaps keep their original semantics.

The isolated worker test exercises Claude and agy records with a foreground fixture that reads `/exit`, a terminal exit observation before the child is reaped, and pane removal with a terminated child. Repeated polls must produce exactly one `exited` event after the final reply. For an unanswered input the event must carry its turn ID. The live epoch test now uses the test process's actual boot and start identities so process loss cannot mask the binding check.

| ID | Mutation | Witness |
| --- | --- | --- |
| CF22 | Check the changed epoch before process exit | `slash_exit_and_pane_close_drain_before_binding_changes` |
| CF23 | Ignore the terminal exit observation while the PID is still visible | `slash_exit_and_pane_close_drain_before_binding_changes` |
| CF24 | Ignore disappearance of the foreground process while the shell remains alive | `slash_exit_and_pane_close_drain_before_binding_changes` |
| CF25 | Discard the pinned file before draining the tail | `slash_exit_and_pane_close_drain_before_binding_changes` |
| CF26 | Skip retirement when the pane has disappeared | `slash_exit_and_pane_close_drain_before_binding_changes` |
| CF27 | Omit the live binding check | `imported_epoch_requires_one_exact_live_binding` |
| CF28 | Drop the unsettled turn ID from the exit | `slash_exit_and_pane_close_drain_before_binding_changes` |
| CF29 | Report an incomplete drain for a clean exit | `slash_exit_and_pane_close_drain_before_binding_changes` |

All eight individual mutations failed. CF22 and CF24 left the log paused at `binding_changed` with no events. CF25 lost the tail and CF26 produced an empty page. CF27 reported `ownership_unverified` in place of `binding_changed`. A separate socket check used disposable servers with synthetic foreground processes, Claude registrations and agy presence locks. Sending `/exit` through `pane.send_input` and closing via `pane.close` each yielded a single exit with the original unanswered turn ID, `drain_complete=true` and a null drain error for both formats.

## Status settlement

The initial Linux follow-up covered 35 single changes. Test names in ST1–ST35 refer to that revision. An isolated test build selected one bypass, omission or field substitution per process. Each listed test passed with the normal path selected and failed with the indicated change. The second distinct turn in ST2 raised a source conflict. ST6 appended another complete record after the snapshot. ST20 used a write-only descriptor for the same inode. ST33 and ST35 used a foreground PTY and reopened the journal across a simulated writer transfer. No live server participated.

| ID | Change | Failing test |
| --- | --- | --- |
| ST1 | Drop the Codex final source reference | `completion_evidence_does_not_release_a_turn_before_the_tail_is_read` |
| ST2 | Omit the turn from a status end key | `status_claude_orders_progress_join_and_one_end_across_restart` |
| ST3 | Publish on the first idle sample | `status_claude_orders_progress_join_and_one_end_across_restart` |
| ST4 | Ignore the changed status sequence on confirmation | `status_claude_empty_end_checks_summary_and_rejects_foreign_stop` |
| ST5 | Ignore the unread cursor suffix | `status_agy_requires_normal_stop_no_background_and_verified_tail` |
| ST6 | Skip the post-read length comparison | `status_agy_requires_normal_stop_no_background_and_verified_tail` |
| ST7 | Allow settlement while held | `status_claude_orders_progress_join_and_one_end_across_restart` |
| ST8 | Ignore the Stop parent UUID | `status_claude_orders_progress_join_and_one_end_across_restart` |
| ST9 | Accept a summary preventing continuation | `status_claude_empty_end_checks_summary_and_rejects_foreign_stop` |
| ST10 | Accept a foreign Stop session | `status_claude_empty_end_checks_summary_and_rejects_foreign_stop` |
| ST11 | Accept a sidechain Stop summary | `status_claude_empty_end_checks_summary_and_rejects_foreign_stop` |
| ST12 | Ignore the agy reply digest | `status_agy_requires_normal_stop_no_background_and_verified_tail` |
| ST13 | Reuse a consumed Stop sequence | `status_join_discards_confirmed_candidate_and_stale_stop` |
| ST14 | Keep the candidate on joined input | `status_join_discards_confirmed_candidate_and_stale_stop` |
| ST15 | Keep the previous Claude candidate on later model work | `status_claude_orders_progress_join_and_one_end_across_restart` |
| ST16 | Drop Claude interrupt confirmation | `status_cancel_needs_stopped_turn_and_exit_is_separate` |
| ST17 | Ignore agy step cancellation | `status_cancel_needs_stopped_turn_and_exit_is_separate` |
| ST18 | Accept an agy report without explicit pending=false | `agy_status_requires_the_official_stop_pair_for_this_session` |
| ST19 | Ignore the session and reply sequence pairing | `agy_status_requires_the_official_stop_pair_for_this_session` |
| ST20 | Keep the first observation through an anchor read error | `status_io_failure_and_backpressure_require_another_verified_page` |
| ST21 | Bypass the journal writer lock | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| ST22 | Allow acknowledgment beyond the offered prefix | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| ST23 | Reclaim a partial segment | `only_whole_segments_can_be_reclaimed` |
| ST24 | Omit checkpoint writes from the transaction | `transaction_abort_never_advances_checkpoint_or_receipt` |
| ST25 | Accept a conflicting source digest | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| ST26 | Omit the pinned reader exit | `status_cancel_needs_stopped_turn_and_exit_is_separate` |
| ST27 | Remove the agy candidate reference | `status_agy_requires_normal_stop_no_background_and_verified_tail` |
| ST28 | Omit the original sequence from duplicate receipts | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| ST29 | Bypass the Claude sidechain exclusion | `claude_exclusions_are_independent_of_stop_and_shape` |
| ST30 | Skip checkpoint anchor verification | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| ST31 | Read through a contested live interval | `claude_rewind_after_conflict_never_replays_the_disputed_range` |
| ST32 | Replace a fixed recovery label with session data | `transcript_tracing_exposes_only_fixed_diagnostics` |
| ST33 | Omit the worker's agy proof update | `status_handoff_requires_a_new_idle_observation_without_a_client` |
| ST34 | Allow a tool-bearing step as the final candidate | `status_agy_tool_or_resumed_cancel_is_not_terminal` |
| ST35 | Remove the worker's idle observation | `status_handoff_requires_a_new_idle_observation_without_a_client` |

## Fresh sessions, long reads and guarded control

In a separate Linux test build, each listed test passed with all checks intact. Each of the following 48 changes was then enabled individually. Every named test failed with its change enabled. The socket tests include response deadlines. The worker tests use an isolated child PTY. P47 changed only the generated schema in memory before comparison with the original fixture. No mutation switches or changed fixtures are part of the build.

| ID | Removed check or injected fault | Failing test |
| --- | --- | --- |
| P01 | Accept takeover without a session | `fresh_binding_preserves_boundary_across_restart` |
| P02 | Skip the first-file boundary | `fresh_binding_preserves_boundary_across_restart` |
| P03 | Skip durable session assignment | `fresh_binding_preserves_boundary_across_restart` |
| P04 | Recapture the boundary on retry | `fresh_binding_preserves_boundary_across_restart` |
| P05 | Leave the active instance unbound | `fresh_binding_preserves_boundary_across_restart` |
| P06 | Discard a registration on a missing hook | `fresh_binding_preserves_boundary_across_restart` |
| P07 | Let old replay certify a new worker | `fresh_binding_preserves_boundary_across_restart` |
| P08 | Skip the first verified page | `fresh_binding_preserves_boundary_across_restart` |
| P09 | Remove resume recognition for Codex | `journal_resume_requires_native_session` |
| P10 | Remove resume recognition for Claude and agy | `journal_resume_requires_native_session` |
| P11 | Remove resume recognition for agy conversation IDs | `journal_resume_requires_native_session` |
| P12 | Ignore historical agy input | `fresh_sessions_reject_copied_history_for_every_cli` |
| P13 | Ignore historical Claude records | `fresh_sessions_reject_copied_history_for_every_cli` |
| P14 | Ignore historical Codex turns | `fresh_sessions_reject_copied_history_for_every_cli` |
| P15 | Suppress the post-commit wake | `journal_wait_only_signals_a_committed_advance` |
| P16 | Signal duplicate retries | `journal_wait_only_signals_a_committed_advance` |
| P17 | Remove the commit fence and signal a rollback | `journal_wait_only_signals_a_committed_advance` |
| P18 | Remove the wait limit | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P19 | Ignore disconnect during the initial read | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P20 | Ignore disconnect while parked | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P21 | Leak cancelled registrations | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P22 | Wake only one reader | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P23 | Return an empty page immediately | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P24 | Park on a nonempty page | `journal_wait_fans_out_and_releases_cancelled_sockets` |
| P25 | Discard source time | `clocks_survive_replay_without_affecting_receipts_or_order` |
| P26 | Discard observed time | `clocks_survive_replay_without_affecting_receipts_or_order` |
| P27 | Trust a supplied commit time | `clocks_survive_replay_without_affecting_receipts_or_order` |
| P28 | Include event clocks in duplicate comparison | `clocks_survive_replay_without_affecting_receipts_or_order` |
| P29 | Drop the first observation during conversion | `file_keys_follow_native_identity_and_reject_reattribution` |
| P30 | Bypass terminal comparison for Prompt | `a_reported_agent_request_is_answered_on_the_hook_channel` |
| P31 | Bypass terminal comparison for Answer | `a_reported_agent_request_is_answered_on_the_hook_channel` |
| P32 | Bypass terminal comparison for SendKeys | `a_reported_agent_request_is_answered_on_the_hook_channel` |
| P33 | Bypass terminal comparison for Close | `a_reported_agent_request_is_answered_on_the_hook_channel` |
| P34 | Bypass terminal comparison for RemoteAnswers | `a_reported_agent_request_is_answered_on_the_hook_channel` |
| P35 | Ignore unavailable journal | `journal_capabilities_require_a_successful_open` |
| P36 | Allow partial restoration | `journal_capabilities_require_a_successful_open` |
| P37 | Ignore failed handoff | `journal_capabilities_require_a_successful_open` |
| P38 | Ignore a paused stream | `journal_capabilities_require_a_successful_open` |
| P39 | Assume every CLI is verified | `journal_capabilities_require_a_successful_open` |
| P40 | Always report global readiness | `journal_capabilities_require_a_successful_open` |
| P41 | Omit evidence from a verified read | `status_handoff_requires_a_new_idle_observation_without_a_client` |
| P42 | Forward guarded prompts through the relay | `transcript_event_methods_never_leave_the_local_server` |
| P43 | Remove the original subscription handler | `subscriptions_drain_retained_bursts_without_per_event_poll_delay` |
| P44 | Drop unguarded cross-machine close routing | `targets_on_another_machine_go_to_the_relay_without_the_machine` |
| P45 | Skip the original release of remote answers | `turning_remote_answers_off_closes_pending_requests` |
| P46 | Suppress delivery of a legacy answer to the hook | `a_reported_agent_request_is_answered_on_the_hook_channel` |
| P47 | Add terminal_id to the generated generation 1 PaneTarget before shape comparison | `advertised_client_shell_method_shapes_stay_at_the_v1_contract` |
| P48 | Accept an existing conversation as startup metadata | `fresh_binding_preserves_boundary_across_restart` |

## Settlement review

An isolated Linux test binary selected one change per process. All 48 controls passed and each corresponding mutation failed its assertion. The first four exercise real pane sampling before journal paging. SR22–24 use the Stop report path and include manifest serialization for a paired Stop. The earlier join test now covers separate inputs as `status_new_input_preserves_confirmed_candidate_and_rejects_stale_stop`. The verified-tail test now includes a system notification and a resumed response.

| ID | Change | Failing test |
| --- | --- | --- |
| SR1 | Treat working as idle in sample_panes | `status_sampled_idle_requests_system_and_interrupts` |
| SR2 | Ignore pending requests in sample_panes | `status_sampled_idle_requests_system_and_interrupts` |
| SR3 | Retain completion proof on a system prompt | `status_sampled_idle_requests_system_and_interrupts` |
| SR4 | Accept an unrelated interrupted message ID | `status_sampled_idle_requests_system_and_interrupts` |
| SR5 | Accept a conflicting interruption row source | `status_sampled_idle_requests_system_and_interrupts` |
| SR6 | Discard ID-less tool refusal evidence | `status_sampled_idle_requests_system_and_interrupts` |
| SR7 | Skip Claude system continuation handling | `status_continuation_survives_replay_and_closes_in_order` |
| SR8 | Skip agy continuation creation | `status_continuation_survives_replay_and_closes_in_order` |
| SR9 | Omit the parent link | `status_continuation_survives_replay_and_closes_in_order` |
| SR10 | Forget the task ID at launch | `status_task_notifications_retain_original_turn_across_other_inputs` |
| SR11 | Ignore background tool use | `status_continuation_survives_replay_and_closes_in_order` |
| SR12 | Omit the turn from continuation start and end keys | `status_task_notifications_retain_original_turn_across_other_inputs` |
| SR13 | Replace the prior input without checking its boundary | `status_next_input_preserves_unproven_and_confirmed_turns` |
| SR14 | Clear the isolated input without an end | `status_isolation_ends_once_before_clean_input` |
| SR15 | Ignore completion before queued input | `status_next_input_preserves_unproven_and_confirmed_turns` |
| SR16 | Split even a mid-turn queue | `status_claude_orders_progress_join_and_one_end_across_restart` |
| SR17 | Join a bare agy input into the next turn | `status_next_input_preserves_unproven_and_confirmed_turns` |
| SR18 | Invalidate the answer on SYSTEM_MESSAGE | `status_agy_requires_fresh_stop_and_verified_tail` |
| SR19 | Trust clipping without a native marker | `status_agy_clipping_requires_marker_and_matching_edges` |
| SR20 | Skip the clipped digest comparison | `status_agy_clipping_requires_marker_and_matching_edges` |
| SR21 | Reuse the same Stop sequence | `status_agy_requires_fresh_stop_and_verified_tail` |
| SR22 | Drop the restored agy proof | `status_sampled_agy_stop_survives_manifest_for_same_session` |
| SR23 | Accept a different session on import | `status_sampled_agy_stop_survives_manifest_for_same_session` |
| SR24 | Omit the agy background flag | `status_sampled_agy_stop_survives_manifest_for_same_session` |
| SR25 | Publish on the first idle poll | `status_claude_orders_progress_join_and_one_end_across_restart` |
| SR26 | Ignore unread bytes at a partial record | `status_agy_requires_fresh_stop_and_verified_tail` |
| SR27 | Skip checkpoint anchor verification | `checkpoint_detects_rewrite_truncation_and_foreign_owners` |
| SR28 | Remove the Claude sidechain exclusion | `claude_exclusions_are_independent_of_stop_and_shape` |
| SR29 | Omit the contested range | `claude_rewind_after_conflict_never_replays_the_disputed_range` |
| SR30 | Acknowledge past the offered prefix | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| SR31 | Accept a conflicting receipt digest | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| SR32 | Reclaim an incomplete segment | `only_whole_segments_can_be_reclaimed` |
| SR33 | Skip the writer lock | `replay_after_disconnect_is_exact_even_after_ack_loss` |
| SR34 | Omit the checkpoint update from the transaction | `transaction_abort_never_advances_checkpoint_or_receipt` |
| SR35 | Remove continuation capability | `journal_capabilities_require_a_successful_open` |
| SR36 | Remove background capability | `journal_capabilities_require_a_successful_open` |
| SR37 | Remove end reasons | `journal_capabilities_require_a_successful_open` |
| SR38 | Keep pending tool text across an unverified interruption | `claude_interrupt_cancels_pending_text_only_with_interrupt_evidence` |
| SR39 | Ignore the Stop parent UUID | `status_claude_orders_progress_join_and_one_end_across_restart` |
| SR40 | Accept a Stop that prevented completion | `status_claude_empty_end_checks_summary_and_rejects_foreign_stop` |
| SR41 | Accept a foreign Stop session | `status_claude_empty_end_checks_summary_and_rejects_foreign_stop` |
| SR42 | Skip the normal agy digest check | `status_agy_requires_fresh_stop_and_verified_tail` |
| SR43 | Ignore held requests during confirmation | `status_claude_orders_progress_join_and_one_end_across_restart` |
| SR44 | Omit the agy final reference | `status_agy_requires_fresh_stop_and_verified_tail` |
| SR45 | Forget the candidate end record | `status_claude_orders_progress_join_and_one_end_across_restart` |
| SR46 | Drop verified Claude cancellation | `status_sampled_idle_requests_system_and_interrupts` |
| SR47 | Consume the task notification without opening a turn | `status_continuation_survives_replay_and_closes_in_order` |
| SR48 | Admit historical interruptions as format evidence | `historical_claude_rows_require_uuid_and_all_exclusions` |
### Stream isolation

Each pre-fix control failed with the listed behavior and passed after correction.

| ID | Behavior removed | Detecting test |
| --- | --- | --- |
| IS1 | Overlay the sampled pause on pages without a stored fault | `read_reports_the_last_sample_even_without_events` |
| IS2 | Preserve the pause during a deferred writer check | `deferred_checks_keep_the_last_pause` |
| IS3 | Keep request errors out of journal capability state | `a_broken_receipt_does_not_disable_other_logs` |
| IS4 | Terminate a Codex turn before dropping its isolated inputs | `codex_isolation_terminates_the_open_turn_only_once` |
| IS5 | Restore the isolation pause when transient diagnostics have been discarded | `restored_isolation_stays_visible_without_diagnostic_history` |
| IS6 | Compare the current pause with the caller's last pause | `journal_wait_tracks_pause_changes_without_an_event` |
| IS7 | Advertise waiting before the first takeover tick | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS8 | Notify subscribers on a pause transition without new events | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS9 | Require a second stable idle sample | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS10 | Invalidate readiness on an outstanding request | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS11 | Include the isolated reader in the prompt guard | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS12 | Check takeover before submitting text to the PTY | `takeover_refuses_a_prompt_before_pty_submission` |
| IS13 | Load the requested stream ahead of the startup scan | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS14 | Recheck the terminal's current idle sequence at submission | `takeover_refuses_a_prompt_before_pty_submission` |
| IS15 | Check the parser cursor against the verified file end | `takeover_signals_idle_before_it_accepts_a_prompt` |
| IS16 | Include the state sequence in the worker's sample pair | `takeover_signals_idle_before_it_accepts_a_prompt` |

On 6B, seven unmodified controls passed. All 16 single changes failed their respective tests in separate processes. IS5 was also exercised through the takeover restart fixture. The test-only switches were removed before CI.

The takeover guard has since become a state of its own that does not depend on the reader, so IS11 no longer applies. IS15 now compares the file length and the parser cursor of two samples with each other: a last line that nobody finishes must not keep the prompt closed. [Takeover of a running turn](#takeover-of-a-running-turn) lists the changes for the present code.

IS17. Returning `rejected` for unresolved ownership failed both `pending_ownership_retries_until_a_verified_scan` and `python_sender_distinguishes_a_rejected_fact_from_a_busy_journal`. The Python sender quarantined a valid pending fact.

### Exit tail, job control and registration

Linux controls passed. Each of 25 independent changes failed its test.
The first 14 repeat the callback checks above. All failures were assertions
(test exit code 101). The other 11 are new.

| Change | Detecting test |
| --- | --- |
| Bypass each of 14 VFS callback wrappers separately | `all_fourteen_preview_callbacks_contain_panics` |
| Ignore the panic flag in real validation for close, device or control separately | `validation_rejects_panics_in_sqlite_advisory_callbacks` |
| Report every append as a gap | `claude_cost_state_after_unregister_is_not_a_gap` |
| Ignore every unverified append | `finished_successor_cannot_extend_retired_stream` |
| Remove the stopped-process condition with the pane still active | `stopped_agent_is_not_an_exit` |
| Ignore the persisted suspension | `suspended_restart_resumes_the_original_log` |
| Disable background verification | `bg_keeps_reading_the_original_owner` |
| Require the old epoch immediately after foreground return | `permission_before_the_first_foreground_tick_is_not_withdrawn` |
| Skip the open process and session check | `duplicate_process_registration_is_rejected` |
| Suppress the independent super-journal warning | `opening_errors_log_one_reason_and_back_off_even_when_the_cause_changes` |

The server process test sends Python requests through a private API socket after
transfer. A separate socket test closes the dispatch channel to force
`server_unavailable` deterministically and checks the pending outbox.

Settlement adds one further check. Removing the reset of the idle observation
on suspension failed `stopped_agent_is_not_an_exit` with a retained sample.
A resumed background job cannot use the foreground pane's status for settlement.

### Per-stream recovery and handoff identity

Five independent omissions failed their controls on Linux. Removing the
page recovery category failed `read_reports_the_last_sample_even_without_events`.
Skipping the per-log confirmation and skipping the transition to recovered
each failed `interrupted_transfer_verifies_each_stream`. Dropping the exit
reason failed `binding_change_closes_old_stream_once`. Keeping a growing
complete record deferred failed `slash_exit_and_pane_close_drain_before_binding_changes`.
Partial records still exercise L18. Restoring a freshly allocated terminal
ID reproduced a mismatch in `live_handoff_reopens_owned_journal_before_resuming_the_same_turn`
on the original code.

### Settlement during replacement and exit

Four Linux controls passed. Four independent deletions failed.

| Omission | Test |
| --- | --- |
| Close at a background Stop before the next planner reply | `agy_background_report_cannot_replace_foreground_final` |
| Preserve the original background parent | `agy_background_report_cannot_replace_foreground_final` |
| Settle evidence at exit | `exit_uses_evidence_before_idle` |
| Save outstanding inputs separately from a rewound cursor | `rewind_retains_latest_unsettled_inputs` |

### Turn boundaries written while prompts were marked

Receipts of `turn.started`, `turn.ended` and `exited` from a server that added
`[h:...]` markers hash a `prompt_ids` list that no later server can rebuild.
Those receipts match a reparsed boundary by source key alone. The
`plain_boundaries` table lists the receipts written without the list, and they
still compare digests.

| Guard | Detecting test |
| --- | --- |
| Match an older receipt by source key alone | `boundaries_committed_with_prompt_ids_replay_once_from_a_rewound_checkpoint` |
| Drop `prompt_ids` from a restored unpublished boundary | `restored_unpublished_boundary_is_published_without_prompt_ids` |
| Keep comparing digests of receipts listed in `plain_boundaries` | `a_turn_boundary_that_changes_on_replay_pauses_the_log` |

### Journal admission and delivery regression checks

Each of these five independent deletions failed its named test with exit 101.
The unchanged implementation passed all five checks.

| Removed behavior | Detecting test |
| --- | --- |
| Reserve the second slot before isolating a pending Codex reply at a gap | `gap_waits_for_two_free_codex_slots` |
| Set the active stream error on conflicting ingest | `conflicting_ingest_pauses_only_its_own_stream` |
| Contain `source_conflict` during reconciliation | `reconciliation_contains_stream_errors` |
| Contain `journal_gap` during reconciliation | `reconciliation_contains_stream_errors` |
| Classify `server_unavailable` separately for the full receipt budget | `python_outbox_survives_unavailable_api_dispatch` |

The reconciliation test injects both failures at the result boundary because
the read path detects gaps independently of the current ingest implementation.

### Background settlement

Using foreground status during background execution failed
`bg_keeps_reading_the_original_owner` with exit 101. The fixture supplies
matching reply proof and two idle polls from the unrelated foreground job.
The original guard passed and kept the native stream readable.

### Fresh registration and takeover

Two independent substitutions failed with exit 101. The unchanged code
passed both tests with the same isolated PTY fixtures.

| Change | Detecting test |
| --- | --- |
| Require a foreground session report for an already bound background process | `fresh_binding_preserves_boundary_across_restart` |
| Use the pane idle sample instead of the verified lane status for takeover | `takeover_signals_idle_before_it_accepts_a_prompt` |

The fresh fixture also reopens a permanent history conflict using an
explicit session and verifies that the replacement publishes the transcript.

## macOS journal and handoff

The macOS 27.2.1 rerun of `320dc69e` passed 4,136 of 4,137 tests with six skipped. The remaining failure was the pending release notice. The checks below separate the native controls from the portable socket fault injection.

| Boundary | Control | Expected observation |
| --- | --- | --- |
| Writer lease and SQLite transaction | `sqlite_commit_and_read_are_compatible_with_the_writer_lease` | A transaction commits, inspection works, a second writer is refused and the data survives reopen. |
| Native ownership | `codex_requires_current_writable_vnode_and_detects_successors`, `claude_registry_matches_native_ps_and_rejects_wrong_session_and_birth`, `foreground_pty_checks_identity_before_and_after_open` | Reject a successor writer, a changed session or process birth, and stale foreground identity. |
| Protected descriptors | `writer_probe_uses_metadata_without_requesting_protected_paths`, `protected_metadata_needs_both_process_and_file_controls` | A denied descriptor alone cannot prove exclusivity. A visible competing writer still blocks publication. |
| Closed peer | `pending_release_requires_exclusive_reopen_and_matching_identity`, `timeout_failure_still_reads_buffered_release_without_blocking` | Inject EINVAL after peer close. Preserve P, F and R. Distinguish EOF and bound the wait on a live silent peer. Only an exclusive reopen of the expected journal proves ownership. |

Run the native controls on macOS. Linux exercises the injected error and ordinary Unix handoff. Cross-compilation alone cannot validate Darwin socket behavior or vnode visibility. The macOS implementation provides no agy ownership evidence.

### Handoff, settlement and hook retry controls

On Linux each of the following 20 Rust substitutions failed its focused test after the unmodified control passed. The temporary builds selected a single change per process. The sender control also failed for three error responses when the per-log deferral was removed.

| Substitution | Detecting test |
| --- | --- |
| Require timeout configuration before reading buffered bytes | `timeout_failure_still_reads_buffered_release_without_blocking` |
| Allow another planner response to replace the foreground candidate during background work | `agy_background_report_before_second_stop_is_progress` |
| Skip the local receipt check for a final reply | `late_detach_checks_the_replacement_before_flushing_buffered_replies` |
| Remove the 40-bit counter limit | `prompt_counter_stops_at_forty_bits` |
| Treat an unknown child as unregistered, or omit the terminal, child or registration recheck separately | `restored_prompt_waits_for_registration_before_first_sample` |
| Allow startup metadata for a CLI other than Claude, or remove continuity admission before the first file exists | `startup_session_before_first_record_allows_one_input` |
| Remove the process-start, suspension, closure or competing-writer check separately, or require a file owner for the first Codex input | `missing_rollout_admission_requires_a_live_foreground_process` |
| Skip receipt lookup, reload a closed stream, omit withdrawal or forbid withdrawal after a source conflict | `saved_hooks_replay_and_pending_permissions_withdraw_after_termination` |
| Propagate a local rejection to the entire reconciliation pass | `reconciliation_skips_a_stream_with_a_local_fault` |
| Stop sending other logs on journal gap, invalid journal or busy journal | `test_pending_ownership_only_blocks_the_same_log` |
### Foreground resume without a second SessionStart

The foreground fixture clears the pane session, resumes the original job,
then appends two batches and reopens the journal. Each change below failed
the named test on Linux. The unchanged tests passed. An isolated test build
selected one mutation per process.

| Change | Detecting test |
| --- | --- |
| Require another session report on foreground return | `foreground_return_continues_the_same_stream` |
| Ignore a different foreground CLI | `foreground_return_requires_the_bound_agent_and_session` |
| Allow an unconfirmed candidate without a verified prefix to resume | `foreground_return_cannot_confirm_a_candidate_file` |
| Omit the resume marker from the atomic epoch update | `foreground_return_continues_the_same_stream` |
| Omit the in-memory resume marker | `foreground_return_continues_the_same_stream` |
| Ignore the marker when admitting subsequent pages | `foreground_return_continues_the_same_stream` |
| Drop the marker on the next checkpoint | `foreground_return_continues_the_same_stream` |

### agy presence lock in place of the session report

A resumed agy holds the presence lock of its conversation from startup, but its
hooks can report the conversation only after the first turn has ended. Every
agy read already requires that the foreground process hold the lock of the
bound session, and agy never takes it for a subagent, so the lock confirms the
session without the pane's report. W23 above now applies to Claude and Codex
only, and the Claude case of the first test below detects it. The candidate
fixture stops the job before agy writes its transcript, because the lock
confirms any file present at the first sample. Each change below failed the
named test on Linux, and the unchanged tests passed.

| Change | Detecting test |
| --- | --- |
| Require the pane's report for agy as well | `agy_presence_lock_confirms_the_session_before_the_pane_reports_it` |
| Accept any CLI's verified owner in place of the report | `agy_presence_lock_confirms_the_session_before_the_pane_reports_it` |
| Require the report before draining a renamed agy file | `agy_presence_lock_confirms_the_session_before_the_pane_reports_it` |
| Allow an unconfirmed candidate without a verified prefix to resume | `foreground_return_cannot_confirm_a_candidate_file` |

### Takeover of a running turn

`takeover_tests` drives the journal API with the real Linux ownership checks. The test process owns the foreground of its terminal and writes the transcript of each CLI. Before the stream followed the running turn, a control run failed 12 of the first 13 scenarios: the rest of the turn was missing, or a replacement stream published history from before the takeover. The idle scenario passed before and after.

The first version derived the prompt guard from the parser state, skipped errors of the file as if they were unusable records, and recognized a transcript by its inode and length. A control run of 17 further scenarios against it failed 15. An idle agent stayed closed after an unknown record, the end of a turn opened the prompt of a working agent, a replacement stream published older records of a rewritten transcript, and a transcript cut while its older records were read kept the worker in an endless loop. The other two passed before and after.

Each change below was applied alone to a copy of the present sources. The listed test then failed, and all transcript tests passed on the unchanged copy.

What belongs to the running turn:

| Change | Detecting test |
| --- | --- |
| Publish the records from before the takeover | `takeover_publishes_the_rest_of_the_running_turn_once` |
| Keep the last turn of an idle agent open | `takeover_of_an_idle_agent_publishes_only_later_turns` |
| Close a Claude turn on an open prompt without a Stop | `takeover_of_claude_with_an_open_prompt_needs_the_stop_to_end_its_turn` |
| Ignore Claude background work at the takeover | `takeover_of_claude_with_an_open_prompt_needs_the_stop_to_end_its_turn` |
| Forget the agy turn that left background work | `a_background_report_after_another_prompt_continues_the_turn_before_takeover` |
| Accept any new record after an idle takeover | `takeover_of_an_idle_agent_publishes_only_later_turns` |
| Omit the start of the running turn | `takeover_publishes_the_rest_of_the_running_turn_once` |
| Publish the start of a turn that is over | `takeover_of_an_idle_agent_publishes_only_later_turns` |
| Forget which turn was taken over | `takeover_signals_idle_before_it_accepts_a_prompt` |
| Keep the issue of an older turn as the current pause | `a_replacement_for_an_idle_agent_is_ready_and_records_requests` |
| Drop self-started Claude work after an idle takeover | `takeover_with_only_background_work_left_publishes_its_report` |
| Ignore a Claude reply without a prompt after an idle takeover | `takeover_of_an_idle_agent_that_goes_on_publishes_what_it_writes` |
| Report a pause for an idle agent without a turn | `a_replacement_for_an_idle_agent_is_ready_and_records_requests` |
| Call the exit of an idle agent incomplete | `an_exit_of_an_idle_agent_after_takeover_is_complete` |
| Call the exit after unknown work complete | `an_exit_after_unknown_work_of_an_idle_agent_is_incomplete` |
| Keep a turn open that stopped just before the takeover | `a_takeover_just_after_the_stop_publishes_nothing_of_that_turn` |
| Let any isolated Claude reader accept self-started work | `status_isolation_ends_once_before_clean_input` |

When the prompt opens:

| Change | Detecting test |
| --- | --- |
| Refuse permission hooks while waiting for idle | `takeover_at_a_permission_request_publishes_the_turn_after_the_answer` |
| Require idle to verify continuity after an interrupted handoff | `an_interrupted_handoff_confirms_the_stream_while_the_taken_over_turn_runs` |
| Open the prompt when a turn has ended or begun in the transcript | `only_two_idle_samples_open_the_prompt_after_a_takeover` |
| Open the prompt after one idle sample | `only_two_idle_samples_open_the_prompt_after_a_takeover` |
| Report the parser's pause instead of an idle pane | `an_unknown_reply_does_not_keep_an_idle_agent_from_its_next_prompt` |
| Guard only pauses without a reason from the parser | `an_unknown_reply_does_not_keep_an_idle_agent_from_its_next_prompt` |
| Keep guarding after the first turn | `the_takeover_guard_ends_with_the_first_turn_after_idle` |
| Keep the guard in memory only | `the_takeover_guard_ends_with_the_first_turn_after_idle` |
| Let a replacement start without the guard | `only_two_idle_samples_open_the_prompt_after_a_takeover` |
| Guard the prompt of another conversation | `a_new_conversation_does_not_wait_for_the_taken_over_turn` |
| Take the guard of the first of several streams | `the_last_of_several_replacements_decides_about_the_prompt` |
| Count an idle pane during a temporary failure | `a_temporary_failure_does_not_count_as_idle` |
| Lift the guard of a failed stream at once | `a_failed_takeover_stream_refuses_a_prompt_only_until_idle` |
| Keep the guard of a failed stream for good | `a_failed_takeover_stream_refuses_a_prompt_only_until_idle` |
| Do not watch the pane of a stream that is not sampled any more | `a_failed_takeover_stream_refuses_a_prompt_only_until_idle` |
| Require a session report after returning to the foreground | `an_idle_agent_without_a_session_report_opens_its_prompt` |
| Require a transcript that is not read before the next prompt | `an_idle_agent_without_a_session_report_opens_its_prompt` |
| Wait for a transcript that the next prompt creates | `a_replacement_without_a_transcript_waits_for_the_pane_only` |
| Open the prompt over bytes that no sample has seen | `unread_bytes_close_the_prompt_of_an_idle_agent` |
| Open the prompt before the older records are read | `the_prompt_waits_until_the_older_records_are_read` |
| Report no pause while older records are read | `the_prompt_waits_until_the_older_records_are_read` |
| Delay the next sample of older records | `the_prompt_waits_until_the_older_records_are_read` |
| Guard the prompt without a completed takeover | `a_takeover_that_was_not_completed_does_not_close_the_prompt` |
| Guard every turn after an older server's takeover | `a_takeover_by_an_older_server_opens_its_prompt_after_idle` |
| Guard no turn after an older server's takeover | `a_takeover_by_an_older_server_opens_its_prompt_after_idle` |

How the older records are read:

| Change | Detecting test |
| --- | --- |
| Pause at an unusable older record | `unusable_records_before_takeover_do_not_stop_the_stream` |
| Read all older records in one sample | `takeover_of_a_long_transcript_reads_it_in_pages` |
| Do not record why the older bytes are missing | `takeover_of_an_idle_agent_publishes_only_later_turns` |
| Read the older records again in every sample | `takeover_publishes_the_rest_of_the_running_turn_once` |
| End the sample when a rollout does not identify its thread | `stream_paused_on_an_unverified_thread_continues_once_it_is_accepted` |
| Retire the process without reading the older records | `an_exit_before_the_older_records_are_read_still_names_the_running_turn` |
| Treat a file that ends early as a line being written | `older_records_of_a_shortened_file_are_an_error` |
| Go on inside a line that has no more bytes | `a_file_shortened_inside_an_oversized_line_is_an_error` |
| Hand an error of the file to the stream's own reader | `a_transcript_cut_during_the_reading_ends_the_sample` |
| Read the older records of an exited agent before checking the length | `a_transcript_cut_while_its_older_records_are_read_ends_the_reading` |
| Stop at an oversized older record | `an_oversized_record_before_takeover_does_not_stop_the_stream` |
| Read the rest of an oversized line as a record | `an_oversized_line_across_the_takeover_is_passed_over` |
| Follow a turn through an unusable record | `unusable_records_before_takeover_do_not_stop_the_stream` |
| Accept a rollout that does not identify its thread | `a_rollout_accepted_later_publishes_nothing_from_before_the_takeover` |

Where a replacement stream begins:

| Change | Detecting test |
| --- | --- |
| Read another transcript from the process start | `a_stream_that_replaces_a_takeover_skips_older_records_of_another_session` |
| Apply the boundary to another transcript of the process | `a_stream_that_replaces_a_takeover_skips_older_records_of_another_session` |
| Open a replacement without the boundary | `a_stream_that_replaces_a_takeover_does_not_reach_behind_it` |
| Apply the boundary to other readers | `another_reader_still_reads_the_whole_process` |
| Do not record the boundary of an older server's takeover | `a_takeover_by_an_older_server_stays_as_it_was_and_still_bounds_its_successor` |
| Assume a running turn at an older server's takeover | `a_successor_of_an_older_takeover_does_not_reopen_an_unfinished_turn` |
| Trust the boundary without the digest | `a_replacement_publishes_nothing_old_from_a_rewritten_transcript` |
| Read the digest behind the end of a shorter file | `a_replacement_publishes_nothing_old_from_a_rewritten_transcript` |
| Fail a new stream over a rewritten transcript | `a_replacement_publishes_nothing_old_from_a_rewritten_transcript` |
| Move the boundary of a stream that has sampled the file | `a_transcript_rewritten_while_its_older_records_are_read_fails_the_stream` |
| Do not store the new boundary | `a_replacement_publishes_nothing_old_from_a_rewritten_transcript` |
| Guard the prompt again from the new boundary | `a_replacement_for_an_idle_agent_is_ready_and_records_requests` |
| Begin at the start of a rollout that is not accepted yet | `a_rollout_accepted_later_publishes_nothing_from_before_the_takeover` |
| Do not add the digest to an older server's takeover | `a_successor_of_an_older_takeover_publishes_what_followed_it` |
| Add the digest without a sample of the older stream | `a_replacement_publishes_nothing_old_from_a_rewritten_transcript` |
| Renew the digest in every sample | `a_transcript_rewritten_while_its_older_records_are_read_fails_the_stream` |
| Know the boundary only from the opening call | `a_replacement_that_was_only_registered_keeps_the_boundary` |
| Wait for a next turn in a transcript that was replaced | `a_transcript_replaced_after_an_idle_takeover_is_reported` |
| Wait for it in a stream without a takeover only | `a_transcript_replaced_after_an_unknown_reply_loses_no_later_reply` |
| Report a replaced transcript before its older records are read | `a_transcript_replaced_while_its_older_records_are_read_is_drained` |
| Link an end to a start that only the replaced log has | `a_stream_replaced_during_a_background_report_ends_it_as_its_own_turn` |

### Reply hook and exit boundary

The PTY fixture waits for the writer to acknowledge the append. No periodic
sample runs from that point through process exit. The hook response precedes
`/exit`. In the successor case a second process also appends and exits before
the next tick. Replacing the verified limit with the current length published
the second process's reply. Restoring the immediate response lost the original
reply and reported a gap at byte 526.

Each independent mutation below failed the named test on Linux with exit 101.
The unchanged tests passed. The hook only schedules a live ownership check.
If the writer has already exited or the check cannot run, the existing
verified limit and gap rules still apply.

| Change | Detecting test |
| --- | --- |
| Send the response immediately without scheduling verification | `reply_hook_verifies_the_last_reply_before_exit` |
| Skip refreshing the pane snapshot | `reply_hook_verifies_the_last_reply_before_exit` |
| Skip the worker's live sample | `reply_hook_verifies_the_last_reply_before_exit` |
| Schedule work on an inactive journal | `reply_hook_ack_waits_for_the_worker_but_survives_queue_failure` |
| Omit response delivery when dropping a pending hook | `reply_hook_ack_waits_for_the_worker_but_survives_queue_failure` |
| Sample other panes on the same hook | `reply_hook_retries_only_the_reporting_child` |
| Keep the pending retry deadline | `reply_hook_retries_only_the_reporting_child` |
| Reuse the previous conflict check | `reply_hook_retries_only_the_reporting_child` |
| Sample while the journal file is unavailable | `reply_hook_does_not_admit_a_finished_successor` |
| Read through current EOF at retirement | `reply_hook_does_not_admit_a_finished_successor` |

### Official hook delivery and handoff

- `official_requests_follow_the_journal_and_waiting_socket` exercises the shipped scripts with isolated homes. Check the same numeric ID before and after handoff, the answer delivered to the original hook and a single open/withdraw pair.
- `accepted_hook_uses_only_the_original_process_even_if_already_answered` checks owner, session and epoch boundaries. `pending_ownership_retries_until_a_verified_scan` covers delayed verification.
- `unavailable_prompt_was_never_dispatched` distinguishes failed dispatch from lost replies. `agent_wait_probe_only_translates_agent_disappearance` covers post-submit probes.
- `restored_prompt_waits_for_registration_before_first_sample` protects visible drafts.
- `live_handoff_waits_for_a_busy_alternate_screen_to_redraw` checks an empty imported display after startup grace.

Follow up after 6B on cold restart. A CLI relaunched with `--resume` may still lack an adopter when another input arrives, allowing a second process for the same conversation.
