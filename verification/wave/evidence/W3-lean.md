# W3-lean gate

- Commit: `97a39aa4e5dff4a880872d416e1aea4215e4ccca`
- Host: `sachas-mini`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W3/97a39aa4e5dff4a880872d416e1aea4215e4ccca/W3-lean-hoyyz11c/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `cargo test --locked --workspace --features testing` | 0 | 220.07 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.16 s | pass | `02.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 12.14 s | pass | `03.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 320.20 s | pass | `04.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 381.58 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Kernel.Durable` | 0 | 0.21 s | pass | `06.log` |
