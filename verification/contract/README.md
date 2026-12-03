# Contract history replay

The rev-3 contract oracle that lived here (the Lean `Logkeeper.Contract` checker, its
`run_contract_histories.py` driver, `OutcomeClassify.lean`, the version 1 JSONL golden
histories and their single-row controls) modelled epochs, tenures and holders. It was deleted
on 2026-12-04 with the rev-3 Lean package and remains in the git history before that date.

Current tools:

- **History replay:** the `contract-check` crate in [`contract/replay`](../../contract/replay)
  checks a JSONL export of an r4 log history from stdin
  (`docs/endgame/CONTRACT.md`).
- **Guarantees:** the abstract IDEAL §0 model in [`verification/lean`](../lean/README.md)
  proves T1, T2, drop safety and P1; see [`formal-inventory.md`](../formal-inventory.md).
