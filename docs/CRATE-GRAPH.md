# Logkeeper crate and module graph

Date: 2026-12-04. Tree: `origin/main` at `6967d1ff1c5`.
Method: the Bijection crate-graph study's method (`crate-graph-study/CRATE-GRAPH-STUDY.md`), installed as
`tools/crate-graph/` and extended with a module-level graph (`tools/crate-graph/tools/modgraph.py`). The
workspace manifests come from `cargo metadata --no-deps`. Every internal edge is measured against the source:
the module graph resolves the paths each module names, at every depth, through re-exports and globs. The dead
code tools judge modules and items by name. Nothing was compiled. Every claim below comes from the tool
outputs or from reading the cited source.

Reproduce: `tools/crate-graph/run.sh -r 6967d1ff1c5` wrote every output below into `target/crate-graph/`.
File names in brackets, such as [13], refer to those outputs.

**Tool (2026-12-04, after wave 5):** Logkeeper's own copy of the tool, `run.sh` and its scripts, is replaced
by the canonical one, `bijectionhq/crate-graph` v0.2.0, vendored at `tools/crate-graph/` (a squashed
subtree; see its `VENDORED.md`). Logkeeper's policy is `crate-graph.json` at the root, which reads the
boundary policy, the module rules and the endgame from `crate-graph/rules/{crates,modules,endgame}.json` of
the analysed revision. The commands are `python3 -I tools/crate-graph/crate-graph run` (every analysis, into
`target/crate-graph/<sha12>/`), `check` (exit 1 on any enforced violation) and `endgame --enforce` (the
gate). The sections below keep the old `run.sh` commands and output numbers where they record a past
measurement; the new tool names its outputs by analysis (`modgraph-api.txt`, `endgame.txt`, ...).

**Status (2026-12-04):** fixes 1, 3 and 4 of §7 are done, in `f5ad3d8e`, `0ef7d29d` and `d7c84aeb`. §9 records
the metrics after them. Sections 0–8 describe the tree at `6967d1ff1c5` and are not rewritten. §10 sets the
endgame: 9 production crates and a dev-only test kit, rules R1–R8 checked by `crate-graph endgame --enforce`, and
the 5 waves that get there. All 5 have landed (§10.6): every rule passes, and §10.9 is RTDB's complete path map.

---

## 0. Verdict

**The crate graph is clean. The module graph is not.** With 4 crates and 5 edges, the crate level has no
defects to find: there are no unused or test-only edges, no cycles, depth is 2, and the 4 layering rules hold.
The structure lives inside the crates, and there it has five defects:

1. **Identity types live in the history-proof crate.** `logkeeper` depends on `logkeeper-history` for
   identity types only: `KeeperId` and `kernel::{Caller, IdentityId}`. History's own subject, `proof`, is named
   by no module in the workspace, only by one test. Both of those types are duplicated:
   - `logkeeper_history::KeeperId` (`history/src/lib.rs:23`) duplicates
     `logkeeper_contract::next::log::KeeperId` (`contract/src/next/log/mod.rs:88`). Callers convert between the
     two at 4 sites.
   - `kernel::Caller` (`history/src/kernel.rs:14`) duplicates `keeper::Caller`
     (`src/stream/log/keeper.rs:64`). The transport converts one into the other
     (`src/stream/transport.rs:1373`).
2. **The contract crate is a third interface and two-thirds other things.** By bytes:
   - The interface is about 60% of its 280 KB.
   - The reference implementation (`MemoryLog`, 40 KB) is not feature-gated, so it compiles into the keeper
     binary.
   - Two test fixtures are compiled in as well: `TestIdentities` and `MemorySegmentKeys`.
   - The conformance suite is 66 KB, behind a feature.

   The interface module `next/log/mod.rs` is 2,995 lines and the workspace's top hub, with 20 production
   users.
3. **The keeper state machine is the protocol vocabulary.** `stream::log::keeper` (1,260 lines) is the main
   hub inside `logkeeper`, with 8 users. Six of the 8 take only the message types (`SegRequest`, `SegReply`,
   `SegRefusal`, `SegState`, `Event`). That also makes a `keeper` ⇄ `wire` cycle.
4. **Five module cycles.** They are `kwire` ⇄ `transport`, `keeper` ⇄ `wire`, `kwire::codec` ⇄ `kwire::frame`,
   `next` ⇄ `segment_keys` in the contract, and `home` → `keyring` → `lineage` → `home` in keyhome. The
   suspected `net` ⇄ `transport` cycle does not exist: `net` reaches `transport` only through `kwire`.
5. **Everything is `pub` and namespaced twice.**
   - 14 of the 16 child modules of `stream::log` are `pub`; the other 2 are tests. Nothing outside the crate
     names 9 of the 14.
   - `logkeeper` exposes 139 `pub` items; 18 of them are named outside it.
   - The library is `pub mod stream;` and nothing else, so every path says `stream::`.
   - The contract's `next` and its crate root re-export each other.

**None of this needs a new crate except possibly one, and none of it touches the protocol.** The fixes are
moves and visibility changes (§7). The two with the most effect are moving the identity types into the contract,
which removes the `logkeeper → logkeeper-history` edge, and taking the reference implementation and test
fixtures out of the interface crate.

---

## 1. The numbers

### 1.1 Crate graph [01–12]

| Metric | Value |
|---|---|
| Workspace packages | 4: `logkeeper` (16,431 LOC), `logkeeper-contract` (8,103), `keyhome` (2,490), `logkeeper-history` (2,302) |
| Internal normal edges | 5. Two are optional: `logkeeper → keyhome` (feature `key-home`) and `keyhome → logkeeper-contract` (feature `logkeeper`) |
| ...with zero source references | 0 |
| ...used only from test code | 0 |
| ...transitively redundant | 1 (`logkeeper → logkeeper-contract`, which is also reached through `keyhome` and `logkeeper-history`) |
| Max depth / longest chain | 2: `logkeeper → keyhome → logkeeper-contract` |
| Dev-dependency cycles | 0 |
| Layering rules (`crate-graph/rules/crates.json`) | 4 rules, 0 violations. The contract is a leaf; history and keyhome depend on the contract only; nothing below depends on `logkeeper` |
| Thin edges (≤ 3 refs) | `keyhome → contract` (3: `next`, `segment_keys`); `logkeeper → keyhome` (2 `use` lines in `node.rs`) |

The `whatif.py` simulation, which deletes unused and test-only edges, removes nothing [06]. There is no crate
hygiene to do.

### 1.2 Module graph [13, 14]

| Metric | Value |
|---|---|
| Library modules (file-backed and inline) | 92: 57 production (19,960 lines), 35 test (9,267 lines) |
| Consumer targets | 8: the `logkeeper` bin, 2 integration tests, 2 examples (`verification/measure`), 2 fuzz bins, `contract/replay` |
| Module cycles | 5 SCCs that ignore ancestor edges (§2.2); 4 that include them |
| Largest production modules | `stream::log` 2,740 · `contract::next::log` 2,579 · `conformance::log` 1,698 · `stream::transport` 1,391 · `stream::log::keeper` 1,260 · `contract::next::log::reference` 1,094 · `history::proof` 876 |
| Widest (fan-out) | `stream::log::node` 17 · `stream::transport` 15 · `stream::log` 11 · `stream::log::net` 8 |
| Module rules (`crate-graph/rules/modules.json`) | 9 rules, 5 of them violated, 14 edges (§2.5) |

---

## 2. Module graph

### 2.1 Hubs (distinct production users) [13 HUBS]

| Module | Users | Lines | What users take |
|---|---|---|---|
| `logkeeper_contract::next::log` | 20 | 2,579 | Types: `BatchSeal`, `Checkpoint`, `DbRef`, `Digest32`, `KeeperId`, `SegmentGenesis`, `Member`, … |
| `logkeeper_contract` (root) | 19 | 35 | `BoxFuture`, `Lsn`, `MAX_APPEND_RECORDS` |
| `logkeeper_contract::next` | 18 | 196 | `CellId`, `PoolId`, `NodeId`, `KeyDigest`, `Scope`, `Record` |
| `keyhome::error` | 13 | 44 | `Error`, `Result`. A normal error hub |
| `logkeeper_contract::next::log::identity` | 10 | 278 | `IdentitySigner/Verifier/Signature`. `memory` and `reference` also take `TestIdentities` |
| `keyhome::key` | 9 | 32 | `Key32` |
| **`logkeeper::stream::log::keeper`** | **8** | **1,260** | `SegRequest`, `SegReply`, `SegRefusal`, `SegState`, `Event`, `Caller`. Only `memory`, `store` and `fuzzing` take `Segments`, the state machine; `transport` takes `DEFAULT_EXPIRY_MS` |
| `logkeeper_contract::next::log::keys` | 8 | 116 | `Signer`, `SignKind`, `verify_signature` |
| `logkeeper::stream::log::wire` | 6 | 577 | Codec functions |

The contract hubs are what a contract should look like: types that everything uses. `keeper` is the outlier.
It is the largest module that many others depend on, and most of them want only its message enum.

### 2.2 Cycles [13 CYCLES]

The list leaves out edges between a module and its own ancestors.

| Cycle | Edges (refs, items, site) | Cut |
|---|---|---|
| `stream::kwire` ⇄ `stream::transport` | kwire → transport: 1 ref, `NodeIdentity`, in the default body of `Transport::renew` (`src/stream/kwire/mod.rs:65`). transport → kwire: 5 refs (`ALPN`, `Request`, `Reply`, `Transport`, `TransportError`) | Make `renew` take a type kwire owns, or move it to transport's concrete client |
| `stream::log::keeper` ⇄ `stream::log::wire` | wire → keeper: 5 (`Event`, `SegRefusal`, `SegReply`, `SegRequest`, `SegState`; `wire.rs:13`). keeper → wire: 1 (`wire::MAX_RECORDS`, `keeper.rs:1054`) | Move the message types and `MAX_RECORDS` into their own module (fix 3) |
| `kwire::codec` ⇄ `kwire::frame` | codec → frame: 7 (`Decoder`, `Encoder`, `read_reply`, …; `codec.rs:8`). frame → codec: 4 (`*_body` fns; `frame.rs:6`) | Small and private. Merge them, or put the body codecs below the framer |
| `contract::next` ⇄ `contract::segment_keys` | next → segment_keys: `sealed_masking` (`contract/src/next/mod.rs:173`). segment_keys → next: `PoolId` (`segment_keys.rs:23`) | Move `sealed_masking` beside `Record`. Its only caller is `Record` |
| `keyhome::home` → `keyring` → `lineage` → `home` | home → keyring: `RETRIES` (`home.rs:134`). keyring → lineage: `LineageId`, `LineageSecrets` (`keyring.rs:17`). lineage → home: `KeyHome` (`lineage.rs:8`) | Move `RETRIES` to a shared constant, or pass it in |

Counting ancestor edges also folds `contract::next::log` and `next::log::identity` into the contract SCC. The
cause is `identity.rs:19` (`use super::{CellId, KeeperId, …}`) against `next/log/mod.rs:45`
(`pub use identity::…`). That is the usual parent-facade pattern and not a defect.

**The `net` ⇄ `transport` suspicion is refuted.** `stream::log::net` (61 lines) names `kwire`, `wire`,
`keeper`, `port`, the contract and history. It never names `transport`. `net` reaches `transport` only through
the `kwire` → `transport` edge above. `node` names both, which is right: it is the composition point.

**The `log-core-not-transport` rule holds.** No module under `stream::log` other than its adapters (`net`, `node`)
names `transport` or `kwire`.

### 2.3 Fan-in and fan-out [13 MODULES]

The production modules with the most fan-out are:
- `stream::log::node`, 17: transport, net, hints, register, the S3 stores, 5 keyhome modules. It is the writer
  node's assembly point, so this is expected.
- `stream::transport`, 15: the contract's identity, metrics, kwire and its frame, store, hints, keeper, wire,
  `history::kernel`.
- `stream::log`, 11.

`transport` is the one to watch. It holds four things:
- the TLS server;
- the TLS client (`connect`);
- discovery (`StaticDiscovery`, `DnsDiscovery`, `environment_discovery`);
- the identity implementations (`NodeIdentity`, `ReloadingIdentity`, `CaIdentityVerifier`).

That is 1,391 lines of its own, plus 707 test lines, behind one `#[cfg(feature = "stream")]`.

The verified modules are leaves: `stream::log::rules` (643 lines) and `contract::rules` (572) have fan-out 0, and
`kwire::layout` has fan-out 0. The Verus proofs include exactly these three files
(`verification/verus/log_rules/proof.rs`, `verification/verus/stream_frame/proof.rs`) [15]. Keep them leaves.

### 2.4 `pub` surface [13 SURFACE]

"Named outside" counts any module outside the crate: another workspace crate, the bin, `tests/`, the examples,
`fuzz/` or `contract/replay`.

| Crate | Production modules | `pub`-reachable | …named outside | `pub` items (incl. re-exported) | …named outside | `pub` methods |
|---|---|---|---|---|---|---|
| `logkeeper` | 26 | 22 | 8 | 139 | **18** | 152 |
| `logkeeper-contract` | 11 | 8 | 7 | 132 | 87 | 118 |
| `logkeeper-history` | 3 | 3 | 3 | 13 | 4 | 4 |
| `keyhome` | 17 | **2** | 0 | 34 (31 via `pub use`) | 16 | 50 |

- **`keyhome` is the model.** All but 2 modules are private, and the API is a list of `pub use` at the root
  (`keyhome/src/lib.rs:34-47`).
- **`logkeeper` is the opposite.** `stream::log` has 14 `pub mod`s (`src/stream/log/mod.rs:18-37`). Nothing
  outside the crate names 9 of them: `admission`, `hints`, `identity`, `node`, `port`, `recovery`, `rules`,
  `store`, `wire`. The same is true of `stream::kwire`, `kwire::codec` and `stream::metrics`. The only parts
  named from outside are:
  - `stream::transport`, by the bin (`Config`, `serve`), `tests/deploy_config.rs` and the example;
  - `stream::log` and `register`, by the example and `tests/chaos_log.rs`;
  - `keeper` and `memory`, by `chaos_log`;
  - `net` and `durability`, by the example;
  - `fuzzing`, by `fuzz/`.

  Unnamed `pub` items by module: `rules` 35, `transport` 14, `keeper` 10, `hints` 9, `wire` 8, `durability` 6,
  `kwire` 6, `node` 5, `store` 5.

  `node` is the writer-side library entry point (`NodeConfig`), so other repositories presumably use it. This
  repository cannot see them, which is why run 13 treats every `pub` item as API.
- **`logkeeper-contract`:**
  - 21 unnamed `pub` items in `conformance::log`;
  - 9 in `segment_keys`;
  - 8 in `next::log`.
- **`logkeeper-history`:** `proof` (9 unnamed items) is named by no workspace crate.

### 2.5 Module rules [13 RULES]

