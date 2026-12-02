# Authenticated history verification inventory

| Rust source | Declaration | Lean definition | Coverage |
| --- | --- | --- | --- |
| `history/src/attest/verify/rules.rs` | `quorum` | `Logkeeper.Generated.Areas.history_rules.Reference.quorum` | Equivalence |
| `history/src/attest/verify/rules.rs` | `step_rule` | `Logkeeper.Generated.Areas.history_rules.Reference.stepRule` | Equivalence |
| `history/src/attest/verify/rules.rs` | `head_fits` | `Logkeeper.Generated.Areas.history_rules.Reference.headFits` | Equivalence |
| `history/src/attest/verify/rules.rs` | `roster_step` | `Logkeeper.Generated.Areas.history_rules.Reference.rosterStep` | Equivalence |
| `history/src/attest/verify/rules.rs` | `pick_survivor` | `Logkeeper.Generated.Areas.history_rules.Reference.pickSurvivor` | Equivalence |
| `history/src/attest/verify/rules.rs` | `page_positions_ok` | `Logkeeper.Generated.Areas.history_rules.Reference.pagePositions` | Equivalence |
| `verification/verus/history_rules/laws.rs` | `a_quorum_needs_f_plus_one_distinct_members` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `an_outsider_or_duplicate_share_rejects` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `an_invalid_signature_rejects` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_link_continues_index_digest_and_at` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_reconfigure_binds_the_roster_and_requires_certification` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_head_lies_in_its_cut` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `an_empty_root_is_exactly_size_zero` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_head_under_an_end_is_the_final_size` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `genesis_checks_its_identity_and_roster` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `genesis_checks_params_and_domains` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_keeper_id_is_never_reused` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `retirement_or_rotation_requires_an_active_id` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `the_picked_survivor_has_the_greatest_end` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_page_is_contiguous_within_floor_and_end` | History verification | Verus law |
| `verification/verus/history_rules/laws.rs` | `a_page_payload_matches_its_archived_digest` | History verification | Verus law |
