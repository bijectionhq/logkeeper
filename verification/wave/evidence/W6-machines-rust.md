# W6-machines-rust gate

- Commit: `9b92522bcf16969857856857a323a97480b19e23`
- Worktree changes: none
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W6/9b92522bcf16969857856857a323a97480b19e23/W6-machines-rust-bc9n9asz/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 1521.33 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 1.58 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 8.58 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | 0 | 172.31 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 600.31 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | 0 | 0.57 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | 0 | 0.53 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | 0 | 0.37 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | 0 | 0.36 s | pass | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.02 s | pass | `10.log` |

The J16 classifier slice requires a majority of explicit activity replies for a guarded Writer refusal. The Unauthorized regression covers ongoing or possible acceptance. The workspace passed 670 tests with one ignored. Verus checked 14 functions in `kernel_outcome` and rejected all seven controls, including `NO6-unauthorized-as-unavailable`. The outcome Cargo filter passed all four tests. The linker accepted 110 equivalences and rejected 231 controls.
