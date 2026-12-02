| Rust file | Definition | Lean reference or purpose | Status |
| --- | --- | --- | --- |
| `history/src/kernel/authority.rs` | `majority` | `Logkeeper.Kernel.majority` | Equivalence |
| `history/src/kernel/authority.rs` | `spec_govern_slot` | `Logkeeper.Kernel.gov` | Equivalence |
| `history/src/kernel/authority.rs` | `spec_voter_ensembles` | `Logkeeper.Kernel.voters` | Equivalence |
| `history/src/kernel/authority.rs` | `link_rules` | `Logkeeper.Kernel.ValidNext` | Equivalence |
| `history/src/kernel/authority.rs` | `zone_count_ok` | `Logkeeper.Kernel.DomainOK` | Equivalence |
| `history/src/kernel/authority.rs` | `cut_bounds` | `Logkeeper.Kernel.CutOK` | Equivalence |
| `history/src/kernel/authority.rs` | `epoch_rank` | `Logkeeper.Kernel.rank` | Equivalence |
| `history/src/kernel/authority.rs` | `spec_note_named` | `Logkeeper.Kernel.namedEnsembles` | Equivalence |
| `history/src/kernel/authority.rs` | `spec_epoch_at` | `Logkeeper.Kernel.epochAt` | Equivalence |
| `verification/verus/kernel_authority/laws.rs` | `count_true` | Counts cast votes for the quorum proof. | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `disjoint_votes_fit` | Bounds the sum of two disjoint vote counts. | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `two_majorities_intersect` | Proves an overlapping slot for two strict majorities. | Verus proof |
