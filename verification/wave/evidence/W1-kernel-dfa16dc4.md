# W1-kernel gate

- Commit: `dfa16dc44dc88fd1f9fbadb5e021ccb92920d651`
- Worktree changes: none
- Host: `sachas-mini`
- Result: **failed**
- Logs: `verification/wave/.results/W1/dfa16dc44dc88fd1f9fbadb5e021ccb92920d651/W1-kernel-kmtyqlvf/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 0.77 s | expected exit 0, got 101 | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 10.65 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 11.28 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 1 | 0.06 s | expected exit 0, got 1 | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 1 | 0.10 s | expected exit 0, got 1 | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Kernel` | 0 | 0.19 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/Logkeeper/Kernel/run_kernel_controls.py` | 0 | 297.47 s | pass | `07.log` |
| `git grep -nE 'Fin 3' -- verification/lean/Logkeeper/Kernel` | 1 | 0.02 s | pass | `08.log` |
