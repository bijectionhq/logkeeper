# W4-history gate

- Commit: `3fc8fcf8d506fc8fc95608000dde77b8d6e0e4cf`
- Host: `sachas-mini`
- Result: **passed after workspace retry**
- Logs: `verification/wave/.results/W4/3fc8fcf8d506fc8fc95608000dde77b8d6e0e4cf/W4-history-g3b651z9/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 1129.67 s | stopped a stalled legacy CLI test | `01.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | ~835 s | retry passed all suites | `01-retry.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 15.28 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 480.59 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus history_rules history_merkle history_encoding stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 612.73 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 277.45 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history` | 0 | 6.01 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history --test differential -- --mutants 100000` | 0 | 833.90 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history verify_authority_returns_zones` | 0 | 2249.67 s | pass | `08.log` |

The first workspace run stalled at the final `cold.seal` in the legacy capacity
CLI test. The complete retry used the same clean source commit and passed the
CLI test and both legacy H8 conformance tests. The differential run compared
100,000 mutants and 1,485 honest proofs with zero disagreements. The final
filter ran and passed `verify_authority_returns_zones`.
