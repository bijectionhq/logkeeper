# W4-shells gate

- Commit: `93715305ae3ac15d2c5544e5e151681b72df200b`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W4/93715305ae3ac15d2c5544e5e151681b72df200b/W4-shells-b24fw3ps/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 711.65 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 26.77 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 11.18 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_chain stream_append_batch stream_append_wire stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 499.40 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 761.50 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --test journal_cli` | 0 | 353.29 s | pass | `06.log` |
