# Example configs

- `logkeeper.json`: Logkeeper's policy in one file, with inline boundary policies, module rules and an
  endgame. Copy it to `crate-graph.json` at the root of a checkout and adapt it.
- Bijection: its config is `crate-graph.json` at the root of the Bijection repository
  (`bijectionhq/bijection`). It is not copied here because it reads its boundary policy from the analysed
  revision (`tree:tools/stack/build/cargo/boundaries.json`) and only makes sense inside that repository. It
  shows `first_party`, `proof_dirs`, `liveness.proof_bindings`, god-object thresholds and an endgame with
  zones, waves and two boundary policies.