| Rule | Violations |
|---|---|
| `fixtures-out-of-production` | 4 sites:<br>• `stream::log::memory` → `TestIdentities` (`src/stream/log/memory.rs:12`)<br>• `next::log::reference` → `TestIdentities`, `TestIdentity` (`reference.rs:18`)<br>• `next::log::reference` → `MemorySegmentKeys` (`reference.rs:13`)<br>• `keyhome::files` → `MemoryKms` (`keyhome/src/files.rs:25`) |
| `caller-not-in-history` | `transport` → `history::kernel::{Caller, IdentityId}` (`src/stream/transport.rs:39`); `kwire` → `IdentityId` (`src/stream/kwire/mod.rs:12`) |
| `one-keeper-id` | `node` 7 refs (`src/stream/log/node.rs:259,313,371`), `net` (`net.rs:44`), `kwire` (`kwire/mod.rs:10`), `transport` (`transport.rs:37`) |
| `kwire-not-transport` | `src/stream/kwire/mod.rs:65` |
| `keeper-not-codec` | `src/stream/log/keeper.rs:1054` |
| `production-not-fuzzing`, `contract-not-conformance`, `contract-interface-not-reference`, `log-core-not-transport` | 0. The fuzz harness is the only user of `stream::log::fuzzing` |

---

## 3. Zero-reference and test-only edges

**Crate level: none.** All 5 normal edges are referenced from production code [03, 04].

The two thin edges are real but optional:
- `logkeeper → keyhome` is 2 `use` lines in `node.rs`, feature `key-home`.
- `keyhome → contract` is 3 references in `keyhome::segment::logkeeper_keys`, feature `logkeeper`.

**Module level.** No production module edge is test-only by construction. The edges that serve only tests or
harnesses are the fixture uses in §2.5, `sealed_fixture` (§6.7) and `stream::log::fuzzing`.

---

## 4. God objects [11]

| Type | Inherent methods | Impl lines | Where |
|---|---|---|---|
| `logkeeper::Log` | 46 | 2,077 | `src/stream/log/mod.rs:445` (one block), plus `src/stream/log/recovery.rs:93` |
| `logkeeper::Segments` | 21 | 656 | `src/stream/log/keeper.rs:409` |
| `logkeeper::MemoryKeepers` | 20 | 219 | `src/stream/log/memory.rs:93` |
| `keyhome::Keyring` | 14 | 159 | `keyhome/src/keyring.rs:56` |
| `keyhome::LineageSecrets` | 13 | 125 | `keyhome/src/lineage.rs:35`, plus `custody.rs` |
| `logkeeper::NodeIdentity` | 12 | 127 | `src/stream/transport.rs:237`, with 3 trait impls |
| `logkeeper_contract::Checkpoint` | 11 | 238 | `contract/src/next/log/mod.rs:340` |

(`logkeeper::In` is listed with 25 methods but is two types named `In`, in `hints.rs:57` and `wire.rs:107`.)

`Log` is the writer: create, adopt, append, fence, seal, recover, checkpoint and drop all sit in one 2,077-line
impl inside the 2,740-line `stream/log/mod.rs`. It is the clearest god object. `Segments` (keeper storage) is
large, but it is one state machine.

The god *modules* are:
- `stream/log/mod.rs`: `Log`, plus config, keeper-set, `sign_seal` and `sealed_fixture`.
- `contract/src/next/log/mod.rs`: 2,995 lines, 2,579 of them production. It holds:
  - 36 `pub` types;
  - 18 `pub` functions, among them the digest-chain math (`chain_base`/`chain_fold`/`chain_step`/`chain_link`,
    lines 961–993) and root encoding (`root_digest`, `RootFetch`, lines 1624–1642);
  - the `LogApi` trait (line 2291);
  - drop admission (`drop_admitted`, `check_drop`, lines 2491–2498).
- `stream/transport.rs` (§2.3).

---

## 5. Dead modules and items

**Dead modules: none.**
- Run [14] uses bin targets as production roots, and every module is reached by the bin, by a test or by a
  harness.
- Run [15] (`deadmods.py`, top-level modules) finds no dead module and no orphan file.
- `keyhome::files` (`FileKeyBucket`, `FileKms`; 258 lines) is test-only: only the `log-measure` example and
  tests use it.

**What the keeper binary does not reach [14].** These are library-only (writer side) or test support:
- `stream::log::node` (438 lines), `memory` (364), `net` (61);
- all of `keyhome` (2,490 lines; reached only through `node`);
- `conformance::log` (1,698);
- `stream::log::fuzzing` (263; harness only).

`memory`, the in-memory keepers, is compiled into every build only because it is not gated.

**Dead private items: none [16].** The repository is lint-clean.

**`pub` items nothing in the repository names [17].** They are API at best:
- `transport::DnsDiscovery` (`src/stream/transport.rs:747`);
- `transport::environment_discovery` (`:810`);
- `DISCOVERY_ENV` (`:85`) and `KEEPERS_ENV` (`:87`), which are read only by `environment_discovery`;
- `logkeeper_contract::next::ForkBasis` (`contract/src/next/mod.rs:114`, with its impl).

**Test-only `pub` items [17].** These are 22 items, among them:
- `MemoryLog` (`contract/src/next/log/reference.rs:108`);
- `MemoryHints` (`hints.rs:199`), `MemoryRegisters` (`register.rs:84`) and `StaticDiscovery`
  (`transport.rs:772`);
- `check_drop` (`next/log/mod.rs:2498`);
- `history::InclusionProof` and `record_digest` (`history/src/proof.rs:71,42`). History's proof API has no
  production user in this repository.

---

## 6. Code closure [10] and the suspicions, checked

### 6.1 Code closure per crate (source KB reachable through normal dependencies)

| Crate | Own | Closure | Notes |
|---|---|---|---|
| `logkeeper-contract` | 279 | 279 | Leaf. About 106 KB is conformance and the reference implementation (§6.5) |
| `logkeeper-history` | 81 | 360 | 4.4× its own size, all of it the contract |
| `keyhome` | 113 | 393 | Through the optional `logkeeper` feature only |
| `logkeeper` | 586 | 1,060 | The whole workspace. 81 KB of it is history, reached only for `KeeperId` and two identity types |

### 6.2 `net` ⇄ `transport` cycle: refuted

There is no direct edge either way between `stream::log::net` and `stream::transport`. The real cycle is
`kwire` ⇄ `transport`, created by a defaulted trait method (`src/stream/kwire/mod.rs:63-71`). `net` reaches
`transport` only transitively through it (§2.2).

### 6.3 `keeper` as a hub: confirmed

It has 8 production users, the most of any module in `logkeeper`, and is 1,260 lines. Six of the users take only
message types, and the dependence creates the `keeper` ⇄ `wire` cycle (§2.1, §2.2).

### 6.4 Almost everything under `stream::log` is `pub mod`: confirmed

14 of 16 children are `pub`; the 2 private ones are test modules. Nothing outside the crate names 9 of the 14.
Of 139 `pub` items, 18 are named outside the crate (§2.4).

### 6.5 `history::kernel` holds the transport's `Caller`: confirmed, and worse

`history/src/kernel.rs` (20 lines) defines `Caller` and `IdentityId` and re-exports four contract types.
Nothing in `logkeeper-history` uses `kernel`. Its users are `transport` (`src/stream/transport.rs:39`), `kwire`
(`kwire/mod.rs:12`) and `net`'s tests.

The transport then converts this `Caller` to `keeper::Caller` (`src/stream/transport.rs:1373`), a second type
with the same role. The same crate also carries a second `KeeperId` (`history/src/lib.rs:23`). Callers convert
to it in `node.rs:259,313,371` and `net.rs:44`.

### 6.6 The contract mixes interface, reference implementation and conformance: confirmed

By bytes of `contract/src`:

| Part | Size | Files | Gated? |
|---|---|---|---|
| Interface | 106 KB + 26 KB + 7 KB + 5 KB + part of 12 KB + part of 16 KB | `next/log/mod.rs`, `rules.rs`, `next/mod.rs`, `keys.rs`, `identity.rs`, `segment_keys.rs` | — |
| Reference implementation | 40 KB | `next/log/reference.rs` (`MemoryLog`, `MemoryLogWorld`) | No. Re-exported at `next/log/mod.rs:47` |
| Test fixtures | about 150 lines | `TestIdentities`/`TestIdentity` (`identity.rs:125-275`) | No |
| Test fixtures | about 80 lines | `MemorySegmentKeys` (`segment_keys.rs:284-360`) | No |
| Conformance suite | 66 KB | `conformance/log.rs`, `conformance/log_history.rs` | Feature `conformance` |

`logkeeper`'s production module `stream::log::memory` builds on `TestIdentities` (`memory.rs:12`).

### 6.7 `contract/src/next/log/mod.rs` at about 3k lines: confirmed

It is 2,995 lines: 2,579 production and 416 test. It is the workspace's top module hub, with 20 users (§4).

### 6.8 Test fixtures wired into production modules: partly confirmed

- **`sealed_fixture`: confirmed.** It sits in the production module `src/stream/log/mod.rs:41-42`, as
  `#[cfg(any(test, feature = "fuzzing"))] pub(crate)`. Normal builds exclude it. Its users are `fuzzing.rs:87`
  and the test modules of `keeper`, `store` and `wire`.
- **`sign_seal`: refuted as a fixture.** `src/stream/log/mod.rs:205` is production code, called at
  `mod.rs:1227,1279,1934,2571`. It is a `pub` one-line wrapper over `BatchSeal::sign_batch`, and it is `pub`
  only for `fuzzing.rs:80,189` and the tests.
- **The fixture that matters is `TestIdentities`.** It is ungated and `pub`, it lives in the contract's identity
  module, and production-compiled `memory` and `reference` use it (§2.5).

### 6.9 Leftover namespaces (`stream::`, `next::`): confirmed

- **`stream::`.** `src/lib.rs` is `pub mod stream;` and nothing else. `src/stream/mod.rs` is 11 lines of
  `mod` declarations. As a result, every path into the crate says `crate::stream::` (57 times) or
  `logkeeper::stream::` (14).
- **`next::`.** `contract/src/lib.rs:21` does `pub use next::*`, and `contract/src/next/mod.rs:6` does
  `pub use crate::{BoxFuture, Lsn, MAX_APPEND_RECORDS}`, so each re-exports the other. Consumers write
  `logkeeper_contract::next::…` 83 times and root-level names 34 times. `next` is half namespace, half a
  196-line module of identity and record types.
- **`stream::log::identity`.** `src/stream/log/identity.rs` is a 5-line `pub use` of the contract's identity
  module. Only `transport` uses it (`transport.rs:383-586`).

---

## 7. Boundary fixes, ranked

The ranking is by structural effect per unit of work. None of these fixes changes the protocol or the wire
format.

| # | Fix | Effect |
|---|---|---|
| 1 | **Done in `f5ad3d8e`.** **One identity vocabulary, in the contract.**<br>• Delete `logkeeper_history::KeeperId` (`history/src/lib.rs:23`) and use the contract's.<br>• Move `kernel::{Caller, IdentityId}` (`history/src/kernel.rs`) next to `KeyDigest`/`Scope` in the contract, or into `transport`.<br>• Merge `keeper::Caller` (`keeper.rs:64`) with it, and delete the conversion at `transport.rs:1373` | • `logkeeper` drops its normal dependency on `logkeeper-history`; it keeps a dev dependency for `record_digest` in `tests.rs:1507`.<br>• History becomes a pure consumer-side library.<br>• 5 conversion sites go (`node.rs:259,313,371`, `net.rs:44`, `transport.rs:1373`).<br>• The `caller-not-in-history` and `one-keeper-id` rules pass |
| 2 | **Take the reference implementation and the fixtures out of the interface.** Put `next/log/reference.rs` (`MemoryLog`), `TestIdentities` (`identity.rs:125-275`) and `MemorySegmentKeys` (`segment_keys.rs:284-360`) behind one feature such as `reference`, alongside `conformance`, or in a `logkeeper-contract-testkit` crate. Gate `stream::log::memory` the same way | • About 50 KB stops compiling into the keeper.<br>• The contract crate becomes the interface.<br>• `fixtures-out-of-production` passes |
| 3 | **Done in `0ef7d29d`.** **Give the segment-wire vocabulary its own module.** Move `SegRequest`, `SegReply`, `SegRefusal`, `SegState`, `Event` and `wire::MAX_RECORDS` out of `keeper.rs` into `stream::log::proto` or similar. `keeper`, `wire`, `port`, `net`, `memory` and `store` depend on it | • Breaks `keeper` ⇄ `wire`.<br>• `keeper`'s fan-in drops from 8 to 3 (`memory`, `store` and `fuzzing` need `Segments`).<br>• The 1,260-line state machine is no longer what every adapter imports |
| 4 | **Done in `d7c84aeb`.** **Break `kwire` ⇄ `transport`.** Remove the defaulted `Transport::renew(NodeIdentity)` (`src/stream/kwire/mod.rs:63-71`) from the kwire trait. Either renewal becomes a method of transport's concrete client, or `renew` takes a kwire-owned type | • `kwire` becomes the layer under `transport`.<br>• `net` stops reaching `transport` transitively |
| 5 | **Shrink and flatten `logkeeper`'s `pub` surface.**<br>• Make the 9 `stream::log` children nothing outside names `pub(crate)`. Keep `pub` what the bin, tests, examples, fuzz or other repositories use: `keeper` (or `proto`, after fix 3), `memory` (gated), `net`, `node`, `register`, `fuzzing`, `transport`, `durability`.<br>• Re-export the API at the crate root, as `keyhome` does, and drop the `stream::` level | • The 139 `pub` items shrink toward the 18 named outside today, plus the `node` API.<br>• The module tree states the API |
| 6 | **Split `Log`** (`src/stream/log/mod.rs:445`, 46 methods and 2,077 lines). Make submodules for append and seal, fence and recovery (`recovery.rs` already holds part), checkpoint and drop, and keeper-set config | `stream/log/mod.rs` shrinks from 2,740 lines to a facade |
| 7 | **Split `contract/src/next/log/mod.rs`** (2,579 production lines). Make `chain` (digest math, lines 961–993), `root` (`root_digest`, `RootFetch`, lines 1624–1642), `api` (`LogApi`, line 2291) and `drop` (admission, lines 2491+). Move `sealed_masking` from `segment_keys` to `Record`'s module | • The top hub becomes several small hubs.<br>• Breaks `next` ⇄ `segment_keys` |
| 8 | **Remove the leftover namespaces and shims.**<br>• Drop `next` as a path level, or the mutual re-export (`contract/src/lib.rs:21` ↔ `next/mod.rs:6`).<br>• Delete `stream::log::identity` (`identity.rs`) and import the contract's identity in `transport`.<br>• Make `sign_seal` `pub(crate)`, with `fuzzing` re-exporting what it needs | One path per item |
| 9 | **Split `transport`** (1,391 lines, fan-out 15) into server, client and discovery, and identity. Delete or wire up the 5 unnamed `pub` items: `DnsDiscovery`, `environment_discovery`, `DISCOVERY_ENV`, `KEEPERS_ENV` and `ForkBasis` | Each part has one reason to change |
| 10 | **Break keyhome's `home` → `keyring` → `lineage` → `home` cycle.** Move `keyring::RETRIES` (used at `home.rs:134`) or `KeyHome`'s use in `lineage.rs:8` | Cycle-free keyhome |

Fixes 1–4 are each a single-commit move. Fix 1 is the only one that changes a `Cargo.toml` edge. Fixes 2 and 5
change what downstream repositories import, so they need a heads-up to consumers.

---

## 8. Limits

- Everything reasons by name, not type. It can miss a use: a method call through a value names no module. Two
  types with one name in one crate are merged in [11]; `In` is flagged there.
