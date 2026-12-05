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

## Keeper frame

| Rust source | Declaration | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `verification/verus/stream_frame/laws.rs` | `take_splits_exactly` | — | Local |
| `verification/verus/stream_frame/laws.rs` | `reject_torn_or_corrupt_frame` | — | Local |

## Segment keeper, writer and contract rules (IDEAL §0, Verus-verified)

No Lean counterpart is linked: the Lean §0 model (`Logkeeper.Ideal`) is
abstract and is not generated from these Rust functions
(`formal-inventory.md`).

| Rust source | Declaration | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `verification/verus/log_rules/laws.rs` | `k1_append_admitted_iff_every_condition` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k1_writer_key_needs_scope` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k3_stores_land_above_accepted` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k2_fence_is_permanent_and_stops_appends` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k2_outsiders_wait_for_silence` | — | Local |
| `verification/verus/log_rules/laws.rs` | `highest_masking` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k4_last_masking_is_the_highest_masking_position` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k4_masking_is_bound_to_the_sealed_byte` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k5_repair_is_a_sealed_continuation` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k5_cover_needs_chain_and_seal` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k6_trim_reclaims_only_covered_positions` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k6_retained_base_never_decreases` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k6_expiry_needs_an_empty_segment` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k7_commit_seen_is_monotone` | — | Local |
| `verification/verus/log_rules/laws.rs` | `q_two` | — | Local |
| `verification/verus/log_rules/laws.rs` | `q_three` | — | Local |
| `verification/verus/log_rules/laws.rs` | `w1_no_append_before_own_cas` | — | Local |
| `verification/verus/log_rules/laws.rs` | `w2_self_seal_on_fenced_not_found_or_expired` | — | Local |
| `verification/verus/log_rules/laws.rs` | `checkpoint_committed_needs_a_matching_committed_seal` | — | Local |
| `verification/verus/log_rules/laws.rs` | `checkpoint_sealed_needs_a_quorum_at_e` | — | Local |
| `verification/verus/log_rules/laws.rs` | `drop_admitted_iff_covered` | — | Local |
| `verification/verus/log_rules/laws.rs` | `roll_due_iff_a_bound_is_reached` | — | Local |
| `verification/verus/log_rules/laws.rs` | `k6_trim_is_gated_on_a_covering_checkpoint` | — | Local |
| `verification/verus/log_rules/laws.rs` | `fence_certificate_quorum_and_end` | — | Local |
| `verification/verus/log_rules/laws.rs` | `drop_admitted_only_with_coverage_of_e` | — | Local |
| `verification/verus/log_rules/laws.rs` | `w3_key_created_before_cas` | — | Local |
| `verification/verus/log_rules/laws.rs` | `w3_key_never_deleted_after_a_failed_or_ambiguous_cas` | — | Local |
| `verification/verus/log_rules/laws.rs` | `t_witness_time_is_monotone_and_refuses_a_jump` | — | Local |
| `verification/verus/log_rules/laws.rs` | `t_witness_inliers_bound_hi_and_keep_lo` | — | Local |
| `verification/verus/log_rules/laws.rs` | `successor_refines_admission` | — | Local |
