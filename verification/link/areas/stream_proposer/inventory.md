# Tickets, segment observation and the retry measure

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/proposer/observe.rs` | `result` | `Logkeeper.Kernel.Observe.result` | Equivalence |
| `src/stream/proposer/observe.rs` | `covers_frontier` | `Logkeeper.Kernel.Observe.confirmable` | Equivalence |
| `src/stream/proposer/observe.rs` | `spend_retry` | `Logkeeper.Liveness.Machine.μ` | Equivalence |
| `verification/verus/stream_proposer/laws.rs` | `observe_requires_segment_quorum` | `Logkeeper.Kernel.Observe.result` | Verus law |
| `verification/verus/stream_proposer/laws.rs` | `linearizable_observe_needs_a_published_sample` | `Logkeeper.Kernel.Observe.confirmable` | Verus law |
| `verification/verus/stream_proposer/laws.rs` | `observation_retry_decreases_the_budget` | `Logkeeper.Liveness.Work.spend_decreases` | Verus law |
| `verification/verus/stream_proposer/laws.rs` | `next_ticket_increases` | `Logkeeper.Legacy.StreamProposer.NextTicket` | Verus law |
| `verification/verus/stream_proposer/laws.rs` | `reply_matches_only_its_ticket` | `Logkeeper.Legacy.StreamProposer.MatchesTicket` | Verus law |
