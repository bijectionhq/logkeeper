# WAL v6 replay laws

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/keeper/wal_replay.rs` | `replay_segment` | — | Runtime frame scan and logical entry reassembly |
| `src/stream/keeper/wal_replay.rs` | `recover` | — | Runtime fold across validated published segment prefixes |
| `verification/verus/stream_wal_replay/laws.rs` | `replay_segment_invariant` | — | Verus proof |
| `verification/verus/stream_wal_replay/laws.rs` | `recover_is_life_fold` | — | Verus proof |
