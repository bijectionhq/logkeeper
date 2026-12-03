# Logkeeper verification

Logkeeper as built is [`docs/endgame/SPEC.md`](../docs/endgame/SPEC.md) (revision 3),
[`docs/endgame/CONTRACT.md`](../docs/endgame/CONTRACT.md) and
[`docs/endgame/IMPLEMENTATION.md`](../docs/endgame/IMPLEMENTATION.md).
[`target-journal.md`](target-journal.md) and [`writer-driven-endgame.md`](writer-driven-endgame.md)
are the design records of the writer-driven journal that the endgame cutover replaced.
[`formal-inventory.md`](formal-inventory.md) lists what was machine-checked before it.

**Status.** The cutover's compile pass has only begun (a workspace `cargo check` at
`a90d002`), and none of the checks below has been run against the cutover code. Several still target deleted names (`Reconfigure`, the repairer identity
class, `Guard`), and the Lean, TLA+ and differential models are not yet restated for the
segment chain, claim and release, and the steward (IMPLEMENTATION §8.2). Restating them is
part of the compile pass.

Run every check from the repository root. CI runs them in the `proofs` job of
`.github/workflows/test.yml`.

| Check | Command |
| --- | --- |
| Wire tables against the kernel wire (`src/stream/kwire`) | `python3 verification/check_journal_wire.py` |
| Verus production proofs | `python3 verification/verus/run.py --verus $VERUS stream_frame` (`log_rules` is unverified: [`formal-inventory.md`](formal-inventory.md)) |
| Verus to Lean correspondence | `python3 verification/link/run.py` |
| Lean package, TLA+ scenarios and their controls | `python3 verification/119-stream-journal/run.py` |
| Keeper effects replayed in Lean | `python3 verification/lean/run_stream_traces.py --seeds 500` |
| Stream I/O controls | `python3 verification/lean/run_stream_io_controls.py` |

## Studies

| Study | Question | Evidence |
| --- | --- | --- |
| [29 · Read index](29-read-index/report.md) | Can a quorum observation supply a fresh exact read cut without a command per read? | [TLC and Lean](29-read-index/ReadIndexProof.lean) |
| [117 · Shared WAL](117-shared-wal/README.md) | Can one write-ahead log serve independent streams with one sync? | [Expected results](117-shared-wal/EXPECTED.md) |
| [118 · Holds against grace](118-holds-vs-grace/README.md) | What must the consumer protect exactly, and what can reachability with a grace period cover? | [Expected results](118-holds-vs-grace/expected-results.txt) |
| [119 · Stream journal](119-stream-journal/README.md) | What can a keeper acknowledgement make visible, and does the chained authority fork? | [Expected results](119-stream-journal/EXPECTED.md) |

Earlier studies of the ordered journal and the consensus keeper were removed with that code;
they remain in the git history before the commit that deleted them.

## Tools and notes

- [`verus`](verus/README.md): production proofs and their controls.
- [`lean`](lean/README.md): the Lean package, with [asynchronous model notes](lean/stream-async.md).
- [`link`](link/README.md): mechanical Verus to Lean correspondence.
- [`simulation`](simulation/README.md): the seeded simulation and its controls.
- [`measure`](measure/RESULTS.md): benchmark harness and results.

## Known gap

`verification/simulation/controls.py` is not in CI: 9 of its 43 controls name mutation sites
that the writer-driven keeper and writer no longer contain, and the runner stops at the first.
Each needs a new site and a rerun of its named test.
`verification/verus/stream_keeper/runtime-controls.py` has the same problem: its
`single-survivor` and `sync-activates-learner` controls, and others, mutate or test the deleted
sweep and `Replace` paths, so it is not in CI either.
