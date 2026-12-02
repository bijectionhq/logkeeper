# Accept wire layout

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/kwire/layout.rs` | `accept_layout` | `Logkeeper.StreamWAL.acceptLayout` | Equivalence |
| `verification/verus/stream_accept_wire/laws.rs` | `accept_header_round_trip` | `Logkeeper.StreamWAL.acceptLayout` | Verus byte law |
| `verification/verus/stream_accept_wire/laws.rs` | `accept_entry_round_trip` | `Logkeeper.StreamWAL.acceptLayout` | Verus byte law |
| `verification/verus/stream_accept_wire/laws.rs` | `measured_scalar_size_matches_emission` | — | Verus byte law |
| `verification/verus/stream_accept_wire/laws.rs` | `measured_record_size_matches_emission` | — | Verus byte law |
| `verification/verus/stream_accept_wire/laws.rs` | `reject_torn_or_corrupt_frame` | — | Verus byte law |
