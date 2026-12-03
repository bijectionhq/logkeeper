# W10-storage gate

- Commit: `1bf22ab4fa0e246211723305f37fde05b2ef23dd`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W10/1bf22ab4fa0e246211723305f37fde05b2ef23dd/W10-storage-lvxt_3a7/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `cargo test --locked --workspace --features testing` | 0 | 549.75 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build` | 0 | 1.76 s | pass | `02.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 9.63 s | pass | `03.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 175.20 s | pass | `04.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 369.38 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Streams.WAL Logkeeper.Streams.Planner` | 0 | 0.15 s | pass | `06.log` |
