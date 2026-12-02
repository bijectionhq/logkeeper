# W7-placement gate

- Commit: `c7f1df7485f3f3320dd5b14394cf6414739798ce`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W7/c7f1df7485f3f3320dd5b14394cf6414739798ce/W7-placement-99uxmvgm/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `cargo test --locked --workspace --features testing` | 0 | 260.61 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.18 s | pass | `02.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 19.81 s | pass | `03.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 549.93 s | pass | `04.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 529.94 s | pass | `05.log` |
| `cargo test --locked --features testing --lib -- stream::placement` | 0 | 1.71 s | pass | `06.log` |
| `cargo test --locked --features testing --lib -- stream::repair::decide` | 0 | 0.64 s | pass | `07.log` |

## Supplemental checks

- The batch held the wave semaphore throughout. The workspace passed 519 tests with one ignored. The Lean axiom audit checked 5,570 theorems across 78 modules. The integrated linker passed 87 equivalences and rejected 185 controls at their declared theorems, including both controls for each W7 equivalence.
- `cargo test --locked --features testing --lib -- stream::stamp` passed both keeper stamp tests at `c7f1df74`.
- `python3 verification/verus/run.py --verus "$LK_TOOLS/verus" stream_repair time_stamp` verified 28 repair and eight stamp functions at `c7f1df74`. It rejected NR1–NR10 and both NT1 controls at their declared checks.
- `python3 verification/lean/run_decide_replay.py` matched all 24 fixtures and rejected the wrong-epoch control. The same runner matched 1,553 Rust-produced decisions from the isolated transport simulation. The registered W7 Rust gate covers the transport simulation once its dependencies land.
- The workspace recheck at `ac5ad0a4` passed 521 tests with one ignored after the W2 authority changes and Writer guard cap. The repair Verus area again verified 28 functions and caught NR1–NR10 using the production kernel types.
- The affected Rust recheck at `389c776b` passed 23 keeper, placement, policy, and stamp tests. The authority and keeper Verus rechecks passed at the same commit, verifying 36 and 50 functions respectively and rejecting each declared control, including NK10 and NK13.
- The affected integrated linker passed 88 equivalences and rejected 187 controls at `389c776b`, including both controls for the new keeper dispatch equivalence.
- The isolated transport replay at `389c776b` used the landed keeper and read-only snapshots of the unlanded transport dependencies. All 15 tests passed, including the Writer guard race and same-ballot recovery after lost installation replies. Lean matched all 1,553 decisions from this run.
- After the additive System model change, the full Lake build passed 80 jobs and the axiom audit checked 5,579 theorems across 78 modules at `4a5a442b`. The subsequent rebase added only the W7 Lean evidence update.
