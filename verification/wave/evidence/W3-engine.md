# W3-engine gate

- Commit: `9e791f6ca900b3b81babd97c1fb5bdc1d39a4f12`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W3/9e791f6ca900b3b81babd97c1fb5bdc1d39a4f12/W3-engine-pbp1tf31/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 321.43 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.24 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 17.56 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_durable stream_checkpoint stream_wal stream_wal_replay stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_writer` | 0 | 1840.77 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 3622.85 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::engine` | 0 | 1076.02 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::gate` | 0 | 1.33 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::plan` | 0 | 0.35 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::sigma` | 0 | 0.18 s | pass | `09.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nd` | 0 | 1.91 s | pass | `10.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/wave/check_sources.py durability-sends` | 0 | 0.06 s | pass | `11.log` |
