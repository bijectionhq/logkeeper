# Verification debt

The owner deferred building, testing and proving to one final pass. Each commit landed without
verification appends its `Verify:` list here. Clear an entry once its checks have run.

## 2026-12-04: CM-6 amended, `guest_supervisor` stays a crate (owner)

Commit: `Keep guest_supervisor as its own crate (CM-6 amended)` (see the commit's `Verify:` trailer).

- `just stack lint llm-wiki` (rulings CM-6, the evidence page's owner-decisions section and open findings)
- `crate-graph check --only boundaries` ran on the change: endgame findings 20 to 16 (`guest_supervisor`
  zoned; `assembly`, `bijection-compile` and clause 16 edges admitted)
- No Rust changed; no `cargo` check, clippy or test needed. built: no

## 2026-12-04: CM-1 to CM-6 decided (owner)

Commit: `Record the owner's CM-1 to CM-6 decisions` (see the commit's `Verify:` trailer).

- `crate-graph check --only boundaries` on the commit: the endgame policy's `base` zone gains `rule`,
  `cadence`, `query_types`, `source_metadata` and `bounded_xml`
- `just stack lint llm-wiki` (rulings CM-1 to CM-6, the evidence page's new section and anchors)
- No Rust changed; no `cargo` check, clippy or test needed. built: no

## 2026-12-04: wire `world::usage` (RG-342 steps 1 to 3)

Commit: `Wire the storage census into Host's restore and maintenance (RG-342)`.

- `cargo check -p world --all-targets`; `cargo clippy -p world --all-targets`; `cargo test -p world --lib usage`
  (`the_census_measures_key_classes`, now over the production `census`)
- `cargo check -p host --all-targets`; `cargo check -p host --features testing`; `cargo clippy -p host --all-targets`
- `cargo test -p host --lib native::usage` (`a_census_is_a_storage_baseline`),
  `cargo test -p host --lib native::maintenance` (`the_census_runs_first_then_once_per_interval`),
  `cargo test -p host --lib native::world::restore::destination` (`the_census_after_a_restore_reads_the_committed_store`)
- `cargo check -p assembly` (caller of `replay_copy`; signature unchanged)
- Gate digests to re-pin (compile-dependent): `crates/host/src/native/activation/tenant_storage.rs` in
  `verification/gate/evidence/{lean/Bijection.System,lean/Bijection.System.PortBridge,lean/Bijection.System.Trace,link/admission,link/upstream,verus/admission}.md`;
  `crates/host/src/native/world/restore/logical.rs` in
  `verification/gate/evidence/{lean/Bijection.System,lean/Bijection.System.PortBridge,lean/Bijection.System.Trace,link/holds,verus/holds}.md`;
  `verification/native-route-census.md` rows for `restore/destination.rs` and `restore/logical.rs`
- `just stack lint llm-wiki` (hosting.md, crate-graph-fixes evidence). built: no

## 2026-12-04: specify RG-342 step 4 (byte deltas at commit and purge)

Commit: `Specify RG-342's byte deltas at commit and purge`. Documentation only.

- `just stack lint llm-wiki` (new evidence page `storage-telemetry-20261204.md`, its index row, and links from
  hosting.md and crate-graph-fixes). No code; no cargo check, clippy or test. built: no

## 2026-12-04: CM-7, Store blindness (owner: A + B, unbuilt)

Commits: `Admit Rule in Store's blindness clause (CM-7)` (`c4a26bf7792`, published `5c936a4cbf0`),
`Add the store_lowering crate and its zone between ports and ring (CM-7)` (`58f1e4c6ec0`), and the
move commits `79e3516e052` (Rank, Catalog, Tally, Presence, contract) and `ef73659f63d` (K1's core;
published `84cf78b63f3`). Each commit's `Verify:` trailer is authoritative.

- `cargo metadata --locked` (Cargo.lock edited by hand in every commit)
- `cargo check --all-targets --all-features`, `cargo clippy --all-targets` and `cargo test` for
  `bijection-store`, `store_lowering`, `world`, `kernel`, `host`, `memory`, `rtdb`, `cell`, `assembly`,
  `bijection-cell` (`services/cell-management`) and the `verification/dst` harness
