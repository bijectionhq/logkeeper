# W5-rust gate

- Commit: `11447eb5534ba1d98d0a7416f0e8a4ffececade7`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W5/11447eb5534ba1d98d0a7416f0e8a4ffececade7/W5-rust-_ff9_lb3/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 921.10 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 175.00 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 82.03 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus contract_spec stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 266.82 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 635.97 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features` | 0 | 11.60 s | pass | `06.log` |
| `LOGKEEPER_CONTRACT_HISTORIES=/Users/sachaichbiah/code/kernel-wave/w5-contract-w1-5-registered.aGxi9f9S/verification/wave/.results/W5/11447eb5534ba1d98d0a7416f0e8a4ffececade7/W5-rust-_ff9_lb3/contract-histories.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features reference_next_conforms` | 0 | 2.08 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo build --locked --manifest-path contract/replay/Cargo.toml` | 0 | 1.64 s | pass | `08.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --golden --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/endgame-w1-5/registered/debug/contract-check` | 0 | 1.52 s | pass | `09.log` |
| `test -s /Users/sachaichbiah/code/kernel-wave/w5-contract-w1-5-registered.aGxi9f9S/verification/wave/.results/W5/11447eb5534ba1d98d0a7416f0e8a4ffececade7/W5-rust-_ff9_lb3/contract-histories.jsonl` | 0 | 0.01 s | pass | `10.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py /Users/sachaichbiah/code/kernel-wave/w5-contract-w1-5-registered.aGxi9f9S/verification/wave/.results/W5/11447eb5534ba1d98d0a7416f0e8a4ffececade7/W5-rust-_ff9_lb3/contract-histories.jsonl --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/endgame-w1-5/registered/debug/contract-check` | 0 | 1.74 s | pass | `11.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --controls --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/endgame-w1-5/registered/debug/contract-check` | 0 | 1.23 s | pass | `12.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- seeded_next_ --test-threads=1` | 0 | 113.80 s | pass | `13.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nc_w --test-threads=1` | 0 | 1.07 s | pass | `14.log` |
