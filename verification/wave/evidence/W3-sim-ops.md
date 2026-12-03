# W3-sim-ops gate

- Commit: `2a158005d331efdc5895f10c5c45407213500b12`
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W3/2a158005d331efdc5895f10c5c45407213500b12/W3-sim-ops-y6rm2su9/`

The first invocation passed seven rows. The disk guard deferred rows 7–9. The three retries used the same registered commands and verdict checks at the same clean landed commit. The logs retain the initial result and each attempt. Some original row timings include waiting for disk space before advancing.

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 865.34 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 10.62 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 7.78 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 279.63 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 906.85 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --test keeper_wal_corruption` | 0 | 21.67 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib --test keeper_wal_corruption -- kernel_loss kernel_first_frame_damage_ kernel_damaged_page_ kernel_ledger_gap_ --test-threads=1` | 0 | 18.47 s | pass | `07-retry-1.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --release --lib -- stream::keeper::simulation::crash --test-threads=1` | 0 | 489.89 s | pass | `08-retry-1.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- startup_refuses_a_data_mount_that_cannot_full_sync` | 0 | 166.59 s | pass | `09-retry-1.log` |
| `bash deploy/tests/bootstrap.sh` | 0 | 4.84 s | pass | `10.log` |

## Durability scenarios and controls

- The named loss row passed same-round WAL body damage, middle-fragment damage, first-frame damage, packed-record loss followed by another member loss, and an admitted ledger gap.
- The release crash row passed `kernel_recovery_preserves_replies_at_every_wal_effect` and `control_nd22`. The same crash-image enumeration rejected the mutant that retained leaves and dropped record bytes at and above the floor.
- The release crash row also passed `control_nk16`. The successor durably sealed inside the reserve after writer loss. The scenario rejected both the Promise-refusing and the link-only Accept-refusing mutants.
- The startup row passed `startup_refuses_a_data_mount_that_cannot_full_sync`. Opening an enrolled keeper with a descriptor that refused Full sync failed at the data root probe.
