# W4-history gate

- Commit: `c88f247fb04243a8205f8c17fa639f00d5dfcadb`
- Host: `sachas-mini`
- Result: **passed**
- Worktree changes: none
- Commit ancestry: verified on `origin/main` before the run.
- Logs: `verification/wave/.results/W4/c88f247fb04243a8205f8c17fa639f00d5dfcadb/W4-history-ib4590w2/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 256.78 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 4.80 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 13.27 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus history_rules history_merkle history_encoding stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 658.69 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 240.46 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history` | 0 | 1.46 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history --test differential -- --mutants 100000` | 0 | 1225.99 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history verify_authority_returns_zones` | 0 | 0.30 s | pass | `08.log` |

The differential run compared 100,000 mutants and 1,485 honest proofs with
zero disagreements. The standalone filter passed `verify_authority_returns_zones`.
The three history Verus baselines passed and their declared negative controls
failed at the expected checks. The linker passed all registered equivalences and
controls. The gate transcript is in `gate-console.log`.
