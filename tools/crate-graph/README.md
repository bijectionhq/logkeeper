# Crate-graph and module-graph analysis

Origin: adapted from the Bijection crate-graph study (`crate-graph-study`, the method of its
`CRATE-GRAPH-STUDY.md`, 2026-11-25). Its `tools/` directory is a git repository; `deadmods.py` and
`deaditems.py` were taken from commit `da30099279b3` (2026-11-28) together with that checkout's
uncommitted changes as of 2026-12-04. The other scripts are not under version control there; they are dated
2026-11-25 to 2026-11-27. Copied 2026-12-04 and generalised for any Cargo workspace.

Everything here reads source text and `cargo metadata --no-deps`. Nothing is compiled.

## Run

```sh
tools/crate-graph/run.sh                     # HEAD of this checkout -> target/crate-graph/
tools/crate-graph/run.sh -r origin/main      # another revision (exported with git archive)
tools/crate-graph/run.sh -C ../other -r v1 /tmp/out
tools/crate-graph/run.sh --enforce endgame   # also exit 1 when an active endgame rule fails (the wave gate)
tools/crate-graph/run.sh --enforce endgame --wave 3   # score as if waves 1..3 were done
```

The script exports the revision's tree into `<out>/tree`, runs `cargo metadata --no-deps --offline` on it,
and writes one file per analysis into `<out>` (the default `target/crate-graph/` is ignored by git). The
scripts that run are always the ones beside `run.sh`, whatever revision is analysed. Python always runs as
`python3 -I`.

| Output | Script | What it says |
|---|---|---|
| `01-graph.txt`, `crates.json` | `graph.py` | Workspace members from `cargo metadata`, their LOC and their internal edges |
| `02-analyze.txt` | `analyze.py` | Depth, fan-in, fan-out and transitive closure per crate |
| `03-usage.txt`, `edges.json` | `usage.py` | References behind each internal edge; zero-reference and thin edges |
| `04-testonly.txt` | `testonly.py` | Normal edges used only from test code |
| `05-global.txt` | `global.py` | Critical path, depth-driving thin edges, dev cycles, redundant edges |
| `06-whatif.txt` | `whatif.py` | Depth and closure after deleting zero-reference and test-only edges |
| `07-crate-modules.txt` | `modules.py` | For each depended-on crate, which of its modules each consumer crate names |
| `08-longest-chain.txt` | `metrics/longest_chain.py` | Longest normal-dependency chain |
| `09-graph-metrics.json` | `metrics/graph_metrics.py` | Crate-graph metrics read from git blobs at the revision |
| `10-code-closure.json` | `metrics/code_closure.py` | Source bytes each crate reaches through normal dependencies |
| `11-god-objects.txt` | `metrics/god_objects.py` | Types by inherent methods, impl lines and impl files |
| `12-boundaries.txt` | `metrics/boundaries_check.py` | The crate layering in `rules/crates.json` |
| `13-modgraph.txt/.json` | `tools/modgraph.py` | Module graph with every member's `pub` surface as an API root: hubs, uses, cycles, `pub` surface, and the module rules in `rules/modules.json` |
| `14-modgraph-bins.txt/.json` | `tools/modgraph.py` | The same graph with only bin targets as production roots: modules the keeper binary never reaches |
| `15-deadmods.txt/.json` | `tools/deadmods.py` | Dead and test-only top-level modules, orphan files |
| `16-deaditems-api.txt` | `tools/deaditems.py` | Dead items when every `pub` item is API (so: dead private items) |
| `17-deaditems-bins.txt` | `tools/deaditems.py` | Items that no bin, test or harness reaches |
| `18-endgame.txt/.json` | `metrics/endgame.py` | The endgame scorecard for `rules/endgame.json`: each rule `pass`, `fail` or `pending` with its evidence, each target crate present or not, the waves, the module → target-crate map and the progress percentage. `run.sh` prints it at the end |

`rules/crates.json` and `rules/modules.json` are Logkeeper's policy, not part of the tools. Edit them as the
intended layering changes.

## Endgame gate

`rules/endgame.json` is the target crate graph of `docs/CRATE-GRAPH.md` ("Target (endgame)"): the 10 target
crates, the 5 waves, the module → crate map and rules R1–R8. A rule is **pending** while a crate it `requires`
is not a workspace member, or while its `wave` is not marked `"done"`. A pending rule is still measured (the
scorecard prints the result after "now:") but never gates. Rules with `"enforce": false` (R8c) are reported
and never gate. R7b may declare `namespaces` (pub modules directly under a crate root that are deliberate, each
with its reason) and R8c may declare `api` (items nothing in the workspace names that are still API, because
RTDB names them or by intent, each group with its reason). All 5 waves are done.

