# W6-machines-rust gate

- Commit: `d425d549da6fcd4c7b8ab80bcaf0762f5f5ca4e4`
- Host: `sachas-mini`
- Result: **passed after workspace retry**
- Worktree changes: none
- Logs: `verification/wave/.results/W6/a01879a41e71e9ac17cad932a29758b77d5e8a9b/W6-machines-rust-s_nlz58n/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | — | pass (586 tests, 1 ignored) | `01-rebased-retry.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.29 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 15.56 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | 0 | 726.96 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 945.36 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | 0 | 10.61 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | 0 | 0.38 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | 0 | 0.52 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | 0 | 0.34 s | pass | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.03 s | pass | `10.log` |

The registered gate ran the formal checks, four proposer Cargo filters, and thinness at `a01879a41e71e9ac17cad932a29758b77d5e8a9b`. The original `01.log` ended during legacy TLS runtime shutdown. The complete workspace retry passed on clean `147c5743b0c9577d2b6294f633c26ae860fc05b6`, with a Git tree identical to the landing candidate. The rebase preserved the Lean files, link inputs, Verus inputs, and proposer files used by the passing checks.

The link runner found the D.4 gate floor, proved 108 equivalences, rejected 227 controls at their declared theorems, and audited 201 harness declarations. The four proposer Cargo filters passed 26 tests. NS1–NS3, NH1–NH4, NO1–NO7, and NB1 were rejected at their declared Verus or Lean link checks.
