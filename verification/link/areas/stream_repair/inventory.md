| Rust file | Definition | Lean reference or purpose | Status |
| --- | --- | --- | --- |
| `src/stream/repair/decide.rs` | `spec_due_kind` | `Logkeeper.Takeover.statusDue` | Equivalence |
| `src/stream/repair/decide.rs` | `spec_preflight` | `Logkeeper.Takeover.preflight` | Equivalence |
| `src/stream/repair/decide.rs` | `spec_retry_same` | `Logkeeper.Takeover.choose` | Equivalence |
| `src/stream/repair/decide.rs` | `spec_next_epoch` | `Logkeeper.Takeover.choose` | Equivalence |
| `verification/verus/stream_repair/laws.rs` | `one_quiet_member_cannot_seal` | A three-member stream needs more than one quiet witness. | Verus proof |
