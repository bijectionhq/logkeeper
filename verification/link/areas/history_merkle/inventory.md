# Authenticated history verification inventory

| Rust source | Declaration | Lean definition | Coverage |
| --- | --- | --- | --- |
| `history/src/attest/merkle_layout.rs` | `floor_power` | Merkle split recursion | Translated helper |
| `history/src/attest/merkle_layout.rs` | `split_width` | Merkle split recursion | Translated helper |
| `history/src/attest/merkle_layout.rs` | `spec_split` | `Logkeeper.Generated.Areas.history_merkle.Reference.split` | Equivalence |
| `history/src/attest/merkle_fold.rs` | `spec_inclusion_root` | `Logkeeper.Generated.Areas.history_merkle.Reference.inclusionRoot` | Equivalence |
| `history/src/attest/merkle_fold.rs` | `spec_consistency_roots` | `Logkeeper.Generated.Areas.history_merkle.Reference.consistencyRoots` | Equivalence |
| `verification/verus/history_merkle/laws.rs` | `split_is_largest_power_below` | History verification | Verus law |
| `verification/verus/history_merkle/laws.rs` | `inclusion_root_uses_the_ordered_child` | History verification | Verus law |
| `verification/verus/history_merkle/laws.rs` | `consistency_roots_use_the_correct_split` | History verification | Verus law |
| `verification/verus/history_merkle/laws.rs` | `a_path_is_consumed_exactly` | History verification | Verus law |
| `verification/verus/history_merkle/laws.rs` | `a_produced_path_verifies` | Attest.Merkle.complete | Verus law |
