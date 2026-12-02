# W2-types-keeper gate

- Commit: `9a5f3cd090e698503eb674331b6230e36904d73a`
- Host: `sachas-mini`
- Result: **passed after the inventory-only link retry**
- Worktree changes: none
- Logs: `verification/wave/.results/W2/9a5f3cd090e698503eb674331b6230e36904d73a/W2-types-keeper-tqon8tk5/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 436.88 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 18.46 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 12.93 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_authority kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 1400.02 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 1 | 0.29 s | expected exit 0, got 1 | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | 3.42 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | 0 | 0.32 s | pass | `07.log` |
| `git grep -nE 'verify\|Signature\|ed25519\|sha2\|Sha256' -- src/stream/keeper/kernel.rs history/src/kernel` | 1 | 0.03 s | pass | `08.log` |


## Link retry after the W4 inventory correction

The gate ran from a clean landed checkout of `9a5f3cd0` with `RUST_TEST_THREADS=1`. The workspace, Lake build, axiom audit, full Verus suite, focused Cargo tests and cryptography grep passed there. The link command stopped at a stale W4 inventory row.

W4 corrected the shared inventory in `2c006316`. The exact registered link command passed from a clean checkout at that SHA. The intervening commits touch the W4 link inventory and documentation, including W2’s targeted evidence. The test, proof and program inputs for the other gate commands match `9a5f3cd0`. Both tested revisions were checked as ancestors of `origin/main`.

The link run passed 91 equivalences and rejected 193 controls at their target theorems. Its command, verdict and raw output are archived under `~/code/lk-kernel-wave/reports/w2-types-keeper-w4-audit-logs/`.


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
