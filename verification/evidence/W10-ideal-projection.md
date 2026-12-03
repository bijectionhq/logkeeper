# W10 IDEAL projection gate

- Tested commit `94b0322cdc504d9ac0efd5fa20cbc802bf69a065`
- Verified ancestor of `origin/main` at `94b0322cdc504d9ac0efd5fa20cbc802bf69a065`
- Worktree changes: none
- Result **passed**

The five checks ran from `verification/lean` in a clean detached worktree
under the machine-wide build semaphore. The status was clean after the last
check at the same commit.

| Command | Outcome |
| --- | --- |
| `lake build Logkeeper.Streams.Ideal` | Build completed successfully (5 jobs). |
| `lake build` | Build completed successfully (12 jobs). |
| `python3 audit_axioms.py` | Lean axiom audit passed for 394 theorems in 10 modules |
| `python3 audit_axioms.py --selftest` | NX1 rejected by audit_axioms.py: Ideal boundary violation: Logkeeper.Ideal.NX1 → Logkeeper.Outside |
| `python3 Logkeeper/Streams/run_ideal_controls.py` | Cross-database replay rejected at Entry.apply_other |

`Streams.project_run` projects each database's exact ordered steps.
`Streams.independent` preserves a projection when replay contains no entry for
that database. `Streams.project_recovered` applies the projection to a shared
prefix. The run takes tagged abstract `Ideal.Step` effects as its input.
Linking the production `SegmentStore` decoder and synced replies to those
abstract effects remains open.
