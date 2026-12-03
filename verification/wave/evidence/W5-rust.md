# W5-rust gate

- Commit: `c3fb33985bd84901c477f145c8d59e37975a7a55`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W5/c3fb33985bd84901c477f145c8d59e37975a7a55/W5-rust-4c1qsjns/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 2073.41 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 11.76 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 6.57 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus contract_spec stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 157.71 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 370.91 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features` | 0 | 5.19 s | pass | `06.log` |
| `LOGKEEPER_CONTRACT_HISTORIES=/private/tmp/lk-w5-contract-rust-landed.1awtw0/verification/wave/.results/W5/c3fb33985bd84901c477f145c8d59e37975a7a55/W5-rust-4c1qsjns/contract-histories.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features reference_next_conforms` | 0 | 1.17 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo build --locked --manifest-path contract/replay/Cargo.toml` | 0 | 1.21 s | pass | `08.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --golden --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/debug/contract-check` | 0 | 3.17 s | pass | `09.log` |
| `test -s /private/tmp/lk-w5-contract-rust-landed.1awtw0/verification/wave/.results/W5/c3fb33985bd84901c477f145c8d59e37975a7a55/W5-rust-4c1qsjns/contract-histories.jsonl` | 0 | 0.00 s | pass | `10.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py /private/tmp/lk-w5-contract-rust-landed.1awtw0/verification/wave/.results/W5/c3fb33985bd84901c477f145c8d59e37975a7a55/W5-rust-4c1qsjns/contract-histories.jsonl --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/debug/contract-check` | 0 | 1.26 s | pass | `11.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --controls --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/debug/contract-check` | 0 | 0.92 s | pass | `12.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- seeded_next_ --test-threads=1` | 0 | 78.22 s | pass | `13.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nc_w --test-threads=1` | 0 | 0.95 s | pass | `14.log` |
