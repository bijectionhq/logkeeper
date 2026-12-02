# Kernel wave launch census

| Revision | Commit |
| --- | --- |
| Logkeeper design snapshot | `521ad12d20b3a9b8d550e3d43ffd5668bb0abad1` |
| Logkeeper implementation baseline and RTDB's pin | `6029404645cab9dcc987e2e5c5989b21878d7ff6` |
| Logkeeper `origin/main` at launch | `5eb283e80cf22c00eff5db01e2a5175368c92bfd` |
| RTDB `origin/main` at first count | `5864491a16c26174a1eecd0f61bf5f00c8f84002` |
| RTDB `origin/main` at validation | `04272b12cdbb6da5a60c1b38060d65e97acf5870` |

The launch tree is 17 commits past the design snapshot. It contains 49 changed
paths outside `verification/kernel/` and 29 design files under that directory
from the launch documentation commit. The design files belong to W8 under §G.1.

## Post-snapshot ownership

This covers `git diff --name-status 521ad12d 5eb283e8`. Ownership follows the wave
lanes and [the overlaps in §G.2c](../kernel/README.md#g2c-overlaps-resolved-ce-i-4-and-post-snapshot-files).
S changes dispatch and R retires the Legacy path. U0(b) assigns the managed
grant implementations and prototypes to W8 at R.

| Path | Owner |
| --- | --- |
| `deploy/README.md` | w3-sim-ops |
| `deploy/terraform/logkeeper-cluster/keeper.sh` | w3-sim-ops, W8 for E31 at R |
| `deploy/terraform/logkeeper-cluster/main.tf` | w3-sim-ops, W8 for E31 at R |
| `deploy/terraform/logkeeper-cluster/tests/cluster.tftest.hcl` | w3-sim-ops, W8 for E31 at R |
| `deploy/terraform/logkeeper-cluster/variables.tf` | w3-sim-ops, W8 for E31 at R |
| `deploy/tests/bootstrap.sh` | w3-sim-ops, W8 for E31 at R |
| `history/src/chain.rs` | w4-history |
| `history/src/grant.rs` | W8 at R |
| `history/src/lib.rs` | w4-history |
| `src/stream/codec.rs` | W8, retired at R |
| `src/stream/keeper/chain.rs` | w4-shells |
| `src/stream/keeper/ledger.rs` | w3-engine |
| `src/stream/keeper/metrics.rs` | w4-shells |
| `src/stream/keeper/mod.rs` | W8, with dispatch and retirement edits at S/R |
| `src/stream/keeper/offline.rs` | W8 |
| `src/stream/keeper/rules.rs` | W8, retired at R |
| `src/stream/keeper/simulation/network.rs` | w3-sim-ops |
| `src/stream/keeper/state.rs` | W8 |
| `src/stream/keeper/tests.rs` | W8 |
| `src/stream/keeper/tests/timed_original.rs` | W8 |
| `src/stream/keeper/timed.rs` | W8, retired at R |
| `src/stream/keeper/timed/pack.rs` | W8, retired at R |
| `src/stream/keeper/wal.rs` | w3-engine |
| `src/stream/proposer/recovery.rs` | w6-session, W8 at R |
| `src/stream/repair.rs` | w7-repair |
| `src/stream/testing/cluster.rs` | w6-session, w3-sim-ops for `SyncMode`, W8 at S/R |
| `src/stream/testing/faults.rs` | w6-session |
| `src/stream/traffic.rs` | W8 |
| `src/stream/transport.rs` | w2-kwire for additive identity items, w3-sim-ops for `SyncMode`, W8 for dispatch and retirement at S/R |
| `src/stream/transport/tests.rs` | w3-sim-ops for `SyncMode`, W8 for remaining lines |
| `src/stream/wire.rs` | W8, retired at R |
| `src/stream/writer/append.rs` | w6-session |
| `src/stream/writer/certify.rs` | w4-shells |
| `src/stream/writer/grants.rs` | W8 at R |
| `src/stream/writer/head.rs` | w6-session |
| `src/stream/writer/history.rs` | w4-shells |
| `src/stream/writer/mod.rs` | w6-session, W8 at S/R |
| `src/stream/writer/reconfigure.rs` | w6-session |
| `src/stream/writer/recovery.rs` | w6-session, W8 at R |
| `src/stream/writer/tests/keeper.rs` | w6-session |
| `src/stream/writer/tests/mod.rs` | w6-session |
| `tests/cli.rs` | W8 |
| `tests/testing_harness.rs` | W8 |
| `verification/119-stream-journal/EXPECTED.md` | w1-tlc |
| `verification/119-stream-journal/OrderedGrants.tla` | W8 at R |
| `verification/119-stream-journal/README.md` | w1-tlc |
| `verification/119-stream-journal/RecoveryBallot.tla` | W8 at R |
| `verification/119-stream-journal/run.py` | w1-tlc, w80-legacy for the atomic Lean path edit, W8 for the retirement entries at R |
| `verification/target-journal.md` | W8 |
| `verification/kernel/**` (29 files) | W8 |

## RTDB call sites

Counts cover Rust invocation expressions under `rust/` outside
`rust/crates/journal-logkeeper/`. They include tests, RTDB wrapper calls, and
both `receiver.method(...)` and `Type::method(...)` syntax. Read the RTDB pin
with `git show` and find call sites with `git grep` against the frozen revision.

```sh
rtdb_sha=04272b12cdbb6da5a60c1b38060d65e97acf5870
git -C "$HOME/code/rtdb" show "$rtdb_sha:rust/Cargo.toml"
calls='published_prefix|confirm_writer_head|retained_prefix|mark_replay|trim_with_checkpoint|verified_failure_domains|verified_ensemble|verified_writer_epoch|sample_clock|open_keyed|close_at|append_timed_original|release_finished_writer|consistency|stabilize_writer_grant|change_writer_grant|historical_published_cut|recover_published_prefix|read_historical_record'
git -C "$HOME/code/rtdb" grep -n -E "([.]|::)(${calls})[[:space:]]*\(" "$rtdb_sha" -- \
  ':(glob)rust/**/*.rs' ':!rust/crates/journal-logkeeper/**'
```

| Call | Sites |
| --- | ---: |
| `published_prefix` | 3 |
| `confirm_writer_head` | 5 |
| `retained_prefix` | 71 |
| `mark_replay` | 2 |
| `trim_with_checkpoint` | 4 |
| `verified_failure_domains` | 2 |
| `verified_ensemble` | 1 |
| `verified_writer_epoch` | 19 |
| `sample_clock` | 3 |
| `open_keyed` | 6 |
| `close_at` | 1 |
| `append_timed_original` | 6 |
| `release_finished_writer` | 1 |
| `consistency` | 0 |
| `stabilize_writer_grant` | 4 |
| `change_writer_grant` | 5 |
| `historical_published_cut` | 9 |
| `recover_published_prefix` | 3 |
| `read_historical_record` | 3 |

The inventory contains 148 call sites at both RTDB revisions. The 24 U0 call sites span
`rust/crates/db`, `rust/crates/flight-sql`, and
`rust/crates/multi`. The adapter at `rust/crates/journal-logkeeper/src/lib.rs`
also defines all five U0 methods. Under
[joint U15](../kernel/DECISIONS.md#joint-decisions-with-rtdb-2026-12-02-rtdb-kernel-design-b9-applied-as-recommended),
Logkeeper W9 owns the adapter changes and RTDB W8 owns the caller migration.
