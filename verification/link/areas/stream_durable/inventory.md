# Stream durable links

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |
| `src/stream/keeper/gate.rs` | `cover_published` | `Logkeeper.DurabilityLink.gateRelease` | Equivalence |
| `src/stream/keeper/gate.rs` | `gate_halt` | `Logkeeper.DurabilityLink.gateHalt` | Equivalence |
| `src/stream/keeper/gate.rs` | `advance_spec` | `Logkeeper.Kernel.Durable.Gate.advance` | Equivalence |
| `src/stream/keeper/gate.rs` | `cover_le` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `all_covered` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `ready_spec` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `with_stage` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `clear_held` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `stop_spec` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `release_spec` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `planned_spec` | — | Whole-step helper |
| `src/stream/keeper/gate.rs` | `completion_spec` | — | Whole-step helper |
| `src/stream/keeper/plan.rs` | `leaves_cover` | `Logkeeper.DurabilityLink.mayDiscard` | Equivalence |
| `src/stream/keeper/plan.rs` | `reserve_admits` | `Logkeeper.DurabilityLink.reserveAdmits` | Equivalence |
| `verification/verus/stream_durable/laws.rs` | `release_requires_published_cover` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `halt_is_absorbing` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `plan_last_fragment_applies` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `life_fold_gone_absorbing` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `may_discard_needs_durable_leaves` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `accepted_reply_needs_complete_ledger` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `admitted_records_at_or_above_floor_have_bytes` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `guard_sees_prior_activity` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `reserve_admits_record_free` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `published_after_synced_and_renamed` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `a_published_group_covers_its_reply_dependency` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `positions` | — | Verus specification of physical gate frontiers |
| `verification/verus/stream_durable/laws.rs` | `valid_target` | — | Verus invariant for the in-flight group |
| `verification/verus/stream_durable/laws.rs` | `recovered_positions` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `release_keeps_positions` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `positions_monotone` | — | Verus proof |
| `verification/verus/stream_durable/laws.rs` | `plan_applies_decoded_log_entry` | — | Verus proof over the logged context and request bytes |
