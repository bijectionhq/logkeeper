# W1-kernel SPEC revision 3 verification

- Commit: `c79e2ff8619d7663a71b1ec5d0126d3cea800f92`
- Observed `origin/main`: `c79e2ff8619d7663a71b1ec5d0126d3cea800f92` (verified ancestor)
- Worktree changes: none
- Host: `sachas-mini`
- Result: **pass** (rev 3 Lean, controls, axiom audit, and endgame Cargo workspace suite; retired legacy Verus/D.4 link checks from `gates.py` are not part of the rev 3 scope)
- Logs: `verification/wave/.results/W1/c79e2ff8619d7663a71b1ec5d0126d3cea800f92/W1-kernel-rev3/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 142.09 s | pass (126 passed, 0 failed, 0 ignored) | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 44.20 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 15.52 s | pass (7,748 theorems in 88 modules) | `03.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Kernel` | 0 | 0.22 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/Logkeeper/Kernel/run_kernel_controls.py` | 0 | 363.30 s | pass (28/28 controls rejected) | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/Logkeeper/Kernel/run_rev3_controls.py` | 0 | 24.41 s | pass (12/12 rev 3 controls rejected) | `06.log` |
| `git grep -nE 'Fin 3' -- verification/lean/Logkeeper/Kernel` | 1 | 0.03 s | pass (0 matches) | `07.log` |

## Scope covered at `c79e2ff8`

- `Logkeeper.Kernel.Rev3.Entry` & `Logkeeper.Kernel.Rev3.Keeper`: SPEC rev 3 types (`Scope`, `StreamConfig`, `ForkBasis`, `Durability`, `Role`, `Caller`, `Ballot` with `node`, `Prev` with `maskingBase`, `Genesis`, `LinkKind::{seal_, release, config, extend, end_}`), authority `PrefixState`, atomic `Promise` admission (`admitsClaim`, `floorAdmits`, `fenceAdmits`, `quietAdmits` with `releasedFor` or `q_W`), `Q_cell` enforcement on `Join`, Custody confinement, irrevocable `Release`, and keeper-local `Maintenance` (`ForgetLeaves`, `ForgetSegment`, `RaiseCreateFloor`).
- `Logkeeper.Kernel.Rev3.System` & `Logkeeper.Kernel.Rev3.VirtualLog`: single-segment P1/L1 (`one_history_of_inv`), T1 sole write authority (`sole_authority_of_inv`), T9 accepted-release soundness (`accepted_release_closes_view_t9`, `claim_closes_prior_view_t9`, resolving `IMPLEMENTATION.md §8.2 item 2`), CONTRACT §5a quorum `last_masking` soundness (`quorum_last_masking_sound`), and cross-segment virtual log chain safety (`unique_committed_extend`, `virtual_log_preserves_invariants`, `custody_chain_preserves_scopes`, `mover_confined_to_epoch_floor`, `extendHop_preserves_lastMasking`).
- `Logkeeper.Kernel.Rev3.ReadBridge`: restates `38324253` against `writer/session.rs` (`52787798`), `proposer/read.rs`, and `contract/src/spec/observation.rs` with four kernel-reduced counterexamples to the current runtime Reader and the proved two-tier admission rule `publishRev3Read` (`rev3_read_admitted`, T3) plus T5 forget-archive coverage (`t5_forget_leaves_covered_by_archive`, `t5_forget_segment_covered_by_archive`).
- `W1-kernel.md` remains untouched as the last passing pre-cutover registered gate (`87e61316`). Historical post-cutover failed attempts on the legacy registered gate remain recorded in `W1-kernel-92a2ae2f.md`, `W1-kernel-dfa16dc4.md`, and `W1-kernel-38324253.md`.
