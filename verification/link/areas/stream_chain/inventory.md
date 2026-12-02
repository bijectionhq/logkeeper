# Keeper attestation

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/keeper/attest.rs` | `true_of` | `Logkeeper.Attest.TrueOf` | Equivalence |
| `src/stream/keeper/attest.rs` | `may_destroy_key` | `Logkeeper.Attest.mayDestroyKey` | Equivalence |
| `verification/verus/stream_chain/laws.rs` | `a_keeper_attests_only_prefixes_of_its_committed_cut` | `Logkeeper.Attest.attest_truthful` | Local — the scalar prefix check links through `true_of` |
| `verification/verus/stream_chain/laws.rs` | `a_keeper_signs_only_committed_canonical_link_cuts` | `Logkeeper.Attest.statements` | Local — canonical link cut selection |
| `verification/verus/stream_chain/laws.rs` | `trim_preserves_the_newly_discarded_leaf_prefix` | — | Local — no trim past durable leaf coverage |
| `verification/verus/stream_chain/laws.rs` | `a_keeper_destroys_only_unreferenced_certified_keys` | `Logkeeper.Attest.destroy_only_unreferenced_certified_key` | Local — keeper key retirement condition |
