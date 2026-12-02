# Verus and Lean correspondence inventory

The harness rows cover every function in `verification/verus/*/laws.rs` and
`proof.rs` except each entry point `main`. The additional rows name imported
predicates and selected dependency helpers. The `areas/<area>/specs.json`
manifests resolve qualified Lean names for the mechanically linked definitions.
Short Lean names below refer to the module named in each Verus area's README.
New coverage rows can live in `areas/<area>/inventory.md`.

- **Equivalence** is checked by Lean against a definition generated from the named Rust source.
- **Predicate link** identifies the checked predicate or projection used by the
  law. The law's executable proof remains with Verus. Remaining aspects of the
  correspondence are described in the row or in the area README.
- **Open** identifies the untranslated construct or the missing projection.
- **Local** or **Translated helper** identifies a function with no independent Lean counterpart claimed.

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/ticket.rs` | `matches_ticket` | `Logkeeper.Legacy.StreamProposer.MatchesTicket` | Equivalence |
| `src/stream/proposer/ticket.rs` | `next_ticket` | `Logkeeper.Legacy.StreamProposer.NextTicket` | Equivalence |

### Stream journal

| Rust source | Declaration | Lean counterpart | Coverage |
|---|---|---|---|
| `src/stream/keeper/rules.rs` | `seal_matches` | `Logkeeper.Legacy.StreamIO.SealMatches` | Equivalence |
| `src/stream/keeper/rules.rs` | `record_charge` | `Logkeeper.Legacy.StreamIO.RecordCharge` | Equivalence |
| `src/stream/keeper/rules.rs` | `live` | `Logkeeper.Legacy.StreamJournal.Keeper.live` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_seal` | `Logkeeper.Legacy.StreamJournal.SealAllowed` | Equivalence |
| `src/stream/keeper/rules.rs` | `preserves_head` | `Logkeeper.Legacy.StreamJournal.SameCommitted` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_append` | `Logkeeper.Legacy.StreamJournal.MayAppend` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_trim` | `Logkeeper.Legacy.StreamJournal.MayTrim` | Equivalence |
| `src/stream/keeper/rules.rs` | `checked_tail` | `Logkeeper.Legacy.StreamJournal.check` | Equivalence |
| `src/stream/keeper/rules.rs` | `read_head` | `Logkeeper.Legacy.StreamJournal.readPage` | Equivalence |
| `src/stream/keeper/rules.rs` | `tombstone` | `Logkeeper.Legacy.StreamJournal.deleteKeeper` | Equivalence |
| `src/stream/keeper/rules.rs` | `sync_head_valid` | `Logkeeper.Legacy.StreamIO.SyncHeadAdmitted` | Equivalence |
| `src/stream/keeper/rules.rs` | `append_retry` | `Logkeeper.Legacy.StreamJournal.appendAt` | Equivalence |
| `src/stream/keeper/rules.rs` | `may_read` | `Logkeeper.Legacy.StreamJournal.readPage` | Equivalence |
| `src/stream/writer/decision.rs` | `covers` | `Logkeeper.Legacy.StreamJournal.Covers` | Equivalence |
| `src/stream/writer/decision.rs` | `acknowledged` | `Logkeeper.Legacy.StreamJournal.QuorumAccepted` | Equivalence |
| `src/stream/writer/decision.rs` | `outranks` | `Logkeeper.Legacy.StreamReconfiguration.SealRankBelow` | Equivalence |
| `src/stream/writer/decision.rs` | `can_sync_from` | `Logkeeper.Legacy.StreamWriter.SyncStart` | Equivalence |
| `src/stream/writer/decision.rs` | `append_head` | `Logkeeper.Legacy.StreamWriter.AppendHead` | Equivalence |
| `src/stream/writer/decision.rs` | `accepted_tail` | `Logkeeper.Legacy.StreamWriter.AcceptedTail` | Equivalence |
| `src/stream/writer/decision.rs` | `fresh_sample` | `Logkeeper.Legacy.StreamHead.FreshSample` | Equivalence |
| `src/stream/writer/decision.rs` | `sample_index` | `Logkeeper.Legacy.StreamHead.SampleIndex` | Equivalence |
| `src/stream/writer/decision.rs` | `eligible_sample` | `Logkeeper.Legacy.StreamHead.EligibleSample` | Equivalence |
| `src/stream/writer/decision.rs` | `head_quorum` | `Logkeeper.Legacy.StreamHead.HeadQuorum` | Equivalence |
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
| `verification/verus/stream_chain/laws.rs` | `a_seal_behind_a_committed_move_is_stale` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_chain/laws.rs` | `a_committed_link_is_never_replaced` | — | Local — chain rule law; P4 links the Lean `StreamReconfiguration` model |
| `verification/verus/stream_proposer/laws.rs` | `a_change_commits_on_both_majorities` | See `committed_across` | Local — decision law; Lean `StreamReconfiguration.linkIncoming` states the two majorities |
| `verification/verus/stream_proposer/laws.rs` | `two_majorities_of_one_ensemble_share_a_member` | — | Local — arithmetic law |
| `verification/verus/stream_proposer/laws.rs` | `a_seal_needs_every_named_ensemble` | See `seal_quorum` | Local — decision law; Lean `StreamReconfiguration` ranks over all named ensembles |
| `verification/verus/stream_proposer/laws.rs` | `fenced_only_when_a_majority_refused_and_no_lane_may_hold_it` | See `reports_fenced` | Local — decision law |
| `verification/verus/stream_writer/laws.rs` | `one_keeper_cannot_head` | See `acknowledged` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `an_ack_in_another_epoch_cannot_head` | See `covers` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `an_ack_for_a_shorter_prefix_cannot_head` | See `covers` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `either_pair_of_survivors_can_head` | See `acknowledged` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `latest_synced_wins_even_if_shorter` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `longer_history_wins_at_equal_synced` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `longer_chain_wins_at_equal_tail` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `chain_never_outweighs_tail` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_writer/laws.rs` | `synced_zero_outranks_no_synced_epoch` | See `outranks` | Verus checks the executable law. |
| `verification/verus/stream_append_batch/laws.rs` | `agrees` | — | Verus byte agreement over a confirmed interval |
| `verification/verus/stream_append_batch/laws.rs` | `extend_exact_payload_agreement` | See `StreamJournal.appendAt` | Verus composition under exact span agreement |
| `verification/verus/stream_append_batch/laws.rs` | `complete_batch_agrees_at_every_submitted_position` | See `StreamJournal.appendAt` | Verus composition under exact span agreement |
| `verification/verus/stream_append_batch/laws.rs` | `retry_then_admission_cover_all_the_positions` | — | Verus executable coverage law |

