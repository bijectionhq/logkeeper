# W6-session gate

- Commit: `3df96daefff0c05fa3de110663cc7150cf09d394`
- Observed `origin/main` at gate start: `a4242126aeff05a3886731b0bb01eec36c524d7a`
- Worktree changes: none
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W6/3df96daefff0c05fa3de110663cc7150cf09d394/W6-session-9epes1nv/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 555.30 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 33.94 s | pass on clean same-commit retry | `02-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 17.42 s | pass on clean same-commit retry | `03-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 186.27 s | pass on clean same-commit retry | `04-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 350.19 s | pass on clean same-commit retry | `05-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::writer::session` | 0 | 37.31 s | pass on clean same-commit retry | `06-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::selftest` | 0 | 125.67 s | pass on clean same-commit retry | `07-deferred.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::next::conformance` | 0 | 105.31 s | pass on clean same-commit retry | `08-deferred.log` |
| `git grep -nE 'JournalError::Fenced[[:space:]]*\{\|(^\|[^[:alnum:]_])(majority\|voters\|gov\|rank)[[:space:]]*\(\|(^\|[^[:alnum:]_])(Link\|KReply)::' -- src/stream/writer/session.rs` | 1 | 0.01 s | pass | `09.log` |

Workspace Cargo passed 682 tests with 1 ignored. The disk-deferred commands resumed on the same clean landed SHA while `origin/main` was `249de7d8aa0e19eadb920e3bf69c456939e183cb`. The continuation checked `Worktree changes: none` before each command.

The full workspace passed H1–H9, both C1–C7 transports, the Observe Locate handoff, the scheduled stamp and synced-media replay, and the corrected J16 custody retake assertion.

The scoped commands passed 14 Writer session tests, 13 harness self-tests, and both conformance transports. The live watch test covered the `due` call in `writer/session.rs::move_for`. The harness passed `control_no2` and `control_nk17`.

All 100 exported histories from the scoped self-test and conformance runs passed. The separate clean J16 Verus run at `b9a5d35f` passed both `kernel_keeper` and `kernel_outcome`, including the exact Writer duration and definite authorization controls.

Raw logs are in `~/code/lk-kernel-wave/reports/w6-session-final-landed-*`. The earlier clean J16 workspace assertion failure and its fix are recorded in `98592b23`.
