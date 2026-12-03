# W6-machines-rust gate

- Commit: `c0810e085c4ee23aeb9e11b619e1084a5a267824`
- Worktree changes: none
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W6/c0810e085c4ee23aeb9e11b619e1084a5a267824/W6-machines-rust-euitb9_0/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 1028.65 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 23.34 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 17.09 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | 0 | 366.98 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 880.60 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | 0 | 2.02 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | 0 | 0.44 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | 0 | 0.51 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | 0 | 0.92 s | pass | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.02 s | pass | `10.log` |

Workspace Cargo passed 684 tests with 1 ignored.

## Proposer audit

| Audit item | Verified law or function | Rejected production controls |
| --- | --- | --- |
| Seal link placement | `seal_follows_the_adopted_chain` | `seal-ignores-adopted-head`, `seal-drops-adopted-chain` |
| Seal termination | `promises_cover` and `winner_index` | `nondecreasing-promise-scan`, `nondecreasing-winner-scan` |
| Move learner | `a_move_promises_only_after_join_and_never_on_abort` | `move-promises-to-member` |
| End position | `end_needs_a_writer_at_the_exact_record_head` | `end-ignores-record-head` |
| Custody admission | `custody_admits_only_start_move` | `custody-admits-submit` |
| Holder operation progress | `holder_operation_progress_decreases` and `chosen` | `holder-ignores-operation-progress`, `nondecreasing-chosen-scan` |
| Unavailable backstops | `busy_and_not_member_are_unavailable` | `busy-or-not-member-is-definite` |

The [`stream_proposer` README](../../verus/stream_proposer/README.md) records the mounted production code and the ticket, writer decision, and observation laws.
