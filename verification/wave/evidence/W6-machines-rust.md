# W6 Rust proposer follow-up pre-push checks

The W6 Rust follow-up carries the committed cut and trim floor together across Observe retries. Holder carries every dispatched Trim floor through reconfiguration, including requests whose waiter canceled.

- The registered `python3 verification/wave/gate.py W6 machines-rust` run on clean `46a8b92d` passed workspace Cargo with 633 tests and one ignored, the full Lake build, the axiom audit, all 11 Verus areas, the Lean linker, and the D.2 source check. Disk free space dropped under 30 GiB before the separate proposer filters. The integrated logs are under `verification/wave/.results/W6/46a8b92d01deac9c9655be506ed07d952e741382/W6-machines-rust-2c4mzufg/`.
- The Lean linker accepted 110 equivalences, rejected all 231 controls at their declared theorems, and audited 202 harness declarations. Both Rust and Lean mutations that drop the Observe floor bound failed at the new equivalence. NS1–NS3, NH1–NH4, NO1–NO7, and NB1 failed at their declared proof checks.
- The recheck on `627f4f2d` passed 639 workspace tests with one ignored, including the newly landed writer refusal, custody, and durability code. All 28 W6 proposer tests also passed when run directly from its root Cargo test binary. Both new regressions fail on the prior machine implementations and pass with these fixes.
- The generated Verus-to-Lean definitions match byte for byte across these trees and the later rebase. The newer changes preserve the proof inputs used by the registered run.
- The final clean rebase `1af3a94a` passed `cargo test --locked --features testing --lib -- stream::proposer::seal stream::proposer::holder stream::proposer::observe stream::proposer::outcome` with all 28 tests. Both newly landed signed Writer checks passed under `cargo test --locked --features testing --lib -- control_nc_w --test-threads=1`. The D.2 source check passed again.

The closing gate will run on the clean landed checkout.