- In run 13, "named outside" covers this repository only. Other repositories that link `logkeeper` by path may
  name more of the `pub` surface.
- Module line counts are a module's own lines: its file or inline body, minus its inline children.

---

## 9. After fixes 1, 3 and 4

Measured with `tools/crate-graph/run.sh -r d7c84aeb`. None of the three changes the wire format or removes a
public path: every moved item is re-exported where it was.

| Fix | Commit | What moved |
|---|---|---|
| 1 | `f5ad3d8e` | `Caller` and `IdentityId` moved to `logkeeper_contract::next`, beside `KeyDigest`, `NodeId` and `Scope`. The contract is the one module below every user: the transport derives a caller, the keeper (log core, which may not name the transport) decides on it, and `kwire` names `IdentityId`. `keeper::Caller` is now a re-export of that type, so it carries `node` and `scope: {cell, pool}`. `logkeeper_history::KeeperId` and `logkeeper_history::kernel` re-export the contract's types. The 5 conversion sites are gone. `logkeeper-history` is a dev-dependency of `logkeeper` (for `record_digest` in `tests.rs`), and `stream` no longer enables `logkeeper-history/serde` |
| 3 | `0ef7d29d` | `stream::log::proto` (210 lines, contract-only) holds `SegRequest`, `SegReply`, `SegRefusal`, `SegState`, `Event`, `seal_verifies` and `MAX_RECORDS`. `keeper` and `wire` re-export them, because those paths are public and RTDB names `keeper::{SegRefusal, SegReply, SegRequest}` |
| 4 | `d7c84aeb` | `stream::certificate` (267 lines, `stream` feature) holds `NodeIdentity` with its loading and naming methods, plus `Named`, `named`, `caller`, `CallerError` and `CA_ENV`. It names neither kwire nor transport. The transport keeps `connector`/`acceptor` in its own `impl NodeIdentity` and re-exports the moved items. `Transport::renew` keeps its signature and default, because RTDB calls it on `dyn Transport` |

| Metric | Before (`262667ae`) | After (`d7c84aeb`) |
|---|---|---|
| Crate edges | `logkeeper → logkeeper-history` normal | dev only (1 ref, `record_digest`) |
| `logkeeper` code closure | 1,060 KB | 985 KB |
| Module cycles, ancestor edges excluded | 5 | 3: `kwire::codec` ⇄ `kwire::frame`, `contract::next` ⇄ `segment_keys`, keyhome's `home → keyring → lineage` |
| Module cycles, all production edges | 4 | 3 |
| `stream::log::keeper` production users | 8, 1,260 lines | 4: `memory`, `store`, `fuzzing` (`Segments`), and `transport` (`DEFAULT_EXPIRY_MS`); 1,061 lines |
| `stream::log::proto` production users | — | 9 |
| `stream::transport` | 1,391 lines, fan-in 3 | 1,149 lines, fan-in 2, fan-out 15 |
| `logkeeper` modules (pub-reachable) | 26 (22) | 28 (24) |
| `logkeeper` `pub` items incl. re-exported (named outside) | 139 (18) | 138 (18) |
| `logkeeper` `pub use` | 10 | 24 |
| Rules violated (run 13 output) | 6 rules, 14 edges, counting the 2 fuzz-harness edges §2.5 treats as by design | 2 rules, 6 edges: `fixtures-out-of-production` (4, fix 2) and `production-not-fuzzing` (2: the fuzz harness edges, by design) |

`caller-not-in-history`, `one-keeper-id`, `keeper-not-codec` and `kwire-not-transport` now pass.
`stream::log::net` no longer reaches `transport` through `kwire`.

---

## 10. Target (endgame)

This is where the crate graph is going, written as a measured target. `crate-graph/rules/endgame.json`
holds the target crates, the waves, the module → crate map and the rules below. The vendored tool scores
them (`python3 -I tools/crate-graph/crate-graph endgame`, or `endgame.txt` of a full `run`). See §10.7 for
how a wave gates on it.

### 10.1 Principle

Split a crate only where the split buys one of three things:

- **a distinct consumer**: RTDB, an auditor and the deploy each link only what they use;
- **a trust property**: what the keepers never link (keys, the client), and what the safety proofs cover;
- **stability**: vocabulary that changes rarely, kept apart from code that changes often.

A split that buys none of these is not made. Nine production crates and one dev-only test kit meet that bar.

### 10.2 Target crates

| Crate | One job | Depends on |
|---|---|---|
| `logkeeper-law` | Pure safety rules (genesis_step, installs, cas outcome, committed_verdict, certificate_admits, drop_covers, roll_due, masking_bound, witness median, fence quorum) | nothing: no async, no I/O; Verus proves the shipped crate |
| `logkeeper-contract` | Vocabulary: head, segment, checkpoint, basis {Empty, Checkpoint, Fork, Reroot, Lost}, sign(SignKind), identity {Caller, Scope, KeeperId}, keys (sealed format, K_S paths), api and role traits, error | law; no tokio, no I/O |
| `logkeeper-proto` | Wire: SegRequest/SegReply/SegRefusal/SegState/Event, kwire frame and codec, versioning | contract; fuzzed, no tokio |
| `logkeeper-net` | TLS, certificate (NodeIdentity), connections, Transport trait | proto |
| `keyhome` | K_S, pool KEK, lineage, custody, KMS/bucket adapters behind features | contract |
| `logkeeper-history` | Offline verifier of history, feed and checkpoint proofs | contract, law only |
| `logkeeper-keeper` | Server core: segments state machine (`core`), store + WAL and durability (`store`), witness signing | law, contract, proto |
| `logkeeper` | Client: Log (writer, reader, feed, checkpoint), head register, hints and placement, recovery pacing (admission, reseal queue) | law, contract, proto, net |
| `logkeeper-server` | Binary (`logkeeper`): config, env, hint publishing, metrics, wiring | keeper, net |
| `logkeeper-testkit` | MemoryLog reference, MemoryKeepers, MemorySegmentKeys, TestIdentities, conformance, chaos and fuzz harnesses | all; dev-dependency ONLY |

Consumers:

- RTDB imports only `logkeeper`, `logkeeper-contract` and `keyhome`, plus `logkeeper-testkit` as a
  dev-dependency.
- Auditors use `logkeeper-history`.
- The deploy runs `logkeeper-server`.

### 10.3 Diagram

```mermaid
flowchart TB
    subgraph USERS["Consumers"]
        direction LR
        RTDB["<b>RTDB</b><br/>db · multi · adapter<br/><i>imports: logkeeper, contract, keyhome</i>"]
        RTDBT["<b>RTDB tests / e2e</b>"]
        AUD["<b>Auditor / stateless reader</b><br/>verifies feeds & checkpoints"]
        OPS["<b>Deploy</b><br/>keeper fleet, one per zone"]
    end
    subgraph TCB["Trusted core: no deps · no async · no I/O · Verus proves the shipped crate"]
        LAW["<b>logkeeper-law</b><br/>genesis_step · installs · cas_outcome<br/>committed_verdict · certificate_admits<br/>drop_covers · roll_due · masking_bound<br/>witness_median · fence quorum"]
    end
    subgraph VOCAB["Vocabulary: changes rarely, no tokio, no I/O"]
        CONTRACT["<b>logkeeper-contract</b><br/>head · segment · checkpoint<br/>basis {Empty, Checkpoint, Fork, Reroot, Lost}<br/>sign(SignKind) · identity {Caller, Scope, KeeperId}<br/>keys (sealed format, K_S paths) · api and role traits · error"]
    end
    subgraph PLUMB["Shared plumbing"]
        PROTO["<b>logkeeper-proto</b><br/>SegRequest · SegReply · SegRefusal<br/>SegState · Event · kwire frame/codec<br/>versioning · <i>fuzzed, no tokio</i>"]
        NET["<b>logkeeper-net</b><br/>TLS · certificate (NodeIdentity)<br/>connections · Transport trait"]
    end
    subgraph CLIENT["Client side: holds keys, sees plaintext"]
        LOG["<b>logkeeper</b> (client)<br/>Log: writer · reader · feed · checkpoint<br/>register (head CAS) · hints/placement<br/>witness · roll/reseal · recovery pacing"]
        KEYHOME["<b>keyhome</b><br/>K_S · pool KEK · lineage · custody<br/>adapters: aws-kms · files · object-store"]
    end
    subgraph SERVER["Server side: ciphertext only, holds no keys"]
        KEEPER["<b>logkeeper-keeper</b><br/>segments state machine (decide)<br/>store + WAL · durability<br/>witness signing"]
        BIN["<b>logkeeper-server</b> (bin)<br/>config · env · hints · metrics · wiring"]
    end
    subgraph VERIFY["Minimal verifier: closure = {contract, law}"]
        HIST["<b>logkeeper-history</b><br/>history / feed / checkpoint proofs"]
    end
    subgraph DEV["Dev-only: never in a production closure"]
        TESTKIT["<b>logkeeper-testkit</b><br/>MemoryLog (reference) · MemoryKeepers<br/>MemorySegmentKeys · TestIdentities<br/>conformance suite · chaos · fuzz"]
    end
    subgraph EXT["Outside the process"]
        S3H[("Object storage<br/>head registers (CAS)")]
        S3K[("Key bucket<br/>keys/&lt;domain&gt;/seg/&lt;S&gt;")]
        KMS[("KMS<br/>wraps pool KEK")]
        NVME[("Keeper NVMe<br/>ciphertext WAL")]
    end
    CONTRACT --> LAW
    PROTO --> CONTRACT
    NET --> PROTO
    KEYHOME --> CONTRACT
    HIST --> CONTRACT
    HIST --> LAW
    LOG --> NET
    LOG --> PROTO
    LOG --> CONTRACT
    LOG --> LAW
    KEEPER --> PROTO
    KEEPER --> CONTRACT
    KEEPER --> LAW
    BIN --> KEEPER
    BIN --> NET
    RTDB --> LOG
    RTDB --> CONTRACT
    RTDB --> KEYHOME
    AUD --> HIST
    OPS --> BIN
    TESTKIT -.-> LOG
    TESTKIT -.-> KEEPER
    TESTKIT -.-> KEYHOME
    TESTKIT -.-> CONTRACT
    RTDBT -.->|dev-dependency| TESTKIT
    LOG ==>|"kwire over TLS"| BIN
    LOG ==>|"CAS heads"| S3H
    KEYHOME ==>|"create-only K_S"| S3K
    KEYHOME ==>|"wrap / unwrap KEK"| KMS
    KEEPER ==>|"append · fsync"| NVME
    KEEPER --x|"✗ R1 keepers hold no keys"| KEYHOME
    KEEPER --x|"✗ R2 server never links client"| LOG
    LOG --x|"✗ R2 client never links server"| KEEPER
    LAW --x|"✗ R3 law has no deps"| CONTRACT
    HIST --x|"✗ R4 verifier stays minimal"| PROTO
    BIN --x|"✗ R5 no test code ships"| TESTKIT
    classDef core fill:#1f3b2c,stroke:#3fb950,color:#e6ffe6,stroke-width:2px
    classDef vocab fill:#1d2f4a,stroke:#58a6ff,color:#e6f0ff
    classDef plumb fill:#2a2a3d,stroke:#a371f7,color:#f0e6ff
    classDef client fill:#3d2a1a,stroke:#f0883e,color:#fff0e0
    classDef server fill:#3d1a1f,stroke:#f85149,color:#ffe6e6
    classDef verify fill:#1a3d3b,stroke:#39c5bb,color:#e0fffb
    classDef dev fill:#2d2d2d,stroke:#8b949e,color:#c9d1d9,stroke-dasharray:5 5
    classDef ext fill:#111,stroke:#666,color:#bbb
    classDef user fill:#24292f,stroke:#d29922,color:#fff8e0
    class LAW core
    class CONTRACT vocab
    class PROTO,NET plumb
    class LOG,KEYHOME client
    class KEEPER,BIN server
    class HIST verify
    class TESTKIT dev
    class S3H,S3K,KMS,NVME ext
    class RTDB,RTDBT,AUD,OPS user
```

### 10.4 Rules

A closure follows normal and build dependencies between workspace members, optional ones included. Each
rule ends **pass**, **fail** or **pending**, with its evidence. A rule is pending while a crate it needs is
not a workspace member, or while the wave that turns it on is not done. A pending rule is still measured,
but it never gates. The IDs are those of `crate-graph/rules/endgame.json`.

| # | Rule | Checked as | Turns on |
|---|---|---|---|
| R1 | **Keepers hold no keys.** | `R1`: the closures of `logkeeper-keeper` and `logkeeper-server` hold neither `keyhome` nor `logkeeper` | when keeper and server exist (wave 4) |
| R2 | **Client and server never link each other.** | `R2a`: the closure of `logkeeper` holds neither keeper nor server. `R2b`: the closures of keeper and server do not hold `logkeeper` | when keeper exists (wave 4) |
| R3 | **`law` has no dependencies**, internal or external, beyond `core` and `std`; no tokio | `R3`: no normal or build dependency at all; no tokio of any kind; no `async`, `tokio` or `std::{fs,net,io,thread,process}` in its non-test source | when law exists (wave 2) |
| R4 | **`history`'s closure is exactly {contract, law}** | `R4` | when law exists (wave 2) |
| R5 | **No production closure contains `testkit`**: it is a dev-dependency everywhere | `R5`: no member depends on it except as a dev-dependency. `R5b` (gates since wave 5; reported only before): the `fixtures-out-of-production` module rule has no violating edge. keyhome's `MemoryKms`, `MemoryKeyBucket`, `FileKms` and `FileKeyBucket` are production code (RTDB's standalone mode), so edges into keyhome are exempt (`except_to`, with its reason) | when testkit exists (wave 1) |
| R6 | **One owner per concept.** Identity types are defined only in contract, wire types only in proto, certificate types only in net | `R6a`: `Caller`, `Scope`, `KeeperId`, `IdentityId`, `NodeId` and `KeyDigest` are defined in contract and nowhere else, and the module rules `one-keeper-id` and `caller-not-in-history` hold. `R6b`: `SegRequest`, `SegReply`, `SegRefusal`, `SegState` and `Event` likewise in proto. `R6c`: `NodeIdentity`, `Named` and `CallerError` likewise in net | `R6a` now; `R6b` and `R6c` when proto and net exist (wave 3) |
| R7 | **Narrow surfaces.** Each crate has a deliberate root facade, and the old stream and next namespaces are gone | `R7a`: no library module path holds a `stream` or `next` segment. `R7b`: every `pub` item that something outside its crate names is exported at the crate root, or by a namespace the rule declares with its reason (`namespaces`: proto's `wire` and `kwire`, the test kit's `conformance` and `fuzzing`) | wave 5 |
| R8 | **Shape.** Depth ≤ 4, zero module cycles, and no `pub` item that nothing outside its crate names | `R8a`: the longest dependency chain between production crates has at most 4 edges (see below). `R8b`: no module cycle over production use edges. `R8c` (a measured count with a target of 0, reported, never gates): `pub` items nothing outside their crate names, over the production crates, less those the rule declares API with a reason (`api`: named by RTDB, or deliberate) | `R8a` now; `R8b` and `R8c` at wave 5 |

