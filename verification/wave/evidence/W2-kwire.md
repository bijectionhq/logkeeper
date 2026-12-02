# W2-kwire gate

- Commit: `2c0063164a174a7f8c065e3eb48ff5d6e285e3d7`
- Host: `sachas-mini`
- Result: **passed after workspace retry**
- Worktree changes: none
- Logs: `verification/wave/.results/W2/2c0063164a174a7f8c065e3eb48ff5d6e285e3d7/W2-kwire-6d7yrmf2/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 1576.69 s | stopped a stalled legacy H4 test | `01.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | ~520 s | retry passed all suites | `01-retry.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.23 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 11.19 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_accept_wire stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 659.78 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 764.00 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::kwire` | 0 | 4.79 s | pass | `06.log` |

The first workspace run passed the root library and stalled during Tokio
shutdown in the legacy `h4_timed_originals_prove_and_miss_their_cutoff_on_demand`
integration test. The complete workspace retry ran on the same clean commit
and passed that test. The initial gate invocation returned 1 for the stopped
workspace process. Its other five checks passed.

All 11 focused tests passed. Verus rejected all five Accept controls. The
link runner rejected both Accept layout mutations at
`stream_accept_wire.link_accept_layout`.
