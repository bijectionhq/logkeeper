# Logkeeper verification

The current design is in
[`docs/endgame/SPEC.md`](../docs/endgame/SPEC.md), with
[`docs/endgame/CONTRACT.md`](../docs/endgame/CONTRACT.md) and
[`docs/endgame/IMPLEMENTATION.md`](../docs/endgame/IMPLEMENTATION.md).
[`formal-inventory.md`](formal-inventory.md) lists what is machine-checked today, with its
status and premises.

Run every check from the repository root. CI runs them in the `proofs` job of
`.github/workflows/test.yml`.

| Check | Command |
| --- | --- |
| Frame, segment-wire and WAL codecs | Rust tests cited in [TRACE.md](../docs/endgame/TRACE.md) |
| Verus production proofs | `python3 verification/verus/run.py --verus $VERUS stream_frame` and `python3 verification/verus/run.py --verus $VERUS log_rules` (coverage in the [formal inventory](formal-inventory.md)) |
| Lean §0 model and theorems | `(cd verification/lean && lake build)` |
| Lean axiom and import audit | `python3 verification/lean/audit_axioms.py` and `--selftest` |

## Studies

| Study | Question | Evidence |
| --- | --- | --- |
| [29 · Read index](29-read-index/report.md) | Can a quorum observation supply a fresh exact read cut without a command per read? | [TLC and Lean](29-read-index/ReadIndexProof.lean) |
| [117 · Shared WAL](117-shared-wal/README.md) | Can one write-ahead log serve independent streams with one sync? | [Expected results](117-shared-wal/EXPECTED.md) |
| [118 · Holds against grace](118-holds-vs-grace/README.md) | What must the consumer protect exactly, and what can reachability with a grace period cover? | [Expected results](118-holds-vs-grace/expected-results.txt) |

Earlier studies of the ordered journal and the consensus keeper were removed with that code;
they remain in the git history before the commit that deleted them.

## Tools and notes

- [`verus`](verus/README.md): production proofs and their controls.
- [`lean`](lean/README.md): the Lean package, the abstract IDEAL §0 model and its theorems.
- [`contract`](contract/README.md): where contract history replay lives now.
- [`simulation`](simulation/README.md): randomized keeper tests, seeded chaos and fault injection.
- [Measurements](../docs/endgame/MEASUREMENTS.md): current harness and recorded campaign results.
