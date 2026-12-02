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
| `verification/verus/kernel_authority/laws.rs` | `a_seal_raises_the_epoch` | Seal admission strictly raises the active epoch | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `reconfigure_and_end_keep_the_epoch` | Reconfigure and End preserve the active epoch | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `a_reconfigure_changes_exactly_one_slot` | The shipped move changes its named slot only | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `no_zone_holds_more_than_f` | Domain admission counts every member of each zone | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `after_end_only_seal_or_reconfigure_at_its_size` | Terminal admission keeps the final size and allows only Seal or Reconfigure | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `the_epoch_of_a_record_is_the_last_link_strictly_before_it` | The governing epoch has the last strictly preceding link position | Verus proof |
| `verification/verus/kernel_authority/laws.rs` | `epoch_lookup_obeys_the_strict_interval` | The shipped lookup implements the strict interval law | Verus proof |
| `history/src/kernel/authority.rs` | `spec_valid_next` | Checks the authority prefix and the exact slot and domain conditions used by the linked `link_rules` projection. | Verus proof |
