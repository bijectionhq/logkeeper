# W6-machines-rust gate

- Commit: `5baea24e25daa65c4b3209720c72842eabdc53f6`
- Host: `sachas-mini`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W6/5baea24e25daa65c4b3209720c72842eabdc53f6/W6-machines-rust-rl5szm9j/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 349.57 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.25 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 17.53 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | 0 | 818.92 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 746.61 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | 0 | 0.54 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | 0 | 0.16 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | 0 | 106.10 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | 0 | 0.15 s | pass | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.02 s | pass | `10.log` |

Workspace Cargo passed 586 tests with 1 ignored. Lean axiom audit passed for 5579 theorems in 78 modules. The four proposer filters passed 26 tests. The D.4 gate floor was present. The link runner accepted 108 equivalences, rejected all 227 controls at their declared theorems, and audited 201 harness declarations. NS1–NS3, NH1–NH4, NO1–NO7, and NB1 were rejected at their declared Verus or Lean link checks.
