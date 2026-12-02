# W2-types-keeper gate

- Commit: `6d3005dec70c26b0bc17b2fdca9c3e949f4401a0`
- Host: `sachas-mini`
- Result: **passed after same-SHA retries**
- Worktree changes: none
- Logs: `verification/wave/.results/W2/6d3005dec70c26b0bc17b2fdca9c3e949f4401a0/W2-types-keeper-0_0jsv24/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 1405.06 s | expected exit 0, got 101 | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 12.74 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 11.29 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_authority kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 1519.59 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | — | 0.01 s | less than 30 GiB free under the home directory | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | — | 0.01 s | less than 30 GiB free under the home directory | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | — | 0.00 s | less than 30 GiB free under the home directory | `07.log` |
| `git grep -nE 'verify\|Signature\|ed25519\|sha2\|Sha256' -- src/stream/keeper/kernel.rs history/src/kernel` | 1 | 0.02 s | pass | `08.log` |

## Clean continuation verification

The checkout at `6d3005dec70c26b0bc17b2fdca9c3e949f4401a0` had no tracked changes at gate start. The tested commit was verified as an ancestor of `origin/main` before the run and after the checks. The registered gate used the continuation source and the repaired slot mutation. All successful commands and retries used this checkout.

The first workspace command passed all unit and simulator tests. The legacy `journal_capacity_enrolls_one_staged_route_and_rebalances_a_stream` test stalled during Tokio shutdown. A process sample showed a background writer publication task retrying a closed transport queue. The test process was terminated so the remaining gate commands could run. Exit 101 and the termination signal are retained in `01.log`.

The isolated CLI test passed at the same SHA. The first full serial workspace retry passed that test and reached a previously observed legacy TLS conformance quota failure. The second full workspace retry, `RUST_TEST_THREADS=1 cargo test --locked --workspace --features testing`, ran at the same SHA and exited 0, including the CLI, TLS conformance and doctest suites. The two retry logs and the stack sample are archived under `~/code/lk-kernel-wave/reports/w2-types-keeper-continuation-logs/`.

The focused authority test includes `params_ok_requires_at_least_three_odd_members_and_the_quiet_floor`. The keeper test includes `genesis_quiet_period_caps_a_guarded_writer_wait`. Verus checked `step`, `join_case` and `accept` against the request-arm contracts and rejected the authority, keeper and ceiling mutations at their declared diagnostics. The link gate exercised the dispatcher and its paired controls, with the Writer guard projected to the effective quiet interval for the existing Lean model.

The runner deferred the link run and both focused Cargo commands when available space fell below the machine floor. The exact registered commands then passed through the runner’s disk check and semaphore at the same SHA.

| Retried command | Exit | Log |
| --- | ---: | --- |
| Workspace with `RUST_TEST_THREADS=1` | 0 | `6d3005de-workspace-retry.log` in the archive |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | `05.retry.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | `06.retry.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | 0 | `07.retry.log` |

Lean checked 5,570 theorems across 78 modules. The link runner passed 83 equivalences and rejected 177 controls at their target theorems.


## W4 authority audit handoff

The handoff proofs landed at `9a5f3cd090e698503eb674331b6230e36904d73a`. The focused post-land `cargo test --locked -p journal-history kernel::` run passed. The post-land `python3 verification/verus/run.py --verus "$LK_TOOLS/verus" kernel_authority` run verified the authority baseline and rejected every declared control at its expected diagnostic. The proof inputs match the landed source tree and the logs are archived under `~/code/lk-kernel-wave/reports/w2-types-keeper-w4-audit-logs/`.

| Authority law | Rejected control |
| --- | --- |
| `a_seal_raises_the_epoch` | NV6 |
| `reconfigure_and_end_keep_the_epoch` | `reconfigure-keeps-epoch` and `end-keeps-epoch` |
| `no_zone_holds_more_than_f` | NV9 |
| `after_end_only_seal_or_reconfigure_at_its_size` | `after-end-accepts-a-second-end` |
| `the_epoch_of_a_record_is_the_last_link_strictly_before_it` | NV11 |
| `a_reconfigure_changes_exactly_one_slot` | NV7 |

W4’s authenticated slot/enrollment law and history-boundary NA2 landed at `bcfbfc95`. Its history-side NV7 landed at `cfd49f67`.
