# Logkeeper production proofs

Use Verus `0.2026.11.22.1ce6a59`, Rust `1.100.0` and Z3 `4.16.0`.
On the co-design machine, the shared launcher selects the pinned Rust
toolchain and Z3. Run from the Logkeeper checkout root.

```sh
tools=/Users/sachaichbiah/code/codesign-agents/tools
python3 verification/verus/run.py --verus "$tools/verus" stream_frame
```

Omit the area name to run every area, or pass several area names to run them
in sequence. With a standalone Verus installation, pass its executable
with `--verus` and set `VERUS_Z3_PATH` to the pinned Z3 executable.
The runner saves each command, stdout and stderr, the area manifest and
SHA-256 hashes of the baseline inputs under `verification/verus/.results/`.
Use `--evidence PATH` to choose a fresh output directory.

## Static binding check

`check_bindings.py` fails in under a second, without Verus or cargo, when a
rename or move breaks a proof binding:

- a file that `proof.rs` binds through `mod`, `#[path]` or `include!` is missing;
- `--verify-module` or a `use super::<module>` in the harness names an
  undeclared module, or an imported item is not defined exactly once;
- a control edit targets a missing or non-harness file, or its `find` text does
  not occur exactly once (edits apply in order, as in the runner);
- an expected diagnostic's `function` is not defined exactly once in its file;
- a link registry (`verification/link`: `specs.json`, `controls.json`,
  `inventory.md`) names a missing file, function or type, or a control's
  `find` text does not occur exactly once.

```sh
python3 -I verification/verus/check_bindings.py       # or: run.py --static
python3 -I verification/verus/test_check_bindings.py  # its self-tests
```

`run.py` runs it before any Verus case. The versioned pre-push hook
`.githooks/pre-push` runs it with its self-tests and
`python3 -I tools/crate-graph/crate-graph endgame --enforce` (about 10 seconds in all).
Enable the hook once per clone:

```sh
git config core.hooksPath .githooks
```

## Area layout

- `proof.rs` includes shipped Rust as the `production` module through relative
  `#[path = "..."]` attributes. Use those attributes for dependencies outside
  the area so the runner can copy them into each case.
- `laws.rs` checks the production code against named reference definitions.
  Record the Lean names, the mapping of inputs and outputs, and the scope
  of the proof in the area's README.
- `area.json` supplies Verus `flags`, the baseline `min_verified_functions`
  and named `controls`. Use `--no-external-by-default` and select
  `--verify-module production` and `--verify-module laws`. Keep the functions
  under proof and their laws free of unchecked bodies, assumptions and proof stubs.

Each control declares a defect, an ordered list of `mutate` edits, expected
diagnostics in `expect`, and its own `min_verified_functions`. An edit has
a repository-relative `file`, a unique `find` string and a `replace` string.
Each control edits at least one shipped file under `src/`, `history/src/`,
`contract/src/`, `law/src/` or `proto/src/`. An expected
diagnostic names the repository-relative `file`, the Rust `function` and Verus
diagnostic `category`, such as `postcondition not satisfied`.
The runner makes a fresh copy for the baseline and for each control. Success
requires the baseline to verify and each control to produce exactly its
declared proof failures while meeting its verification count.

Run the [mechanical Lean correspondence checker](../link/README.md) alongside
the Verus runner. It regenerates Lean predicates from the live Rust spec
functions, checks the named equivalences, and runs controls on both sides.

```sh
python3 verification/link/run.py
```

The area READMEs describe the checked production functions and Lean mappings.

Areas: [`stream_frame`](stream_frame/README.md) (the keeper wire's
frames, over the `logkeeper-proto` crate's own source, `proto/src/kwire/`) and [`log_rules`](log_rules/README.md) (over the `logkeeper-law`
crate's own source, `law/src/`: the IDEAL §0 segment
keeper and writer laws K1 to K7, Q, W1 and W2, and the contract's
checkpoint, drop, roll, masking-binding, writer-scope and witness-inlier
rules; verified, 92 functions, 50 controls). The areas of the rev-3 keeper kernel, proposer, writer, WAL,
repairers, signed time and the rev-3 contract model were deleted with that
code in phase 2; `history_encoding`, `history_merkle`, `history_rules` and
`kernel_authority` went with the rev-3 attest library when the r4 history
proofs (`history/src/proof.rs`) replaced it. The r4 proof verifier has no
Verus area yet.
