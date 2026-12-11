# Changelog

Versions follow the policy in README.md (Versioning). Each release is an annotated tag `vX.Y.Z`.

## v0.2.1 (2026-12-11)

- Refresh the example for the current Logkeeper crate graph and API. The example
  no longer names retired environment discovery, history or hint-store items.

## v0.2.0 (2026-12-04)

Adds two rule options from Logkeeper's copy of the tool (its wave 5), so Logkeeper can vendor this
repository without losing rule semantics. A v0.1.0 config means the same under v0.2.0.

- `facade` takes `namespaces` (`{lib: {module: why}}`): an item named outside its crate passes when a pub
  module directly under the root that the rule declares exports it (two codecs whose functions share names).
  modgraph's surface gains `named_outside_in_namespace` (item -> the top-level pub module that exports it).
- `unnamed_pub` takes `api` (`{crate: [{items, why}]}`): pub items nothing in the workspace names but that a
  consumer outside it does, or that are deliberate API, each group with its reason; they are counted apart
  and the evidence lists what is left. modgraph's surface gains `pub_items_never_named_outside`.
- Since v0.1.0 (detector fixes, which can change findings): edges read every target's files and gate only
  what `cfg(test)` gates, and report feature-only edges apart from unreferenced ones; renamed dependencies
  named through a leading `::` count; serde helper paths inside string attributes count; deadmods counts root
  re-exports and resolves local modules first; `liveness.reference_roots` (files whose path mentions count as
  uses, reported as `referenced`; a `!glob` excludes files, and a blanket reference file is flagged);
  modgraph drops `pub(in path)` and unused glob imports as edges; every output is keyed by the analysed
  checkout only.
- `examples/logkeeper.json` is Logkeeper's policy after its wave 5.

## v0.1.0 (2026-12-04)

First release as its own repository. The code is the tool as it stood at `tools/crate-graph/` in the
Bijection repository (commit `98518212b59`), with its history.

- One entry point, `crate-graph run|check|endgame|diff|tool`, configured by one `crate-graph.json`
  (`"format": 1`).
- Analyses: `crates`, `edges`, `spine`, `whatif`, `hubs`, `closure`, `boundaries`, `god_objects`,
  `modgraph-<run>`, `deadmods-<run>`, `deaditems-<run>` and the `endgame` scorecard.
- Endgame rule kinds: `closure_excludes`, `closure_equals`, `no_deps`, `dev_only`, `defined_only_in`,
  `modrules`, `no_module_named`, `facade`, `max_depth`, `module_cycles`, `unnamed_pub`, `boundaries`,
  `members_within`.
- Standalone packaging: README (CLI, config, adoption, versioning), `.gitignore`, `examples/README.md`, and a
  manual-dispatch test workflow. No license file.
