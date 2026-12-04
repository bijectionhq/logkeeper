# Verification debt

The owner deferred building, testing and proving to one final pass (2026-12-04). Until that pass, a commit
may land with only the static gates run:

- `python3 verification/verus/run.py --static` (bindings resolve; runs neither Verus nor Lean);
- `python3 -I tools/crate-graph/crate-graph endgame --enforce` (runs `cargo metadata` only, compiles nothing;
  before the switch to the vendored tool, `tools/crate-graph/run.sh --enforce endgame`).

From wave 5's third commit on, the owner's rule is firm: no build at all, not even `cargo check`, until the
final pass. Each commit's message ends with a `Verify:` trailer naming what the final pass must run for it;
this table collects them. A row leaves the table only when the final pass has run its checks and they
passed.

| SHA | Change | Checks run | Checks owed |
|---|---|---|---|
| `d7c84aeb` | refactor(stream): node certificate identity below kwire and transport | none recorded in the commit; the full gates of waves 1–4 ran over this code | nothing |
| `ec241d43` | docs(crate-graph): boundary fixes 1, 3 and 4 done, new metrics | crate-graph docs, rules and tests | nothing |
| `c8f23f46` | docs(crate-graph): the endgame crate graph as a measured target | crate-graph docs, rules and tests | nothing |
| `93d82c50` | wave 1: test code into a dev-only `logkeeper-testkit` | the wave's full gate | nothing |
| `ef926d02` | docs: record wave 1's commit | docs only | nothing |
| `5c028ee5` | wave 2: the safety rules into `logkeeper-law` | the wave's full gate | nothing |
| `c8afcf57` | docs: record wave 2's commit | docs only | nothing |
| `17f5c757` | wave 3: `logkeeper-proto` and `logkeeper-net` | the wave's full gate | nothing |
| `44fcd5f8` | docs: record wave 3's commit | docs only | nothing |
| `db2ded0e` | Verus static binding check and a versioned pre-push hook | the wave's full gate | nothing |
| `475ea5c1` | wave 4: `logkeeper-keeper` and `logkeeper-server` | full gate on the code; reduced gate on the commit | nothing |
| `503612ef` | docs: record wave 4's commit | docs only | nothing |
| `fa3e7915` | wave 5: contract `next::log` split into private modules behind a root facade | `cargo check --workspace --all-targets --all-features`; `run.py --static`; `run.sh --enforce endgame` | `cargo test -p logkeeper-contract --all-features`; `cargo test --workspace --all-features`; `cargo doc -p logkeeper-contract --no-deps` (intra-doc links in the new modules) |
| `f2ad34dc` | wave 5: client `stream::log` flattened into the root; RTDB shims removed | `cargo check --workspace --all-targets --all-features` (the `log-measure` example included); `cargo check -p logkeeper`; `run.py --static`; `run.sh --enforce endgame` | `cargo test -p logkeeper --all-features`; `cargo test --workspace --all-features`; `cargo fuzz build` (`fuzz/` is outside the workspace) |
| `0b4db883` | wave 5: net facade; `Transport` leaves `kwire` | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo check -p logkeeper-net --no-default-features`; `cargo test -p logkeeper-net -p logkeeper-server -p logkeeper --all-features` |
| `859266e5` | wave 5: crate-graph R7b namespaces and R8c declared API | `run.py --static`; `run.sh --enforce endgame` (runs the new code on the real tree). Built: no | `python3 -I tools/crate-graph/tools/test_endgame.py` and the other `tools/crate-graph` tests |
| `d993ef68` | wave 5: proto facade with `wire` and `kwire` namespaces; hint re-exports removed | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper-proto -p logkeeper-net -p logkeeper-server --all-features`; `cargo fuzz build segment_wire` |
| `c0dbc8e8` | wave 5: keeper, server, history, law and test kit facades | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test --workspace --all-features`; `cargo build --manifest-path contract/replay/Cargo.toml`; `cargo fuzz build`; `python3 verification/verus/run.py` (full Verus: law's modules are private now) |
| `8ee42e2d` | wave 5: keyhome cycle broken, metrics at the root, R5b exemption | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p keyhome --all-features` |
| `1863d6e8` | wave 5: marked done; R7a, R7b, R8b gate; R8c's declared API; last facade trims | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features` (no new dead-code warnings in `logkeeper` or `logkeeper-contract`); `cargo test -p logkeeper -p logkeeper-contract --all-features`; `python3 -I tools/crate-graph/tools/test_endgame.py` |
| docs(crate-graph): wave 5's record and RTDB's path map (the commit that adds this file) | `docs/CRATE-GRAPH.md` §10.5–10.9, TRACE, IMPLEMENTATION, CONTRACT, READMEs, verification docs; doc comments in `.rs` files | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features` (comment-only changes in `.rs` files) |
| style: plain comments on crate-private imports (the commit after the docs commit) | comments and one merged `use` in `keeper/src/core.rs`, `history/src/proof.rs` | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check -p logkeeper-keeper -p logkeeper-history --all-targets --all-features` |
| crate-graph: Logkeeper's policy in `crate-graph.json` and `crate-graph/rules/` (the first commit of the switch to the vendored tool) | `crate-graph.json`; the rules moved from `tools/crate-graph/rules/`; zones for every member; three testkit dev edges allowed | `run.sh --enforce endgame` (15/15, as before); upstream `crate-graph check` and `endgame --enforce` on this commit. Built: no | nothing (no Rust change); at the final pass, `python3 -I tools/crate-graph/crate-graph check` |
| crate-graph: remove Logkeeper's own copy of the tool (the commit after the policy commit) | `tools/crate-graph/` deleted, to be replaced by the vendored `bijectionhq/crate-graph` | none (an intermediate commit: no tool at `tools/crate-graph` until the next one). Built: no | at the final pass, `python3 -I tools/crate-graph/crate-graph check` on the tip |
| crate-graph: vendor `bijectionhq/crate-graph` v0.2.0 (the subtree's squash and merge commits, after the removal) | `tools/crate-graph/` is the upstream tool at v0.2.0, unchanged | the vendored tests (`python3 -I -m unittest discover -s tools/crate-graph/tests -t tools/crate-graph`, 30 tests). Built: no | nothing beyond the final pass's `python3 -I tools/crate-graph/crate-graph check` |
| crate-graph: `tools/crate-graph/VENDORED.md` (the commit after the vendoring merge) | the source, tag and commit, and how to re-vendor | `crate-graph endgame --enforce` (15 of 15 pass, 10 of 10 crates, 100%) and `crate-graph check` (0 enforced violations). Built: no | nothing beyond the final pass's `python3 -I tools/crate-graph/crate-graph check` |
| crate-graph: every caller runs the vendored tool (the commit after `VENDORED.md`) | `.githooks/pre-push`, `docs/CRATE-GRAPH.md` (the tool note, §10 and §10.7 "How a wave gates", §10.8), `verification/verus/README.md`, `docs/endgame/API-v1.md`'s `Verify:` lines, this file's header | `sh .githooks/pre-push` (bindings and `crate-graph endgame --enforce`, exit 0). Built: no | nothing beyond the final pass's `python3 -I tools/crate-graph/crate-graph check` |
| `aad7cf78` | lean: the `K_S` lifecycle in `Sys` and `Step` (key type `X`, `createKey`, `casFail`, `dropOrphan`, `dropKey`; `wake`, seal to `Hot` and `drop` gain key premises) | none. Built: no | the Lean final pass below |
| `3496242b` | lean: `Logkeeper.Ideal.Keys`, the `K_S` theorems; TRACE §0.1 names them | none. Built: no | the Lean final pass below |
| `883f14e5` | lean: `Logkeeper.Ideal.Term`, TERM-v1; `Next.done expectedEnd` | none. Built: no | the Lean final pass below |
| API-v1 c1 (law: the seal table) | `law/src/head.rs`: `transition` and the seal shapes; its unit tests; PROOF-TASKS `API1-c1-transition-total` | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo test -p logkeeper-law`; `cargo clippy -p logkeeper-law --all-targets`; the Verus proof (Codex lane, PROOF-TASKS `API1-c1-transition-total`) |
| API-v1 c2 (TERM-v1 head shape; seal through `law::transition`) | contract `EndCause`, `Ending`, `Next::{Park, Reroot, End}`, `HEAD_TAG` v14, `MAX_TERMINAL_MEMO`, `NO_ROOT`, shapes, `settled_by`, `from_law`; `Log::seal`, `MemoryLog::seal`; every test site; new conformance, contract and client tests | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper-contract -p logkeeper-testkit -p logkeeper-history --all-features`; `cargo test -p logkeeper --all-features --test log --test chaos_log`; `cargo build --example log-measure` (or whatever the `log_measure.rs` example is named); Lean `Step.endCold` (PROOF-TASKS `API1-c9-lean-endcold`) |
| API-v1 c3 (reads, feeds and proofs at the final cut) | `Log::recorded_end`'s terminal branch, `feed_via`'s terminal arm, `InclusionProof::resolve_anchor`'s terminal segment anchor; four tests | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo test -p logkeeper-contract -p logkeeper-history -p logkeeper-testkit --all-features`; `cargo test -p logkeeper --all-features --test log` |
| API-v1 c4 (`RootFetch` is a constructor argument) | `Log::new(.., roots)`, `NodeConfig::{connect_with, connect, connect_with_hints}(.., roots)`, `MemoryLog::handle(.., roots)`, `LogHarness::node_with`; `set_root_fetch` deleted from `LogApi`, `Log`, `MemoryLog`; every call site | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper --all-features`; `cargo test -p logkeeper-testkit --all-features`; `cargo build --examples --all-features` |
| API-v1 c5 (outcome at the type level) | `LogError` -> `Refusal`; `WriteError`, `Unknown`, `UnknownCause`, `ReadResult`, `WriteResult`; `law::append_outcome`; every `LogApi` method typed by role; client, reference log, recovery queue and history recorder mapped per §5.1 with the design partner's `Unreachable` rule; new and renamed tests | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test --workspace --all-features`; `cargo test -p logkeeper-law`; Verus (Codex lane, PROOF-TASKS `API1-c5-append-outcome`) |
| API-v1 c6 (a zeroizing `Signer`) | `Signer` wraps `ed25519_dalek::SigningKey` (`ZeroizeOnDrop`); `Signer::generate() -> Self`; verification stays on `ring`; three tests | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo update -p ed25519-dalek` or the first build (Cargo.lock not edited: ed25519-dalek 2.2.0 and its dependencies are in the local registry cache); `cargo test -p logkeeper-contract`; `cargo test -p logkeeper --all-features --test log`; `cargo deny check` (new dependency) |
| API-v1 c7 (role traits and the `Writer` capability) | `LogApi` deleted; contract `roles` (`Heads`, `Reads`, `Writer`, `Maintenance`, `Clock`, `Sealed`, `ResealFailed`, `feed_via`, `admit_drop`); client `src/writer.rs` (`WriterCore`, `Secrets`, `WriterHandle`, `WriterHost`), `Inner::writers` of `Weak`s, `Log::seal -> Sealed`; `MemoryLog` roles and `MemoryWriter`; every test site; five client tests and the `compile_fail` doctest | `run.py --static`; crate-graph `endgame --enforce`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test --workspace --all-features`; `cargo test --doc -p logkeeper-contract` (the `compile_fail` doctest on `Writer`); `cargo build --examples --all-features` |
| API-v1 c8 (docs: TERM-v1 and API-v1 are built) | CONTRACT §1, §5, §8; SPEC §4, §8, §9; IMPLEMENTATION; TRACE rows flipped to built (unverified) with their commits; API-v1 status | `run.py --static`; crate-graph `endgame --enforce`. Built: no | nothing (docs only) |
| G4 claim (`codex-g4`) | `docs/endgame/CODEX-TASKS.md` claim | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | nothing (docs only) |
| G4 lineage (`refactor(keyhome): consolidate LineageSecrets methods`) | Move the custody methods into `lineage.rs` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check -p keyhome --all-targets --all-features`; `cargo clippy -p keyhome --all-targets --all-features`; `cargo test -p keyhome --all-features` |
| G4 format (`refactor(keyhome): isolate the keyring format`) | Move keyring format v3 and its codec behind the existing facade | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check -p keyhome --all-targets --all-features`; `cargo clippy -p keyhome --all-targets --all-features`; `cargo test -p keyhome --all-features` |
| G4 rotation (`refactor(keyhome): isolate keyring rotation decisions`) | Move successor selection, insertion and puncturing into functions over the decoded keyring | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check -p keyhome --all-targets --all-features`; `cargo clippy -p keyhome --all-targets --all-features`; `cargo test -p keyhome --all-features` |
| G4 landed (`b0c58464`) | Record completion of the G4 source split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | nothing beyond the G4 code rows above |

## Codex G1

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G1 claim | Claim the `logkeeper-net` transport split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Nothing (docs only) |
| G1 discovery | Move keeper discovery behind the net facade | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Check and clippy for `logkeeper-net` with and without `tls`; test `logkeeper-net`, `logkeeper-server` and `logkeeper` with all features |
| G1 client | Move the TLS client, including renewal and connection pooling | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Check and clippy for `logkeeper-net` with and without `tls`; test `logkeeper-net`, `logkeeper-server` and `logkeeper` with all features |
| G1 serve | Move serving and its connection admission gate | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Check and clippy for `logkeeper-net` with and without `tls`; test `logkeeper-net`, `logkeeper-server` and `logkeeper` with all features |
| G1 identity | Consolidate `NodeIdentity` impls and move the reload code | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Check and clippy for `logkeeper-net` with and without `tls`; test `logkeeper-net`, `logkeeper-server` and `logkeeper` with all features |
| G1 verify | Move both verifiers and their existing identity tests | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Check and clippy for `logkeeper-net` with and without `tls`; test `logkeeper-net`, `logkeeper-server` and `logkeeper` with all features |
| G1 landing | Record `6b0d86a0` as the final transport split commit | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | Nothing (docs only) |

## Codex G2

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G2 claim | claim the server config split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (documentation only) |
| G2 service | move `KeeperService` and its trait impl | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-server` (all targets and features) |
| G2 metrics | move the metrics startup, renderer and its existing test into `metrics` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-server` (all targets and features) |
| G2 serve | move `Config::serve` into `serve` and extract startup steps | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-server` (all targets and features, including `deploy_config`) |
| G2 landed | record the landed server split at `ed06b99e` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (documentation only) |

## Codex G3

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G3 claim | Claim the proto wire split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G3 cursor names | Rename the private hint and wire cursors | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-proto` with all targets and features |
| G3 wire encoder | Move segment request, reply and WAL event encoders into `wire/encode.rs` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-proto`, `logkeeper-net`, `logkeeper-keeper`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G3 wire decoder | Move segment decoders and existing tests into `wire/decode.rs` and `wire/tests.rs` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-proto`, `logkeeper-net`, `logkeeper-keeper`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G3 landed | Record `d0c7762d` as the completion commit | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |

## Codex G5

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G5 claim (`codex-g5`) | Claim the `InclusionProof` split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check`, `cargo clippy` and `cargo test` for `logkeeper-history` in the final pass |
| G5 codec | Move the proof codec and byte reader | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-history` (all targets and features) |
| G5 verifier | Move verification and extract the record and seal checks, anchor check, and chain step walk | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-history` (all targets and features) |
| G5 anchors | Move anchor resolution and extract the checkpoint predecessor walk | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-history` (all targets and features) |
| G5 landed (`7a973752`) | Record completion of the `InclusionProof` split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-history` (all targets and features) in the final pass |

## Lean final pass: `K_S` lifecycle and TERM-v1

Written without running Lean (owner directive). From `verification/lean`, run:

1. `lake build` (it must also build `Logkeeper.Streams.Ideal`, which runs with `warningAsError`);
2. `python3 audit_axioms.py`: no `sorry`, `admit` or `axiom`; every theorem depends only on `propext`,
   `Classical.choice` and `Quot.sound`;
3. `python3 audit_axioms.py --selftest`: prints the NX1 rejection;
4. `python3 Logkeeper/Streams/run_ideal_controls.py`: the cross-database control still fails where it should.

Expected count. The audit reported 394 theorems in 10 modules at `94b0322c`. It should now report 12 modules
(`Logkeeper.Ideal.Keys` and `Logkeeper.Ideal.Term` are new) and at least 417 theorems: 23 written theorems are
new (`inv_keys`, 15 in `Keys`, 7 in `Term`). The audit also counts compiler-generated lemmas (`injEq`, `inj`,
`sizeOf_spec`) of the new types `KeyState`, `Cipher` and `EndCause` and of `Next.done`'s new argument, so
the exact number is known only after the build. Record it here.

May need repair (most likely first):
- `Logkeeper.Ideal.Example.run`: 15 concrete steps, closed by `rfl` and `decide`; the `Verified` proofs of
  `dropKey` and `drop` (`⟨rfl, _, rfl, rfl, rfl⟩`) and casFail's `by simp [upd, Sys.init]`;
- `kinv_step` (`Keys.lean`): the `subst` directions and the `any_goals rfl` closing of `KInv.install`'s
  equalities;
- `inv_keys` and the new `inv_step` arms (`Invariant.lean`): `grind` over the larger `Sys`;
- `terminal_seal_requires` (`Term.lean`): the `change ... at hd` reductions of `Next.toHead`.

## Codex G7

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G7 claim | Claim the `Log` role split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G7 reads and clock | Move the log into a module directory and extract reads, feeds, and clock witnesses | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G7 heads | Move create, adopt and seal into the heads module and keep the seal steps together | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G7 genesis | Move successor preparation, admission and installation with writer tasks | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G7 maintenance | Move fencing, repair, trim, segment drop and orphan bookkeeping | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G7 writer host and checkpoints | Move append, reseal and WriterHost wiring together and isolate checkpoint construction | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G7 landed | Record the completed split at `26cafbe3` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |

## Codex G6

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G6 claim | Claim the `Segments::decide` split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G6 core module | Move the keeper core to `core/mod.rs` and separate its existing tests and law fixtures | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 live state and replay | Move `Live` and WAL event application | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 genesis and witness | Move genesis admission and time witness signing, and fix duplicate test module declarations | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 append and beacon | Move append and beacon decisions to the append handler module | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 fence and repair | Move live fence and repair decisions and signed fence replies | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 read requests | Move query, read and describe decisions and segment accessors | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 trim, drop and dispatch | Move retention decisions and extract common live request authorization from the dispatcher | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 witness and accessors | Move witness state accessors and tests, the genesis verifier setter and the live segment count to their respective modules | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-keeper`, `logkeeper-server`, `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G6 landed | Record the completed split at `6f8afb9f` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |

## Codex G8

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G8 claim | Claim the client integration test split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G8 support | Extract the shared client integration fixtures | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 placement and witness | Move pool migration, keeper placement and witness scenarios | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 reads and checkpoints | Move read, feed, checkpoint and trim scenarios | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 genesis, expiry and keys | Move genesis, expiry, drop and key scenarios and share the fault fixtures | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 append and loss | Move writer append outcomes and declared loss scenarios | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 fence, seal and register | Move fence, recovery, terminal and register scenarios | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 test entry point | Move the log test target to tests/log/main.rs and resolve source citations | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` (all features; all targets for check and clippy) |
| G8 landed | Record the completed split at `5d7276f5` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |

## Codex G9

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G9 claim | Claim the conformance and reference log split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G9 conformance heads, terminal and witness | Move the shared harness and cases for head transitions, terminal seals and clock witnesses into private modules | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| tk-hooks FaultLog | `logkeeper-testkit`: `FaultLog` decorator and `LogCall` (RTDB test hooks, item 12), with unrun tests | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` (all features; all targets for check and clippy) |
| G9 conformance writer and reads | Move writer, fence and read cases while preserving the runner order | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G9 conformance checkpoint and drop | Move checkpoint, drop and root-fetch refusal cases and finish the conformance module split | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G9 reference world | Move the world and segment state into a private reference module | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G9 reference heads and reads | Move head transitions and reads with their role-trait implementations | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| G9 reference writer, maintenance and clock | Move writer operations, maintenance and witness with their role-trait implementations | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` and `logkeeper` (all features; all targets for check and clippy) |
| tk-hooks writer_of, holds_key, world_sharing | `logkeeper-testkit` `reference/hooks.rs`: `MemoryLog::writer_of`, `MemoryLog::world_sharing`, `MemoryLogWorld::holds_key` (RTDB test hooks, items 1, 10, 11), with unrun tests | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` (all features; all targets for check and clippy) |
| G9 landed | Record the conformance and reference split at `3bc663a0` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| tk-hooks fault models | `logkeeper-testkit` `reference/faults.rs`: `MemoryLogWorld::{lose_quorum, accept_on_minority, short_fence, silence, set_time, skew, limit_appends, lose_member, expire}` (RTDB test hooks, items 2–9) wired into the reference seal, fence, append, query, witness and `needs_reseal`; declared loss in the reference seal; unrun tests | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` (all features; all targets for check and clippy); the reference conformance run (`the_reference_log_conforms`) and `logkeeper`'s tests over `MemoryLog` |
| tk-hooks fault state module | Break the `reference::faults` ↔ `reference::world` module cycle (R8b) that `edbab385` introduced: the fault models' state moves to `reference/fault_state.rs` | `run.py --static`; crate-graph `endgame --enforce` (R8b passes again); `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper-testkit` (all features; all targets for check and clippy) |
| tk-hooks fence and expiry docs | Document and test three reference semantics RTDB relies on: the writer re-fences its own segment, is admitted at once, and opens a writer on an expired segment whose first append is `Expired` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | test `logkeeper-testkit` (all features) |

## Codex G10

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G10 claim | Claim the stale-reference sweep | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
## Codex G11

| Commit | Change | Checks run | Checks owed |
|---|---|---|---|
| G11 claim | Claim the final-pass planner | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G10 API reference sweep | Update the contract, spec, trace, implementation map, READMEs and Rust comments to use the current API and keeper wire terminology | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper`, `logkeeper-contract`, `logkeeper-keeper` and `logkeeper-proto` (all features; all targets for check and clippy) |
| G11 ledger readers | Read committed ledgers and Git trailers and add fixture samples for the three layouts | `python3 -I -m unittest discover -s tools/verify-debt`; `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (Python unit tests ran) |
| G10 operator and verification guides | Replace retired journal procedures and verify source citations against the split modules | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | check, clippy and test `logkeeper` and `logkeeper-testkit` (all features; all targets for check and clippy) |
| G10 migration references | Refresh the crate graph destinations and API-v1 source paths and outcome citations | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G11 command normalization | Translate ledger and trailer wording into final-pass command arguments | `python3 -I -m unittest discover -s tools/verify-debt`; `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (Python unit tests ran) |
| G10 stale-reference gate | Guard tracked Markdown and Rust comments against retired references, with exceptions for dated records, migration inputs and current error variants | `python3 -I tools/stale-refs.py` (0 live hits); `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (static Python gate and documentation) |
| G10 landed | Record the completed stale-reference sweep and pre-push gate at `28cd3ba9` | `python3 -I tools/stale-refs.py` (0 live hits); `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| G11 plan and runner | Group verification debt by commit range and emit Markdown, JSON and a fail-fast shell runner | `python3 -I -m unittest discover -s tools/verify-debt`; generated the Logkeeper, RTDB and Bijection plans; `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (Python unit tests and plan generation ran) |
| G11 landed | Record the completed planner at `95dcc721` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | none (docs only) |
| SCALE S1 layout and publisher | Hint path `hint/<cell>/<zone>/<bucket>/<keeper>`, `HINT_BUCKETS`, per-bucket `_members` summary written by keepers with CAS (join, renew, leave, TTL pruning); deploy grants moved to `hint/<cell>/` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check -p logkeeper-proto -p logkeeper-server --all-targets --all-features`; `cargo test -p logkeeper-proto`; `cargo test -p logkeeper-server hints`; `cargo clippy -p logkeeper-server --all-targets --all-features` |
| SCALE S1 reader and node refresh | `HintStore` gains `get` and `children` (zone listing) and loses the cell-wide `list`; `read_bucket` (summary GET, bucket-prefix LIST fallback), `node_hints` (`NODE_BUCKETS` per zone by rendezvous rank, up to `+2` for empty buckets), `law::rendezvous_best`; `LogConfig::node_buckets`, `NodeConfig::{node_buckets, hint_buckets}`, `Log::node`; stale-summary placement test | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper-law scale`; `cargo test -p logkeeper --all-features hints`; `cargo test -p logkeeper --test log placement_and_hints`; `cargo clippy -p logkeeper --all-targets --all-features`; Verus `SCALE-S1-rendezvous-best` |
| SCALE S4 key path | `K_S` at `keys/<domain>/db/<db>/seg/<segment>`; `SegmentKeys::{create, get, delete}` take `&DbRef`, `create` records the CAS's expected head version (KS-ORPHAN-v1), new `list(&DbRef)`; `KeyBucket::list`; contract, keyhome, testkit, client, chaos | `sh .githooks/pre-push`. Built: no | check and clippy logkeeper-contract, keyhome (`--features logkeeper,object-store`), logkeeper-testkit, logkeeper (`--all-targets --all-features`); test the same packages (`--all-features`), `tests/chaos_log.rs` with and without `key-home` |
| SCALE S2 bounded placement | `KeeperHint::{load, capacity}` (optional trailer: older hints decode as 0 / 1), the advertiser reports them; `KeeperSet` holds `Candidate`s (load, capacity, bucket rank); `choose_scored`: per zone the top two by rendezvous in the best-ranked non-exhausted bucket, then `law::prefer_second`; `keeper_set_ranked` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper-proto`; `cargo test -p logkeeper-law scale`; `cargo test -p logkeeper --all-features log::tests`; `cargo test -p logkeeper --test log placement_and_hints`; `cargo test -p logkeeper-server hints`; Verus `SCALE-S2-prefer-second` |
| SCALE S4 orphan GC | After a winning Hot CAS, `Log::drop_orphans` lists the db's K_S prefix and deletes only keys `law::listed_orphan_deletable` (KS-ORPHAN-v1) decides: not named by the walked chain or a checkpoint/root it carries, recorded `expected` below the new head, at or above the walk's version floor; in-process records add the base check | `sh .githooks/pre-push`. Built: no | check and clippy logkeeper-law, logkeeper (`--all-targets --all-features`); test logkeeper-law (`segment::tests`), `tests/log` (`orphan_gc`, `drop_and_keys`), `tests/chaos_log.rs` with and without `key-home`; Verus `log_rules` (new `listed_orphan_deletable` spec; PROOF-TASKS `SCALE-S4-orphan-gc`) |
| SCALE S4 docs | TRACE §0.1 key-path and orphan-GC rows built (unverified); SPEC §1 key path and KS-ORPHAN-v1; SCALE-v1 S4 and RTDB delta; CONTRACT, IMPLEMENTATION, READMEs; CRATE-GRAPH §10.9 S4 delta; PROOF-TASKS `SCALE-S4-orphan-gc` | `sh .githooks/pre-push`. Built: no | none (docs only) |
| SCALE S3 bounded witness | `Log::witness` asks `QUORUM + 1` zones, one keeper each plus a second on failure, by rendezvous on `(node, nonce)` (`witness_picks`), success rule unchanged; additive `Clock::bounded_time` reuses a witnessed interval within `LogConfig::witness_reuse` (`WITNESS_REUSE` 1 s), widened at both ends (`law::witness_reuse`, `law::witness_drift`, `WITNESS_DRIFT_PPM`), seeded by append acks; `NodeConfig::witness_reuse_ms`; `FaultLog::bounded_time` | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper-law scale`; `cargo test -p logkeeper --all-features clock`; `cargo test -p logkeeper --test log witness`; `cargo test -p logkeeper --test chaos_log`; `cargo test -p logkeeper-testkit`; `cargo clippy --workspace --all-targets --all-features`; Verus `SCALE-S3-witness-reuse`, `SCALE-S3-witness-sampling` |
| SCALE S4 key_prefix check | `KeyHomeConfig.key_prefix` must be `keys/<domain>/db/` (per-database `K_S`), and the flat `keys/<domain>/seg/` is refused; unit test updated | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo test -p logkeeper --features stream node::tests` |
| SCALE S5 scaling test (**GATING** for the final pass: the final pass is not done until `tests/scale.rs` passes) | `tests/scale.rs`: one workload on cells of 10 and 1,000 keepers and of 10 and 10,000 databases, per-operation counts equal or within the S5 table's bounds; testkit counting decorators (`CountingPort`, `CountingHints`, `CountingRegisters`, `CountingSegmentKeys`); SCALE-v1, SPEC, TRACE and CRATE-GRAPH §10.9 marked built (unverified) | `run.py --static`; crate-graph `endgame --enforce`; `sh .githooks/pre-push`. Built: no | `cargo test -p logkeeper --test scale` (gating); `cargo check -p logkeeper-testkit --all-targets --all-features`; `cargo clippy -p logkeeper-testkit -p logkeeper --all-targets --all-features` |
| SCALE-v1.1 S6 layout and publisher | Bucket trie by bit prefix `hint/<cell>/<zone>/b<p>/`: `law::{bucket_prefix, split_side, child_prefix, split_child, leaf_splits, bucket_walk}` (`HINT_HASH_BITS`, `MAX_BUCKET_READS`), proto `HintBucket`, `hint_hash`, `BucketSummary::{Leaf, Split}` (`logkeeper/hint-bucket/v1`), `bucket_step`, `leaf_write`, `MAX_BUCKET_MEMBERS` (64); proto depends on `logkeeper-law`; the advertiser walks to its leaf from a cached depth (`Advertiser::depth`), splits an overfull leaf children first then CASes the parent to `Split`, writes its hint in its leaf; `publish_local` likewise; `HINT_BUCKETS`, `hint_bucket`, `HintConfig.buckets` retired | `sh .githooks/pre-push`. Built: no | `cargo check -p logkeeper-law -p logkeeper-proto -p logkeeper-server --all-targets --all-features`; `cargo test -p logkeeper-law scale`; `cargo test -p logkeeper-proto hint`; `cargo test -p logkeeper-server hints`; `cargo clippy -p logkeeper-proto -p logkeeper-server --all-targets --all-features`; Verus `log_rules` (new S6 specs; PROOF-TASKS `SCALE-S6-*`) |
