# W7 Rust pre-push checks

The W7 Rust runtime and simulator passed the pre-push checks across the registered run and affected rechecks.

- The registered `python3 verification/wave/gate.py W7 rust` run on clean `c21e70ee` passed workspace Cargo with 603 tests and one ignored, the full Lake build, the axiom audit, all 11 Verus areas, and the repair source check. Disk free space dropped under the 30 GiB floor before the remaining runner commands. The continuation passed the repair, placement, stamp, and repair-simulation filters.
- The Verus run verified 28 repair functions, eight stamp functions, and 133 keeper functions. NR1–NR10, both NT1 mutations, NK10, and NK13 failed at their declared proof checks. The pass delegates takeover decisions to `Assessment::decide` and contains no ballot, epoch comparison, idleness, spare, or quorum policy.
- The integrated focused preflight on `2ee4cbab` passed 46 tests across repair, placement, stamp, and both simulation modules. The 15 takeover scenarios and controls passed again on `d4300372`, alongside W6's per-keeper clock fixture. Lean matched all 1,553 actual decisions from the rebased Rust run. The official replay runner accepted the 24 model fixtures and rejected the wrong-epoch trace in the placement gate.
- The affected run on `d4300372` passed the 109-equivalence linker with 229 rejected controls. The durable and WAL Verus rechecks passed. The WAL replay retry verified 18 functions and caught every control after the first invocation returned no diagnostic for one mutation.
- The latest affected recheck on `4cc62ac6` passed 48 library tests covering legacy append, transport shutdown, timed packs, the Stamp guard, and both takeover simulation modules. All eight selected H4 and H8 integration tests and all five journal CLI tests passed.

The registered gate will run again from the clean landed checkout. The pre-push logs are under `verification/wave/.results/W7/c21e70eeca5f835094de382b56095e4c2a8fb9f9/` in the gate checkout.
