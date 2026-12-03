# Proposer machine correspondence

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/holder.rs` | `entry_has_majorities` | `Logkeeper.Kernel.Holder.chosen` | Equivalence |
| `src/stream/proposer/holder.rs` | `refusal` | `Logkeeper.Kernel.Holder.refusal` | Equivalence |
| `src/stream/proposer/holder.rs` | `barrier_ready` | `Logkeeper.Kernel.Holder.barrierReady` | Equivalence |
| `verification/verus/kernel_holder/laws.rs` | `chosen_is_prefix_closed` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `chosen_is_monotone` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `a_move_link_needs_both_majorities` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `ok_requires_choice_and_publication` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `a_joiner_must_cover_the_whole_prefix` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `a_move_carries_every_dispatched_trim` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `withheld_entries_are_never_sent` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `other_lanes_wait_for_the_learners_link` | `Logkeeper.Kernel.Holder.move_waits_for_link_receipt` | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `refused_submission_cannot_send` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `end_needs_a_writer_at_the_exact_record_head` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `a_move_promises_only_after_join_and_never_on_abort` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `custody_admits_only_start_move` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `holder_operation_progress_decreases` | `Logkeeper.Liveness.machine_terminates` | Verus law |
