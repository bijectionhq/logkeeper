# W5-lean gate

- Commit: `f435419c20f0b8c5f0c55a8948f188ee1608bb58`
- Host: `sachas-mini`
- Registered rerun: **failed at the workspace test step**
- Worktree changes: none
- Tested commit was an ancestor of `origin/main` at gate start and at evidence recording.
- Logs: `verification/wave/.results/W5/f435419c20f0b8c5f0c55a8948f188ee1608bb58/W5-lean-1v2k2_ww/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 5148.58 s | expected exit 0, got 101 | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.34 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 19.04 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 401.81 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 2234.82 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Contract` | 0 | 0.29 s | pass | `06.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --golden` | 0 | 4.38 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/Logkeeper/Contract/run_contract_controls.py` | 0 | 1358.36 s | pass | `08.log` |

## Earlier post-push workspace result

The closing global run started immediately after pushing the tested commit.
It ran from the same clean worktree on Rust 1.94.1. The workspace command
`cargo test --locked --workspace --features testing` with `RUST_TEST_THREADS=1`
passed 460 tests with one ignored.

- Commit: `f435419c20f0b8c5f0c55a8948f188ee1608bb58`
- Worktree changes: none
- Log: `verification/wave/.results/W5/a62b24b870be2ac5eb515b398cf36307f27fd3aa/landing-dxHYxr/final_workspace.log`

## Workspace rerun diagnostics

The registered rerun failed in
`h4_cold_recovery_proves_acknowledged_timed_writes_after_each_zone_loss`
with `Conflict { head: Lsn(0) }`. It passed the remaining seven registered
steps. Three bounded workspace retries on the same clean commit produced
these results.

| Log | Outcome |
| --- | --- |
| `01-retry.log` | Timed out in `h4_timed_originals_prove_and_miss_their_cutoff_on_demand` after the cold-recovery test passed. |
| `01-retry-2.log` | Timed out in `dev_runs_loopback_keepers_from_a_directory`. |
| `01-retry-3.log` | Failed in `a_gone_writer_is_sealed_only_once_a_majority_reports_it_idle` with `None` instead of `Some(Epoch(1))`. |
