# W4-history gate

- Commit: `7113ff6f2e23ba3bd8935a63084ece1c976c0ef8`
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W4/7113ff6f2e23ba3bd8935a63084ece1c976c0ef8/W4-history-uet92r7j/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 255.12 s | pass | `01-retry-1.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 332.89 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 13.42 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus history_rules history_merkle history_encoding stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 1162.44 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 5072.62 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history` | 0 | 14.33 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history --test differential -- --mutants 100000` | 0 | 1145.80 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history verify_authority_returns_zones` | 0 | 45.49 s | pass | `08.log` |

## Residual audit coverage

- B5-VERIFIER. Five external compile-fail doctests check construction of `VerifiedChain`, `VerifiedCut`, `VerifiedLeaf`, `VerifiedArchive` and `VerifiedPage`.
- G11.E1. `majority_loss_salvage_verifies_survivor_cuts_and_pages` checks every survivor pair at each append and certificate publication boundary in an in-memory five-keeper stream. It verifies the stored cuts and archives, checks recovered pages against the committed oracle, and rejects damaged payloads and pages past the cut. In the focused run, the selected cut left zero records uncovered in 55 loss cases, one in 79 and two in 16.
- The first workspace run reported the known legacy H4 cold-recovery failure. A subsequent H4 receiver-digest test stalled in Tokio shutdown and its subprocess was stopped. The same workspace command passed on the same clean SHA. The failed run is retained as `01.log`, and the passing retry is `01-retry-1.log`.
