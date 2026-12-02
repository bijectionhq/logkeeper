# Checkpoint links

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/keeper/checkpoint_bytes.rs` | `checkpoint_step` | `Logkeeper.StreamWAL.publishEvent` | Equivalence |
| `verification/verus/stream_checkpoint/laws.rs` | `checkpoint_machine_retire_after_index` | — | Verus proof |
| `verification/verus/stream_checkpoint/laws.rs` | `snapshot_load_identity` | — | Verus proof over lifecycle metadata and frame contents |
| `verification/verus/stream_checkpoint/laws.rs` | `snapshot_content_round_trip` | — | Verus proof over arbitrary checkpoint frame contents |
