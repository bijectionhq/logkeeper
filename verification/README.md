# Logkeeper verification

The current design is in
[`docs/endgame/SPEC.md`](../docs/endgame/SPEC.md), with
[`docs/endgame/CONTRACT.md`](../docs/endgame/CONTRACT.md) and
[`docs/endgame/IMPLEMENTATION.md`](../docs/endgame/IMPLEMENTATION.md).
[`formal-inventory.md`](formal-inventory.md) lists the source bindings with their
status and premises.

Run every check from the repository root. CI runs them in the `proofs` job of
`.github/workflows/test.yml`.

| Check | Command |
| --- | --- |
| Segment-wire and WAL codecs | Rust tests cited in [TRACE.md](../docs/endgame/TRACE.md) |
| Verus production proofs | `python3 verification/verus/run.py --verus $VERUS log_rules` (coverage in the [formal inventory](formal-inventory.md)) |
| Lean §0 model and theorems | `(cd verification/lean && lake build)` |
| Lean axiom and import audit | `python3 verification/lean/audit_axioms.py` and `--selftest` |

## Tools and notes

- [`verus`](verus/README.md): production proofs and their controls.
- [`lean`](lean/README.md): the Lean package, the abstract IDEAL §0 model and its theorems.
- [`contract`](contract/README.md): where contract history replay lives now.
- [`simulation`](simulation/README.md): randomized keeper tests, seeded chaos and fault injection.
- [Measurements](../docs/endgame/MEASUREMENTS.md): current harness and recorded campaign results.
