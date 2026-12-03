# W10-storage-rerun gate

- Commit: `cc8c795bf98ef2b7a98452697ea618d104cb2be3`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W10/cc8c795bf98ef2b7a98452697ea618d104cb2be3/W10-storage-rerun-50e7h2br/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `cargo test --locked --workspace --features testing` | 0 | 517.99 s | pass | `01.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 143.92 s | pass | `02.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 378.86 s | pass | `03.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Streams.WAL Logkeeper.Streams.Planner` | 0 | 0.15 s | pass | `04.log` |

The Lean package matches the full storage gate at `1bf22ab4fa0e246211723305f37fde05b2ef23dd`. The recheck passed 668 workspace tests with one ignored and 110 link equivalences with 231 controls. The source commit `b902317d42ec16a461d39a06a1bbc8aff1fa647f` differs from the rebased recheck only in the upstream W7 evidence file.
