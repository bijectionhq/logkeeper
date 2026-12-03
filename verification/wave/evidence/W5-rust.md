# W5-rust gate

- Commit: `760f9322cc8c12f00c1d85aabe27a0f38be56ae3`
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W5/760f9322cc8c12f00c1d85aabe27a0f38be56ae3/W5-rust-3azi71nw/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 2652.30 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.49 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 14.22 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus contract_spec stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 563.35 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 474.64 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features` | 0 | 14.68 s | pass | `06.log` |
| `LOGKEEPER_CONTRACT_HISTORIES=/Users/sachaichbiah/code/kernel-wave/w5-contract-full-core.PFmsfrfK/verification/wave/.results/W5/760f9322cc8c12f00c1d85aabe27a0f38be56ae3/W5-rust-3azi71nw/contract-histories.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features reference_next_conforms` | 0 | 4.26 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo build --locked --manifest-path contract/replay/Cargo.toml` | 0 | 0.20 s | pass | `08.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --golden --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/full-core/debug/contract-check` | 0 | 4.66 s | pass | `09.log` |
| `test -s /Users/sachaichbiah/code/kernel-wave/w5-contract-full-core.PFmsfrfK/verification/wave/.results/W5/760f9322cc8c12f00c1d85aabe27a0f38be56ae3/W5-rust-3azi71nw/contract-histories.jsonl` | 0 | 0.01 s | pass | `10.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py /Users/sachaichbiah/code/kernel-wave/w5-contract-full-core.PFmsfrfK/verification/wave/.results/W5/760f9322cc8c12f00c1d85aabe27a0f38be56ae3/W5-rust-3azi71nw/contract-histories.jsonl --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/full-core/debug/contract-check` | 0 | 1.30 s | pass | `11.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --controls --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/full-core/debug/contract-check` | 0 | 0.85 s | pass | `12.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- seeded_next_ --test-threads=1` | 0 | 1734.10 s | pass | `13.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nc_w --test-threads=1` | 0 | 0.98 s | pass | `14.log` |
