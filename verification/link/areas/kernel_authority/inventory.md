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
| `verification/verus/kernel_authority/laws.rs` | `positioned` | Well-placed link positions for cut composition | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `first_link_at_or_above_head` | Lower bound on the next link in a well-placed log | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `well_placed_prefix_cut` | Cut composition over a well-placed log | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `cut_of_a_well_placed_prefix_is_valid` | Composition of shipped cut operations | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `prefix` | Prefix relation for rank order | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `rank_orders_prefixes_of_one_ballot` | Rank order for comparable prefixes at one epoch | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `production_majorities_intersect` | The shipped strict comparison implies overlapping votes | Verus proof |
