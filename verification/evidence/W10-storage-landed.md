# W10 landed storage gate

- Commit: `b902317d42ec16a461d39a06a1bbc8aff1fa647f`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Verified ancestor of `origin/main` at `f488e713f7106ebb1b463da5845039a3297f6184`
- Logs: `verification/wave/.results/W10/b902317d42ec16a461d39a06a1bbc8aff1fa647f/W10-storage-landed-v0eqwzp4/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `cargo test --locked --workspace --features testing` | 0 | 594.82 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build` | 0 | 14.81 s | pass | `02.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 8.76 s | pass | `03.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 181.33 s | pass | `04.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 450.39 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Streams.WAL Logkeeper.Streams.Planner` | 0 | 0.17 s | pass | `06.log` |

The detached worktree was clean when the gate started. The runner used the
historical wave gate with the W10 storage step registered in memory. All six
checks ran under the machine-wide build semaphore.

Workspace Cargo passed 668 tests with one ignored. The Lean axiom audit
covered 5,639 theorems across 80 modules. The eight Verus areas passed their
baselines and rejected 116 controls. The link gate passed 110 equivalences and
rejected all 231 controls. The targeted Lean build checked shared WAL replay
and the stream-local planner.

This receipt covers the landed storage stage of the retired rev-3 model. The
full K7 stream projection and its leakage controls remain on a local branch.
The earlier storage receipts in `f67bc82d` describe pre-landing snapshots.
