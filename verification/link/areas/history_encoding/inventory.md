# Authenticated history verification inventory

| Rust source | Declaration | Lean definition | Coverage |
| --- | --- | --- | --- |
| `verification/verus/history_encoding/laws.rs` | `encodings_round_trip` | History verification | Verus law |
| `verification/verus/history_encoding/laws.rs` | `frames_are_injective` | History verification | Verus law |
| `verification/verus/history_encoding/laws.rs` | `committed_body_round_trips` | History verification | Verus law |
| `verification/verus/history_encoding/laws.rs` | `encodings_are_injective` | History verification | Verus law |
| `verification/verus/history_encoding/laws.rs` | `decode_refuses_trailing_bytes` | History verification | Verus law |
| `verification/verus/history_encoding/laws.rs` | `domains_are_prefix_free` | History verification | Verus law |
| `history/src/attest/messages.rs` | `Committed`, `Leaf`, `Round` body codecs | History verification | Production Verus, exact canonical bytes |
| `history/src/attest/fields.rs` | Genesis, link, anchor and roster body codecs | History verification | Production Verus, exact canonical bytes |
| `history/src/attest/transport.rs` | Share and proof envelope body codecs | History verification | Production Verus, counted canonical fields and nested codecs |
