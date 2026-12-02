# W5-lean gate

- Commit: `947ea8e1fc99d82b00fb8150b65cf2ccd0a07833`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W5/947ea8e1fc99d82b00fb8150b65cf2ccd0a07833/W5-lean-6_nf44xe/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 495.33 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 13.13 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 11.26 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 573.79 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 152.44 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Contract` | 0 | 0.19 s | pass | `06.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_contract_histories.py --golden` | 0 | 2.27 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/Logkeeper/Contract/run_contract_controls.py` | 0 | 358.31 s | pass | `08.log` |

## Landing recheck

- Rebased candidate `a62b24b870be2ac5eb515b398cf36307f27fd3aa` on `a73bc3beeeea6b28e8b4b6f35519192df580891f`.
- Workspace tests on Rust 1.94.1, full Lean build, axiom audit, links and golden replay passed.
- The earlier rerun stalled during the legacy TLS harness shutdown. The focused case passed before the full retry.
- Legacy Verus areas and controls passed again after rebase.
- Logs `verification/wave/.results/W5/a62b24b870be2ac5eb515b398cf36307f27fd3aa/landing-dxHYxr/`
