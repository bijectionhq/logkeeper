# Verus and Lean correspondence inventory

The harness rows cover every function in `verification/verus/*/laws.rs` and
`proof.rs` except each entry point `main`. The additional rows name imported
predicates and selected dependency helpers. `specs.json` resolves qualified Lean
names for the mechanically linked definitions. Short Lean names below refer to
the module named in each Verus area's README.

- **Equivalence** is checked by Lean against a definition generated from the named Rust source.
- **Predicate link** identifies the checked predicate or projection used by the
  law. The law's executable proof remains with Verus. Remaining aspects of the
  correspondence are described in the row or in the area README.
- **Open** identifies the untranslated construct or the missing projection.
- **Local** or **Translated helper** identifies a function with no independent Lean counterpart claimed.

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/ticket.rs` | `matches_ticket` | `Logkeeper.StreamProposer.MatchesTicket` | Equivalence |
| `src/stream/proposer/ticket.rs` | `next_ticket` | `Logkeeper.StreamProposer.NextTicket` | Equivalence |
| `verification/verus/consensus_admission/laws.rs` | `a_checkpoint_past_the_boundary_is_refused` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_named_voter_never_refuses_a_vote` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_parked_follower_holds_the_leaders_applied_log` | `Parking.accept_requires_exact_log` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `a_parked_replica_reopens_only_for_work` | `Parking.parked_answers_preserve_state` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `a_recently_heard_voter_is_not_silent` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_recovery_fence_refuses_every_seal` | `RecoveryFence.fence_refuses_every_seal` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `a_recovery_restages_only_its_own_aborted_copy` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_repair_pass_respects_its_slots` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_reused_keeper_grants_nothing` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_reused_keeper_never_registers` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `a_roster_moves_only_with_two_live_voters` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `accepted_batches_are_consecutive` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `admitted_body_preserves_budgets` | `PeerBudget.reserve_body_preserves_budget` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `an_aborted_move_restages_only_for_the_same_source` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `average_keepers_stay_roomy` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `backoff_is_bounded_and_grows` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `dead_only_after_the_repair_delay` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `distance` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `grown_is_bounded` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `grown_never_shrinks` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `key_less` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `leadership_moves_only_to_a_matched_voter` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `learners_leave_only_after_the_stale_delay` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `one_sender_leaves_control_work_for_others` | `PeerBudget.saturated_data_admits_control_and_maintenance` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `one_sender_leaves_the_others_their_frames` | `PeerBudget.one_sender_cannot_spend_others_remaining_body_capacity` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `one_sender_leaves_the_others_their_share` | `PeerBudget.one_sender_cannot_spend_others_remaining_body_capacity` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `only_a_quiet_applied_uniform_group_is_idle` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `only_a_settled_idle_leader_parks` | `Parking.leader_parks_only_settled` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `only_another_incarnation_is_a_reuse` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `only_certified_members_serve_reads` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `only_installed_members_vote` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `only_orphaned_copies_seek_retirement` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `only_superseded_outsiders_are_excluded` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `ordinary_admission_keeps_reserved_classes_feasible` | `PeerBudget.saturated_data_admits_control_and_maintenance` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `oversized_batches_shrink` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `payload_append_is_never_control` | `PeerBudget.control_header_cannot_dispatch_payload` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `recovery_needs_acknowledgement_and_no_live_quorum` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `recovery_outranks_the_lost_history` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `release_is_exact` | `PeerBudget.reserve_body_preserves_budget` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `repair_order_prefers_priority_then_rotation` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `replay_detects_a_rolled_back_segment` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `restart_never_restores_leadership` | `RestartRead.present_never_restores_leadership` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `restart_trusts_the_newest_intact_slot` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `restores_leader` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `retirement_never_removes_a_named_copy` | `RetireOnProof.retired_copy_outside_every_quorum` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `rotation_serves_a_ready_lane_within_five` | `PeerBudget.persistent_lane_served_within_five` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `slow_media_is_never_responsive` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `snapshots_use_bulk` | `PeerBudget.vote_and_empty_append_are_control` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `suffix_admission_respects_the_limit` | `Headroom.Follower.trace_preserves_all_budgets` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `the_catalog_fences_only_superseded_configurations` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `total` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `total_grows` | — | Local — consensus admission harness helper or subproof |
| `verification/verus/consensus_admission/laws.rs` | `version_mismatch_never_triggers_repair` | — | Open — the area README documents the production property |
| `verification/verus/consensus_admission/laws.rs` | `vote_and_metadata_only_append_are_control` | `PeerBudget.vote_and_empty_append_are_control` | Open — the area README relates this law to the model theorem |
| `verification/verus/consensus_admission/laws.rs` | `write_version_and_peer_feature_gates` | — | Open — the area README documents the production property |

### Stream journal

| Rust source | Declaration | Lean counterpart | Coverage |
|---|---|---|---|
| `src/stream/keeper/rules.rs` | `seal_matches` | `Logkeeper.StreamIO.SealMatches` | Equivalence |
| `src/stream/keeper/rules.rs` | `record_charge` | `Logkeeper.StreamIO.RecordCharge` | Equivalence |
| `src/stream/keeper/rules.rs` | `live` | `Logkeeper.StreamJournal.Keeper.live` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_seal` | `Logkeeper.StreamJournal.SealAllowed` | Equivalence |
| `src/stream/keeper/rules.rs` | `preserves_head` | `Logkeeper.StreamJournal.SameCommitted` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_append` | `Logkeeper.StreamJournal.MayAppend` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_trim` | `Logkeeper.StreamJournal.MayTrim` | Equivalence |
| `src/stream/keeper/rules.rs` | `checked_tail` | `Logkeeper.StreamJournal.check` | Equivalence |
| `src/stream/keeper/rules.rs` | `read_head` | `Logkeeper.StreamJournal.readPage` | Equivalence |
| `src/stream/keeper/rules.rs` | `tombstone` | `Logkeeper.StreamJournal.deleteKeeper` | Equivalence |
| `src/stream/keeper/rules.rs` | `sync_head_valid` | `Logkeeper.StreamIO.SyncHeadAdmitted` | Equivalence |
| `src/stream/keeper/rules.rs` | `append_retry` | `Logkeeper.StreamJournal.appendAt` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_read` | `Logkeeper.StreamJournal.readPage` | Equivalence |
| `src/stream/writer/decision.rs` | `covers` | `Logkeeper.StreamJournal.Covers` | Equivalence |
| `src/stream/writer/decision.rs` | `acknowledged` | `Logkeeper.StreamJournal.QuorumAccepted` | Equivalence |
| `src/stream/writer/decision.rs` | `outranks` | `Logkeeper.StreamJournal.RecoveryLE` | Equivalence |
| `src/stream/writer/decision.rs` | `matches_epoch` | `Logkeeper.StreamWriter.MatchesEpoch` | Equivalence |
| `src/stream/writer/decision.rs` | `can_sync_from` | `Logkeeper.StreamWriter.SyncStart` | Equivalence |
| `src/stream/writer/decision.rs` | `append_head` | `Logkeeper.StreamWriter.AppendHead` | Equivalence |
| `src/stream/writer/decision.rs` | `accepted_tail` | `Logkeeper.StreamWriter.AcceptedTail` | Equivalence |
| `src/stream/writer/decision.rs` | `fresh_sample` | `Logkeeper.StreamHead.FreshSample` | Equivalence |
| `src/stream/writer/decision.rs` | `sample_index` | `Logkeeper.StreamHead.SampleIndex` | Equivalence |
| `src/stream/writer/decision.rs` | `eligible_sample` | `Logkeeper.StreamHead.EligibleSample` | Equivalence |
| `src/stream/writer/decision.rs` | `head_quorum` | `Logkeeper.StreamHead.HeadQuorum` | Equivalence |
| `verification/verus/stream_keeper/laws.rs` | `create_cannot_reuse_a_stream_id` | See `live` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `seal_requires_a_higher_epoch_or_same_identity` | See `may_seal` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `sync_cannot_replace_headted_records` | See `preserves_head` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `sync_head_is_monotone_and_bounded` | See `sync_head_valid` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `append_requires_both_current_promise_and_sync` | See `may_append` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `append_retry_must_match_the_whole_existing_range` | See `append_retry` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `trim_cannot_cross_the_head` | See `may_trim` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `check_reports_the_existing_tail` | See `checked_tail` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `read_cannot_expose_the_accepted_tail` | See `read_head` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `read_cannot_cross_the_floor` | See `may_read` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `delete_is_terminal` | See `tombstone` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `create_admits_only_a_named_member_under_a_held_key` | See `may_create` | Verus checks the executable law. |
| `verification/verus/stream_keeper/laws.rs` | `discard_needs_a_tip_without_this_keeper_covering_its_chain` | See `may_discard` | Verus checks the executable law. |
| `verification/verus/stream_chain/laws.rs` | `a_link_continues_the_chain_tail_at_the_record_tail` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `no_link_follows_a_delete` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `an_append_link_carries_the_promise` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_publication_cut_holds_the_links_below_its_head` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_keeper_signs_the_committed_head_not_the_accepted_tail` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_head_is_signed_only_by_a_member_holding_its_leaves` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_link_is_signed_once_after_it_commits` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_learner_admits_itself_only_with_the_whole_assigned_tail` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_seal_behind_the_committed_chain_is_stale` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_committed_link_is_never_replaced` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_writer/laws.rs` | `one_keeper_cannot_head` | See `acknowledged` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `an_ack_in_another_epoch_cannot_head` | See `covers` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `an_ack_for_a_shorter_prefix_cannot_head` | See `covers` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `either_pair_of_survivors_can_head` | See `acknowledged` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `latest_synced_wins_even_if_shorter` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `longer_history_wins_at_equal_synced` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `synced_zero_outranks_no_synced_epoch` | See `outranks` | Verus checks the executable law. |

## Stream WAL

| Source | Declaration | Reference | Status |
| --- | --- | --- | --- |
| `src/stream/keeper/wal_layout.rs` | `frame_body_fits` | `Logkeeper.StreamWAL.FrameBodyFits` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `checksum_matches` | `Logkeeper.StreamWAL.ChecksumMatches` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `extent_fits` | `Logkeeper.StreamWAL.ExtentFits` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `place_extent` | `Logkeeper.StreamWAL.PlaceExtent` | Equivalence |
| `src/stream/keeper/wal_bytes.rs` | `frame_decode_wire` | `Logkeeper.StreamWAL.FrameDecodeWire` | Equivalence |
| `src/stream/keeper/wal_bytes.rs` | `frame_wire` | `Logkeeper.StreamWAL.FrameWire` | Equivalence |
| `src/stream/keeper/wal_bytes.rs` | `fragment_wire` | `Logkeeper.StreamWAL.FragmentWire` | Equivalence |
| `src/stream/keeper/checkpoint_bytes.rs` | `index_wire` | `Logkeeper.StreamWAL.IndexWire` | Equivalence |
| `src/stream/keeper/checkpoint_bytes.rs` | `extent_wire` | `Logkeeper.StreamWAL.ExtentWire` | Equivalence |
| `src/stream/keeper/checkpoint_bytes.rs` | `stream_index_wire` | `Logkeeper.StreamWAL.StreamIndexWire` | Equivalence |
| `verification/verus/stream_wal/laws.rs` | `frame_never_reads_past_segment` | `Logkeeper.StreamWAL.FrameBodyFits` | Arithmetic consequence |
| `verification/verus/stream_wal/laws.rs` | `extent_stays_in_its_pack` | `Logkeeper.StreamWAL.ExtentFits` | Arithmetic consequence |
| `verification/verus/stream_wal/laws.rs` | `new_extents_are_adjacent` | `Logkeeper.StreamWAL.PlaceExtent` | Arithmetic consequence |
| `verification/verus/stream_wal/laws.rs` | `frame_head` | `Logkeeper.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `frame_decodes_its_encoding` | `Logkeeper.StreamWAL.encoded_frame_decodes` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_frame_reencodes_exactly` | `Logkeeper.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `every_frame_truncation_is_rejected` | `Logkeeper.StreamWAL.encoded_frame_truncation` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `corrupted_frame_crc_is_rejected` | `Logkeeper.StreamWAL.mismatched_frame_crc_is_rejected` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `pack_write_read_correspondence` | `Logkeeper.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `corrupted_extent_crc_is_rejected` | `Logkeeper.StreamWAL.ChecksumMatches` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_stream_index_reencodes_exactly` | `Logkeeper.StreamWAL.StreamIndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `stream_index_decodes_its_encoding` | `Logkeeper.StreamWAL.StreamIndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `index_header_fields` | `Logkeeper.StreamWAL.IndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `index_header_round_trip` | `Logkeeper.StreamWAL.IndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_index_header_reencodes_exactly` | `Logkeeper.StreamWAL.IndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `every_index_header_truncation_is_rejected` | `Logkeeper.StreamWAL.IndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `corrupted_index_header_crc_is_rejected` | `Logkeeper.StreamWAL.IndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `extent_fields` | `Logkeeper.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `extent_round_trip` | `Logkeeper.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_extent_reencodes_exactly` | `Logkeeper.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `wal_entry_round_trip` | `Logkeeper.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_wal_entry_reencodes_exactly` | `Logkeeper.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `fragment_round_trip` | `Logkeeper.StreamWAL.FragmentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_fragment_reencodes_exactly` | `Logkeeper.StreamWAL.FragmentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `framed_checkpoint_row_round_trip` | `Logkeeper.StreamWAL.StreamIndexWire` | Composed Verus byte law |
