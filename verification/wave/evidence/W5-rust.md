# W5-rust gate

- Commit: `df9a1fee102e2dd32051d6bf33d826f938f26f92`
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W5/df9a1fee102e2dd32051d6bf33d826f938f26f92/W5-rust-3ato2doq/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 941.40 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 19.48 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 8.08 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus contract_spec stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 338.98 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 838.30 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features` | 0 | 12.40 s | pass | `06.log` |
| `LOGKEEPER_CONTRACT_HISTORIES=/private/tmp/lk-w5-contract-rust-u3-followup.7UNsIw/verification/wave/.results/W5/df9a1fee102e2dd32051d6bf33d826f938f26f92/W5-rust-3ato2doq/contract-histories.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-contract --all-features reference_next_conforms` | 0 | 1.25 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo build --locked --manifest-path contract/replay/Cargo.toml` | 0 | 1.63 s | pass | `08.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --golden --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/debug/contract-check` | 0 | 1.56 s | pass | `09.log` |
| `test -s /private/tmp/lk-w5-contract-rust-u3-followup.7UNsIw/verification/wave/.results/W5/df9a1fee102e2dd32051d6bf33d826f938f26f92/W5-rust-3ato2doq/contract-histories.jsonl` | 0 | 0.00 s | pass | `10.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py /private/tmp/lk-w5-contract-rust-u3-followup.7UNsIw/verification/wave/.results/W5/df9a1fee102e2dd32051d6bf33d826f938f26f92/W5-rust-3ato2doq/contract-histories.jsonl --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/debug/contract-check` | 0 | 1.65 s | pass | `11.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --controls --rust-checker /Users/sachaichbiah/code/kernel-wave/targets/w5-contract-rust/debug/contract-check` | 0 | 1.11 s | pass | `12.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- seeded_next_ --test-threads=1` | 0 | 123.77 s | pass | `13.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nc_w --test-threads=1` | 0 | 0.93 s | pass | `14.log` |
