# W7-lean gate

- Commit: `abe79cf57ede8e9591ce7e812685edd5be734640`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W7/abe79cf57ede8e9591ce7e812685edd5be734640/W7-lean-7c3rvs8y/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 543.57 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.22 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 38.53 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 684.99 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 245.49 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Takeover Logkeeper.Liveness Logkeeper.Time` | 0 | 0.21 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py --scenario custody` | 0 | 144.53 s | pass | `07.log` |

## Closing verdicts

- Workspace Cargo passed 461 tests with one ignored, including the legacy managed recovery and both H8 conformance cases. The run used Rust 1.94.1 and `RUST_TEST_THREADS=1`.
- Lean audited 5,490 theorems across 77 modules. All three W7 targets built. The native decision replay matched 24 fixtures and rejected the wrong epoch during the landing recheck.
- The eight legacy Verus areas matched the pre-push verdicts. The link gate passed all 73 equivalences and rejected all 107 controls.
- Custody passed the writer, idle restoration, no-spare, and fair-writer restoration baselines. The five controls reached the intended violations of quiet fencing, confinement, the no-duel rule, the chain bound, and eventual restoration.
- The pre-push evidence at `abe79cf5` records the landing recheck and the intermittent legacy test failures from earlier attempts.
