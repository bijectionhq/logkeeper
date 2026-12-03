# Proposer machine correspondence

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/outcome.rs` | `classify` | `Logkeeper.Kernel.Outcome.classify` | Equivalence |
| `src/stream/proposer/outcome.rs` | `fenced_current` | `Logkeeper.Kernel.Outcome.fencedCurrent` | Equivalence |
| `src/stream/proposer/outcome.rs` | `reports_active` | `Logkeeper.Kernel.Outcome.reportsActive` | Equivalence |
| `verification/verus/kernel_outcome/laws.rs` | `definite_requires_quorum` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `ended_requires_a_committed_end` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `unauthorized_is_definite` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `active_requires_a_refusal_majority_and_no_pending_grant` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `fence_hint_retains_the_maximum_witness_and_its_tenure` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `fence_ensemble_is_at_the_start_of_the_span` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `busy_and_not_member_are_unavailable` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_outcome/laws.rs` | `expired_and_gone_are_missing` | Corresponding production contracts | Verus law |
