# W7-lean gate

- Commit: `05261231aa6e8388640d947d98daec0157d86c5c`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W7/05261231aa6e8388640d947d98daec0157d86c5c/W7-lean-6kc_yrlt/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 4473.64 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 5.35 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 11.91 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 234.99 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 183.76 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Takeover Logkeeper.Liveness Logkeeper.Time` | 0 | 0.20 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py --scenario custody` | 0 | 229.34 s | pass | `07.log` |

## Landing recheck

The landing candidate `17c493e0` includes the W6 durable-evidence changes, W5 Rust contract proofs, and W4 authenticated history. The tests below ran on `fb978b3d9ab2431bbd903a6e4b86748f74d909df`. The final rebase changed only `verification/kernel/DECISIONS.md`.

| Check | Outcome | Log |
| --- | --- | --- |
| `cargo test --locked --workspace --features testing` | 461 passed, one ignored | `cargo.log` |
| `lake build` | Full library built with all three executable entries registered | `lake.log` |
| `python3 verification/lean/audit_axioms.py` | 5,490 theorems across 77 modules passed | `audit.log` |
| `lake build Logkeeper.Takeover Logkeeper.Liveness Logkeeper.Time` | All three targets built | `targets.log` |
| `python3 verification/lean/run_decide_replay.py` | 24 decisions matched and the wrong epoch was rejected | `replay.log` |
| `python3 verification/link/run.py` | 73 equivalences and 107 controls passed | `link.log` |

Logs are in `verification/wave/.results/W7/fb978b3d9ab2431bbd903a6e4b86748f74d909df/W7-lean-rebase/`. Cargo used Rust 1.94.1 and `RUST_TEST_THREADS=1`. The legacy Verus and Custody TLC inputs are identical to the registered run above. Custody passed its four baselines. Its five controls reached the expected violations of quiet fencing, confinement, the no-duel rule, the chain bound, and eventual restoration.

Earlier workspace runs encountered the intermittent legacy managed recovery and H8 conformance failures. The full CLI suite passed separately, and the complete landing recheck passed all of those cases.