**R8a's limit is the design's own longest chain.** The target diagram's longest chains are
server → keeper → proto → contract → law and logkeeper → net → proto → contract → law: 4 edges, 5 crates.
R8a's limit is exactly that, 4, so any layer the design does not have fails it. It counts normal and build
edges between the `production` crates of `crate-graph/rules/endgame.json` only (`"over": "production"`): the dev-only
test kit depends on every crate, so counting it would add one edge to every chain without adding a layer (in
the diagram its edges are dotted). Before wave 3 R8a counted every member, test kit included, and measured
testkit → logkeeper → keyhome → contract → law; after wave 3 the production chain is
logkeeper → net → proto → contract → law, and the scorecard prints it.

### 10.5 Module → crate migration map

| Before the crate split | Wave destinations |
|---|---|
| `contract/src/rules.rs`, `src/stream/log/rules.rs` | `logkeeper-law` |
| `contract/src/next/log/mod.rs` | `logkeeper-contract`, split into head, segment, checkpoint, basis, sign, identity, keys and api |
| `contract/src/next/log/reference.rs`, `contract/src/conformance/`, `test_support`, `MemorySegmentKeys`, `TestIdentities`, `src/stream/log/{memory,fuzzing}` | `logkeeper-testkit` |
| `src/stream/log/{proto,wire}`, `src/stream/kwire` | `logkeeper-proto` |
| `src/stream/{transport,certificate}`, `src/stream/log/net` | `logkeeper-net`; what wave 3 left (below) went to `logkeeper` and `logkeeper-server` at wave 4 |
| `src/stream/log/{keeper,store}`, `src/stream/durability` | `logkeeper-keeper` (`core`, `store`, `store::durability`) |
| `src/stream/log/{mod (Log),register,hints,node,recovery,admission}` | `logkeeper` |
| `src/main.rs`, `src/stream/metrics`, `src/stream/transport`'s serving loop, `tests/deploy_config.rs` | `logkeeper-server` (`deploy/` itself stays at the root) |
| `src/stream/log/hints`'s record format | `logkeeper-proto` (`hint`) |

`crate-graph/rules/endgame.json` holds this map as module paths (`map`, longest prefix wins) and items (`items`). A
module no entry names stays in its own crate when that crate is a target crate: `keyhome`, `history`, and in
`logkeeper` the `port` client seam. One entry is not in the list above: `src/stream/log/identity.rs`, a 5-line
shim of the contract's identity, maps to the contract, which means: delete it. The scorecard lists every
production module with its lines, where it is and where it goes; progress is the share of those lines already
in their target crate.

Wave 3 split three modules at the seams the map could not see, and `crate-graph/rules/endgame.json` maps what is left:

- `src/stream/transport.rs` kept the keeper's `Config` and serving loop (`Config::serve`: segment store,
  identity reload task, hints, metrics, accept loop) and `render_metrics`. They need the keeper's
  `SegmentStore`, so they map to `logkeeper-server` (wave 4). The connection itself
  (`logkeeper_net::serve_connection`: TLS accept, ALPN, caller, cell gate, pipelined answers) moved to net,
  and reaches the keeper only through `logkeeper_net::SegmentService`, which `SegmentStore` implements.
- `src/stream/log/net.rs` kept `TransportPort`, the Log's `KeeperPort` adapter: the port is the client seam,
  so it maps to `logkeeper`. Its wire glue (encode, call, decode) moved to `logkeeper_net::segment::call`.
- `src/stream/kwire` split at I/O: frames, codec, layout and reassembly are pure and went to proto; reading
  and writing them on a stream, the `Transport` trait and `TransportError` went to net. What is left is a
  2-line re-export of `Transport` for RTDB (§10.9), mapped to net and removed at wave 5.

Wave 4 split the keeper and the server out of the client:

- `logkeeper-keeper` (`keeper/`) holds the state machine as `core` (`src/stream/log/keeper.rs`, with its
  randomized law tests as `core::law_tests`) and its I/O as `store` (`src/stream/log/store.rs`: the WAL and the
  witness file) and `store::durability` (`src/stream/durability.rs`: `SyncMode`, file syncs). `core` does no I/O
  and reads no clock: `store` gives it the time and persists every event it returns. The crate root re-exports
  `Segments`, `Caller`, `SegmentStore`, `StoreSettings`, `SyncMode`, `wall_us` and the constants. It depends on
  law, contract and proto only; `SyncMode` reads from JSON under its feature `serde`.
- `logkeeper-server` (`server/`) is the binary, still named `logkeeper` (`[[bin]] name = "logkeeper"`), with
  the same CLI (`keeper --config FILE [--parent-stdin]`, `--build-revision`, `--verify-image-revision`) and
  environment. Its library holds `config` (`Config`, `HintConfig`), `serve` (`Config::serve`), `metrics`
  (including `render_metrics`), and `hints` (the publishing side, below). `net`'s `SegmentService` is
  implemented on `service::KeeperService(Arc<SegmentStore>)`: both the trait and the store are foreign to the
  server, so a newtype carries the impl, and the keeper does not link net. `tests/deploy_config.rs` moved with
  it. `deploy/` stays at the root: external Terraform sources `//deploy/terraform/logkeeper-cluster` by path.
  `deploy/build-binaries.sh` now builds `-p logkeeper-server --bin logkeeper`; the image, its path
  (`/usr/local/bin/logkeeper`) and its entry point are unchanged.
- Hints split by role. The record (`KeeperHint`, `HintState`, `hint_key`, `hint_prefix`, the `v5` bytes) is
  pure and went to `logkeeper_proto::hint`. The client keeps listing (`HintStore`, `MemoryHints`, `S3Hints`,
  `keeper_set`) and re-exports the record at `stream::log::hints`. The server's `hints` holds the
  publishing side: `Advertiser`, `publish_local`, and an `S3Hints` that only puts.
- `recovery` and `admission` stay in the client, against the earlier map: `ResealQueue` drives the client's
  `Log::reseal` after a zone loss (it names `Log`), and admission paces the client's shared resources (key-home
  fetches, the reseal storm). Moving them would make the keeper link the client (R2). The map now sends them
  to `logkeeper`.
- What stays in the client for RTDB (§10.9): `stream::log::keeper` (3 lines: the proto wire types and the
  contract's `Caller`) and `stream::transport` (2 lines: four net items). Both map to the crate they re-export
  and go at wave 5.
- `logkeeper-testkit` depends on the keeper: `MemoryKeepers` and the fuzz harness (`fuzzing`, which the
  cargo-fuzz `segment_request` target runs) step `logkeeper_keeper::Segments`. Test-only edges: the client's
  dev-dependencies name the keeper (its `log::net` tests run real stores) and the server (the `log-measure`
  example runs real keepers); the server's serving tests reach it through `logkeeper_net::segment::call`
  directly, not through the client. R1 and R2 count normal and build edges only (§10.4).

Wave 5 narrowed the surfaces; nothing moved between crates:

- The contract's `next::log` (`next/log/mod.rs`, about 3k lines, with `next/mod.rs`, `next/log/{identity,keys}.rs`
  and `segment_keys.rs`) is twelve private modules under the root, which re-exports the vocabulary:
  `sign`, `identity`, `codec` (crate-private byte helpers), `segment`, `checkpoint`, `basis`, `genesis`, `head`,
  `error`, `verify`, `api`, `keys`. Each names only the ones before it (R8b). `LogError` names `Head`, which names
  nearly every type, so the checks that answer with a `LogError` (`Checkpoint::{sealed, committed,
  committed_from, verify}`, `FenceCertificate::{check, check_for, admits, admits_for}`, `RootBasis::{check,
  fold}`, `Head::check_basis`) are `impl` blocks in `verify`. `sealed_masking` and `ciphertext_leaf` moved from the
  key module to `segment`, beside `Record` and the chain.
- The client's `stream::log` is the crate root: `src/log.rs` (the `Log`) and its former children are private
  modules, and `src/lib.rs` is the API. The RTDB shims (`stream::transport`, `stream::kwire`,
  `stream::log::keeper`, `stream::log::identity`, the client's and the server's hint re-exports) are gone.
- Every other crate's modules are private, its root the API, except four declared namespaces (R7b):
  `logkeeper_proto::{wire, kwire}`, two codecs whose functions share names, and
  `logkeeper_testkit::{conformance, fuzzing}`. No crate re-exports another's items any more (history's contract
  re-exports, the keeper's `Caller`, the server's `SyncMode`): one owner per concept.
- `net`'s `Transport` trait left `kwire` for a new private `client` module: `Transport::renew` names the
  certificate's `NodeIdentity`, which put the frame layer beside the TLS transport (`kwire-not-transport`).
- keyhome's cycle `home -> keyring -> lineage -> home` went with `RETRIES`, which now lives in `home`.

### 10.6 Waves

| Wave | Content | Turns on | Status | Commit |
|---|---|---|---|---|
| 1 | `logkeeper-testkit` | R5, R5b | done | `93d82c50` |
| 2 | `logkeeper-law`: one copy of the rules; Verus moves to the real crate | R3, R4 | done | `5c028ee5` |
| 3 | `logkeeper-proto` + `logkeeper-net` | R6b, R6c | done | `17f5c757` |
| 4 | keeper + server split | R1, R2 | done | `475ea5c1` |
| 5 | surfaces: `pub(crate)`, facades, drop `stream::` and `next::` | R7, R8b, R8c | done | `fa3e7915`, `f2ad34dc`, `0b4db883`, `859266e5`, `d993ef68`, `c0dbc8e8`, `8ee42e2d`, `1863d6e8` |

### 10.7 How a wave gates

1. Land the wave's crates and moves. A new crate turns on the rules that require it.
2. Set the wave's `status` to `"done"` in `crate-graph/rules/endgame.json`. That turns on the rules
   gated on the wave.
3. Commit, then run `python3 -I tools/crate-graph/crate-graph endgame --enforce`. It reads the committed
   `HEAD` (uncommitted changes are never measured) and exits 1 when an enforced rule that is not pending
   fails, and names the rules on its last line. Push only on exit 0 (the pre-push hook runs it).
   `crate-graph endgame --enforce --wave <n>` scores as if waves 1..n were done, which shows what is left
   before marking a wave done. `crate-graph check` also gates the boundary policy and the module rules.
4. Fill in the wave's row in §10.6, the RTDB rows in §10.9, and the scorecard in §10.8.

### 10.8 Status

This section records the wave 5 snapshot. See the [implementation map](endgame/IMPLEMENTATION.md)
for the current source layout.

