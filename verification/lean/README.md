# Logkeeper Lean package

The package states Logkeeper's top-level guarantees over an abstract model of the IDEAL §0
design (one key per segment, one checkpoint, one reader rule), with the authority rules of
`docs/endgame/SPEC-r4-authority.md` §2 to §4 and §7. The theorems and their premises are
listed in [`../formal-inventory.md`](../formal-inventory.md#lean-abstract-0-model).

| Module | Contents |
| --- | --- |
| `Logkeeper.Ideal.Quorum` | Quorums over any member list (`n < 2·|Q|`), quorum intersection |
| `Logkeeper.Ideal.Chain` | The hash chain, the premise `ChainInjective` (H-inj), agreement and extension lemmas |
| `Logkeeper.Ideal.System` | The state (with the `K_S` key home over an abstract data-key type), the steps (genesis, write, accept, beacon, commit, fence, repair, restart, empty restart, seal (the terminal seal `Next.done expectedEnd` included), wake, adopt, declared loss, drop, fresh-read steps; `createKey`, `casFail`, `dropOrphan`, `dropKey`), checkpoints and `Checkpoint.Verified` |
| `Logkeeper.Ideal.Invariant` | The inductive invariant and its preservation by every step |
| `Logkeeper.Ideal.Theorems` | T1(a), T1(b), T1(c), T2(i), T2(iii), drop safety, P1, repair, declared loss and its RPO, empty restarts |
| `Logkeeper.Ideal.Keys` | The `K_S` lifecycle (IDEAL §0.1): its invariant `KInv`; `K_S` created before the head CAS, never deleted by a lost or ambiguous CAS, pairwise distinct data keys, orphan keys decrypt nothing, Drop erases |
| `Logkeeper.Ideal.Term` | TERM-v1: `EndCause` (`Moved`, `Lost`, `Terminal`); a terminal seal needs a quorum fence and `expected_end = E`; `End` is absorbing (wake refused); reads at the final cut stay available until Drop |
| `Logkeeper.Ideal.Roots` | Root bases (`Empty`, `Checkpoint`, `Fork`, `Reroot`, `Lost`): fork, re-root (cold restore) and adopt continuity |
| `Logkeeper.Ideal.Example` | A concrete reachable run (non-vacuity witness) |

The model is abstract: it is not linked to the shipped Rust code. The rev-3 models
(`Kernel`, `Legacy`, `Contract`, `Takeover`, `Streams`, `StreamWAL`, `StreamTrace`,
`Liveness`, `Time`) and their drivers were deleted; they remain in the git history.

Run `lake build` from this directory, then `python3 audit_axioms.py` (and
`python3 audit_axioms.py --selftest`). The audit rejects `sorry`, `admit` and `axiom` in the
sources, checks that every theorem depends only on `propext`, `Classical.choice` and
`Quot.sound`, and checks that `Logkeeper.Ideal` imports nothing else from the package.
