# W6-session gate

- Commit: `c0810e085c4ee23aeb9e11b619e1084a5a267824`
- Observed `origin/main` at gate start: `c0810e085c4ee23aeb9e11b619e1084a5a267824`
- Worktree changes: none
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W6/c0810e085c4ee23aeb9e11b619e1084a5a267824/W6-session-ych8hkfs/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 1105.25 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 35.86 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 13.25 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 212.29 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 864.52 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::writer::session` | 0 | 36.89 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::selftest` | 0 | 191.59 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::next::conformance` | 0 | 131.36 s | pass | `08.log` |
| `git grep -nE 'JournalError::Fenced[[:space:]]*\{\|(^\|[^[:alnum:]_])(majority\|voters\|gov\|rank)[[:space:]]*\(\|(^\|[^[:alnum:]_])(Link\|KReply)::' -- src/stream/writer/session.rs` | 1 | 0.03 s | pass | `09.log` |

Workspace Cargo passed 684 tests with 1 ignored. The seeded restart and retired-ensemble Activity regressions passed. The full workspace also passed H1–H9, both C1–C7 transports, the Observe Locate handoff, the scheduled stamp and synced-media replay, and the J16 custody retake.

The Lean axiom audit passed for 6,929 theorems. The linker passed 110 equivalences and 231 controls and inventoried 213 declarations.

The scoped commands passed 15 Writer session tests, 13 harness self-tests, and both conformance transports. The live watch test covered `due` in `writer/session.rs::move_for`. The harness passed `control_no2` and `control_nk17`. The D.2 check found no matches.

The workspace and scoped runs exported 359 accepted histories and 3 expected rejected controls. On the same clean landed commit, the supplemental production Writer mutation runner exported NC.W1 and NC.W2. The Lean and Rust checkers independently rejected both.

The earlier clean J16 Verus run at `b9a5d35f` passed `kernel_keeper` and `kernel_outcome`, including the exact Writer duration and definite authorization controls. Its custody retake assertion fix is recorded in `98592b23`. The intermediate gate at `4b689e21` exposed a batch restart that now reports the excluding certified Seal despite an unsettled record tail.

Raw logs are in `~/code/lk-kernel-wave/reports/w6-session-certified-seal-fence-*`.
