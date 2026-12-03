# W6-machines-rust gate

- Commit: `9e06acade3c99ca9de0101daac7e33a50c4399a9`
- Worktree changes: none
- Host: `sachas-mini-2`
- Result: **passed across the registered run and clean continuation**
- Logs: `verification/wave/.results/W6/9e06acade3c99ca9de0101daac7e33a50c4399a9/W6-machines-rust-tppwdamn/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 568.83 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | — | 0.00 s | less than 30 GiB free under the home directory | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | — | 0.00 s | less than 30 GiB free under the home directory | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | — | 0.00 s | less than 30 GiB free under the home directory | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | — | 0.00 s | less than 30 GiB free under the home directory | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | — | 0.00 s | less than 30 GiB free under the home directory | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | — | 0.00 s | less than 30 GiB free under the home directory | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | — | 0.00 s | less than 30 GiB free under the home directory | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | — | 0.00 s | less than 30 GiB free under the home directory | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.01 s | pass | `10.log` |

## Clean continuation

The registered run passed commands 01 and 10. Its disk guard deferred commands 02–09. The continuation ran the same registered commands through the wave semaphore on the same clean landed commit. Both start logs record `Worktree changes: none`.

| Command | Exit | Result | Log |
| --- | ---: | --- | --- |
| 02 Lake build | 0 | pass | `02-clean-continuation.log` |
| 03 Lean axiom audit | 0 | 5,645 theorems checked | `03-clean-continuation.log` |
| 04 Verus | 0 | 11 areas passed | `04-clean-continuation.log` |
| 05 Lean links | 0 | 110 equivalences accepted, 231 controls rejected | `05-clean-continuation.log` |
| 06 Seal | 0 | 13 tests passed | `06-clean-continuation.log` |
| 07 Holder | 0 | 5 tests passed | `07-clean-continuation.log` |
| 08 Observe | 0 | 7 tests passed | `08-clean-continuation.log` |
| 09 Outcome | 0 | 4 tests passed | `09-clean-continuation.log` |

Workspace Cargo passed 679 tests with one ignored. The outcome regression verifies that a Writer refusal requires a majority of explicit activity replies and carries the longest witnessed quiet interval. `kernel_outcome` verified 14 functions and rejected all seven controls, including `NO6-unauthorized-as-unavailable`, the classifier control corresponding to NC-UNAUTH.
