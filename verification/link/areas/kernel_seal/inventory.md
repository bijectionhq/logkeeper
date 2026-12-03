# Proposer machine correspondence

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/seal.rs` | `phase_next` | `Logkeeper.Kernel.Seal.phaseNext` | Equivalence |
| `src/stream/proposer/seal.rs` | `may_report_refusal` | `Logkeeper.Kernel.Seal.report` | Equivalence |
| `verification/verus/kernel_seal/laws.rs` | `seal_requires_the_majorities_of_every_named_ensemble` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_seal/laws.rs` | `a_seal_does_not_install_without_a_fetched_history` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_seal/laws.rs` | `seal_selects_a_maximal_rank` | `Logkeeper.Kernel.Seal.winner_rank_maximal` | Verus law |
| `verification/verus/kernel_seal/laws.rs` | `seal_follows_the_adopted_chain` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_seal/laws.rs` | `no_definitive_seal_refusal_after_accept` | Corresponding production contracts | Verus law |
| `verification/verus/kernel_seal/laws.rs` | `own_reseal_is_publication_only` | Corresponding production contracts | Verus law |
