# W2-types gate

- Commit: `6a51c1083fdda7b7855eea575fd4f94f9202d56e`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W2/6a51c1083fdda7b7855eea575fd4f94f9202d56e/W2-types-uvziuq4f/`
- Worktree had local changes at gate start.

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 324.21 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 9.47 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 6.61 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 215.56 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 112.69 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | 1.26 s | pass | `06.log` |

## Rebased validation

- Types revision `71d7832bc7bea77a21d0359d540b5f3b10167f31` uses the same three Rust files as the immutable archive checked on base `ee165fa3b6cbc87e1aee7eaea66bb291a52f0836`.
- The rebased workspace Cargo run passed 448 tests with one ignored. The focused history types check passed its one test. Lake built 40 jobs, the Lean audit checked 2,658 theorems across 38 modules, and all 44 legacy equivalences and 49 mutations passed. Log `verification/wave/.results/W2/71d7832bc7bea77a21d0359d540b5f3b10167f31/types-rebased/checks.log`.
- The subsequent W6 change touched only Lean proof files and evidence. The landing base's Lean, link and legacy Verus source trees match the inputs of the passed [W6 gate](W6-lean.md) on `fa805807`. That check audited 2,671 theorems and passed all 44 legacy equivalences and 49 mutations.