Measured with `tools/crate-graph/run.sh --enforce endgame` after wave 5 at `1863d6e8` (exit 0): 10 of 10 target
crates exist and all 15 rules pass (R8c is report-only); none is pending. The vendored tool
(`crate-graph endgame --enforce`, v0.2.0) gives the same scorecard on the commit that switched to it; its
newer module graph sees the contract's integration tests name `check_drop` and `HEAD_TAG`, so R8c counts 66
declared API items there instead of 68. 100% of the mapped lines (20,812 of
20,812; test modules left out) sit in their target crate. Module cycles (R8b): 2 before wave 5 (keyhome's
`home -> keyring -> lineage`, and the contract's `next -> next::log -> next::log::identity -> segment_keys`),
0 after. Unnamed `pub` items (R8c, production crates): 101 before wave 5, 0 after, with 68 more declared API in
`crate-graph/rules/endgame.json` (below).

| Target crate | Exists | Lines in place | Lines to move in |
|---|---|---:|---:|
| `logkeeper-law` | yes | 1,237 | 0 |
| `logkeeper-contract` | yes | 3,534 | 0 |
| `logkeeper-proto` | yes | 1,505 | 0 |
| `logkeeper-net` | yes | 1,350 | 0 |
| `keyhome` | yes | 1,896 | 0 |
| `logkeeper-history` | yes | 894 | 0 |
| `logkeeper-keeper` | yes | 1,629 | 0 |
| `logkeeper` | yes | 4,047 | 0 |
| `logkeeper-server` | yes | 644 (95 of them the `logkeeper` binary) | 0 |
| `logkeeper-testkit` | yes | 4,076 | 0 |

Code closure after wave 5 (KB, own / closure, [10]): `logkeeper-law` 62 / 62, `logkeeper-contract` 129 / 191,
`logkeeper-proto` 58 / 249, `logkeeper-net` 66 / 315, `keyhome` 113 / 305, `logkeeper-history` 80 / 271,
`logkeeper-keeper` 95 / 344, `logkeeper` 160 / 590, `logkeeper-server` 46 / 457. Wave 5 moved no code between
crates; the contract's own size grew by its new module headers and docs.

**The facades after wave 5** (each crate's public paths; everything else is private or crate-private):

- `logkeeper_law` (52): `admits_append`, `after_cas`, `AfterCas`, `Answer`, `answer`, `Break`, `break_on`, `CasOutcome`, `certificate_admits`, `ClockJump`, `Combined`, `commit_after`, `committed_verdict`, `CommittedVerdict`, `count_at_most`, `digest_eq`, `drop_covers`, `drop_end`, `expires`, `fence_end`, `fence_wait`, `fenced_after`, `FenceEnd`, `genesis_step`, `GenesisStep`, `held_prefix`, `in_scope`, `installs`, `is_member`, `masking_bound`, `masking_of`, `masking_step`, `may_store`, `MemberAnswer`, `needs_reseal`, `orphan_deletable`, `repair_keeps`, `roll_due`, `seal_covers`, `seen_before`, `Summary`, `summary_join`, `summary_of`, `trim_base`, `trim_through`, `TrimOutcome`, `witness_inliers`, `witness_median`, `witness_time`, `WitnessInliers`, `writer_authorized`, `writer_may_append`
- `logkeeper_contract` (99): `admit_drop`, `Answer`, `Appended`, `BATCH_SEAL_BYTES`, `BatchSeal`, `BoxFuture`, `Caller`, `CellId`, `chain_base`, `chain_fold`, `chain_fold_leaves`, `chain_link`, `chain_step`, `check_drop`, `Checkpoint`, `CheckpointError`, `CheckpointEvidence`, `ciphertext_leaf`, `D_SEG`, `DbId`, `DbRef`, `Digest32`, `drop_admitted`, `DurablePoint`, `ED25519`, `EMPTY_CHAIN`, `Feed`, `feed_via`, `FenceCertificate`, `FetchedRoot`, `fork_chain`, `ForkBasis`, `Fresh`, `Head`, `HEAD_TAG`, `HeadRecord`, `HeadVersion`, `IdentityId`, `IdentitySignature`, `IdentitySigner`, `IdentityVerifier`, `KeeperId`, `kek_path`, `Key32`, `KeyDigest`, `L_KEY`, `leaf_digest`, `LOG_FORMAT`, `LogApi`, `LogError`, `LogResult`, `LossEvidence`, `Lsn`, `MASKING_LEN`, `MAX_APPEND_RECORDS`, `MAX_SCOPE_NAME`, `MAX_SEGMENT_RECORDS`, `MAX_WITNESS_STEP`, `Member`, `MEMBERS`, `Next`, `NodeId`, `NoRoots`, `open_record_payload`, `Page`, `payload_aad`, `PAYLOAD_TAG`, `PoolId`, `Predecessor`, `Query`, `QUORUM`, `Record`, `roll_due`, `root_digest`, `RootBasis`, `RootFetch`, `Scope`, `seal_record_payload`, `seal_record_payload_with_nonce`, `sealed_masking`, `segment_key_path`, `SegmentGenesis`, `SegmentHeader`, `SegmentId`, `SegmentKey`, `SegmentKeyError`, `SegmentKeys`, `SegmentRef`, `Signature`, `signed_bytes`, `signed_message`, `SignedFenced`, `SignedWitness`, `Signer`, `SignKind`, `TimeWitness`, `verify_signature`, `Versioned`, `Witnessed`
- `logkeeper_proto` (11): `Event`, `hint_key`, `hint_prefix`, `HintState`, `KeeperHint`, `MAX_RECORDS`, `seal_verifies`, `SegRefusal`, `SegReply`, `SegRequest`, `SegState`
- `logkeeper_proto::wire` (7): `decode_event`, `decode_reply`, `decode_request`, `encode_event`, `encode_reply`, `encode_request`, `VERSION`
- `logkeeper_proto::kwire` (19): `ALPN`, `assemble`, `Assembly`, `decode_reply`, `decode_request`, `Decoder`, `encode_reply`, `encode_request`, `frame_len`, `MAX_FRAME_BYTES`, `physical_frames`, `PhysicalFrame`, `read_reply_body`, `read_request_body`, `Reassembly`, `Reply`, `reply_body`, `Request`, `request_body`
- `logkeeper_net` (22): `answer_segment`, `CA_ENV`, `CaIdentityVerifier`, `call`, `caller`, `CallerError`, `connect`, `Discovery`, `DISCOVERY_ENV`, `DnsDiscovery`, `environment_discovery`, `KEEPER_PORT`, `KEEPERS_ENV`, `Named`, `named`, `NodeIdentity`, `ReloadingIdentity`, `SegmentService`, `serve_connection`, `StaticDiscovery`, `Transport`, `TransportError`
- `keyhome` (34): `AwsKms`, `BootClock`, `Error`, `FileKeyBucket`, `FileKms`, `Key32`, `KeyBucket`, `KeyHome`, `Keyring`, `KEYRING_FORMAT`, `KeyringName`, `Keyrings`, `Kms`, `L_KEY`, `Leaf`, `LeaseClock`, `LineageId`, `LineageSecrets`, `MemoryKeyBucket`, `MemoryKms`, `OBJECT_BITS`, `ObjectStoreBucket`, `open`, `PAGE_BITS`, `PageKey`, `Precondition`, `Result`, `seal`, `secondary_repair_stuck`, `SECONDARY_REPAIR_STUCK_TOTAL`, `SegmentKeys`, `Successor`, `Tag`, `Versioning`
- `logkeeper_history` (9): `Anchor`, `InclusionProof`, `leaf_steps`, `MAX_PROOF_ITEMS`, `PROOF_TAG`, `ProofError`, `record_digest`, `Step`, `Verified`
- `logkeeper_keeper` (7): `DEFAULT_EXPIRY_MS`, `Segments`, `SegmentStore`, `StoreSettings`, `SyncMode`, `wall_us`, `WallClock`
- `logkeeper` (27): `Condition`, `ConfiguredKeeper`, `head_key`, `HintDiscovery`, `HintStore`, `keeper_set`, `KeeperDirectory`, `KeeperPort`, `KeeperSet`, `KeyHomeConfig`, `Log`, `LogConfig`, `MemoryHints`, `MemoryRegisters`, `NodeConfig`, `Objects`, `Pacing`, `PortError`, `RegisterError`, `RegisterFaults`, `RegisterStore`, `ResealQueue`, `S3Hints`, `S3Registers`, `sign_seal`, `Tag`, `TransportPort`
- `logkeeper_server` (2): `Config`, `HintConfig`
- `logkeeper_testkit` (8): `MemoryKeepers`, `MemoryLog`, `MemoryLogWorld`, `MemoryPort`, `MemorySegmentKeys`, `sealed_fixture`, `TestIdentities`, `TestIdentity`
- `logkeeper_testkit::conformance` (8): `Call`, `check`, `LogHarness`, `Op`, `Outcome`, `Recorder`, `run`, `VERSION`
- `logkeeper_testkit::fuzzing` (4): `call`, `mutate`, `run`, `seeds`

**R8c's declared API.** R8c counts the `pub` items that nothing in the workspace names. After wave 5 it is 0, and
`crate-graph/rules/endgame.json` (`R8c.api`) declares 68 more with a reason per group, of two kinds: items only RTDB names
(keyhome's keyring, lineage, leaf and counter API; the contract's `check_drop`, `drop_admitted`, `kek_path`,
`segment_key_path`, `MEMBERS`, `SegmentHeader`, `chain_link`, `ciphertext_leaf`; net's `CaIdentityVerifier`),
and deliberate API (the contract's formats an independent implementation or verifier needs; the history
verifier's whole proof API, for auditors; the client's hint-listing seam, object-store backends and feature
`stream`'s node wiring; net's operator environment, discovery implementations and certificate parsing; proto's
`PhysicalFrame` and `wire::VERSION`; the server's `HintConfig`). `logkeeper-law`'s root re-exports both of its
rule modules whole (`pub use segment::*`), and the tool counts no surface for glob re-exports; ten of its items
(result types such as `FenceEnd` and `AfterCas`, and helpers such as `witness_median`) are named only inside
the law and by its Verus proofs. They are API by intent: the law publishes every rule it proves.

R7b passes through four declared namespaces (`R7b.namespaces`): `logkeeper_proto::wire` and
`logkeeper_proto::kwire`, the segment-wire body codec and the keeper-frame codec, whose `encode_request`,
`decode_reply` and so on share names, and `logkeeper_testkit::conformance` and `logkeeper_testkit::fuzzing`,
whose names are generic and whose `run`s would clash.

Code closure after wave 1 (source KB through normal dependencies, [10]): `logkeeper` 985 → 700,
`logkeeper-contract` 281 → 147, `logkeeper-history` 362 → 228, `keyhome` 394 → 260. R5b's 5 edges were
keyhome's `MemoryKms` (outside wave 1) and 4 uses inside `logkeeper-testkit` itself, which the
`fixtures-out-of-production` rule did not yet exempt.

After wave 2 (KB, own + closure): `logkeeper-law` 62 / 62, `logkeeper-contract` 121 / 183,
`logkeeper-history` 80 / 264, `keyhome` 113 / 297, `logkeeper` 403 / 701. The contract's closure grows by the
keeper's and writer's rules (`law/src/segment.rs`, which the contract does not call), because law is one
crate: that is the price of one copy, and it reaches only pure code. `fixtures-out-of-production` now exempts
`logkeeper_testkit`, so R5b's one remaining edge is keyhome's `MemoryKms` (`keyhome::files ->
keyhome::lineage`). The module rules `production-not-fuzzing` and `contract-not-conformance` named
`logkeeper::stream::log::fuzzing` and `logkeeper_contract::conformance`, which wave 1 removed, so they were
vacuous; they are deleted, because R5 is strictly stronger: a production module cannot name
`logkeeper_testkit::{fuzzing, conformance}` without a normal dependency on the test kit, which R5 refuses.
`crate-graph/rules/crates.json` now has `law-is-a-leaf` and `contract-on-law-only` in place of `contract-is-a-leaf`.

After wave 3 (KB, own + closure): `logkeeper-proto` 51 / 235, `logkeeper-net` 65 / 301, `logkeeper` 302 / 717
(its own code drops from 403 KB; its closure gains proto and net). `cargo tree -e normal`: proto's closure is
`logkeeper-contract`, `logkeeper-law` and byte crates (`bytes`, `crc32fast`, `ring`, `sha2`, `zeroize`), no
tokio; net's holds no `logkeeper`. R8a now counts production crates only (§10.4) and names the chain it
measures. `crate-graph/rules/crates.json` adds `proto-on-contract-only` and `net-on-proto-and-contract`, and lists both
as libraries, so `nothing-below-depends-on-logkeeper` covers them. In `crate-graph/rules/modules.json`,
`log-core-not-transport` also forbids `logkeeper_net` and `logkeeper_proto::kwire` from the Log core,
`kwire-not-transport` now holds the frame layers (`logkeeper_proto::kwire`, `logkeeper_net::kwire`) under
`logkeeper_net::{transport, certificate}`, and `keeper-not-codec` names `logkeeper_proto::wire`. The module
cycle `kwire::codec -> kwire::frame` is gone (R8b: 2 cycles left).

After wave 4 (KB, own + closure): `logkeeper-keeper` 95 / 336, `logkeeper-server` 46 / 448, `logkeeper`
161 / 581 (its own code drops from 302 KB and its closure from 717 KB: the keeper, the store, the serving loop
and the binary left it), `logkeeper-proto` 57 / 241 (the hint record). `cargo tree -e normal`: the keeper's
closure is `logkeeper-contract`, `logkeeper-law`, `logkeeper-proto`, `parking_lot`, `crc32fast`, `libc` and
the contract's byte crates, no tokio; the server's adds net, tokio, rustls and the AWS S3 SDK (hint
publishing); neither holds `keyhome` or `logkeeper`. R8a's longest production chain is now
logkeeper-server -> logkeeper-net -> logkeeper-proto -> logkeeper-contract -> logkeeper-law (4 edges, the
design's own). `crate-graph/rules/crates.json` lists the keeper as a library (so `nothing-below-depends-on-logkeeper`
covers it) and adds `keeper-on-law-contract-proto` and `server-on-keeper-and-net`, each allowing the test kit
as a dev-dependency. In `crate-graph/rules/modules.json`, `keeper-not-codec` now names `logkeeper_keeper::core`. The
client's root dropped `libc` and `crc32fast` with the store.

The rules part of the scorecard [18], after wave 5:

```text
== RULES (status: pass | fail | pending; 'report' = measured, never gates)
R1   pass             keepers hold no keys
                     closures: logkeeper-keeper = {logkeeper-contract, logkeeper-law, logkeeper-proto}; logkeeper-server = {logkeeper-contract, logkeeper-keeper, logkeeper-law, logkeeper-net, logkeeper-proto}
R2a  pass             the client never links the keeper
                     closures: logkeeper = {keyhome, logkeeper-contract, logkeeper-law, logkeeper-net, logkeeper-proto}
R2b  pass             keeper and server never link the client
                     closures: logkeeper-keeper = {logkeeper-contract, logkeeper-law, logkeeper-proto}; logkeeper-server = {logkeeper-contract, logkeeper-keeper, logkeeper-law, logkeeper-net, logkeeper-proto}
R3   pass             law has no dependencies, no async, no I/O
                     dependencies: none; forbidden: none; source hits: 0
R4   pass             the verifier's closure is exactly {contract, law}
                     logkeeper-history closure = {logkeeper-contract, logkeeper-law}, want {logkeeper-contract, logkeeper-law}
R5   pass             testkit is dev-only everywhere
                     dev-dependency of: logkeeper, logkeeper-contract, logkeeper-history, logkeeper-keeper, logkeeper-proto, logkeeper-server
R5b  pass             no fixture is named by a production module
                     fixtures-out-of-production: 0 violating edges
R6a  pass             identity types are defined only in the contract
                     6 items, all defined in logkeeper-contract only; one-keeper-id: 0 violating edges; caller-not-in-history: 0 violating edges
R6b  pass             wire types are defined only in proto
                     5 items, all defined in logkeeper-proto only
R6c  pass             certificate types are defined only in net
                     3 items, all defined in logkeeper-net only
R7a  pass             no stream:: or next:: namespace
                     none
R7b  pass             each crate's root is its facade
                     items named outside but not at the root: keyhome 0, logkeeper 0, logkeeper_contract 0, logkeeper_history 0, logkeeper_keeper 0, logkeeper_law 0, logkeeper_net 0, logkeeper_proto 0, logkeeper_server 0, logkeeper_testkit 0; through declared namespaces: logkeeper_proto::kwire 18, logkeeper_proto::wire 6, logkeeper_testkit::conformance 8, logkeeper_testkit::fuzzing 2
R8a  pass             crate depth at most 4, the design's own longest chain
                     depth 4, max 4 over the production crates: logkeeper-server -> logkeeper-net -> logkeeper-proto -> logkeeper-contract -> logkeeper-law
R8b  pass             zero module cycles
                     0 cycles
R8c  pass (report)    no pub item unnamed outside its crate
                     0 unnamed pub items (target 0): keyhome 0, logkeeper 0, logkeeper-contract 0, logkeeper-history 0, logkeeper-keeper 0, logkeeper-law 0, logkeeper-net 0, logkeeper-proto 0, logkeeper-server 0; 68 more are declared API (named by RTDB or deliberate, rules/endgame.json)
```

### 10.9 RTDB migration

The source paths below come from RTDB's pre-wave-1 pin `8b0f5fa7`. The destinations
use the crate facades established by wave 5 (`1863d6e8`), with the later
[API-v1 changes](endgame/API-v1.md#1-what-changes-in-one-page) noted for the log roles
and outcomes. For the private module layout, see the [implementation map](endgame/IMPLEMENTATION.md).
The tables were generated, not written by hand: the module graph of `8b0f5fa7` (`tools/crate-graph/run.sh -r
8b0f5fa7`) lists every public item at its defining module, and each is looked up among the final crate roots
and the four declared namespaces (§10.8).

**Dependencies.** RTDB names, at the same revision:

- `logkeeper` (the client; was `signed-logkeeper`): feature `stream` as before; feature `testing` now only
  exposes `Log::admit_successor` (wave 1).
- `logkeeper-contract`: drop feature `conformance` (removed at wave 1); keep `serde`.
- `logkeeper-proto` (new): the segment-wire types (`SegRequest`, `SegReply`, `SegRefusal`, ...), the hint
  record (`KeeperHint`, `HintState`, `hint_prefix`).
- `logkeeper-net` (new): `Transport`, `NodeIdentity`, `Discovery`, `CaIdentityVerifier`, `connect`.
- `logkeeper-keeper` (new, `rtdb-simulation` only, as a dev-dependency): `SegmentStore`, `StoreSettings` for
  `tests/cell/durable_keepers.rs`. The client cannot re-export it (R2).
- `logkeeper-testkit` (new, dev-dependency only, R5; `features = ["serde"]` for the history export):
  `MemoryLog`, `MemoryKeepers`, `MemoryPort`, `MemorySegmentKeys`, `TestIdentities`, the conformance suite.
- `logkeeper-history`, `keyhome`: unchanged dependencies.
- The keeper binary is `logkeeper-server`'s (`cargo build -p logkeeper-server --bin logkeeper`, wave 4); its
  CLI, environment and image path are unchanged.

**Defining paths.** Old module, the items it defined, where they are now:

| Old module (8b0f5fa7) | Items | New path |
|---|---|---|
| `keyhome` | `L_KEY` | `keyhome::{..}` |
| `keyhome::metrics` | `SECONDARY_REPAIR_STUCK_TOTAL`, `secondary_repair_stuck` | `keyhome::{..}` |
| `logkeeper::stream::durability` | `SyncMode` | `logkeeper_keeper::{..}` |
| `logkeeper::stream::kwire` | `Transport`, `TransportError` | `logkeeper_net::{..}` |
| `logkeeper::stream::kwire` | `ALPN`, `MAX_FRAME_BYTES`, `Reply`, `Request` | `logkeeper_proto::kwire::{..}` |
| `logkeeper::stream::kwire::codec` | `decode_reply`, `decode_request`, `encode_reply`, `encode_request` | `logkeeper_proto::kwire::{..}` |
| `logkeeper::stream::log` | `KeeperSet`, `Log`, `LogConfig`, `sign_seal` | `logkeeper::{..}` |
| `logkeeper::stream::log::admission` | `Pacing` | `logkeeper::{..}` |
| `logkeeper::stream::log::fuzzing` | `call`, `mutate`, `run`, `seeds` | `logkeeper_testkit::fuzzing::{..}` |
| `logkeeper::stream::log::hints` | `HintStore`, `MemoryHints`, `Objects`, `keeper_set` | `logkeeper::{..}` |
| `logkeeper::stream::log::hints` | `HintState`, `KeeperHint`, `hint_key`, `hint_prefix` | `logkeeper_proto::{..}` |
| `logkeeper::stream::log::keeper` | `DEFAULT_EXPIRY_MS`, `Segments` | `logkeeper_keeper::{..}` |
| `logkeeper::stream::log::memory` | `MemoryKeepers`, `MemoryPort` | `logkeeper_testkit::{..}` |
| `logkeeper::stream::log::net` | `TransportPort` | `logkeeper::{..}` |
| `logkeeper::stream::log::node` | `ConfiguredKeeper`, `HintDiscovery`, `KeeperDirectory`, `KeyHomeConfig`, `NodeConfig` | `logkeeper::{..}` |
| `logkeeper::stream::log::port` | `KeeperPort`, `PortError` | `logkeeper::{..}` |
| `logkeeper::stream::log::proto` | `Event`, `MAX_RECORDS`, `SegRefusal`, `SegReply`, `SegRequest`, `SegState`, `seal_verifies` | `logkeeper_proto::{..}` |
| `logkeeper::stream::log::recovery` | `ResealQueue` | `logkeeper::{..}` |
| `logkeeper::stream::log::register` | `Condition`, `MemoryRegisters`, `RegisterError`, `RegisterFaults`, `RegisterStore`, `Tag`, `head_key` | `logkeeper::{..}` |
| `logkeeper::stream::log::rules` | `AfterCas`, `Answer`, `Break`, `CasOutcome`, `ClockJump`, `Combined`, `GenesisStep`, `MemberAnswer`, `Summary`, `TrimOutcome`, `admits_append`, `after_cas`, `answer`, `break_on`, `commit_after`, `expires`, `fence_wait`, `fenced_after`, `genesis_step`, `held_prefix`, `in_scope`, `installs`, `masking_step`, `may_store`, `needs_reseal`, `orphan_deletable`, `repair_keeps`, `seal_covers`, `summary_join`, `summary_of`, `trim_base`, `trim_through`, `witness_time`, `writer_authorized`, `writer_may_append` | `logkeeper_law::{..}` |
| `logkeeper::stream::log::store` | `SegmentStore`, `StoreSettings`, `WallClock` | `logkeeper_keeper::{..}` |
| `logkeeper::stream::log::wire` | `VERSION`, `decode_event`, `decode_reply`, `decode_request`, `encode_event`, `encode_reply`, `encode_request` | `logkeeper_proto::wire::{..}` |
| `logkeeper::stream::transport` | `CA_ENV`, `CaIdentityVerifier`, `CallerError`, `DISCOVERY_ENV`, `Discovery`, `DnsDiscovery`, `KEEPERS_ENV`, `KEEPER_PORT`, `Named`, `NodeIdentity`, `ReloadingIdentity`, `StaticDiscovery`, `caller`, `connect`, `environment_discovery`, `named` | `logkeeper_net::{..}` |
| `logkeeper::stream::transport` | `Config`, `HintConfig` | `logkeeper_server::{..}` |
| `logkeeper_contract` | `BoxFuture`, `Lsn`, `MAX_APPEND_RECORDS` | `logkeeper_contract::{..}` |
| `logkeeper_contract::conformance::log` | `LogHarness`, `run` | `logkeeper_testkit::conformance::{..}` |
| `logkeeper_contract::conformance::log_history` | `Call`, `Op`, `Outcome`, `Recorder`, `VERSION`, `check` | `logkeeper_testkit::conformance::{..}` |
| `logkeeper_contract::next` | `Caller`, `ForkBasis`, `IdentityId`, `KeyDigest`, `MAX_SCOPE_NAME`, `NodeId`, `Record`, `Scope` | `logkeeper_contract::{..}` |
| `logkeeper_contract::next::log` | `Answer`, `Appended`, `BATCH_SEAL_BYTES`, `BatchSeal`, `Checkpoint`, `CheckpointError`, `CheckpointEvidence`, `DbId`, `DbRef`, `Digest32`, `DurablePoint`, `EMPTY_CHAIN`, `Feed`, `FenceCertificate`, `FetchedRoot`, `Fresh`, `Head`, `HeadRecord`, `HeadVersion`, `KeeperId`, `LOG_FORMAT`, `LossEvidence`, `MAX_WITNESS_STEP`, `MEMBERS`, `Member`, `Next`, `NoRoots`, `Page`, `Predecessor`, `QUORUM`, `Query`, `RootBasis`, `RootFetch`, `SegmentGenesis`, `SegmentHeader`, `SegmentId`, `SegmentRef`, `Signature`, `SignedFenced`, `SignedWitness`, `TimeWitness`, `Versioned`, `Witnessed`, `admit_drop`, `chain_base`, `chain_fold`, `chain_fold_leaves`, `chain_link`, `chain_step`, `check_drop`, `drop_admitted`, `feed_via`, `fork_chain`, `leaf_digest`, `root_digest` | `logkeeper_contract::{..}` |
| `logkeeper_contract::next::log` | `LogApi`, `LogError`, `LogResult` | [`logkeeper_contract` role traits and read/write results](endgame/API-v1.md#1-what-changes-in-one-page) |
| `logkeeper_contract::next::log::identity` | `ED25519`, `IdentitySignature`, `IdentitySigner`, `IdentityVerifier`, `signed_message` | `logkeeper_contract::{..}` |
| `logkeeper_contract::next::log::identity` | `TestIdentities`, `TestIdentity` | `logkeeper_testkit::{..}` |
| `logkeeper_contract::segment_keys` | `D_SEG`, `Key32`, `L_KEY`, `MASKING_LEN`, `MAX_SEGMENT_RECORDS`, `PAYLOAD_TAG`, `SegmentKey`, `SegmentKeyError`, `SegmentKeys`, `ciphertext_leaf`, `kek_path`, `open_record_payload`, `payload_aad`, `roll_due`, `seal_record_payload`, `seal_record_payload_with_nonce`, `sealed_masking`, `segment_key_path` | `logkeeper_contract::{..}` |
| `logkeeper_contract::segment_keys` | `MemorySegmentKeys` | `logkeeper_testkit::{..}` |
| `logkeeper_history::proof` | `Anchor`, `InclusionProof`, `MAX_PROOF_ITEMS`, `PROOF_TAG`, `ProofError`, `Step`, `Verified`, `leaf_steps`, `record_digest` | `logkeeper_history::{..}` |

**Re-export paths.** `8b0f5fa7` also exposed items through re-exports; each maps like the item it names:

| Old path (8b0f5fa7) | New path |
|---|---|
| `logkeeper_contract::X` for an item of `next` or `next::log` (root `pub use next::*`) | `logkeeper_contract::X` (unchanged) |
| `logkeeper_contract::next::{BoxFuture, Lsn, MAX_APPEND_RECORDS, DbId}`, `next::log::{BoxFuture, CellId, KeyDigest, Lsn, NodeId, PoolId, Record, Scope}` | `logkeeper_contract::{..}` |
| `logkeeper_contract::next::log::{D_SEG, Key32, L_KEY, ..}` (the `segment_keys` items it re-exported) and `next::log::{IdentitySignature, IdentitySigner, IdentityVerifier, SignKind, Signer, signed_bytes, verify_signature}` | `logkeeper_contract::{..}` |
| `logkeeper_contract::next::log as contract` (a module alias, then `contract::X`) | `logkeeper_contract as contract`, or `logkeeper_contract::X` |
| `logkeeper_contract::next::log::identity` (the module) | gone: its items are at `logkeeper_contract::` (`TestIdentities`, `TestIdentity`: `logkeeper_testkit::`) |
| `logkeeper_history::{KeeperId, SignKind, Signer, verify_signature, KeyDigest, Lsn}`, `logkeeper_history::proof::{FetchedRoot, NoRoots, RootFetch}`, `logkeeper_history::kernel::*` | `logkeeper_contract::{..}` |
| `signed_logkeeper::stream::log::keeper::Caller` | `logkeeper_contract::Caller` |
| `signed_logkeeper::stream::log::keeper::{SegRequest, SegReply, SegRefusal, SegState, Event, seal_verifies}` | `logkeeper_proto::{..}` |
| `signed_logkeeper::stream::log::store::{SegmentStore, StoreSettings}` | `logkeeper_keeper::{..}` |
| `signed_logkeeper::stream::log::identity::TestIdentities` (and the rest of that shim) | `logkeeper_testkit::TestIdentities`; the contract's identity items at `logkeeper_contract::` |
| `signed_logkeeper::stream::log::memory::MemoryKeepers` | `logkeeper_testkit::MemoryKeepers` |
| `signed_logkeeper::stream::log::{Log, KeeperSet, LogConfig}`, `stream::log::{port::{KeeperPort, PortError}, net::TransportPort, register::{Condition, RegisterError, RegisterStore, Tag, MemoryRegisters}, hints::keeper_set}` | `logkeeper::{..}` |
| `signed_logkeeper::stream::log::hints::{HintState, KeeperHint, hint_key, hint_prefix}` | `logkeeper_proto::{..}` |
| `signed_logkeeper::stream::{log as lk, transport}` (module aliases) | `logkeeper as lk` for the client's items; `logkeeper_net as transport` |
| `signed_logkeeper::stream::transport::{NodeIdentity, Discovery, CaIdentityVerifier, connect}` | `logkeeper_net::{..}` |
| `signed_logkeeper::stream::kwire::Transport` | `logkeeper_net::Transport` |
| `logkeeper::stream::transport::{Config, HintConfig}` | `logkeeper_server::{Config, HintConfig}`; `SyncMode` is `logkeeper_keeper::SyncMode` |
| `keyhome::metrics::{SECONDARY_REPAIR_STUCK_TOTAL, secondary_repair_stuck}` | `keyhome::{..}` |
| every other `keyhome::X` | unchanged |

**No longer public.** Nothing in the workspace or in RTDB names these:

| Old module (8b0f5fa7) | Items no longer public | Why, and what to use |
|---|---|---|
| `logkeeper::stream::durability` | `flush`, `sync_data`, `sync_directory`, `sync_file`, `sync_full`, `sync_full_directory` | crate-private in `logkeeper_keeper` (store durability) |
| `logkeeper::stream::log` | `DEFAULT_SEGMENT_LIFETIME` | crate-private; equals `logkeeper_contract::D_SEG`, the default of `LogConfig` |
| `logkeeper::stream::log::admission` | `Admission`, `Admitted` | crate-private: `ResealQueue` paces through it, configured by `logkeeper::Pacing` |
| `logkeeper::stream::log::hints` | `Advertiser` | the keeper binary's (`logkeeper-server`), crate-private: `Config::serve` runs it |
| `logkeeper::stream::log::keeper` | `MIN_EXPIRY_QUIETS`, `predecessor_holds` | crate-private in `logkeeper_keeper` |
| `logkeeper::stream::log::store` | `MAGIC`, `WITNESS_MAGIC` | crate-private in `logkeeper_keeper` (WAL formats) |
| `logkeeper_contract::conformance::log` | `a_declared_loss_needs_evidence`, `a_feed_walks_down_to_the_history`, `a_pool_move_and_fork_use_one_checkpoint`, `a_witness_is_write_free_signed_and_nonce_bound`, `a_writer_checkpoints_a_cut_in_its_sealed_predecessor`, `cold_reroots_move_strictly_forward_and_collapse`, `concurrent_seals_one_wins`, `create_is_create_only`, `drop_segment_requires_verified_covering_checkpoint`, `end_is_terminal`, `fence_is_seen_by_query`, `fresh_genesis_and_reseal_through_the_api`, `handover_checkpoints_verify_before_fencing`, `head_versions_rise_by_one_per_cas`, `masking_survives_parking`, `non_writer_fence_waits_for_silence`, `outsiders_are_refused`, `park_requires_through_equal_end`, `predecessors_are_walkable`, `seal_from_a_stale_version_conflicts`, `wake_append_query_read` | not public: run every scenario with `logkeeper_testkit::conformance::run` |
| `logkeeper_contract::next::log` | `has_quorum_loss`, `put_db` | crate-private; use `LossEvidence`'s methods |

#### SCALE-v1 S1–S3 delta (2026-12-04)

Sharded hints, bounded placement and bounded witness ([SCALE-v1](endgame/SCALE-v1.md) S1–S3; `059ae448`,
`db8a42f0`, `ba0daa25`, `1f821c38`, built, unverified). RTDB's hint configuration (`HintDiscovery`, keeper
advertisement), any `HintStore` it implements and any `KeeperHint` it builds change:

| Item | Before | Now |
|---|---|---|
| Hint path | `keeper/<cell>/<zone>/<ring>/<keeper>` | `hint/<cell>/<zone>/<bucket>/<keeper:032x>`, `bucket = hint_bucket(keeper, B)`; plus the per-bucket summary `hint/<cell>/<zone>/<bucket>/_members` (`BucketMembers`). IAM: keepers get, put (conditional for `_members`) and delete under `hint/<cell>/`; nodes get and list it. Nothing deployed, no migration |
| `logkeeper_proto` hint items | `KeeperHint`, `HintState`, `hint_key`, `hint_prefix` | adds `HINT_BUCKETS` (64, a cell constant), `hint_bucket`, `hint_key_in`, `hint_bucket_prefix`, `hint_zone_prefix`, `hint_members_key`, `hint_members_key_of`, `MEMBERS_OBJECT`, `BucketMembers`; `hint_prefix` is now `hint/<cell>/` |
| `KeeperHint` | no load | adds `load`, `capacity` (`with_load`); bytes gain an optional trailer, a hint without it decodes as 0 / 1. A struct literal must name both |
| `logkeeper::HintStore` | `put`, `get_prefix`, `list(cell)`, `publish` | `put`, `get(key)`, `get_prefix` (one bucket only), `children(prefix)` (zone listing), `publish_in(cell, hint, buckets, now_ms)`, `publish`; the cell-wide `list` is gone |
| `logkeeper` hint readers | `keeper_set(&[KeeperHint], now)` | adds `node_hints`, `read_bucket`, `bucket_rank`, `RankedHint`, `keeper_set_ranked`; `KeeperDirectory::refresh` reads through `node_hints` |
| `logkeeper::KeeperSet` | `members` field, `choose` | `Candidate` (member, load, capacity, bucket rank), `KeeperSet::ranked`, `members()`, `choose_scored`; `KeeperSet::new` and `choose` keep their signatures |
| `logkeeper::LogConfig` | | adds `node_buckets` (`NODE_BUCKETS` = 3) and `witness_reuse` (`WITNESS_REUSE` = 1 s) |
| `logkeeper::NodeConfig` | | adds optional `node_buckets`, `hint_buckets` (removed in v1.1), `witness_reuse_ms`; `segment_keys.key_prefix` must be `keys/<domain>/db/` |
| `logkeeper_server::HintConfig` | | adds `buckets` (default `HINT_BUCKETS`; must equal the nodes' `hint_buckets`; removed in v1.1) |
| `logkeeper_contract::Clock` | `witness` | `witness` unchanged in meaning (always fresh, now `QUORUM + 1` zones); adds `bounded_time(scope)` with a default; new `WITNESS_REUSE`, `WITNESS_DRIFT_PPM` |
| `Log` | | adds `node()`, `bounded_time(scope)` |
| `logkeeper_testkit` | | adds `CountingPort`, `CountingHints`, `CountingRegisters`, `CountingSegmentKeys`, `Counts`, `request_kind` |

#### SCALE-v1 S4 delta (2026-12-04)

Per-database key paths and orphan collection ([SCALE-v1](endgame/SCALE-v1.md) S4, KS-ORPHAN-v1; `ad3a1a61`,
`47848f50`, built, unverified). RTDB's keyhome adapter and any direct caller change:

| Item | Before | Now |
|---|---|---|
| `K_S` key-home path | `keys/<domain>/seg/<segment>` | `keys/<domain>/db/<db:032x>/seg/<segment:032x>`; nothing deployed, no migration |
| `logkeeper_contract::segment_key_path` | `(domain, segment)` | `(domain, &DbRef, segment)`; new `segment_key_prefix(domain, &DbRef)` |
| `SegmentKeys::create` | `(&PoolId, SegmentId, &Key32)` | `(&DbRef, SegmentId, expected: HeadVersion, &Key32)`: `expected` is the head version the genesis attempt's CAS expects, recorded in the key's envelope |
| `SegmentKeys::get` | `(&PoolId, SegmentId)` | `(&DbRef, SegmentId)`; the KEK's pool is `db.pool` |
| `SegmentKeys::delete` | `(SegmentId)` | `(&DbRef, SegmentId)` |
| `SegmentKeys::list` | none | `(&DbRef) -> Vec<ListedSegmentKey { segment, expected: Option<HeadVersion> }>`: the live keys of that database, listing its prefix only |
| `keyhome::SegmentKeys` inherent methods | `create_segment_key(pool, segment, key)`, `segment_key(pool, segment)`, `leased_segment_key(pool, segment)`, `delete_segment_key(segment)` | `create_segment_key(pool, db, segment, expected, key)`, `segment_key(pool, db, segment)`, `leased_segment_key(pool, db, segment)`, `delete_segment_key(db, segment)`, new `list_segment_keys(pool, db)` |
| `keyhome::KeyBucket` | `name`, `versioning`, `get`, `put`, `delete` | adds `list(prefix)`, default `Unsupported`: a custom bucket must implement it, or orphan collection deletes nothing |
| `logkeeper_testkit::MemorySegmentKeys` | keyed by segment | keyed by `(db, segment)`; adds `plant`, `lists`, `listed_entries`, `deletes`, `entries_of` |

`logkeeper::KeyHomeConfig.key_prefix` must now be `keys/<domain>/db/` (was `keys/<domain>/seg/`; a startup check
only, naming no key path): RTDB's node configuration changes its `segment_keys.key_prefix` accordingly.

#### SCALE-v1.1 delta (2026-12-04)

Splitting buckets, draining keepers and no listings ([SCALE-v1](endgame/SCALE-v1.md) S6–S8; `637be42a`,
`d84c4c4f`, `ca3660e5`, `6178a071`, `27e742cb`, built, unverified). RTDB's hint configuration, any `HintStore` it
implements, any `KeeperHint`, `Candidate` or keeper `Config` it builds, and any exhaustive match on `SegRefusal`
change:

| Item | Before (S1–S3) | Now |
|---|---|---|
| Hint path | `hint/<cell>/<zone>/<bucket>/...`, `bucket = h(keeper) mod HINT_BUCKETS` | `hint/<cell>/<zone>/b<p>/<keeper:032x>` and `.../b<p>/_members`, `p` the bucket's bit prefix in a trie over `hint_hash(keeper)` (root `b`); nothing deployed, no migration |
| `logkeeper_proto` hint items | `HINT_BUCKETS`, `hint_bucket`, `hint_key_in`, `hint_members_key_of`, `hint_members_key(cell, zone, u32)`, `BucketMembers::{bytes, decode}` | removed; adds `HintBucket`, `hint_hash`, `BucketSummary::{Leaf, Split}` (`logkeeper/hint-bucket/v1`), `bucket_step`, `BucketStep`, `leaf_write`, `LeafWrite`, `MAX_BUCKET_MEMBERS` (64), `HINT_HASH_BITS`, `MAX_BUCKET_READS`, `hint_object_key`, `BucketMembers::partition`; `hint_key(cell, bucket, hint)`, `hint_members_key(cell, zone, bucket)` and `hint_bucket_prefix(cell, zone, bucket)` take a `HintBucket`. `logkeeper-proto` now depends on `logkeeper-law` |
| `KeeperHint` | tag `v5`, `state: HintState::{Serving, Draining}` mid-record | tag `v6`, `HintState::{Active, Draining}` (`Active` is the `Default`), the state an optional one-byte trailer after `capacity` (absent: `Active`) |
| `SegRefusal` | 16 codes | adds `Draining` (wire code 17): definite, nothing created; the client maps it to `Refusal::Full` |
| `logkeeper::HintStore` | `put`, `get`, `get_prefix`, `children`, `publish_in(cell, hint, buckets, now_ms)`, `publish` | `put`, `get`, `publish_at(cell, hint, now_ms)` (split-aware), `publish`; `get_prefix`, `children` and the `Objects` alias are removed (a refresh issues GETs only) |
| `logkeeper` hint readers | `node_hints(store, cell, node, node_buckets, buckets, now)`, `read_bucket`, `bucket_rank` | `node_hints(store, cell, zones, node, node_buckets, &mut BucketDepths, now)`, `read_leaf`, `node_target`, `BucketDepths`; `read_bucket` and `bucket_rank` removed |
| Member address lookup | a node resolved only its own leaves' keepers, so it could not reach a member of a segment another node placed (RTDB worked around it with one GET of that keeper's hint per zone) | `HintDiscovery::with_lookup(Arc<MemberLookup>)`, `HintDiscovery::set_zones`, `MemberLookup`, `resolve_member`: one GET of the hint object at the zone's cached depth, or a walk to its leaf (`law::member_lookup`, ≤ `law::MEMBER_LOOKUP_READS` GETs per zone), cached until the hint expires. RTDB's workaround is no longer needed |
| `logkeeper::Candidate` | member, load, capacity, rank | adds `state: HintState`; `choose` skips `Draining` (`law::placeable`). A struct literal must name it |
| `logkeeper::LogConfig` | `witness_reuse` set by `new` and read by the clock, but not declared | declares `witness_reuse` (default `WITNESS_REUSE`, set by `NodeConfig.witness_reuse_ms`); the crate did not compile before (found by RTDB's re-pin) |
| `logkeeper::NodeConfig` | `hint_buckets` | `hint_buckets` removed; adds `zones` (the cell's zones, default the distinct zones of `keepers`, required with `keeper_hints`) and `zones()` |
| `logkeeper_server::HintConfig` | `buckets` | removed |
| `logkeeper_server::Config` | | adds `draining` (default false); `SIGUSR1` enters draining at run time |
| `logkeeper_server::Advertiser` | `buckets`, `update_members` | `buckets` replaced by `depth: Arc<AtomicU32>` (start `Arc::default()`); `update_members` replaced by `find_leaf`, `update_leaf`; `publish_local(root, cell, hint, now_ms)` |
| `logkeeper_keeper` | | `Segments::{set_draining, draining}`, `SegmentStore::{set_draining, draining}` |
| `logkeeper_law` | | adds `bucket_prefix`, `split_side`, `child_prefix`, `split_child`, `leaf_splits`, `bucket_walk`, `BucketSeen`, `BucketWalk`, `HINT_HASH_BITS`, `MAX_BUCKET_READS`, `member_lookup`, `MEMBER_LOOKUP_READS`, `placeable`, `draining_refuses` |
| `logkeeper_testkit` | `CountingHints` counts `get_prefix`, `children` | counts `get`, `put`, `publish`; adds `MemoryKeepers::drain` |

#### SCALE-v1.1 discovery delta (2026-12-04)

Keeper discovery RTDB can share instead of keeping its own (`780f524d`, `44e707bc`, built: no). Additive: no
signature changed.

| Item | Before | Now |
|---|---|---|
| `logkeeper::HintDiscovery` | addresses only from the seed at `new`; a refresh wrote its leaves' addresses into a private map with no expiry | adds `learn(&self, hints: impl IntoIterator<Item = KeeperHint>)`: each address kept until its hint expires (the later expiry wins); `locate` tries a live learned address, then the seed, then the member lookup |
| `logkeeper::KeeperDirectory` | built only by `NodeConfig::connect` and `connect_with_hints`; bucket depths for one node | adds `new(hints: Arc<dyn HintStore>, cell: impl Into<String>, zones: Vec<String>, discovery: Arc<HintDiscovery>)` and `discovery(&self) -> &Arc<HintDiscovery>`; `refresh` feeds `HintDiscovery::learn` and keeps depths per `NodeId` |

RTDB: one `KeeperDirectory` per cell, shared by its pool logs. Build one `HintDiscovery` (seed, `with_lookup` over a
`MemberLookup` on the same `HintStore` and cell, `set_zones`), connect every pool log's transport over it, build
the directory with `KeeperDirectory::new` over the same discovery, and call `refresh(&log)` for each log on its
timer. RTDB's one-log-per-pool discovery is no longer needed.

#### HEADS-v1 delta (2026-12-04)

Writer-signed heads where equivocation is evident ([HEADS-v1](endgame/HEADS-v1.md); `fc8c8db8`, `809fbad6`,
`3b13ca98`, `2fc2ec3f`, `3577a772`, built, unverified). This is a hard cutover with nothing deployed. Any `BatchSeal` RTDB
builds or decodes, any `Reads` or `Writer` it implements, and any exhaustive match on `SegRefusal` change:

| Item | Before | Now |
|---|---|---|
| `BatchSeal` | `{ last, chain, commit, signature }`, 112 bytes | `{ last, previous_last, previous, chain, commit, signature }`; **`BATCH_SEAL_BYTES = 152`**; encoding `last ‖ previous_last ‖ previous ‖ chain ‖ commit ‖ signature` |
| Seal payload (`SignKind::Batch`) | `segment ‖ last ‖ chain ‖ commit`, context `logkeeper/batch/v1` | `segment u128 ‖ last u64 ‖ previous_last u64 ‖ previous 32 ‖ chain 32 ‖ commit u64`, context `logkeeper/batch/v2` |
| `BatchSeal::sign_batch` / `logkeeper::sign_seal` | `(signer, segment, last, chain, commit)` | `(signer, segment, last, previous_last, previous, chain, commit)` |
| `BatchSeal::payload` | `(segment, last, &chain, commit)` | `(segment, last, previous_last, &previous, &chain, commit)`; adds `payload_of(segment)`, `span_valid(base)`, `holds(at)`, `links_onto(&before)`, `equivocates(&other)` |
| Format tags | `LOG_FORMAT` 14, `HEAD_TAG` v14, `PROOF_TAG` v13, wire `0xEF`, WAL `LKSEGW17` | `LOG_FORMAT` 15, `HEAD_TAG` v15, `PROOF_TAG` v14, wire `0xEE`, WAL `LKSEGW18` |
| `Reads` | `head`, `fresh`, `query`, `read`, `predecessor`, `genesis`, `feed` | adds **required** `latest_seal(&SegmentRef) -> ReadResult<Option<BatchSeal>>`, `seals_after(&SegmentRef, after: Lsn, max: usize) -> ReadResult<Vec<BatchSeal>>`, `seal_holding(&SegmentRef, at: Lsn) -> ReadResult<BatchSeal>`, and the default `heads(&[DbRef]) -> Vec<ReadResult<Option<Versioned<Head>>>>` (`HEADS_CONCURRENCY` 32, input order; `join_bounded` exported). A wrapper RTDB implements must forward the three |
| `Writer` | `committed_seal(through)` exact batch end only | adds **required** `committed_seal_holding(at: Lsn) -> ReadResult<BatchSeal>`: the batch holding `at`, current segment or self-sealed predecessor |
| `latest_seal` answers | | `None` when empty or nothing is committed; `Unreachable` (retry) when the quorum carries no verifying seal at or below its commit |
| `SegRefusal` | 17 codes | adds `Equivocated { held: Option<BatchSeal> }` (wire code 18): definite, nothing stored; `held` itself equivocates with the sent seal. The client mapped it to `Refusal::Corrupted`; it now maps it to `Refusal::Equivocated` (below) |
| `logkeeper_law` | | adds `PreviousAdmission`, `previous_admission`, `previous_held`, `SealSpan`, `seal_span_valid`, `seal_holds`, `seal_link`, `seals_equivocate`; and (RTDB P29) `ResealAdmission { Admit, Equivocation }`, `reseal_admission(held_previous_last, sent_previous_last, same_previous, same_chain)` |
| `BatchSeal::reseals` (RTDB P29) | | adds `reseals(&held) -> bool`: same `last` and the same `previous_last`, `previous`, `chain`. A keeper refuses a Beacon or duplicate Append seal at a held seal's `last` that does not re-sign it, `Equivocated { held: Some(original) }` |
| `logkeeper_testkit` | | `MemoryLog` implements the new reads and `committed_seal_holding`; `FaultLog` faults `latest_seal` as `LogCall::Query`, `seals_after` and `seal_holding` as `LogCall::Read`, `committed_seal_holding` as `LogCall::CommittedSeal` (no new `LogCall` variant) |

Equivocation reaches the writer (HEADS-v1 "Equivocation reaches the writer"; unbuilt, unverified). A keeper's
`Equivocated` is no longer folded into `Corrupted`: it reaches the writer's caller with its evidence. **RTDB's
exhaustive matches on `Refusal` and on `UnknownCause` must add the new variants**:

| Item | Before | Now |
|---|---|---|
| `Refusal` | `SegRefusal::Equivocated` → `Corrupted` | adds **`Equivocated { held: Option<Box<BatchSeal>>, sent: Box<BatchSeal> }`**: definite from `Writer::append` when every member refused and some refused `Equivocated` (nothing of the call stored); `held` verifies under the segment key and `held.equivocates(&sent)` |
| `UnknownCause` | `Append`, `Register`, `Keepers` | adds **`Equivocated { held: Option<Box<BatchSeal>>, sent: Box<BatchSeal> }`**: no quorum, some member refused `Equivocated` and another may hold the batch; resolve as `Append` (reseal, `E >= last`) after paging |
| `Unknown`, `UnknownCause` derives | `Clone, Copy, ..` | `Clone, ..` (no `Copy`: they carry boxed seals) |
| A writer that saw `Equivocated` | broken, the append `Unknown(Append)` | compromised: marked `Fenced`, every later append `Definite(Fenced)` before sending, `needs_reseal()` true (also after a quorum `Ok`, and on a beacon) |
| `logkeeper_law` | | adds `EquivocationReport { NotSeen, Definite, Unknown }`, `append_equivocation(sent, any_held, any_equivocated)` (`append_outcome` unchanged) |
| `logkeeper_testkit` | | adds `MemoryKeepers::forge_appends(segment, signer, keepers)`, `MemoryLogWorld::forge_resign(segment)`, and the **required** `LogHarness::forge_resign(&self, log: &Self::Log, segment: &SegmentRef)`; `FaultLog`: an injected `Append` fault reporting equivocation compromises the wrapped writer |
| `logkeeper` (`testing` feature only) | | `Log::writer_signer(segment) -> Option<Arc<Signer>>`, for tests that forge a second key holder |

EQUIV-RECOVER adds `logkeeper_contract::RecoveryBound { through: Lsn, seal: BatchSeal }` and the required
`SegmentReads::recovery_bound(&SegmentRef, &BatchSeal) -> ReadResult<RecoveryBound>`. RTDB's `Reads` wrappers forward it.
On either equivocation outcome with held evidence, RTDB can recover through the returned seal, check the
replay against its chain digest, and quarantine the suffix beyond `through` even if the fence recovered a
later end. [HEADS-v1 recovery bound](endgame/HEADS-v1.md#recovery-bound-after-equivocation)

Anchoring (SEALREC-v1, normative). After a drop, an auditor can anchor only at `E(S)`, through the fence
certificate, and at a `Committed` checkpoint's `through`, through the writer seal. RTDB's custody receipts carry the
genesis and the exact seal (`committed_seal`, `committed_seal_holding`, `seals_after`, `seal_holding`), captured
before the reply. The code keeps a little more than the ruling relies on. A successor link's
`Predecessor::Segment.seal` is the writer's seal at `E`, but its `commit` is usually below `E`, and it lives only as
long as the successor genesis is reachable. It is never a custody anchor (HEADS-v1 "Anchoring after a drop").

#### Keeper frame API cleanup (audit-4 R8c)

`logkeeper_proto::kwire` drops `request_body`, `reply_body`,
`physical_frames` and its result type `PhysicalFrame`. `read_reply_body`
is crate-private. The request and reply codecs still use the same frame bytes.

#### Pool change feed delta

| Boundary | RTDB integration |
|---|---|
| `logkeeper_contract` | Import `FeedKey`, `Birth`, `ColdImage`, `Cut`, `PoolFeed`, `FeedKeyRange`, `AdvanceInterval`, `AdvanceCursor`, `AdvancePage`, `Advances`, `SealAdvance`, `MAX_ADVANCE_INTERVALS`, and `MAX_ADVANCES` from the crate root. |
| Database birth | Call `Heads::birth(db, Birth { feed_key, image, after })` with a `ColdImage { root, cut: Cut { through, chain, last_masking }, basis }`. Keep it in the RTDB birth record and supply it unchanged on a pool move. |
| `logkeeper::Log` | Implements `PoolFeed::advances(keeper: KeeperId, scope: &Scope, intervals: &[AdvanceInterval], limit: usize) -> BoxFuture<'_, ReadResult<Advances>>` over the authenticated `KeeperPort`. Pages follow interval order. On `Refusal::CursorExpired { interval, floor }`, reread the head feed only for `interval` (the request index) and pass `Some(floor)` for that interval. Both `AdvancePage::next` and `floor` are `AdvanceCursor { generation, sequence, scope, range }`. `SealAdvance::sequence` orders entries within a keeper and scope. Check per-database continuity with `SealAdvance::links_onto` and the authorized segment history. |
| Format cutover | `SegmentGenesis.feed_key`, `SegmentHeader.feed_key` and `HeadRecord.feed_key` are mandatory. The scoped feed originally used wire `0xE7`, WAL `LKSEGW27`, manifest `LKCUT008`, segment slots `LKSLOT08`, and feed shards `LKADV001`. Decoders refuse old versions. |
| Wire | `SegRequest::Advances`, `SegReply::Advances`, `SegRefusal::CursorExpired`. Consumers call `PoolFeed` without importing the wire or keeper crate. |
| `logkeeper-testkit` | `MemoryLog` and `FaultLog` implement `PoolFeed` and `Heads::birth`. `LogCall::Advances` faults the call. `MemoryKeepers` serves it over the port. `conformance::run_advances` exercises both logs. |

The RTDB pool-feed lane handles discovery, authorization, fallback and serving pool watches. This path
replaces the full name sweep cited by audit-2 finding 2 (C11). See
[SCALE-v1](endgame/SCALE-v1.md#pool-change-feed-keeper-side).

#### Advance shard reclamation (audit-4 B6)

The keeper persists one `LKAFLO01` retirement watermark per scope that has reclaimed a
shard. `CursorExpired` names the interval and can carry the scope retirement watermark.

#### Source WAL outbox (audit-4 B4)

`logkeeper_keeper::SegmentStore::advance_outbox` reads a bounded, range-indexed page of
durable source observations for forwarding. The keeper opens `LKCUT012` manifests and
`LKADV003` shard images with original acceptance times and refuses older formats.
`SegmentStore::source_advances` materializes source sequence assignments after segment WAL
sync and replays them from `LKSRC002` heads and `LKSRP002` pages.

#### Split ending delta

The RTDB `header-privacy` lane can use these names directly from `logkeeper_contract`.

| Boundary | RTDB integration |
|---|---|
| Seal request | `Next::End(Ending::Split { successors: Vec<(DbRef, Digest32)>, expected_end: Lsn })` through `Heads::seal`. Each tuple is `(child, filter_digest)`, where `Digest32 = [u8; 32]`. RTDB supplies the digest and owns salting and filter storage. |
| Settled head | `Head::End { cause: EndCause::Split { successors }, end, .. }` carries the same `Vec<(DbRef, Digest32)>`. Match `root: Some(_)` to identify a parked split. For a hot split, `Head::split_segment()` exposes the final segment header in the sealed basis. |
| Refusals | `MAX_SPLIT_SUCCESSORS = 16`. Excess gives `Definite(TooLarge { max })`. Duplicate or parent identity gives `Definite(InvalidBasis)`. Every subsequent append, fence or seal observes `Definite(Ended { current })` when the split is visible. |
| Replay | Re-read the head after `Unknown` and use `Ending::settled_by` with the same cut and ordered refs and digests. `Writer::reseal` returns `Ended` without a writer. |
| Formats | Contract package `0.5.0`, `LOG_FORMAT = 20`, `HEAD_TAG = b"logkeeper/head/v20\0"`, segment ID v21, inclusion proof v19, segment wire `0xE9`, keeper WAL `LKSEGW25`, manifest `LKCUT006`, slot `LKSLOT06`, conformance history v20. Earlier formats are refused. |
| Testkit | `MemoryLog` and `FaultLog` exercise split through the existing role traits. Fault injection uses `LogCall::Seal`, with no new harness method. |

See [Split ending](endgame/HEADS-v1.md#split-ending) for the persistence and final-cut rules.

#### Inherited proof descent delta

The fixed fork-depth export is retired. `InclusionProof::verify_with` follows the supplied predecessor
walk and returns `ProofError::RootFetchBudget` when it runs out of root-fetch credits. Match the new
variant in exhaustive `ProofError` matches. See [the proof contract](endgame/CONTRACT.md#7-history-proofs-logkeeper_history)
for the budget formula and walk requirements. That change kept proof encoding at v16.

#### Plaintext commitment cutover

The RTDB `frame-headers` lane supplies a salted commitment for each record before append. Frame
headers, recorded time and fork birth fields are RTDB's evidence format. RTDB and Bijection can
verify these openings against the following contract without obtaining the data key.

| Boundary | RTDB integration |
|---|---|
| Append | Set `logkeeper_contract::Record::plain_commit: Digest32` using `Record::plain(bytes, plain_commit)` or `Record::masking(bytes, plain_commit)`. `Writer::append(at, Vec<Record>)` takes these records. `Record::sealed(bytes, plain_commit)` builds a ciphertext record. |
| Keyless read | Forward the required `SegmentReads::plain_batch(&SegmentRef, Lsn) -> BoxFuture<'_, ReadResult<PlainBatch>>` in wrappers. `PlainBatch` exposes `seal: BatchSeal` and ordered `commits: Vec<Digest32>`. `logkeeper::Log::plain_batch` provides the same operation as an inherent async method. |
| Custody | Use `PlainBatch::path(at)` and retain the genesis header, seal, commitment and `PlainCommitmentPath { index, siblings }`. Verify through `BatchSeal::verifies_plain_commitment(&SegmentHeader, Lsn, &Digest32, &PlainCommitmentPath)`, and check the RTDB opening independently. A FenceBacked end supplies no writer-signed plaintext evidence. |
| Batch seal | `BatchSeal::sign_batch` and `logkeeper::sign_seal` take `plain_root` between `chain` and `commit`. `BatchSeal::payload` takes `&plain_root` in the same position. `BATCH_SEAL_BYTES = 184`. Existing `Refusal::Equivocated` carries root mismatch incidents. |
| Formats | Contract `0.3.0`, `LOG_FORMAT = 18`, batch/v3, segment ID v19, head v18, inclusion proof v17, wire `0xEB`, keeper WAL `LKSEGW23`, manifest `LKCUT004`, slot `LKSLOT04`. Earlier formats are refused. |

See [HEADS-v1 plaintext commitments](endgame/HEADS-v1.md#plaintext-commitments).

#### Head annex delta

The RTDB restorable-floor lane can store its value in the same register observation as the head.

| Boundary | RTDB integration |
|---|---|
| Read | `logkeeper_contract::Versioned<Head>::annex: Bytes` is returned by `HeadReads::head`, `HeadReads::heads` and head writes alongside `value` and `version`. New registers start empty. |
| Write | Forward required `logkeeper_contract::Heads::set_annex(&DbRef, HeadVersion, Bytes) -> BoxFuture<'_, WriteResult<Versioned<Head>>>` in wrappers. `logkeeper::Log::set_annex` is also an inherent async method. `logkeeper_contract::MAX_HEAD_ANNEX = 256`. |
| Conflicts | On `HeadMoved { current }`, reconsider the annex write at the returned head. An ended head refuses an annex CAS as `Ended { current }`. Re-read `Unknown(Register)` and compare the requested and observed bytes. |
| Seal retry | `Versioned<Head>::differs_only_by_annex(&self, other: &Self) -> bool` compares same-register observations. Retry a stale seal at the newer version when this comparison succeeds. Logkeeper retries an in-flight seal after an annex-only CAS loss. Seals carry the winning observation's annex. |
| Feed and epoch | Annex writes produce no lifecycle events. Hosts must publish no feed entry for them and keep the writer epoch from the Hot seal that installed the writer. |
| Format | Contract `0.4.0`, `LOG_FORMAT = 19`, head tag `logkeeper/head/v19\0`, segment ID v20, inclusion proof v18, wire `0xEA`, keeper WAL `LKSEGW24`, manifest `LKCUT005`, slot `LKSLOT05`, conformance history v19. Older encodings are refused. |
| Testkit | `MemoryLog` and `FaultLog` support the same method. `LogCall::SetAnnex` injects the annex write outcome. |

See [Head annex](endgame/HEADS-v1.md#head-annex) for ordering and error semantics.

#### W4d read ports

Import `HeadReads` for `head`, `heads`, `fresh` and `feed`. Import `SegmentReads` for
`query`, `read`, `predecessor`, `genesis`, `latest_seal`, `seals_after`, `seal_holding`,
`plain_batch` and `recovery_bound`. Keep separate trait objects where both are needed.
A wrapper implements `feed` explicitly. To walk through the wrapper's own overrides,
call `feed_via(self, self, db, from, max)`. Drop admission also takes both ports explicitly.

#### W4d keeper construction

`KeeperIdentity::signed(zone, cell, signer, verifier)` takes the keeper ID from
the signer. Pass that identity to `StoreSettings::new(identity, quiet_ms)` or
`Segments::new(identity, quiet_ms, capacity)`. An embedded unsigned keeper uses
`KeeperIdentity::unsigned(keeper, zone, cell)`. Direct callers supply both
monotonic and wall time to `Segments::step(caller, now_ms, wall_us, request)`.
Route witness requests to `WitnessSigner` and advances to `AdvanceFeed`.
`SegmentStore::step` dispatches all three and publishes durable segment changes
and advances under the same lock.

#### W4d fence state and formats

`SegReply::State` carries a `SegState::fencing` of `Fencing::Open` or
`Fencing::Fenced(Option<SignedFenced>)`. `SegState::is_fenced()` tests the state.
`signed_fenced(keeper)` extracts evidence bound to that keeper and accepted position.
Update exhaustive reply matches and code that reads the old fence fields.
Segment wire `0xE8`, keeper WAL `LKSEGW26`, manifest `LKCUT007`, and slot
`LKSLOT07` refuse older formats.

#### W4d zone vocabulary

Import `logkeeper_contract::Zone` and construct it with `Zone::new(name)`.
`Member`, `KeeperHint`, `SignedWitness`, keeper identity and node/server
configuration use the same type. Hint key and lookup functions take `&Zone`.
Valid values retain their string representation in JSON, signed payloads,
genesis bytes and hint keys.

#### W4d cold images and fence cuts

Match `Head::Cold(image)` and read `image.root`, `image.basis` and `image.cut`.
The same `ColdImage` is the input to `Heads::birth`. A recovered fence exposes
`FenceRecovery::cut` with `through`, `chain` and `last_masking`. The register
codec retains format 20 and its established bytes.

#### W4d discovery cutover

For hint placement construct one `KeeperDirectory::new(hints, cell, zones, buckets, seed)?`
per cell. Here `cell: CellId`, `zones: Vec<Zone>` and `buckets: NonZeroUsize`. Pass
`directory.discovery().clone()` to each pool transport and use `directory.refresh(&log)`.
Standalone resolution uses `MemberLookup::new(store, cell, zones)` and
`HintDiscovery::new(seed, lookup)`. Zone lists are fixed at construction, and
`LogConfig` has no discovery budget. The node JSON `discovery` object accepts
`{"mode":"static"}` or `{"mode":"hints","zones":["a","b","c"],"buckets":3}`.
`NodeConfig::connect` returns `ConnectedLog`. `connect_with` takes an explicit
address resolver for hosts that wire storage and discovery themselves.

#### Historical RTDB import snapshot

What RTDB named before migration (a grep of `rtdb/rust` at `origin/main`, 2026-12-04):
`logkeeper_contract::next::log::{HeadRecord, Head, D_SEG, DbId, ..}` and `as contract` (`e2e`, `rtdb-logkeeper`),
`logkeeper_contract::segment_keys::SegmentKey` (`e2e`), `logkeeper_contract::next::Scope` (`e2e`),
`logkeeper_contract::next::log::identity::TestIdentities` (`rtdb-logkeeper` tests),
`signed_logkeeper::stream::log::{Log, KeeperSet, LogConfig, port::{KeeperPort, PortError}, net::TransportPort,
register::{..}, hints::{HintState, KeeperHint, hint_prefix, keeper_set}, keeper::{SegRefusal, SegReply,
SegRequest, Caller}, memory::MemoryKeepers, identity::TestIdentities, store::{SegmentStore, StoreSettings}}`,
`signed_logkeeper::stream::transport::{NodeIdentity, Discovery, CaIdentityVerifier, connect}`,
`signed_logkeeper::stream::kwire::Transport`, `logkeeper_history::KeeperId`, and keyhome's root items and
`keyhome::metrics::*`. Each is in a table above.