A wave agent, before pushing:

1. lands its crates and moves (a new crate turns on the rules that `require` it);
2. sets its wave's `status` to `"done"` in `rules/endgame.json` (this turns on rules gated on that wave);
3. runs `tools/crate-graph/run.sh --enforce endgame` on its commit (`-r <rev>` for another revision) and
   pushes only on exit 0;
4. updates the waves table and the scorecard in `docs/CRATE-GRAPH.md`.

`--wave <n>` scores as if waves 1..n were done, to see what a wave still has to fix before marking it done.
Without `--enforce`, the scorecard never changes the exit status.

## Tests

```sh
python3 -I tools/crate-graph/tools/test_deadmods.py    # prints PASS or FAIL
python3 -I tools/crate-graph/tools/test_deaditems.py
python3 -I tools/crate-graph/tools/test_endgame.py
```

The first two run the tools on `tools/deadmods_fixture/`; `test_endgame.py` builds a synthetic workspace and
modgraph run, and checks every endgame rule kind for pass, fail and pending, and the `--enforce` exit status. `run.sh` passes `--ignore-dir tools/crate-graph` so the
fixture is never read as Logkeeper code.

## What changed from the study

- No repository paths or crate names are built in. Crates come from `cargo metadata` (or, for the git-blob
  metrics, from the root manifest's `[workspace] members` at the revision), not from `crates/*` and
  `services/*` globs. The repository and revision are arguments.
- `global.py` starts the critical path at the deepest crate instead of a named one. `whatif.py` drops the
  study's hand-kept exception lists; pass `--keep a->b` instead. `graph_metrics.py` and `code_closure.py`
  report every crate instead of a fixed probe list.
- `god_objects.py` also counts inherent methods and impl lines, keys types by crate, and flags homonyms.
- `longest_chain.py` also reads `--no-deps` metadata, which has no resolve graph.
- `deadmods.py` and `deaditems.py` read every file under the workspace root instead of named top-level
  directories. A file counts as an outside user when its nearest `Cargo.toml` is not a workspace member
  (sibling workspaces such as `fuzz/` and `contract/replay/`). New flags: `--ignore-dir`, and `--proof-dir`
  for repositories whose `verification/` also holds runnable targets (Logkeeper's `verification/measure/`
  examples). Two lexer fixes: a string's line continuation no longer drops a line, and `use a::X as Y` is no
  longer read as one name `XasY` (that made `keyhome::segment` look dead).
- New: `tools/modgraph.py`. With 4 crates the crate graph has 5 edges; the structure is in the module graph.
  It resolves paths at every module depth (re-exports and globs followed) and reports hubs, per-module uses,
  cycles, the `pub` surface and what of it anything outside the crate names, liveness from bins / tests /
  fuzz harnesses, and rule violations with their sites. See its docstring. Its JSON also lists each module's
  item definitions (`defs`) and, per crate, the items named from outside that the crate root does not export
  (`named_outside_not_at_root`, and which top-level pub module exports each: `named_outside_in_namespace`)
  and the pub items nothing outside names (`pub_items_never_named_outside`), which the endgame rules R7 and R8c
  read.
- New: `metrics/endgame.py` and `rules/endgame.json`, in place of the study's `endgame_gap.py`: the target
  crate graph as rules that pass, fail or wait (pending) for the crates and waves they need.

## Not installed

- `metrics/endgame_gap.py`, `metrics/zone_map.py`, `metrics/boundaries_check_v1_pre_zones.py`: they read the
  Bijection zone map and endgame rule files. `rules/crates.json` with `boundaries_check.py` covers today's
  crate layering, and `metrics/endgame.py` with `rules/endgame.json` the target.
- `metrics/wide_structs.py`: not in the requested set.

At 4 crates, `analyze.py`, `global.py`, `whatif.py` and `longest_chain.py` print a few lines each (depth 2,
no zero-reference edge to delete). They still run, so a new crate or a new edge shows up at once.

## Limits

Everything reasons by name, not by type. A name used in two places keeps both alive; a method call through a
value names no module. So the tools can miss dead code, and a module whose values only flow through generic
code can look unused. Read "dead" as "nothing names it", then check the source.
