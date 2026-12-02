# W2-types-keeper gate

- Commit: `1af1b17e1d79d42760f47ae2d876e6b5c4ff2a13`
- Host: `sachas-mini-2`
- Result: **passed**
- Logs: `verification/wave/.results/W2/1af1b17e1d79d42760f47ae2d876e6b5c4ff2a13/W2-types-keeper-k150ryb2/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 805.69 s | pass | `01-retry-1.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 200.26 s | pass | `02-retry-1.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 147.47 s | pass | `03-retry-1.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus contract_spec history_encoding history_merkle history_rules kernel_authority kernel_holder kernel_keeper kernel_outcome kernel_seal stream_accept_wire stream_append_batch stream_append_wire stream_chain stream_checkpoint stream_durable stream_keeper stream_proposer stream_repair stream_wal stream_wal_replay stream_writer time_stamp` | 0 | 612.01 s | pass | `04-w8-link.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 743.50 s | pass | `05-w8-link.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | 668.45 s | pass | `06-retry-1.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | 0 | 0.45 s | pass | `07-retry-1.log` |
| `git grep -nE 'verify\|Signature\|ed25519\|sha2\|Sha256' -- src/stream/keeper/kernel.rs history/src/kernel` | 1 | 0.03 s | pass | `08.log` |

The gate ran on the clean, landed commit `1af1b17e`. `b38674fc` introduced the
checked keeper adapter and six keeper controls. `1af1b17e` records the downstream
proof diagnostics expected from existing authority mutations.

The initial workspace run returned exit 101 in
`h4_timed_original_proofs_bind_the_requested_epoch` with `Unavailable`. The
initial disk preflight deferred the remaining heavy commands below 30 GiB free.
The original logs `01.log`–`07.log` retain those outcomes. The table records the successful retries on the same clean commit. The Rust
commands used Rust 1.94.1 and `RUST_TEST_THREADS=1`.

The Verus and D.4 results come from the clean same-commit
[W8.0-link gate](W8.0-link.md) published at `0b75757f`. The Verus run covered
all areas in the registered W2 command. The D.4 command and inputs were identical.
The archived Verus output was checked against every W2 baseline and declared
mutation diagnostic count before reuse.

Verus rejected KK5, KK6, KK9, KK13, KK14 and KK15 at their declared proof
obligations. D.4 checked the registered links and their negative controls.
