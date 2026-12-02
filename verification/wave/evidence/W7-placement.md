# W7 placement verification

- Commit: `142b918907eac526453744d410f9819b0212abd1`
- Worktree changes: none
- Result: covered by the passing [W7 Rust gate](W7-rust.md)

The closing Rust gate ran after W7 landed. Its `07.log` records all five placement tests and its `06.log` records all seven custody decision tests under the `stream::repair` filter. The same run passed the workspace, Lean build and axiom audit, the Verus areas required by the placement checkpoint, and the link gate.

The dedicated `W7 placement` rerun at the same clean commit also passed the full workspace with 637 tests and one ignored. It stopped before the repeat Lean build when the shared disk fell below the wave's 30 GiB floor. Its workspace log is `verification/wave/.results/W7/142b918907eac526453744d410f9819b0212abd1/W7-placement-anvdjqet/01.log`.
