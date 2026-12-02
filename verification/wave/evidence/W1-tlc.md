# W1-tlc gate

- Commit: `b8e81ece22ce9ae00ace6deada9f3489c2f5b72e`
- Host: `sachas-mini`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W1/b8e81ece22ce9ae00ace6deada9f3489c2f5b72e/W1-tlc-mr5axl93/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 460.80 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.21 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 12.08 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 496.38 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 1311.49 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py` | 0 | 2197.89 s | pass | `06.log` |

The tested commit was already an ancestor of `origin/main` when the gate
started. Study 119 reproduced all ten legacy TLC baseline results, including
2,116,120 distinct takeover states. The StreamJournal kernel passed 12
baselines, reached 20 witnesses, and caught all 28 invariant and two temporal
controls. The weak-fairness baseline checked seal completion, move abort, and
append resumption. The results match [EXPECTED.md](../../119-stream-journal/EXPECTED.md).
