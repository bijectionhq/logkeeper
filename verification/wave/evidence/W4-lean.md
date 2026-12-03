# W4-lean gate

- Commit: `eb44df95a89c7c2133d57044740aaebf5cdf92b7`
- Host: `sachas-mini-2`
- Result: **passed**
- Tracked worktree changes at gate start: none
- Environment: `RUSTUP_TOOLCHAIN=1.94.1`, `RUST_TEST_THREADS=1`, `CARGO_PROFILE_DEV_DEBUG=0`
- Logs: `verification/wave/.results/W4/eb44df95a89c7c2133d57044740aaebf5cdf92b7/W4-lean-gpo6rplg/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 888.26 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 19.75 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 8.09 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 313.72 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 862.20 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Attest` | 0 | 0.18 s | pass | `06.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake exe attest_exec` | 0 | 2.31 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/attest_controls.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 5.44 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py --lake /Users/sachaichbiah/.elan/bin/lake --selftest` | 0 | 9.17 s | pass | `09.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history --lib revocation_is_not_protection` | 0 | 6.34 s | pass | `10.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py --scenario theft` | 0 | 6.38 s | pass | `11.log` |

## Authenticated history controls

- NV15 failed at `Merkle.Encoded.mth_injective` after the leaf and node tags were made equal.
- NA2/L2 failed at HV13 `domains_verified` after link admission accepted an extra member per zone.
- NX1 compiled successfully, then the axiom audit rejected the import from `Logkeeper.Kernel.NX1` to `Logkeeper.Attest.Crypto`.
- The HX1 Rust test `revocation_is_not_protection` passed using generated fixture keys.
- Theft TLC finished the baseline with 712 distinct states, found the rotation witness and reached `NoFork` violations for all five negative controls.
