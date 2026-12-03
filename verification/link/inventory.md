# Verus and Lean correspondence inventory

The harness rows cover every function in `verification/verus/*/laws.rs` and
`proof.rs` except each entry point `main`. The additional rows name imported
predicates and selected dependency helpers. The `areas/<area>/specs.json`
manifests resolve qualified Lean names for the mechanically linked definitions.
Short Lean names below refer to the module named in each Verus area's README.
New coverage rows can live in `areas/<area>/inventory.md`.

- **Equivalence** is checked by Lean against a definition generated from the named Rust source.
- **Predicate link** identifies the checked predicate or projection used by the
  law. The law's executable proof remains with Verus. Remaining aspects of the
  correspondence are described in the row or in the area README.
- **Open** identifies the untranslated construct or the missing projection.
- **Local** or **Translated helper** identifies a function with no independent Lean counterpart claimed.

| Rust source | Symbol | Lean counterpart | Coverage |
| --- | --- | --- | --- |

### Stream journal

| Rust source | Declaration | Lean counterpart | Coverage |
|---|---|---|---|

## Stream WAL

| Source | Declaration | Reference | Status |
| --- | --- | --- | --- |
