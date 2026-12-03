# W6-machines-rust gate

- Commit: `7269396997c25725b7fcacb4dd305ddfaf637e0c`
- Worktree changes: none
- The tested commit was verified as an ancestor of `origin/main` before the registered run and again before recording this evidence.
- Host: `sachas-mini-2`
- Result: **passed across the registered run and Cargo continuation**
- The registered run exited 1 when the disk guard deferred commands 06–09.
- Logs: `verification/wave/.results/W6/7269396997c25725b7fcacb4dd305ddfaf637e0c/W6-machines-rust-98yut_dr/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 1041.50 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.32 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 12.94 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | 0 | 250.56 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 677.09 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | — | 0.02 s | less than 30 GiB free under the home directory | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | — | 0.01 s | less than 30 GiB free under the home directory | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | — | 0.01 s | less than 30 GiB free under the home directory | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | — | 0.01 s | less than 30 GiB free under the home directory | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.02 s | pass | `10.log` |

## Cargo continuation

The registered run started with an empty `git status --porcelain` and passed commands 01–05 and 10. The four deferred Cargo commands ran again through the wave semaphore on the same landed commit from a clean checkout. They exited 0 with 13 Seal tests, 5 Holder tests, 7 Observe tests, and 3 outcome tests. The continuation log in `focus-clean-continuation.log` records the tested commit, `Worktree changes: none` at the start, and an empty status after the last command.

Workspace Cargo passed 641 tests with one ignored, including both new proposer regressions and both signed Writer controls. Lake and the audit passed for 5,579 theorems across 78 modules. All 11 Verus areas passed. The D.4 link floor was present. The linker accepted 110 equivalences, rejected all 231 controls at their declared theorems, and inventoried 202 harness declarations. NS1–NS3, NH1–NH4, NO1–NO7, and NB1 were rejected at their designated Verus or Lean link checks. Both new Observe floor-dropping controls were rejected at the joint frontier equivalence.