## Stream WAL

| Source | Declaration | Reference | Status |
| --- | --- | --- | --- |
| `src/stream/keeper/wal_layout.rs` | `frame_body_fits` | `Logkeeper.Legacy.StreamWAL.FrameBodyFits` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `checksum_matches` | `Logkeeper.Legacy.StreamWAL.ChecksumMatches` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `extent_fits` | `Logkeeper.Legacy.StreamWAL.ExtentFits` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `place_extent` | `Logkeeper.Legacy.StreamWAL.PlaceExtent` | Equivalence |
| `src/stream/keeper/wal_layout.rs` | `replayable_prefix` | `Logkeeper.Legacy.StreamWAL.durablePrefix` | Equivalence |
| `src/stream/keeper/wal_replay.rs` | `replay_routes` | `Logkeeper.Legacy.StreamWAL.ReplayRoute` | Equivalence |
| `src/stream/keeper/wal_replay.rs` | `next_record_at` | `Logkeeper.Legacy.StreamWAL.NextRecord` | Equivalence |
| `src/stream/keeper/wal_bytes.rs` | `frame_decode_wire` | `Logkeeper.Legacy.StreamWAL.FrameDecodeWire` | Equivalence |
| `src/stream/keeper/wal_bytes.rs` | `frame_wire` | `Logkeeper.Legacy.StreamWAL.FrameWire` | Equivalence |
| `src/stream/keeper/wal_bytes.rs` | `fragment_wire` | `Logkeeper.Legacy.StreamWAL.FragmentWire` | Equivalence |
| `src/stream/keeper/checkpoint_bytes.rs` | `extent_wire` | `Logkeeper.Legacy.StreamWAL.ExtentWire` | Equivalence |
| `src/stream/keeper/checkpoint_bytes.rs` | `stream_index_wire` | `Logkeeper.Legacy.StreamWAL.StreamIndexWire` | Equivalence |
| `verification/verus/stream_wal/laws.rs` | `frame_never_reads_past_segment` | `Logkeeper.Legacy.StreamWAL.FrameBodyFits` | Arithmetic consequence |
| `verification/verus/stream_wal/laws.rs` | `extent_stays_in_its_pack` | `Logkeeper.Legacy.StreamWAL.ExtentFits` | Arithmetic consequence |
| `verification/verus/stream_wal/laws.rs` | `new_extents_are_adjacent` | `Logkeeper.Legacy.StreamWAL.PlaceExtent` | Arithmetic consequence |
| `verification/verus/stream_wal/laws.rs` | `round_marker_names_the_exact_synced_end` | — | Verus byte and offset round trip |
| `verification/verus/stream_wal/laws.rs` | `replay_requires_a_complete_durable_prefix` | `Logkeeper.Legacy.StreamWAL.durablePrefix` | Verus replay bound |
| `verification/verus/stream_wal/laws.rs` | `frame_head` | `Logkeeper.Legacy.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `frame_decodes_its_encoding` | `Logkeeper.Legacy.StreamWAL.encoded_frame_decodes` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_frame_reencodes_exactly` | `Logkeeper.Legacy.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `every_frame_truncation_is_rejected` | `Logkeeper.Legacy.StreamWAL.encoded_frame_truncation` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `corrupted_frame_crc_is_rejected` | `Logkeeper.Legacy.StreamWAL.mismatched_frame_crc_is_rejected` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `pack_write_read_correspondence` | `Logkeeper.Legacy.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `corrupted_extent_crc_is_rejected` | `Logkeeper.Legacy.StreamWAL.ChecksumMatches` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_stream_index_reencodes_exactly` | `Logkeeper.Legacy.StreamWAL.StreamIndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `stream_index_decodes_its_encoding` | `Logkeeper.Legacy.StreamWAL.StreamIndexWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `extent_fields` | `Logkeeper.Legacy.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `extent_round_trip` | `Logkeeper.Legacy.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_extent_reencodes_exactly` | `Logkeeper.Legacy.StreamWAL.ExtentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `wal_entry_round_trip` | `Logkeeper.Legacy.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_wal_entry_reencodes_exactly` | `Logkeeper.Legacy.StreamWAL.FrameWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `request_and_fragment_share_the_exact_stream_id` | `Logkeeper.Legacy.StreamWAL.FragmentWire` | Verus byte equality and round trip of the shared stream codec |
| `verification/verus/stream_wal/laws.rs` | `fragment_round_trip` | `Logkeeper.Legacy.StreamWAL.FragmentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `accepted_fragment_reencodes_exactly` | `Logkeeper.Legacy.StreamWAL.FragmentWire` | Verus byte law |
| `verification/verus/stream_wal/laws.rs` | `framed_checkpoint_row_round_trip` | `Logkeeper.Legacy.StreamWAL.StreamIndexWire` | Composed Verus byte law |
| `verification/verus/stream_wal_replay/laws.rs` | `successive_write_fragments_cover_the_exact_entry` | See `StreamWAL.scanSegment` | Verus byte law for successive source spans |
| `verification/verus/stream_wal_replay/laws.rs` | `a_split_read_copies_each_prefix_once` | — | Verus byte law for reads across fragment boundaries |
| `verification/verus/stream_wal_replay/laws.rs` | `write_fragments_advance_to_the_last_byte` | — | Verus executable fragment-boundary law |
| `verification/verus/stream_wal_replay/laws.rs` | `decoded_stream_and_position_must_match_the_replay_target` | See `replay_routes` and `next_record_at` | Verus executable replay law |
| `verification/verus/stream_append_wire/laws.rs` | `canonical_lengths_stay_within_their_same_enclosing_field` | — | Verus executable protobuf span law |
| `verification/verus/stream_append_wire/laws.rs` | `append_prefix_preserves_the_full_stream_id` | See `StreamWAL.AppendWireLayout` | Verus executable stream and request-tag law |
| `verification/verus/stream_append_wire/laws.rs` | `written_length_decodes_its_original_size` | See `StreamWAL.AppendWireLayout` | Verus encoder and decoder composition |
| `verification/verus/stream_append_wire/laws.rs` | `written_record_keeps_its_original_bytes` | See `StreamWAL.AppendWireLayout` | Verus byte law for the payload supplied to emission |
| `verification/verus/stream_append_wire/laws.rs` | `measured_scalar_size_matches_emission` | See `StreamWAL.AppendWireLayout` | Verus exact size law for omitted and present scalars |
| `verification/verus/stream_append_wire/laws.rs` | `measured_record_size_matches_emission` | See `StreamWAL.AppendWireLayout` | Verus exact size law for length-delimited records |
