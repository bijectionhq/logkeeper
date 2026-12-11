# crate-graph

Crate- and module-graph analysis of a Cargo workspace at a git revision. It reads source text and
`cargo metadata --no-deps --offline`; it compiles nothing and reaches no network. It needs Python 3.12 or
later (standard library only), git, and cargo for the metadata call.

The tool is self-contained: it imports nothing from the repository it analyses. Each repository keeps its
own policy in one config file, by default `crate-graph.json` at the root of its checkout, and vendors this
repository at `tools/crate-graph/` (see [Adopting it](#adopting-it)).

## Run

The commands below run from the root of a repository that vendors the tool at `tools/crate-graph/`. From a
clone of this repository, run `python3 -I crate-graph <command> -C <path-to-workspace-checkout>` instead.

```sh
python3 -I tools/crate-graph/crate-graph run                  # HEAD -> target/crate-graph/<sha12>/
python3 -I tools/crate-graph/crate-graph run -r origin/main   # another revision
python3 -I tools/crate-graph/crate-graph check                # exit 1 when an enforced rule has a violation
python3 -I tools/crate-graph/crate-graph endgame              # only the endgame scorecard
python3 -I tools/crate-graph/crate-graph endgame --wave 3 --enforce   # score as if waves 1..3 were done; gate
python3 -I tools/crate-graph/crate-graph diff origin/main~20 origin/main   # what changed between revisions
python3 -I tools/crate-graph/crate-graph tool deadmods <metadata.json> --why crate::module   # one detector
```

Options: `-C REPO` (the checkout, default the current repository), `-r REV` (default `HEAD`), `-c CONFIG`
(default `<REPO>/crate-graph.json`), `-o OUT`, `--only a,b` (these analyses and what they need) and
`--keep-tree`. The revision is exported with `git archive` into `<out>/tree`, so uncommitted changes are never
measured; the tree is deleted after the run unless `--keep-tree`. The analysis code is always this checkout's,
whatever revision is analysed. `diff` runs the cheaper analyses (crates, edges, spine, closure, boundaries,
god_objects) unless `--only` says otherwise.

## Outputs

Every analysis writes `<name>.txt` (for reading) and `<name>.json`, which always holds
`{analysis, revision, summary, violations, details}`. A violation is `{rule, message, enforce}`. `report.json`
collects every summary and every violation and names the checkout it read; `metadata.json` is the `cargo metadata`
output. A run first removes a previous run's outputs from its output directory, so the directory holds one run.

| Analysis | What it says |
|---|---|
| `crates` | First-party members, their lines, depth, fan-in, fan-out, closure and dependents; graph totals |
| `edges` | References behind each edge between first-party crates (every target's files: lib, bins, build script, tests, benches, examples); zero-reference, thin and test-only normal edges, unreferenced dev and build edges, and feature-only edges (no reference, but they enable features of their target) |
| `spine` | Critical path from the deepest crate (or `start`), paths from `probes`, depth-driving thin edges, cycles through dev-dependencies, transitively redundant edges |
| `whatif` | Depth and closure if zero-reference edges were deleted and test-only ones made dev-dependencies |
| `hubs` | For each depended-on crate, which of its top-level names each consumer uses; `pub mod`s nobody names |
| `closure` | Source bytes each crate reaches through normal dependencies (read code reach, not crate count) |
| `boundaries` | Each configured boundary policy (below): direct manifest edges, declared closures, zones, source paths |
| `god_objects` | Types by inherent methods, impl lines and impl files; optional thresholds |
| `modgraph-<run>` | The module graph: hubs, uses, cycles, `pub` surface, liveness (with `referenced`: live only through reference roots), and the module rules |
| `deadmods-<run>` | Dead and test-only top-level modules, orphan files; modules and orphans only reference roots name |
| `deaditems-<run>` | Dead and test-only items; items only reference roots name |
| `endgame` | The target crate graph as a scorecard: rules pass, fail or wait (pending), targets, waves, progress |

## Config

One JSON object, `"format": 1`. Every section is optional. A value that names a file (a boundary policy,
module rules, the endgame, proof bindings) may be inline JSON or a path: `tree:<path>` is read from the analysed
revision (so a revision is checked against its own policy), any other path is relative to the config file.
Unknown keys are errors. `examples/logkeeper.json` is a complete example; `examples/README.md` points to
Bijection's config, which exercises every section.

- `workspace`: `manifest` (default `Cargo.toml`); `first_party`, the directories whose members are the
  graph's nodes (default: every member; vendored members outside it count like registry crates);
  `proof_dirs`, directories of proof sources that never supply production reach (the first is passed to the
  detectors); `ignore_dirs`, never read (put this tool's directory here: its fixtures are Rust files).
- `edges.thin_refs`, `spine.{start, probes, thin_refs, top}`, `whatif.{keep: ["a->b"], skip_from}`,
  `hubs.crates`.
- `boundaries`: a list of `{name, policy, enforce}`. A policy is `{format: 1, zones, production_source_deny,
  boundaries: [rule]}`; a rule has `id`, `from`, `to` (packages or `@zone`), `context`, `graphs` and at most one
  of `direct_allow` (`"to"` or `"from"`, with `dev_allow`) and `direct_deny` (manifest sections). A rule with
  neither forbids reaching `to` through declared normal and build edges. These are the semantics of
  Bijection's build check (`tools/stack/build/cargo/units.py` in the Bijection repository);
  `crate_graph/boundaries.py` states them.
- `god_objects`: `top`, and optional `max_methods`, `max_lines`, `max_impl_files`, `enforce`.
- `liveness`: `runs` (`[{name, api_roots}]`, where `api_roots` is `"members"` when the crates are libraries
  other repositories link, or a list; default one `bins` run with none), `skip_dirs` (vendored packages, not
  judged), `proof_bindings` (a source-binding inventory for the detectors' `--proof-bindings`),
  `reference_roots` (globs, relative to the checkout, of files whose mentions count as uses: a module's source
  path, a sibling file with its name, or a `crate::module` path keeps the module live, and `file.rs::item` or
  `crate::...::item` keeps an item live; for proof areas, gate digests and generator inputs. `!glob` excludes
  files, such as a table that lists every file, which deadmods flags because it would keep everything alive.
  What lives only through them is reported as `referenced`, never as dead), `top`, and
  `module_rules`: `[{id, why, from, to, except_from, except_to, items, include_tests, ignore_reexports,
  enforce}]`, where a pattern names a module and its descendants, `mod$` the module alone, `*` everything.
- `endgame`: `targets` (`[{crate, job, zone}]`), `waves` (`[{n, name, status}]`), `map` (`{module|bin|crate,
  to}`), `items`, `production`, `modgraph_run`, and `rules`. Rule kinds: `closure_excludes`, `closure_equals`,
  `no_deps`, `dev_only`, `defined_only_in`, `modrules`, `no_module_named`, `facade` (with
  `namespaces`, top-level pub modules declared deliberate), `max_depth` (with `over: "production"`),
  `module_cycles`, `unnamed_pub` (with `api`, pub items declared deliberate), `boundaries` (a named policy has no finding) and
  `members_within` (every first-party member is a target). A rule is pending while a crate in its `requires`
  is missing or its `wave` is not done; pending rules are measured but never gate. `crate_graph/endgame.py`
  documents each kind.

`enforce` defaults to true for boundary policies, module rules and endgame rules, and to false for
god-object thresholds. Only `check` and `endgame --enforce` turn violations into an exit status.

## Tests

```sh
python3 -I -m unittest discover -s tests -t .                                  # in this repository
python3 -I -m unittest discover -s tools/crate-graph/tests -t tools/crate-graph   # where it is vendored
```

The detector tests run on `tests/fixtures/deadmods/`; the endgame test checks every rule kind for pass, fail
and pending and the gate; `test_analyses.py` covers config loading, one rule or finding per analysis, and an
end-to-end run (which calls `cargo metadata` on a throwaway repository).

## Adopting it

1. Vendor this repository at `tools/crate-graph/` with a squashed subtree, pinned to a release tag:

   ```sh
   git subtree add --prefix=tools/crate-graph --squash https://github.com/bijectionhq/crate-graph.git v0.2.0
   ```

   and add `tools/crate-graph/VENDORED.md` naming the source, tag and commit, and saying that changes go
   upstream. Never edit the vendored copy; change this repository, tag a release and re-vendor:

   ```sh
   git subtree pull --prefix=tools/crate-graph --squash https://github.com/bijectionhq/crate-graph.git vX.Y.Z
   ```

2. Write `crate-graph.json` at the repository root, starting from `examples/logkeeper.json`. Put
   `tools/crate-graph` in `workspace.ignore_dirs` (the test fixtures are Rust files), and keep policies that
   should follow the code (a boundary policy, the endgame) in tracked files referenced as `tree:<path>`.
3. Run `python3 -I tools/crate-graph/crate-graph run` and read `target/crate-graph/<sha12>/`. Gate on
   `check` or `endgame --enforce` (with `--wave N` while waves are in progress) only once the report is clean
   enough to hold.

## Versioning

Releases are annotated tags `vMAJOR.MINOR.PATCH`, listed in `CHANGELOG.md`. A major version changes the
config format (`"format"`), removes or renames a config key, command or option, or changes the meaning of a
rule kind so that a passing config can start failing; a minor version adds analyses, rule kinds, keys or
options; a patch fixes a detector or report without changing the config contract. Detector fixes can still
change findings, so a consumer re-runs its report after any upgrade. Consumers pin a tag, never `main`.

## Origin

The method comes from a crate-graph study of the Bijection workspace (2026-11-25 to 2026-11-29). A copy
generalised for any workspace was made for Logkeeper on 2026-12-04 (`cargo metadata` discovery, the module
graph, the endgame scorecard); this tool merges both. It lived at `tools/crate-graph/` in the Bijection
repository until it moved here, with its history, on 2026-12-04. It drops the study's hard-coded paths and
crate lists, its zone map of the pre-wave crate graph and its one-off gap script (the `boundaries` endgame
rule replaces it), and reads every revision through `git archive` and `cargo metadata` instead of parsing
manifests from git blobs.


## Limits

Everything reasons by name, not by type. A name used in two places keeps both alive; a method call through a
value names no module. So the tools can miss dead code, and a module whose values only flow through generic
code can look unused: read "dead" as "nothing names it", then check the source. `resolved` boundary rules are
checked on the declared graph, which can only over-report. Test code is found by target kind, file name and
`#[cfg(test)]`. Paths in string-valued derive attributes (`#[serde(with = "m")]`, `serialize_with`,
`deserialize_with`, `default`) are read as code; other strings, comments and doc links name nothing. Code
named only outside Rust (proofs, digests, generators) needs `liveness.reference_roots`.
