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
| `src/ordered/codec/frame.rs` | `bodyLengthBounded` | `Logkeeper.Codec.bodyLengthBounded` | Equivalence |
| `src/ordered/codec/frame.rs` | `commandVersion` | `Logkeeper.Codec.commandVersion` | Equivalence |
| `src/ordered/codec/frame.rs` | `decisionHeader` | `Logkeeper.Codec.decisionHeader` | Equivalence |
| `src/ordered/codec/frame.rs` | `decisionHeaderMatches` | `Logkeeper.Codec.decisionHeaderMatches` | Equivalence |
| `src/ordered/codec/frame.rs` | `decisionRequestBytes` | `Logkeeper.Codec.decisionRequestBytes` | Equivalence |
| `src/ordered/codec/frame.rs` | `flagByte` | `Logkeeper.Codec.flagByte` | Equivalence |
| `src/ordered/codec/frame.rs` | `objectNameCountFits` | `Logkeeper.CompactImage.objectNameCountFits` | Equivalence |
| `src/ordered/codec/frame.rs` | `readFixedField` | `Logkeeper.Codec.readFixedField` | Equivalence |
| `src/ordered/codec/frame.rs` | `readFlag` | `Logkeeper.Codec.readFlag` | Equivalence |
| `src/ordered/codec/frame.rs` | `withdrawalIdentityAdmissible` | `Logkeeper.Codec.withdrawalIdentityAdmissible` | Equivalence |
| `src/ordered/codec/frame.rs` | `withdrawnWorkerCountBounded` | `Logkeeper.Codec.withdrawnWorkerCountBounded` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `allSnapshotRowsValid` | `Logkeeper.CompactImage.allSnapshotRowsValid` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `boundedMap` | `Logkeeper.CompactImage.boundedMap` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `checksSnapshotRow` | — | Open — closure-call specification |
| `src/ordered/codec/snapshot_checks.rs` | `fenceRowValid` | `Logkeeper.CompactImage.fenceRowValid` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `generationInRange` | `Logkeeper.CompactImage.generationInRange` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `holdReceiptMatches` | `Logkeeper.CompactImage.holdReceiptMatches` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `lastSnapshotKey` | — | Local — maximal element of the native map |
| `src/ordered/codec/snapshot_checks.rs` | `leaseRowValid` | `Logkeeper.CompactImage.leaseRowValid` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `objectControlTrailerCanonical` | `Logkeeper.CompactImage.objectControlTrailerCanonical` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `oldRootKeyIncreases` | `Logkeeper.CompactImage.oldRootKeyIncreases` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `receiptExpiryPartition` | `Logkeeper.CompactImage.receiptExpiryPartition` | Open — stored receipt fields and map-to-retry-row projection |
| `src/ordered/codec/snapshot_checks.rs` | `receiptPartition` | `Logkeeper.CompactImage.receiptPartition` | Open — stored receipt fields and map-to-retry-row projection |
| `src/ordered/codec/snapshot_checks.rs` | `receiptPositionFresh` | `Logkeeper.CompactImage.receiptPositionFresh` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `receiptPositionsUnique` | `Logkeeper.CompactImage.receiptPositionsUnique` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `receiptRowValid` | `Logkeeper.CompactImage.receiptRowValid` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `reducerInvariant` | `Logkeeper.CompactImage.reducerInvariant` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `rootReferenceRowValid` | `Logkeeper.CompactImage.rootReferenceRowValid` | Equivalence |
| `src/ordered/codec/snapshot_checks.rs` | `strictlyIncreasingKeys` | `Logkeeper.CompactImage.strictlyIncreasingKeys` | Equivalence |
| `src/ordered/lease_reducer.rs` | `after_disposal` | `DisposalLease.OwnerStep.dispose` | Open — owner-scoped map and hold backing projection |
| `src/ordered/lease_reducer.rs` | `after_prune` | `DisposalLease.OwnerImage.prune` | Open — owner-scoped map and hold backing projection |
| `src/ordered/lease_reducer.rs` | `held_by` | `DisposalLease.OwnerImage.backed` | Open — owner-scoped map and hold backing projection |
| `src/ordered/lease_reducer.rs` | `interval_available` | `DisposalLease.interval_available` | Equivalence |
| `src/ordered/lease_reducer.rs` | `retired_rows` | `DisposalLease.OwnerStep.dispose` | Open — owner-scoped map and hold backing projection |
| `src/ordered/object_names.rs` | `objectNameBefore` | `Logkeeper.CompactImage.objectNameBefore` | Open — pivot-based comparison versus inductive list lexicographic order |
| `src/ordered/object_names.rs` | `objectNamesCanonical` | `Logkeeper.CompactImage.objectNamesCanonical` | Open — fixed-width and adjacency projection |
| `src/ordered/object_names.rs` | `orderAt` | `Logkeeper.CompactImage.objectNameBefore` | Open — pivot-based comparison versus inductive list lexicographic order |
| `src/ordered/object_names.rs` | `zeroName` | `Logkeeper.CompactImage.zeroName` | Equivalence |
| `src/ordered/object_withdrawal.rs` | `referenced` | `Logkeeper.ObjectWithdrawal.referenced` | Open — physical root and suffix ownership projection |
| `src/ordered/replication/rules.rs` | `ballot_lt` | `Logkeeper.PrefixAgreement.ballotRank` | Equivalence |
| `src/ordered/replication/slot_header.rs` | `big_endian_round_trips` | `Logkeeper.VoterSlotHeader.big_endian_round_trips` | Open — bitvector operations or nested descriptor projection |
| `src/ordered/replication/slot_header.rs` | `decodeBE` | `Logkeeper.VoterSlotHeader.decodeBE` | Open — bitvector operations or nested descriptor projection |
| `src/ordered/replication/slot_header.rs` | `encodeBE` | `Logkeeper.VoterSlotHeader.encodeBE` | Open — bitvector operations or nested descriptor projection |
| `src/ordered/replication/slot_header.rs` | `slotDescriptor` | `Logkeeper.VoterSlotHeader.slotDescriptor` | Open — bitvector operations or nested descriptor projection |
| `src/ordered/replication/slot_header.rs` | `slotHeaderLengthValid` | `Logkeeper.VoterSlotHeader.slotHeaderLengthValid` | Open — bitvector operations or nested descriptor projection |
| `src/ordered/replication/slot_header.rs` | `slotHeaderMatches` | `Logkeeper.VoterSlotHeader.slotHeaderMatches` | Open — bitvector operations or nested descriptor projection |
| `src/ordered/replication/slot_header.rs` | `voterSlotMagic` | `Logkeeper.VoterSlotHeader.voterSlotMagic` | Equivalence |
| `src/ordered/replication/transport_fields.rs` | `ballotBytes` | `Logkeeper.VoterTransport.ballotBytes` | Open — fixed-width word encoding and nested slot structures |
| `src/ordered/replication/transport_fields.rs` | `ballotValid` | `Logkeeper.VoterTransport.ballotValid` | Open — fixed-width word encoding and nested slot structures |
| `src/ordered/replication/transport_fields.rs` | `responseKind` | `Logkeeper.VoterTransport.responseKind` | Equivalence |
| `src/ordered/replication/transport_fields.rs` | `transportGroupMatches` | `Logkeeper.VoterTransport.transportGroupMatches` | Equivalence |
| `src/ordered/replication/transport_fields.rs` | `transportMagic` | `Logkeeper.VoterTransport.transportMagic` | Equivalence |
| `src/ordered/replication/transport_fields.rs` | `voteSlotsMatch` | `Logkeeper.VoterTransport.voteSlotsMatch` | Open — fixed-width word encoding and nested slot structures |
| `src/ordered/retention.rs` | `pinsSuffix` | `Logkeeper.Protocol.pinsSuffix` | Equivalence |
| `src/ordered/retention.rs` | `recordCredit` | `Logkeeper.Protocol.Credit.addDebit` | Equivalence |
| `src/ordered/retention.rs` | `trimCredit` | `Logkeeper.Protocol.trimCredit` | Equivalence |
| `verification/verus/compact_image/laws.rs` | `a_checked_hold_has_a_matching_receipt` | `CompactImage.holdReceiptMatches` | Predicate link via `link_holdReceiptMatches` |
| `verification/verus/compact_image/laws.rs` | `accepted_compact_image_bytes_reencode_exactly` | `CompactImage.accepted_compact_image_bytes_reencode_exactly` | Open — ordered map rebuild and full layout projection |
| `verification/verus/compact_image/laws.rs` | `accepted_fence_has_bounded_coordinates` | `CompactImage.fenceRowValid` | Predicate link via `link_fenceRowValid` |
| `verification/verus/compact_image/laws.rs` | `accepted_lease_has_retained_owner_and_bounds` | `CompactImage.leaseRowValid` | Predicate link via `link_leaseRowValid` |
| `verification/verus/compact_image/laws.rs` | `accepted_object_control_trailer_matches_encoder_presence` | `CompactImage.objectControlTrailerCanonical` | Predicate link via `link_objectControlTrailerCanonical` |
| `verification/verus/compact_image/laws.rs` | `accepted_old_root_rows_are_in_revision_order` | `CompactImage.oldRootKeyIncreases` | Predicate link via `link_oldRootKeyIncreases` |
| `verification/verus/compact_image/laws.rs` | `accepted_reference_has_known_root_and_increasing_key` | `CompactImage.rootReferenceRowValid` | Predicate link via `link_rootReferenceRowValid` |
| `verification/verus/compact_image/laws.rs` | `accepting_a_receipt_preserves_unique_decision_positions` | `CompactImage.receiptPositionFresh`, `receiptRowValid`, `receiptPartition`, `receiptExpiryPartition` | Predicate link via `link_receiptPositionFresh` (freshness and row guard. exact typed keys and expiry partition pending) |
| `verification/verus/compact_image/laws.rs` | `decoded_receipts_use_exact_retry_and_expiry_keys` | `CompactImage.receiptPositionFresh`, `receiptRowValid`, `receiptPartition`, `receiptExpiryPartition` | Predicate link via `link_receiptPositionFresh` (freshness and row guard. exact typed keys and expiry partition pending) |
| `verification/verus/compact_image/laws.rs` | `insertion_preserves_checked_snapshot_rows` | `CompactImage.allSnapshotRowsValid`, `boundedMap` | Predicate link via `link_allSnapshotRowsValid` (checked rows. map update and decoder construction pending) |
| `verification/verus/compact_image/laws.rs` | `one_invalid_hold_prevents_recovery` | `CompactImage.one_invalid_hold_prevents_recovery` | Predicate link via `link_allSnapshotRowsValid` (row predicate. closure-call specification and map traversal pending) |
| `verification/verus/compact_image/laws.rs` | `the_reducer_invariant_excludes_reused_receipt_positions` | `CompactImage.reducerInvariant`, `receiptPositionsUnique` | Predicate link via `link_reducerInvariant` (projected image. construction from native reducer state pending) |
| `verification/verus/compact_image/laws.rs` | `vacant_generation_obeys_epoch` | `CompactImage.generationInRange` | Predicate link via `link_generationInRange` |
| `verification/verus/compact_image/layout.rs` | `canonicalCompactImageLayout` | `Logkeeper.CompactImage.canonicalCompactImageLayout` | Open — typed admission conditions and exact consumed-byte layout projection |
| `verification/verus/compact_image/layout.rs` | `compactImageAdmissible` | `Logkeeper.CompactImage.compactImageAdmissible` | Open — typed admission conditions and exact consumed-byte layout projection |
| `verification/verus/compact_image/layout.rs` | `compactImageBytesAdmissible` | `Logkeeper.CompactImage.compactImageBytesAdmissible` | Open — typed admission conditions and exact consumed-byte layout projection |
| `verification/verus/compact_image/layout.rs` | `compactImageLayoutBytes` | `Logkeeper.CompactImage.compactImageLayoutBytes` | Open — typed admission conditions and exact consumed-byte layout projection |
| `verification/verus/compact_image/layout.rs` | `oldRootsInOrder` | `Logkeeper.CompactImage.strictlyIncreasingKeys` | Open — tuple row projection in the layout proof |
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
| `verification/verus/mirrored_voter_media/laws.rs` | `a_mismatched_digest_is_ineligible` | — | Local — digest comparison helper |
| `verification/verus/mirrored_voter_media/laws.rs` | `a_reply_requires_both_syncs` | `SelectionFence.SyncTrace`, `mirrored`, `reply_requires_both_syncs` | Open — guarded match and projection from physical write log to inductive trace |
| `verification/verus/mirrored_voter_media/laws.rs` | `a_sync_or_tear_keeps_the_acknowledged_rank` | `SelectionFence.Keeps`, `Step` | Predicate link via `link_keeps` (rank predicate) |
| `verification/verus/mirrored_voter_media/laws.rs` | `acknowledged` | `SelectionFence.SyncTrace`, `mirrored`, `reply_requires_both_syncs` | Open — guarded match and projection from physical write log to inductive trace |
| `verification/verus/mirrored_voter_media/laws.rs` | `any_surviving_slot_keeps_the_acknowledged_rank` | `SelectionFence.any_surviving_slot_keeps_the_acknowledged_rank`, `one_tear_leaves_the_mirrored_image` | Predicate link via `link_keeps` (rank predicate) |
| `verification/verus/mirrored_voter_media/laws.rs` | `ballot_le` | `Logkeeper.PrefixAgreement.ballotRank` | Equivalence |
| `verification/verus/mirrored_voter_media/laws.rs` | `dominates` | `Logkeeper.SelectionFence.Image.Dominates` | Equivalence |
| `verification/verus/mirrored_voter_media/laws.rs` | `keeps` | `Logkeeper.SelectionFence.Keeps` | Equivalence |
| `verification/verus/mirrored_voter_media/laws.rs` | `one_detectable_tear_after_ack_selects_the_acknowledged_image` | `SelectionFence.any_surviving_slot_keeps_the_acknowledged_rank`, `one_tear_leaves_the_mirrored_image` | Predicate link via `link_keeps` (rank predicate) |
| `verification/verus/mirrored_voter_media/laws.rs` | `promise_le` | — | Translated helper |
| `verification/verus/mirrored_voter_media/laws.rs` | `read_back_visits_both_physical_slots` | `SelectionFence.AtFence`, `MirrorsFence` | Open — physical read events, authenticated descriptors and external disk contracts |
| `verification/verus/mirrored_voter_media/laws.rs` | `selection_prefers_the_newer_generation` | `SelectionFence.selectSlot`, `selection_prefers_the_newer_generation` | Open — relation appears in the shipped selection contract, with error and slot-index projections |
| `verification/verus/mirrored_voter_media/laws.rs` | `state_of` | — | Translated helper |
| `verification/verus/mirrored_voter_media/laws.rs` | `sync_step` | `SelectionFence.SyncStep` | Open — guarded match and media-event projection |
| `verification/verus/mirrored_voter_media/laws.rs` | `sync_trace` | `SelectionFence.SyncTrace`, `mirrored`, `reply_requires_both_syncs` | Open — guarded match and projection from physical write log to inductive trace |
| `verification/verus/object_name_codec/laws.rs` | `admitted_object_names_are_bounded_sorted_unique_and_nonzero` | `CompactImage.objectNameBefore`, `objectNamesCanonical`, `admitted_object_names_are_bounded_sorted_unique_and_nonzero` | Open — fixed-width lexicographic and adjacent-list projections |
| `verification/verus/object_name_codec/laws.rs` | `increasing_names_are_pairwise_ordered` | `CompactImage.objectNameBefore`, `objectNamesCanonical`, `admitted_object_names_are_bounded_sorted_unique_and_nonzero` | Open — fixed-width lexicographic and adjacent-list projections |
| `verification/verus/object_name_codec/laws.rs` | `object_name_order_is_transitive` | `CompactImage.objectNameBefore`, `objectNamesCanonical`, `admitted_object_names_are_bounded_sorted_unique_and_nonzero` | Open — fixed-width lexicographic and adjacent-list projections |
| `verification/verus/object_withdrawal/laws.rs` | `canAdmitReferences` | `Logkeeper.ObjectWithdrawal.canAdmitReferences` | Equivalence |
| `verification/verus/object_withdrawal/laws.rs` | `canWithdraw` | `Logkeeper.ObjectWithdrawal.canWithdraw` | Equivalence |
| `verification/verus/object_withdrawal/laws.rs` | `fenced` | `Logkeeper.ObjectWithdrawal.fenced` | Equivalence |
| `verification/verus/object_withdrawal/laws.rs` | `fenced_refuses_opaque_references` | `ObjectWithdrawal.fenced`, `canAdmitReferences` | Predicate link via `link_fenced` (fence domain. opaque branch pending) |
| `verification/verus/object_withdrawal/laws.rs` | `fenced_refuses_reference` | `ObjectWithdrawal.fenced`, `canAdmitReferences` | Predicate link via `link_canAdmitReferences` (explicit names) |
| `verification/verus/object_withdrawal/laws.rs` | `referenced_refuses_withdrawal` | `ObjectWithdrawal.referenced`, `canWithdraw` | Predicate link via `link_canWithdraw` (given complete/live projections) |
| `verification/verus/object_withdrawal/laws.rs` | `retry_withdrawal_matches_version` | `ObjectWithdrawal.State.fence`, `order_preserves_fence` | Predicate link via `link_fenced` (membership. map update, exact version and trace composition pending) |
| `verification/verus/object_withdrawal/laws.rs` | `withdrawn_name_stays_fenced` | `ObjectWithdrawal.State.fence`, `order_preserves_fence` | Predicate link via `link_fenced` (membership. map update, exact version and trace composition pending) |
| `verification/verus/ordered_admission/laws.rs` | `debit` | `Logkeeper.OrderedAdmission.debit` | Equivalence |
| `verification/verus/ordered_admission/laws.rs` | `debit_matches_reference` | `OrderedAdmission.debit` | Predicate link via `link_debit` |
| `verification/verus/ordered_admission/laws.rs` | `debit_value` | — | Translated helper |
| `verification/verus/ordered_admission/laws.rs` | `fingerprint_equality_matches_reference` | `OrderedAdmission.matchesFingerprint` | Predicate link via `link_matchesFingerprint` |
| `verification/verus/ordered_admission/laws.rs` | `maintenance_at_data_ceiling` | `OrderedAdmission.maintenance_at_data_ceiling` | Predicate link via `link_debit` |
| `verification/verus/ordered_admission/laws.rs` | `matchesFingerprint` | `Logkeeper.OrderedAdmission.matchesFingerprint` | Equivalence |
| `verification/verus/ordered_admission/laws.rs` | `pinsSuffix` | `Logkeeper.OrderedAdmission.pinsSuffix` | Equivalence |
| `verification/verus/ordered_admission/laws.rs` | `pins_suffix_matches_reference` | `OrderedAdmission.pinsSuffix` | Predicate link via `link_pinsSuffix` |
| `verification/verus/ordered_admission/laws.rs` | `retainsReceipt` | `Logkeeper.OrderedAdmission.retainsReceipt` | Equivalence |
| `verification/verus/ordered_admission/laws.rs` | `retains_receipt_matches_reference` | `OrderedAdmission.retainsReceipt` | Predicate link via `link_retainsReceipt` |
| `verification/verus/ordered_budgets/laws.rs` | `admitted_ordinary_append_preserves_funding` | `OrderedBudgets.fundedBudget`, `appendBudget` | Predicate link via `link_fundedBudget` (invariant and charge. executable result projection pending) |
| `verification/verus/ordered_budgets/laws.rs` | `fundedBudget` | `Logkeeper.OrderedBudgets.fundedBudget` | Equivalence |
| `verification/verus/ordered_budgets/laws.rs` | `funded_window_implies_retained_room` | `OrderedBudgets.funded_window_implies_retained_room` | Predicate link via `link_fundedBudget` |
| `verification/verus/ordered_budgets/laws.rs` | `funding_new_window` | `OrderedBudgets.funding_new_window`, `trace_preserves_funding` | Predicate link via `link_fundedBudget` (funding predicate) |
| `verification/verus/ordered_budgets/laws.rs` | `maintenance_funding_is_independent` | `OrderedBudgets.fundedBudget`, `appendBudget` | Predicate link via `link_fundedBudget` (invariant and charge. executable result projection pending) |
| `verification/verus/ordered_budgets/laws.rs` | `recordCharge` | `Logkeeper.OrderedBudgets.recordCharge` | Equivalence |
| `verification/verus/ordered_budgets/laws.rs` | `record_charge_matches_reference` | `OrderedBudgets.referenceCharge`, `recordCharge` | Predicate link via `link_recordCharge` |
| `verification/verus/ordered_budgets/laws.rs` | `referenceCharge` | `Logkeeper.OrderedBudgets.referenceCharge` | Equivalence |
| `verification/verus/ordered_checkpoint/laws.rs` | `a_closed_checkpoint_refuses_new_acquisition` | `OrderedCheckpoint.a_closed_checkpoint_refuses_new_acquisition` | Predicate link via `link_may_acquire` |
| `verification/verus/ordered_checkpoint/laws.rs` | `a_held_checkpoint_cannot_close` | `OrderedCheckpoint.a_held_checkpoint_cannot_close` | Predicate link via `link_may_close` |
| `verification/verus/ordered_checkpoint/laws.rs` | `matches_preparation` | `Logkeeper.OrderedCheckpoint.matches_preparation` | Equivalence |
| `verification/verus/ordered_checkpoint/laws.rs` | `may_acquire` | `Logkeeper.OrderedCheckpoint.may_acquire` | Equivalence |
| `verification/verus/ordered_checkpoint/laws.rs` | `may_close` | `Logkeeper.OrderedCheckpoint.may_close` | Equivalence |
| `verification/verus/ordered_checkpoint/laws.rs` | `next_revision` | `Logkeeper.OrderedCheckpoint.next_revision` | Equivalence |
| `verification/verus/ordered_checkpoint/laws.rs` | `preparation_revision_advances` | `OrderedCheckpoint.preparation_revision_advances` | Predicate link via `link_next_revision` |
| `verification/verus/ordered_checkpoint/laws.rs` | `publication_keeps_prepared_custody` | `OrderedCheckpoint.publication_keeps_prepared_custody` | Predicate link via `link_matches_preparation` |
| `verification/verus/ordered_codec/domains.rs` | `commandAdmissible` | `Logkeeper.Codec.commandAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/domains.rs` | `decisionBodyAdmissible` | `Logkeeper.Codec.decisionBodyAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/domains.rs` | `optionalObjectNamesAdmissible` | `Logkeeper.Codec.optionalObjectNamesAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/domains.rs` | `recordAdmissible` | `Logkeeper.Codec.recordAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/domains.rs` | `serviceDecisionAdmissible` | `Logkeeper.Codec.serviceDecisionAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/domains.rs` | `serviceOperationAdmissible` | `Logkeeper.Codec.serviceOperationAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/domains.rs` | `serviceReplyAdmissible` | `Logkeeper.Codec.serviceReplyAdmissible` | Open — command and service domain projection through nested data-carrying variants |
| `verification/verus/ordered_codec/laws.rs` | `a_torn_object_name_is_rejected` | `CompactImage.objectNameCountFits` | Predicate link via `link_objectNameCountFits` |
| `verification/verus/ordered_codec/laws.rs` | `admitted_withdrawn_worker_count_round_trips` | `Codec.withdrawnWorkerCountBounded` | Predicate link via `link_withdrawnWorkerCountBounded` (count guard) |
| `verification/verus/ordered_codec/laws.rs` | `body_over_limit_is_rejected` | `Codec.bodyLengthBounded`, `boundedBodyLength` | Predicate link via `link_bodyLengthBounded` (decoder guard) |
| `verification/verus/ordered_codec/laws.rs` | `decision_request_bytes_round_trip` | `Codec.decisionRequestBytes`, `decision_body_round_trips_over_command_codec` | Predicate link via `link_decisionRequestBytes` (fixed header extent. supplied command codec remains independent) |
| `verification/verus/ordered_codec/laws.rs` | `decision_time_round_trips` | `Codec.decisionHeader`, `decisionHeaderMatches` | Predicate link via `link_decisionHeaderMatches` |
| `verification/verus/ordered_codec/laws.rs` | `fixed_field_round_trips_with_suffix` | `Codec.readFixedField` | Predicate link via `link_readFixedField` |
| `verification/verus/ordered_codec/laws.rs` | `flag_round_trips` | `Codec.flagByte`, `readFlag` | Predicate link via `link_readFlag` |
| `verification/verus/ordered_codec/laws.rs` | `noncanonical_flag_is_rejected` | `Codec.flagByte`, `readFlag` | Predicate link via `link_readFlag` |
| `verification/verus/ordered_codec/laws.rs` | `oversized_withdrawn_worker_count_is_rejected` | `Codec.withdrawnWorkerCountBounded` | Predicate link via `link_withdrawnWorkerCountBounded` (count guard) |
| `verification/verus/ordered_codec/laws.rs` | `referenced_commands_and_operations_share_the_name_domain` | `Codec.commandAdmissible`, `serviceOperationAdmissible` | Open — nested variant patterns and canonical name list projection |
| `verification/verus/ordered_codec/laws.rs` | `short_decision_header_is_rejected` | `Codec.decisionHeader`, `decisionHeaderMatches` | Predicate link via `link_decisionHeaderMatches` |
| `verification/verus/ordered_codec/laws.rs` | `withdrawal_command_admission_requires_both_nonzero_fields` | `Codec.withdrawalIdentityAdmissible` | Predicate link via `link_withdrawalIdentityAdmissible` |
| `verification/verus/ordered_codec/laws.rs` | `wrong_command_version_is_rejected` | `Codec.commandVersion` | Predicate link via `link_commandVersion` |
| `verification/verus/ordered_cohort/laws.rs` | `accept_quorum` | `Logkeeper.OrderedCohort.accept_quorum` | Equivalence |
| `verification/verus/ordered_cohort/laws.rs` | `accept_quorum_is_majority` | `OrderedCohort.accept_quorum_is_majority` | Predicate link via `link_accept_quorum` |
| `verification/verus/ordered_cohort/laws.rs` | `has_paid_repair_quorum` | `Logkeeper.OrderedCohort.has_paid_repair_quorum` | Equivalence |
| `verification/verus/ordered_cohort/laws.rs` | `matches_chosen_seal` | `Logkeeper.OrderedCohort.matches_chosen_seal` | Equivalence |
| `verification/verus/ordered_cohort/laws.rs` | `may_extend` | `Logkeeper.OrderedCohort.may_extend` | Equivalence |
| `verification/verus/ordered_cohort/laws.rs` | `repair_requires_the_chosen_destination` | `OrderedCohort.repair_requires_the_chosen_destination` | Predicate link via `link_matches_chosen_seal` |
| `verification/verus/ordered_cohort/laws.rs` | `seal_requires_paid_successor_quorum` | `OrderedCohort.seal_requires_paid_successor_quorum` | Predicate link via `link_has_paid_repair_quorum` |
| `verification/verus/ordered_cohort/laws.rs` | `sealed_cohort_refuses_new_decisions` | `OrderedCohort.sealed_cohort_refuses_new_decisions` | Predicate link via `link_may_extend` |
| `verification/verus/ordered_lease_reducer/laws.rs` | `expiry_disposal_clears_owner` | `DisposalLease.may_dispose`, `expiry_disposal_clears_owner`, `OwnerStep.dispose`, `unissued_disposal_is_noop` | Open — owner-scoped map updates and issued-history relation |
| `verification/verus/ordered_lease_reducer/laws.rs` | `old_root_cannot_renew` | `DisposalLease.checkpoint_open` | Open — inline checkpoint contract. compound guard checked in `link_read_lease_end` |
| `verification/verus/ordered_lease_reducer/laws.rs` | `pending_erasure_blocks_writer_changes` | `DisposalLease.writer_open`, `OwnerStep.vacate`, `ErasureCommit.generation_survives_vacancy` | Open — inline writer-open contract and mutable authority transition |
| `verification/verus/ordered_lease_reducer/laws.rs` | `read_lease_end` | `DisposalLease.read_lease_end` | Equivalence |
| `verification/verus/ordered_lease_reducer/laws.rs` | `read_lease_requires_exact_protected_basis` | `DisposalLease.read_lease_end`, `interval_available` | Predicate link via `link_read_lease_end` (access, exact owner, protected interval and end bound) |
| `verification/verus/ordered_lease_reducer/laws.rs` | `read_lease_retains_greatest_end` | `DisposalLease.retained_end`, `OwnerStep.leaseRead`, `OwnerStep.lease` | Open — mutation of the per-enrollment map and historical greatest-end projection |
| `verification/verus/ordered_lease_reducer/laws.rs` | `release_read_keeps_end_if_backed` | `DisposalLease.OwnerImage.prune`, `OwnerStep.release` | Open — hold/lease map mutation and backing projection |
| `verification/verus/ordered_lease_reducer/laws.rs` | `rotation_adds_recovery_without_dropping_existing_holds` | `DisposalLease.grant_holds`, `OwnerStep.rotate`, `ErasureCommit.erasure_floor` | Predicate link via `link_erasure_floor` (ordered rotation area. hold-map transition pending) |
| `verification/verus/ordered_lease_reducer/laws.rs` | `settlement_must_match_erasure_floor` | `DisposalLease.settlement_fence` | Open — inline settlement contract |
| `verification/verus/ordered_lease_reducer/laws.rs` | `vacancy_never_substitutes_for_enrollment` | `DisposalLease.read_lease_end`, `interval_available` | Predicate link via `link_read_lease_end` (access, exact owner, protected interval and end bound) |
| `verification/verus/ordered_lease_reducer/laws.rs` | `vacancy_preserves_epoch_and_generation` | `DisposalLease.writer_open`, `OwnerStep.vacate`, `ErasureCommit.generation_survives_vacancy` | Open — inline writer-open contract and mutable authority transition |
| `verification/verus/ordered_lease_reducer/laws.rs` | `withdrawal_preserves_pending_owners` | `DisposalLease.OwnerStep.enroll`, `OwnerStep.withdraw`, `OwnerImage.backed` | Open — exact ownership and held versus enrolled backing |
| `verification/verus/ordered_lease_reducer/laws.rs` | `writer_lease_does_not_regress_or_change_other_ends` | `DisposalLease.retained_end`, `OwnerStep.leaseRead`, `OwnerStep.lease` | Open — mutation of the per-enrollment map and historical greatest-end projection |
| `verification/verus/ordered_receipt/laws.rs` | `abstract_book` | `Logkeeper.Protocol.Ordered.abstract_book` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `barriers_never_replay` | `Protocol.Ordered.replay`, `replay_mutation`, `reissued_append_identifies_chosen_append` | Predicate link via `link_replay` (retry rule) |
| `verification/verus/ordered_receipt/laws.rs` | `expired_receipt_without_hold` | `Protocol.Ordered.retains_receipt` | Predicate link via `link_retains_receipt` (retention predicate. map update pending) |
| `verification/verus/ordered_receipt/laws.rs` | `expired_request_cannot_admit_fresh_work` | `Protocol.Ordered.fresh_request_expired` | Predicate link via `link_fresh_request_expired` |
| `verification/verus/ordered_receipt/laws.rs` | `expiry_preserves_recoverable_receipts` | `Protocol.Ordered.retains_receipt` | Predicate link via `link_retains_receipt` (retention predicate. map update pending) |
| `verification/verus/ordered_receipt/laws.rs` | `fresh_request_expired` | `Logkeeper.Protocol.Ordered.fresh_request_expired` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `mutation_receipt_within_horizon` | `Protocol.Ordered.retains_receipt` | Predicate link via `link_retains_receipt` (retention predicate. map update pending) |
| `verification/verus/ordered_receipt/laws.rs` | `mutation_retry_exact` | `Protocol.Ordered.replay`, `replay_mutation`, `reissued_append_identifies_chosen_append` | Predicate link via `link_replay` (retry rule) |
| `verification/verus/ordered_receipt/laws.rs` | `original_placement_matches` | `Logkeeper.Protocol.Ordered.original_placement_matches` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `reconciliation_requires_original_placement` | `Protocol.Ordered.original_placement_matches` | Predicate link via `link_original_placement_matches` |
| `verification/verus/ordered_receipt/laws.rs` | `record_after_apply` | `Logkeeper.Protocol.Ordered.record_after_apply` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `recording_uses_the_applied_outcome` | `Protocol.Ordered.abstract_book`, `positive_receipt_is_applied`, `refused_barrier_leaves_no_receipt` | Predicate link via `link_retain_applied` (lifecycle predicates and row projection) |
| `verification/verus/ordered_receipt/laws.rs` | `replay` | `Logkeeper.Protocol.Ordered.replay` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `replay_mutation` | `Logkeeper.Protocol.Ordered.replay_mutation` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `retain_applied` | `Logkeeper.Protocol.Ordered.retain_applied` | Equivalence |
| `verification/verus/ordered_receipt/laws.rs` | `retains_receipt` | `Logkeeper.Protocol.Ordered.retains_receipt` | Equivalence |
| `verification/verus/ordered_replay/laws.rs` | `bounded_replay_emits_original_record` | — | Local — ordered replay harness does not name a Lean counterpart |
| `verification/verus/ordered_replay/laws.rs` | `exhausted_replay_has_the_original_terminal_cut` | — | Local — ordered replay harness does not name a Lean counterpart |
| `verification/verus/ordered_replay/laws.rs` | `included` | — | Local — ordered replay harness does not name a Lean counterpart |
| `verification/verus/ordered_replay/laws.rs` | `replay_head_and_page_charge_the_exact_successor` | — | Local — ordered replay harness does not name a Lean counterpart |
| `verification/verus/ordered_replay/laws.rs` | `resume_requires_exact_cut_in_original_interval` | — | Local — ordered replay harness does not name a Lean counterpart |
| `verification/verus/ordered_replay/laws.rs` | `selected_replay_indices_cover_exact_interval` | — | Local — ordered replay harness does not name a Lean counterpart |
| `verification/verus/ordered_reducer/laws.rs` | `a_funded_window_replaces_the_allocation_and_resets_spend` | `Reducer.fundWindow`, `effect` | Open — native window projection and reducer dispatch |
| `verification/verus/ordered_reducer/laws.rs` | `a_funded_withdrawal_adds_exactly_its_fresh_fence` | `Reducer.commitWithdrawal`, `ObjectWithdrawal.Step.withdraw` | Open — native fence map and reference scan projection |
| `verification/verus/ordered_reducer/laws.rs` | `a_paid_append_advances_history_and_charges_one_lane` | `Reducer.commitAppend`, `appendEffect` | Open — concrete record, archive, cut and budget projection |
| `verification/verus/ordered_reducer/laws.rs` | `a_refused_read_does_not_change_the_retry_book_or_expiry` | `Reducer.recordReceipt`, `Protocol.Ordered.record_after_apply` | Open — paired receipt and expiry map projection |
| `verification/verus/ordered_reducer/laws.rs` | `a_retained_read_conflicts_and_a_mutation_replays_its_original` | `Reducer.cachedReceipt`, `RequestStep.cached` | Open — retained outcome and request projection |
| `verification/verus/ordered_reducer/laws.rs` | `a_successful_vacancy_keeps_its_epoch_and_generation` | `Reducer.canVacate`, `vacate`, `ErasureCommit.Step.vacate` | Open — complete authority and command projection |
| `verification/verus/ordered_rotation/laws.rs` | `admits_history` | `ErasureCommit.admits_history` | Equivalence |
| `verification/verus/ordered_rotation/laws.rs` | `erasure_floor` | `ErasureCommit.erasure_floor` | Equivalence |
| `verification/verus/ordered_rotation/laws.rs` | `exact_preparation` | `ErasureCommit.exact_preparation` | Equivalence |
| `verification/verus/ordered_rotation/laws.rs` | `generation_survives_vacancy` | `ErasureCommit.vacate`, `Step.grant` | Open — mutable authority projection through transition |
| `verification/verus/ordered_rotation/laws.rs` | `publication_closes_old_history` | `ErasureCommit.erasure_floor`, `admits_history` | Predicate link via `link_admits_history` (also links the floor calculation) |
| `verification/verus/ordered_rotation/laws.rs` | `rotated_suffix_refuses_superseded_grant` | `ErasureCommit.rotate`, `abstract_grant`, `rotated_suffix_refuses_superseded_grant` plus `Kernel.Ordered.authorize_writer` | Predicate link via `link_successor_generation` (separate writer authorization link. composition pending) |
| `verification/verus/ordered_rotation/laws.rs` | `rotation_head` | `ErasureCommit.rotation_head` | Equivalence |
| `verification/verus/ordered_rotation/laws.rs` | `rotation_installs_successor_generation` | `ErasureCommit.successor_generation` | Predicate link via `link_successor_generation` |
| `verification/verus/ordered_rotation/laws.rs` | `rotation_requires_exact_incumbent_and_head` | `ErasureCommit.rotation_head` | Predicate link via `link_rotation_head` |
| `verification/verus/ordered_rotation/laws.rs` | `rotation_requires_exact_preparation` | `ErasureCommit.exact_preparation` | Predicate link via `link_exact_preparation` |
| `verification/verus/ordered_rotation/laws.rs` | `successor_generation` | `ErasureCommit.successor_generation` | Equivalence |
| `verification/verus/ordered_serving_lease/laws.rs` | `absent_unleased_identity_is_disposable` | — | Local — concrete outcome witness |
| `verification/verus/ordered_serving_lease/laws.rs` | `admits` | `DisposalLease.Admits` | Equivalence |
| `verification/verus/ordered_serving_lease/laws.rs` | `decision_time` | `DisposalLease.decision_time` | Equivalence |
| `verification/verus/ordered_serving_lease/laws.rs` | `decision_time_is_monotone` | `DisposalLease.decision_time` | Predicate link via `link_decision_time` |
| `verification/verus/ordered_serving_lease/laws.rs` | `disposal_requires_withdrawal_and_drift` | `DisposalLease.withdrawn`, `may_dispose`, `MayDispose`, `Admits` | Predicate link via `link_may_dispose` (leased-time predicate. full disposal result composition pending) |
| `verification/verus/ordered_serving_lease/laws.rs` | `grant_change_preserves_holds` | `DisposalLease.grant_holds`, `Kernel.Ordered.ImageStep.fence` | Open — mutation of hold map and authority |
| `verification/verus/ordered_serving_lease/laws.rs` | `lease_end` | `DisposalLease.lease_end` | Equivalence |
| `verification/verus/ordered_serving_lease/laws.rs` | `lease_requires_current_enrolled_grant` | `DisposalLease.lease_end`, `Kernel.Ordered.authorize_writer` | Predicate link via `link_lease_end` |
| `verification/verus/ordered_serving_lease/laws.rs` | `may_dispose` | `DisposalLease.MayDispose` | Equivalence |
| `verification/verus/ordered_serving_lease/laws.rs` | `withdrawn` | `DisposalLease.withdrawn` | Equivalence |
| `verification/verus/ordered_serving_lease/laws.rs` | `withdrawn_owner_page_is_exact_and_bounded` | `DisposalLease.eligible_owner`, `qualifying_owners`, `owner_page` | Predicate link via `link_withdrawn_owners` (eligible set. page relation pending) |
| `verification/verus/ordered_serving_lease/laws.rs` | `withdrawn_owners` | `DisposalLease.qualifying_owners` | Equivalence |
| `verification/verus/ordered_trim/laws.rs` | `between` | — | Translated helper |
| `verification/verus/ordered_trim/laws.rs` | `trimPrefixSafe` | `Logkeeper.Protocol.trimPrefixSafe` | Equivalence |
| `verification/verus/ordered_trim/laws.rs` | `trim_credit_matches_removed_records` | `Protocol.trimCredit`, `trim_credit_matches_removed_records` | Predicate link via `link_trimCredit` (requires exact queue/debit projection) |
| `verification/verus/ordered_trim/laws.rs` | `trim_preserves_replay` | `Protocol.trimPrefixSafe`, `pinsSuffix` | Predicate link via `link_trimPrefixSafe` (single hold and interval predicate. multi-hold traversal pending) |
| `verification/verus/ordered_trim/laws.rs` | `trim_refuses_a_live_pin` | `Protocol.trimPrefixSafe`, `pinsSuffix` | Predicate link via `link_trimPrefixSafe` (single hold and interval predicate. multi-hold traversal pending) |
| `verification/verus/ordered_writer/laws.rs` | `a_displaced_enrollment_cannot_acquire_replay` | `Kernel.Ordered.is_current_enrollment` | Predicate link via `link_is_current_enrollment` |
| `verification/verus/ordered_writer/laws.rs` | `abstract_authority` | `Logkeeper.Kernel.Ordered.abstract_authority` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `abstract_history` | `Logkeeper.Kernel.Ordered.abstract_history` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `abstract_state` | `Logkeeper.Kernel.Ordered.abstract_state` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `append_next_lsn` | `Logkeeper.Kernel.Ordered.append_next_lsn` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `append_only_by_current_grant_at_next_lsn` | `Kernel.Ordered.authorize_writer`, `append_next_lsn`, `append_at_next_lsn` | Predicate link via `link_append_next_lsn` (also links authorization) |
| `verification/verus/ordered_writer/laws.rs` | `applied_append_extends_history` | `Kernel.Ordered.image_step_refines_kernel`, `trim_keeps_the_logical_history` | Predicate link via `link_abstract_state` (authority/history projection. step and trace refinement pending) |
| `verification/verus/ordered_writer/laws.rs` | `authorize_writer` | `Logkeeper.Kernel.Ordered.authorize_writer` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `grant_installation_fences_older_epochs` | `Kernel.Step.fenceWriter`, `Kernel.Ordered.next_writer_epoch` | Predicate link via `link_next_writer_epoch` (epoch calculation) |
| `verification/verus/ordered_writer/laws.rs` | `is_current_enrollment` | `Logkeeper.Kernel.Ordered.is_current_enrollment` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `next_writer_epoch` | `Logkeeper.Kernel.Ordered.next_writer_epoch` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `trim_keeps_the_logical_history` | `Kernel.Ordered.image_step_refines_kernel`, `trim_keeps_the_logical_history` | Predicate link via `link_abstract_state` (authority/history projection. step and trace refinement pending) |
| `verification/verus/ordered_writer/laws.rs` | `vacancy_clears_the_grant` | `Kernel.Ordered.withdraw_grant`, `abstract_authority` | Predicate link via `link_withdraw_grant` |
| `verification/verus/ordered_writer/laws.rs` | `withdraw_grant` | `Logkeeper.Kernel.Ordered.withdraw_grant` | Equivalence |
| `verification/verus/ordered_writer/laws.rs` | `withdrawal_clears_only_the_matching_grant` | `Kernel.Ordered.withdraw_grant`, `abstract_authority` | Predicate link via `link_withdraw_grant` |
| `verification/verus/prefix_agreement/laws.rs` | `accept_at_or_above_promise` | `DurableAcceptor.PrepareAdmitted`, `AcceptAtPromise`, `prepare_or_retry_is_step`, `accept_at_promise_is_step` | Predicate link via `link_ballot_lt` (ballot order. transition contracts pending) |
| `verification/verus/prefix_agreement/laws.rs` | `chosen_votes_bind_ballot_voter_and_image` | `PrefixAgreement.Chosen`, `JournalRefinement.Majority`, `distinct_configured_votes_are_majority` | Open — certificate assembly, roster counting and exact prefix projection |
| `verification/verus/prefix_agreement/laws.rs` | `increasing_between` | — | Local — indexed-order proof helper |
| `verification/verus/prefix_agreement/laws.rs` | `installation_carries_exact_predecessor_image` | `JournalRefinement.ExactImage`, `Protocol.Transfer.exactImage` | Open — image returned from shipped option-valued contracts and authority projection |
| `verification/verus/prefix_agreement/laws.rs` | `majority_counts_each_voter_once` | `PrefixAgreement.Chosen`, `JournalRefinement.Majority`, `distinct_configured_votes_are_majority` | Open — certificate assembly, roster counting and exact prefix projection |
| `verification/verus/prefix_agreement/laws.rs` | `majority_counts_only_configured_voters` | `PrefixAgreement.Chosen`, `JournalRefinement.Majority`, `distinct_configured_votes_are_majority` | Open — certificate assembly, roster counting and exact prefix projection |
| `verification/verus/prefix_agreement/laws.rs` | `majority_is_strict` | `PrefixAgreement.Chosen`, `JournalRefinement.Majority`, `distinct_configured_votes_are_majority` | Open — certificate assembly, roster counting and exact prefix projection |
| `verification/verus/prefix_agreement/laws.rs` | `promise_only_advances_above_floor` | `DurableAcceptor.PrepareAdmitted`, `AcceptAtPromise`, `prepare_or_retry_is_step`, `accept_at_promise_is_step` | Predicate link via `link_ballot_lt` (ballot order. transition contracts pending) |
| `verification/verus/prefix_agreement/laws.rs` | `sealing_carries_exact_predecessor_image` | `JournalRefinement.ExactImage`, `Protocol.Transfer.exactImage` | Open — image returned from shipped option-valued contracts and authority projection |
| `verification/verus/prefix_agreement/laws.rs` | `winner_dominates_observed` | `PrefixAgreement.WinnerDominates`, `RankLE` | Predicate link via `link_ballot_lt` (primary rank. winner fold pending) |
| `verification/verus/receipt_signatures/laws.rs` | `accepted_barrier_binds_claim` | `Premises.SignatureScope.canonicalStart`, `exactBarrierInvocation`, `canonical_fields_bind_claim`, `accepted_barrier_binds_claim` | Open — nested claim and request structures, domain/preimage encoding and signature contract |
| `verification/verus/receipt_signatures/laws.rs` | `accepted_barrier_receipt_is_exact` | `Premises.SignatureScope.exactBarrierReceipt`, `exactReceiptScope`, `accepted_barrier_receipt_is_exact` | Open — nested Rust record and result patterns, receipt and signed claim projections |
| `verification/verus/receipt_signatures/laws.rs` | `authenticated_barrier_receipt_binds_signed_cut` | `Premises.SignatureScope.exactBarrierReceipt`, `exactReceiptScope`, `accepted_barrier_receipt_is_exact` | Open — nested Rust record and result patterns, receipt and signed claim projections |
| `verification/verus/receipt_signatures/laws.rs` | `canonical_fields_bind_claim` | `Premises.SignatureScope.canonicalStart`, `exactBarrierInvocation`, `canonical_fields_bind_claim`, `accepted_barrier_binds_claim` | Open — nested claim and request structures, domain/preimage encoding and signature contract |
| `verification/verus/receipt_signatures/laws.rs` | `decoded_claim_has_canonical_start` | `Premises.SignatureScope.canonicalStart`, `exactBarrierInvocation`, `canonical_fields_bind_claim`, `accepted_barrier_binds_claim` | Open — nested claim and request structures, domain/preimage encoding and signature contract |
| `verification/verus/receipt_signatures/laws.rs` | `equal_checkpoint` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `equal_cut` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `equal_parts` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `equal_placement` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `equal_u64` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `equal_uuid` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `first_ascii_byte` | — | Local — byte encoding/injectivity helpers |
| `verification/verus/receipt_signatures/laws.rs` | `repair_authority_is_active` | `Premises.BarrierKeys.valid_successor_extends_rotations`, `repair_authority_is_active`, `retained_across_rotations` | Predicate link via `link_validSuccessorKeys` (key set/authorization relations. signature authentication pending) |
| `verification/verus/receipt_signatures/laws.rs` | `rotation_domain_is_distinct` | `Premises.SignatureScope.verify`, `rotation_domain_is_distinct` | Open — external signature contract, UTF-8, exact receipt/evidence preimages |
| `verification/verus/receipt_signatures/laws.rs` | `rotation_signs_in_its_own_domain` | `Premises.SignatureScope.verify`, `rotation_domain_is_distinct` | Open — external signature contract, UTF-8, exact receipt/evidence preimages |
| `verification/verus/receipt_signatures/laws.rs` | `rotation_verification_uses_its_own_domain` | `Premises.SignatureScope.verify`, `rotation_domain_is_distinct` | Open — external signature contract, UTF-8, exact receipt/evidence preimages |
| `verification/verus/receipt_signatures/laws.rs` | `valid_successor_extends_rotations` | `Premises.BarrierKeys.valid_successor_extends_rotations`, `repair_authority_is_active`, `retained_across_rotations` | Predicate link via `link_validSuccessorKeys` (key set/authorization relations. signature authentication pending) |
| `verification/verus/receipt_signatures/reference.rs` | `authenticates` | `Logkeeper.Premises.SignatureScope.verify` | Open — nested claim structures, result patterns or external signature contract |
| `verification/verus/receipt_signatures/reference.rs` | `barrier_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `be64_width` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `canonicalStart` | `Logkeeper.Premises.SignatureScope.canonicalStart` | Open — nested claim structures, result patterns or external signature contract |
| `verification/verus/receipt_signatures/reference.rs` | `checkpoint_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `cut_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `domain_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `enrollment_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `exactBarrierInvocation` | `Logkeeper.Premises.SignatureScope.exactBarrierInvocation` | Open — nested claim structures, result patterns or external signature contract |
| `verification/verus/receipt_signatures/reference.rs` | `exactBarrierReceipt` | `Logkeeper.Premises.SignatureScope.exactBarrierReceipt` | Open — nested claim structures, result patterns or external signature contract |
| `verification/verus/receipt_signatures/reference.rs` | `exactReceiptScope` | `Logkeeper.Premises.SignatureScope.exactReceiptScope` | Open — nested claim structures, result patterns or external signature contract |
| `verification/verus/receipt_signatures/reference.rs` | `placement_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `repairAuthority` | `Logkeeper.Premises.BarrierKeys.repairAuthority` | Equivalence |
| `verification/verus/receipt_signatures/reference.rs` | `request_id_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `rotation_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `uuid_bytes` | — | Local — byte encoding helpers used under `SignatureScope` |
| `verification/verus/receipt_signatures/reference.rs` | `validSuccessorKeys` | `Logkeeper.Premises.BarrierKeys.validSuccessorKeys` | Equivalence |
| `verification/verus/receipt_signatures/reference.rs` | `verificationKeys` | `Logkeeper.Premises.BarrierKeys.verificationKeys` | Equivalence |
| `verification/verus/rotation_slot_evidence/laws.rs` | `at_fence` | `Logkeeper.SelectionFence.AtFence` | Equivalence |
| `verification/verus/rotation_slot_evidence/laws.rs` | `distinct_voters` | `List.Nodup` | Equivalence |
| `verification/verus/rotation_slot_evidence/laws.rs` | `exact_rows` | `SelectionFence.RotationEvidence`, `StrictMajority`, `rotation_evidence_names_a_majority_with_both_exact_reads` | Open — voter evidence and roster/selected prefix composition |
| `verification/verus/rotation_slot_evidence/laws.rs` | `mirrors_fence` | `SelectionFence.MirrorsFence` | Open — slot-pair and authenticated physical read projections |
| `verification/verus/rotation_slot_evidence/laws.rs` | `only_new_configured_peers_can_enter_the_round` | — | Local — wire ordering and peer registration helper laws |
| `verification/verus/rotation_slot_evidence/laws.rs` | `ordered_rows_are_distinct` | `SelectionFence.RotationEvidence` (voter uniqueness) | Predicate link via `link_distinct_voters` (distinctness predicate. sortedness implication stays in Verus/Lean) |
| `verification/verus/rotation_slot_evidence/laws.rs` | `published_evidence_preserves_the_exact_rotation_and_roster` | `SelectionFence.RotationEvidence`, `StrictMajority`, `rotation_evidence_names_a_majority_with_both_exact_reads` | Predicate link via `link_distinct_voters` (voter uniqueness and attested `AtFence`. physical reads and roster/selected prefix composition pending) |
| `verification/verus/rotation_slot_evidence/laws.rs` | `recording_a_rotation_vote_preserves_exact_configured_rows` | `SelectionFence.RotationEvidence`, `StrictMajority`, `rotation_evidence_names_a_majority_with_both_exact_reads` | Open — voter evidence and roster/selected prefix composition |
| `verification/verus/rotation_slot_evidence/laws.rs` | `rotation_evidence_names_a_majority_with_both_exact_reads` | `SelectionFence.RotationEvidence`, `StrictMajority`, `rotation_evidence_names_a_majority_with_both_exact_reads` | Predicate link via `link_distinct_voters` (voter uniqueness and attested `AtFence`. physical reads and roster/selected prefix composition pending) |
| `verification/verus/rotation_slot_evidence/laws.rs` | `the_wire_preserves_the_fence_and_both_images_in_physical_order` | — | Local — wire ordering and peer registration helper laws |
| `verification/verus/voter_mirror_body/laws.rs` | `complete_mirror_preserves_original_bytes` | — | Open — production byte correspondence for mirrored voter copies |
| `verification/verus/voter_slot_header/laws.rs` | `voter_slot_header_rejects_inexact_extent` | `VoterSlotHeader.slotHeaderLengthValid`, `voter_slot_header_rejects_inexact_extent` | Open — fixed-width bit shifts, OR and truncation in `decodeBE` |
| `verification/verus/voter_slot_header/laws.rs` | `voter_slot_header_round_trips` | `VoterSlotHeader.voter_slot_header_round_trips`, `voter_slot_scope_is_exact` | Predicate link via `link_voterSlotMagic` (magic bytes. headers and word encoding pending) |
| `verification/verus/voter_slot_header/laws.rs` | `voter_slot_scope_is_exact` | `VoterSlotHeader.voter_slot_header_round_trips`, `voter_slot_scope_is_exact` | Predicate link via `link_voterSlotMagic` (magic bytes. headers and word encoding pending) |
| `verification/verus/voter_transport/laws.rs` | `a_reply_cannot_change_witness_mode` | `VoterTransport.voteReadBackMatches` | Open — predicate is inline in a shipped function contract |
| `verification/verus/voter_transport/laws.rs` | `scope_requires_both_groups` | `VoterTransport.transportGroupMatches`, `scope_requires_both_groups` | Predicate link via `link_transportGroupMatches` |
| `verification/verus/voter_transport/laws.rs` | `transport_ballot_round_trips` | `VoterTransport.ballotBytes`, `ballotValid`, `voteSlotsMatch` | Open — fixed-width word encoding and nested physical slot structures |
| `verification/verus/voter_transport/laws.rs` | `vote_reads_the_two_physical_slots_in_order` | `VoterTransport.ballotBytes`, `ballotValid`, `voteSlotsMatch` | Open — fixed-width word encoding and nested physical slot structures |
| `verification/verus/runtime_groups/laws.rs` | `conflicting_definition_is_refused` | — | Verus checks the executable law. |
| `verification/verus/runtime_groups/laws.rs` | `identical_definition_is_idempotent` | — | Verus checks the executable law. |
| `verification/verus/runtime_groups/laws.rs` | `unpersisted_group_is_never_served` | — | Verus checks the executable law. |

### Stream journal

| Rust source | Declaration | Lean counterpart | Coverage |
|---|---|---|---|
| `src/stream/keeper/rules.rs` | `seal_matches` | `Logkeeper.StreamIO.SealMatches` | Equivalence |
| `src/stream/keeper/rules.rs` | `valid_epoch_run` | `Logkeeper.StreamIO.EpochRunValid` | Equivalence |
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
| `src/stream/keeper/rules.rs` | `may_replace` | `Logkeeper.StreamReplacement.ReplaceAllowed` | Equivalence |
| `src/stream/keeper/rules.rs` | `decide_replace` | `Logkeeper.StreamReplacement.replaceDecision` | Equivalence |
| `src/stream/keeper/rules.rs` | `valid_ensemble_ids` | `Logkeeper.StreamReplacement.ValidEnsemble` | Equivalence |
| `src/stream/keeper/rules.rs` | `install_ensemble` | `Logkeeper.StreamReplacement.installEnsemble` | Equivalence |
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
| `verification/verus/stream_keeper/laws.rs` | `replace_requires_a_synced_current_ensemble_with_one_new_member` | See `may_replace` | Verus checks the executable law. |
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
