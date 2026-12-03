# Endgame W1-5 simulator gate

- Commit: `11447eb5534ba1d98d0a7416f0e8a4ffececade7`
- Worktree changes: none
- Result: **passed**

The tested commit was already an ancestor of `origin/main`. Cargo used Rust 1.94.1 and the release artifacts built on the same commit. A compiler wrapper rejected compilation requests so the run could safely use the cache while the shared disk was below the build floor. All simulator seed settings used their defaults, and `LOGKEEPER_CONTRACT_HISTORIES` pointed at a fresh JSONL export.

| Command | Exit | Result |
| --- | ---: | --- |
| `~/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --release --lib seeded_ -- --test-threads=1 --show-output` | 0 | 11 passed, one ignored, zero failed. |
| `rg -c '^SIM_COVERAGE batch ' ~/code/lk-kernel-wave/reports/w5-contract-rust-eg-w1-5-cached-gate-11447eb5-cargo.log` | 0 | 22 audits checked the exact positions and bytes of cold-reopened certified copies. |
| `rg -c '^SIM_COVERAGE lone-survivor ' ~/code/lk-kernel-wave/reports/w5-contract-rust-eg-w1-5-cached-gate-11447eb5-cargo.log` | 0 | 16 seeds recovered the exact certified batch from the only remaining keeper. |
| `cd verification/lean && ~/.elan/bin/lake --no-build query Logkeeper.Contract.Check` | 0 | The current checkout's Lean checker artifacts were valid. |
| `python3 verification/lean/run_contract_histories.py "$LOGKEEPER_CONTRACT_HISTORIES"` | 0 | Lean accepted all 96 exported histories. |

The ignored test is `stream::keeper::wal_bytes::fuzz::seeded_wal_frames`, which is selected by the separate deterministic simulation campaign.

Raw logs and the JSONL export are under `~/code/lk-kernel-wave/reports/w5-contract-rust-eg-w1-5-cached-gate-11447eb5*`. The JSONL SHA-256 is `d91bd2cac248664349f927f1f8aa534166c80fac1ee9e924048bec6a9a1ce36b`.
