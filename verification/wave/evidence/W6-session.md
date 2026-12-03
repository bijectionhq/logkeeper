# W6-session gate

- Commit: `28d39e352e497ab3f81aadcd3fef32d1c00deb01`
- Observed `origin/main` at gate start: `28d39e352e497ab3f81aadcd3fef32d1c00deb01`
- Worktree changes: none
- Host: `sachas-mini-2`
- Result: **passed for the landed source slice**
- Logs: `verification/wave/.results/W6/28d39e352e497ab3f81aadcd3fef32d1c00deb01/W6-session-xxoket4h/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 623.70 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 10.43 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 7.09 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 147.93 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 368.99 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::writer::session` | 0 | — | pass on clean same-commit retry | `06-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::selftest` | 0 | — | pass on clean same-commit retry | `07-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::next::conformance` | 0 | — | pass on clean same-commit retry | `08-deferred.log` |
| `git grep -nE 'JournalError::Fenced[[:space:]]*\{\|(^\|[^[:alnum:]_])(majority\|voters\|gov\|rank)[[:space:]]*\(\|(^\|[^[:alnum:]_])(Link\|KReply)::' -- src/stream/writer/session.rs` | 1 | 0.01 s | pass | `09.log` |

Workspace Cargo passed 679 tests with 1 ignored. The three scoped Cargo commands ran after the disk wait on the same landed commit. They started with `Worktree changes: none` while `origin/main` was `ff2b1f278c40b7d1a0c3cea84427b4ed555a1c94`. All 14 session tests, 12 self-tests, both explicit conformance transports and 100 exported histories passed.

This evidence covers the landed writer and harness, including Head attribution and positive certificate recovery after majority loss. H9’s certificate-store suppression and persisted-forgery cases await the keeper hooks. The raw logs are archived under `~/code/lk-kernel-wave/reports/w6-session-head-frontier-landed-*`.

### X26 storage follow-up

- Commit: `648cba8e081922f9b1874fd65c41f2f1cb92222b`
- Observed `origin/main` at gate start: `648cba8e081922f9b1874fd65c41f2f1cb92222b`
- Worktree changes: none
- Result: four registered checks passed. The disk floor deferred five checks.

The registered `W6 session` run at this landed SHA passed workspace Cargo (680 passed, one ignored), Lake, the axiom audit and D.2. The workspace passed `snapshot_preserves_link_evidence_and_accept_keeps_the_highest_stored_head` and H9 recovery after majority loss. Verus, the linker and the three scoped test commands were deferred below 30 GiB free. The local raw logs are `~/code/lk-kernel-wave/reports/w6-session-x26-landed-{gate,01..09}.log`.

### H9 and J16

- Commit: `b9a5d35fe0f0b43fbf1b88ddda9a5aa9a4e41cb8`
- Observed `origin/main` at both starts: `b9a5d35fe0f0b43fbf1b88ddda9a5aa9a4e41cb8`
- Worktree changes: none

The registered `W6 session` workspace run passed the persisted H9 suppression and forgery test. The root suite finished with 497 passed, one ignored, and one failure at the custody retake test’s stale `Unavailable` assertion. D.2 passed. The disk floor deferred the other seven registered checks. `8f148b1d` updates the assertion to the exact J16 activity duration after the focused retake test passed. The follow-up registered gate at that landed SHA is pending.

The separate clean Verus run `python3 verification/verus/run.py --verus "$LK_TOOLS/verus" kernel_keeper kernel_outcome` passed, with 135 and 14 functions verified at baseline. It rejected the `writer-quiet-refusal-duration` and `NO6-unauthorized-as-unavailable` controls by their expected diagnostics. The local raw logs are `~/code/lk-kernel-wave/reports/w6-session-h9-j16-landed-{gate,01..09}.log` and `w6-session-j16-landed-verus.log`.
