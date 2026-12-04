## Standing items

- Clippy `-D warnings` fails outside multi and e2e: crypt `aad.rs:7`, `aad.rs:10`, `key_table.rs:135`, `receiver_clock.rs:132`, `tokens.rs:526`; fold `history.rs:143`; plan `expr.rs:515` (`never_loop`, deny by default); plain warnings in format, index, storage, maintenance, tls and trie (reported by logkeeper-04).
- Joint M4 e2e ×5 and the full `verification/run.py` sweep, at the final SHA pair.
## Per commit

- `e2e: the harness and scenarios code against Logkeeper API-v1` (needs the cell lane): run `cargo check --locked -p rtdb-e2e --tests`, `cargo test --locked -p rtdb-e2e --test scenarios` (new: `a_write_fenced_after_send_is_unknown_and_its_keyed_retry_applies_it_exactly_once`); not compiled.
- `test(flight-sql): the recorded lifecycle backend answers seal_terminal`: run `cargo check --locked -p rtdb-flight-sql --tests`, `cargo test --locked -p rtdb-flight-sql --test flight a_create_relayed_through_the_lifecycle_route_reaches_the_backend_under_the_callers_principal`; not compiled.
- `dev(crate-graph): record rtdb.multi/seal-terminal`: run `python3 tools/crate-graph/persisted.py`; nothing to compile.
- `tidy(cell): split wake, reseal and handoff acts` (codex-cell): not built; run `cargo check --locked -p rtdb-cell -p rtdb-edge -p rtdb-multi -p rtdb-e2e --all-targets`, `cargo test --locked -p rtdb-cell --lib` with `a_wake_creates_its_awake_timer`, `a_writer_that_sees_fenced_reseals` and `a_handoffs_successor_seals` separately, and `cargo test --locked -p rtdb-e2e --test scenarios a_planned_handoff_fences_first`.
- `refactor(sql): planning reports own errors and notices`: run `cargo check --locked -p rtdb-sql --tests`, `cargo test --locked -p rtdb-sql --test missing_names`, `cargo test --locked -p rtdb-sql --test returning` and `cargo test --locked -p rtdb-sql --test aggregate_forms`; vocabulary lint only.
- P17 exclusion-aware custody indexing, summary round-trip, and mutation controls: run `cd verification/rtdb && lake build RTDB.Repr.Catalog.CustodyIndex`.
- P18 writer-owned adapter retry scan and mutation controls: run `python3 verification/rtdb/shell_gate.py adapter-erase && python3 verification/rtdb/shell_gate.py --selftest && (cd verification/rtdb && lake build RTDB.Erase.AdapterRetry)`.
- P20 FoldMeta effect routing, refusal atomicity, and mutation controls: run `python3 verification/rtdb/shell_gate.py fold-meta && python3 verification/rtdb/shell_gate.py --selftest && (cd verification/rtdb && lake build RTDB.Core.FoldMetaDispatch)`.
- Held row admission correspondence and mutation controls: run `BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/rtdb/run_area.py system_time && python3 verification/rtdb/shell_gate.py held-rows && python3 verification/rtdb/shell_gate.py --selftest`.
- P22 terminal register, memo round trip, disposal witness, and mutation controls: run `python3 verification/rtdb/shell_gate.py terminal-disposal && python3 verification/rtdb/shell_gate.py --selftest && (cd verification/rtdb && lake build RTDB.Serve.Terminal)`.
## Regressions

- flight-sql Store Append returns Internal "Source reader did not advance" (`replication/src/driver/intake.rs`, the `position <= leader.resolver()?.source_position()` checks at the interactive-attachment and physical arms).
  Failing test: `cargo test --locked -p rtdb-flight-sql --test flight store_watch_returns_the_first_touch_and_resumes_across_disjoint_writes` (v1_contract.rs:92, red on main at 4537029fbc).
