# Proposer machine correspondence

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/holder.rs` | `refusal` | `Logkeeper.Kernel.Holder.refusal` | Equivalence |
| `verification/verus/kernel_holder/laws.rs` | `chosen_is_prefix_closed` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `chosen_is_monotone` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `ok_requires_choice_and_publication` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `withheld_entries_are_never_sent` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `refused_submission_cannot_send` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `end_needs_a_writer_at_the_exact_record_head` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `holder_operation_progress_decreases` | `Logkeeper.Liveness.machine_terminates` | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `custody_only_extends_or_releases` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `holder_switches_only_after_extend_publication` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `extend_requires_successor_promises` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `extend_binds_the_frozen_predecessor` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_holder/laws.rs` | `only_seal_can_follow_a_terminal_link` | Corresponding production contracts | Verus law |
