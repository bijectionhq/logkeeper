# Vendored: bijectionhq/crate-graph

This directory is a squashed `git subtree` of
[bijectionhq/crate-graph](https://github.com/bijectionhq/crate-graph).

| | |
|---|---|
| Source | `https://github.com/bijectionhq/crate-graph.git` |
| Tag | `v0.2.0` |
| Commit | `b510bded24fdf5deb8ae18f5dcfd0dcdb22cc46f` |

Do not edit files here, except this note. Change the tool upstream, tag a release, then re-vendor from the
root of the Logkeeper checkout (with a clean worktree) and update the tag and commit above in the same
change:

```sh
git subtree pull --prefix=tools/crate-graph --squash https://github.com/bijectionhq/crate-graph.git vX.Y.Z
```

Logkeeper's own policy stays outside this directory: `crate-graph.json` at the repository root, and the
boundary policy, module rules and endgame it reads from the analysed revision under `crate-graph/rules/`.
The gate is `python3 -I tools/crate-graph/crate-graph endgame --enforce` (and `check` for every enforced
rule); see `docs/CRATE-GRAPH.md`.
