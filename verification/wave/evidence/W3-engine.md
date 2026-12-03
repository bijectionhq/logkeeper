# W3-engine gate

- Commit: `5365ae93f0c66f3aa0b294cade0de2ae1639041c`
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W3/5365ae93f0c66f3aa0b294cade0de2ae1639041c/W3-engine-x09z3p1w/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 3571.87 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 4.00 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 10.99 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_durable stream_checkpoint stream_wal stream_wal_replay stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_writer` | 0 | 177.93 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 357.41 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::engine` | 0 | 1.56 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::gate` | 0 | 0.14 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::plan` | 0 | 0.10 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::sigma` | 0 | 0.11 s | pass | `09.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nd` | 0 | 0.38 s | pass | `10.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/wave/check_sources.py durability-sends` | 0 | 0.03 s | pass | `11.log` |
