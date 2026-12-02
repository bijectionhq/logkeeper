# Logkeeper production proofs

Use Verus `0.2026.11.20.9da409b`, Rust `1.100.0` and Z3 `4.16.0`.
On the co-design machine, the shared launcher selects the pinned Rust
toolchain and Z3. Run from the Logkeeper checkout root.

```sh
tools=/Users/sachaichbiah/code/codesign-agents/tools
python3 verification/verus/run.py --verus "$tools/verus" stream_keeper
```

Omit the area name to run every area, or pass several area names to run them
in sequence. With a standalone Verus installation, pass its executable
with `--verus` and set `VERUS_Z3_PATH` to the pinned Z3 executable.
The runner saves each command, stdout and stderr, the area manifest and
SHA-256 hashes of the baseline inputs under `verification/verus/.results/`.
Use `--evidence PATH` to choose a fresh output directory.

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
Each control edits at least one shipped file under `src/`, `history/src/` or
`contract/src/`. An expected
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

- [Stream chain](stream_chain/README.md)
- [Stream keeper](stream_keeper/README.md)
- [Stream proposer](stream_proposer/area.json)
- [Stream WAL](stream_wal/README.md)
- [Stream WAL replay](stream_wal_replay/README.md)
- [Append wire decoding](stream_append_wire/README.md)
- [Stream writer](stream_writer/README.md)
- [Stream append batches](stream_append_batch/README.md)
