# Codex source tasks: Logkeeper god-object splits

Briefs for Codex agents. The first five splits ran alongside TERM-v1 and API-v1, which
worked in `contract/`, `src/`, `law/` and the keeper state machine.

Claim a task by editing its `status:` line (`todo` → `claimed <agent>` → `landed <sha>`). Append new
tasks rather than editing old ones.

## Rules for every task (owner directives, 2026-12-04)

- **No builds.** No cargo check, build, test or clippy, and no Verus, Lean or TLC. Write carefully: one
  final pass compiles and tests everything.
- **Behaviour unchanged.** Every item keeps its name and its public path at the crate root. Only private
  module layout changes. Keep visibility the same (`pub(crate)` stays crate-visible).
- **Moves must be mechanically safe.** Move whole items or `impl` blocks. Before each commit, check by
  reading that every `use`, `super::` and `crate::` path resolves from the new location, and that `cfg`
  and macro attributes moved with their items.
- **Static gates only, run before every push:**
  - `sh .githooks/pre-push`, which also refuses committed merge-conflict markers. After every rebase, also run
    `git grep -nE '^(<<<<<<<|=======|>>>>>>>)( |$)'`: nothing compiles, so nothing else would catch them.
  - `python3 verification/verus/run.py --static`, the proof-binding check (text only). If it names a
    moved item, update the binding in the same commit.
  - `python3 -I tools/crate-graph/crate-graph endgame --enforce` (uses `cargo metadata` only). It must
    stay at 15/15.
  - `sh .githooks/pre-push`.
- **How to land (MANDATORY; never stop because a push was rejected):** after each commit run
  `sh /Users/sachaichbiah/code/logkeeper/tools/land.sh sh .githooks/pre-push` (RTDB lanes:
  `sh /Users/sachaichbiah/code/logkeeper/tools/land.sh dev/lint-vocabulary.sh`). It fetches, rebases, merges the
  append-only VERIFY-DEBT.md automatically by keeping both sides (a conflict in PROOF-TASKS.md or CODEX-TASKS.md, whose
  status lines are edited in place, stops with exit 2 for you to resolve by hand), refuses
  conflict markers, runs the gate, pushes, and retries until it lands. Exit 0 = landed. Exit 2 = a real code conflict:
  resolve those files (keep others' newer code, re-apply your change), `git add`, `git rebase --continue`, run it
  again. Exit 3 = gate failed: fix, commit, run again. A non-fast-forward rejection is never a reason to stop.
- **Land on main progressively.** One small commit per step, pushed as soon as its gates pass. Rebase
  before every push: other lanes push to main all the time.
- **Every commit message:**
  - ends with a `Verify:` trailer listing the packages to check, clippy and test, plus "built: no";
  - adds a row to `VERIFY-DEBT.md`.
- **Never** use `git stash`, pattern kills (`pkill -f`), `cargo fmt` on the workspace, or `--no-verify`.
  If anything is refused, stop and report.
- **Measure** before and after with `python3 -I tools/crate-graph/crate-graph run`: the god-object table
  in `god-objects.txt` and the module graph in `modgraph-api.txt`. Record both numbers in the commit
  message.

## G1 Split `logkeeper-net`'s transport module
status: landed 6b0d86a0
files: `net/src/transport.rs` (1,151 lines), `net/src/certificate.rs`, `net/src/lib.rs`
today:
- `NodeIdentity` has methods in 3 blocks across 2 files: `transport.rs:82`, `:133`, `:168` and
  `certificate.rs`.
- One file holds all of these:
  - `ReloadingIdentity` (`:183`–`:340`);
  - `CaIdentityVerifier` and `KeeperVerifier` (`:341`–`:485`);
  - `Discovery`, `DnsDiscovery`, `StaticDiscovery` and `environment_discovery` (`:486`–`:576`);
  - `connect` and the `Client` with its `Transport` impl (`:577`–`:771`);
  - `admit` and `serve_connection` (`:772`–end).
target: private modules behind net's unchanged root facade:
- `identity`: every `NodeIdentity` method in one home, plus `ReloadingIdentity` and `pem_fingerprint`;
- `verify`: `CaIdentityVerifier` and `KeeperVerifier`;
- `discovery`: the discovery items;
- `client`: `connect` and `Client`;
- `serve`: `admit` and `serve_connection`;
- `transport.rs` is then left with the TLS client and server configuration, or is removed.

Feature gating stays as it is: everything TLS stays behind `tls`.
done-when:
- `NodeIdentity` has exactly one impl file for its inherent methods;
- no net module is over about 400 lines;
- the facade exports are byte-identical;
- the gates pass.

## G2 Split `logkeeper-server`'s config module
status: landed ed06b99e
files: `server/src/config.rs` (834 lines), `server/src/lib.rs`, `server/src/main.rs`
today: `config.rs` mixes four things:
- the data types `Config` (`:61`) and `HintConfig` (`:99`) with their serde defaults;
- `Config::read`;
- `Config::serve`, about 150 lines from `:133`: it builds the store, starts the identity reload task,
  hint advertising and metrics, and runs the accept loop;
- `render_metrics` (`:287`) and `KeeperService` (`:51`).
target: private modules behind the unchanged server root (`Config`, `HintConfig`):
- `config`: the data, the serde defaults and `read`;
- `serve`: `Config::serve`, rewritten as a short sequence of named private start-up steps (open store,
  start reload, start hints, start metrics, accept loop). These are pure moves of existing statements
  into private fns with the same captured values, and the order of operations is unchanged;
- `metrics`: `render_metrics`;
- `service`: `KeeperService` and its `SegmentService` impl.
done-when:
- the `serve` body is under about 40 lines and calls the named steps;
- `tests/deploy_config.rs` still compiles by reading;
- the gates pass.

## G3 Name proto's wire cursors, and split encode from decode
status: landed d0c7762d
files: `proto/src/wire.rs` (775 lines), `proto/src/hint.rs`, `proto/src/lib.rs`
today:
- Two different private types are both named `In` (`hint.rs:48` and `wire.rs:104`), and the tool counts
  them as one 25-method god object.
- `Out` (`wire.rs:27`) is the writer.
- `wire.rs` mixes encode and decode for every message family.
target:
- Rename the cursors: hint's `In` → `HintReader`, wire's `In` → `WireReader`, `Out` → `WireWriter`. All
  are private, so there is no API change.
- Split `wire.rs` into private `wire/encode.rs` and `wire/decode.rs`, or one module per message family
  if that reads better. The public `wire` namespace keeps its 7 items exactly.
- Wire bytes must not change. Golden-byte tests exist in `proto` (and the conformance kit): do not edit
  expected bytes.
done-when:
- no homonym appears in the god-object table;
- `wire` has no file over about 350 lines;
- the gates pass.

## G4 keyhome: give `LineageSecrets` one home, and split `Keyring`
status: landed b0c58464
files: `keyhome/src/lineage.rs`, `keyhome/src/custody.rs`, `keyhome/src/keyring.rs`, `keyhome/src/lib.rs`
today:
- `LineageSecrets` has inherent methods in `lineage.rs:44` and `custody.rs:21`.
- `Keyring` (`keyring.rs:55`, 14 methods, 159 lines) mixes its storage format, rotation and successor
  logic, and reads and writes through the key home.
target:
- **`LineageSecrets`:** all its inherent methods in `lineage.rs`. `custody.rs` keeps only the
  custody-group items, calling `LineageSecrets`' public or `pub(crate)` methods.
- **`Keyring`:** a private `keyring/format.rs` (encode and decode, `KEYRING_FORMAT`) and a private
  `keyring/rotation.rs` (successor and rotation decisions as pure functions over the decoded form), with
  `Keyring` keeping I/O and orchestration.
- keyhome's root facade, as wave 5 left it, stays unchanged.
- Don't move `MemoryKms`, `MemoryKeyBucket`, `FileKms` or `FileKeyBucket`: they are production code
  (RTDB standalone) with a documented rule exemption.
done-when:
- each of the two types has one impl file;
- rotation logic is in pure functions;
- the gates pass.

## G5 history: make `InclusionProof` reviewable
status: landed 7a973752
files: `history/src/proof.rs` (874 lines), `history/src/lib.rs`
today:
- One `impl InclusionProof` block holds `verify` (`:347`), `verify_with` (`:358`, about 210 lines),
  `resolve_anchor` (`:571`, about 160 lines), `bytes` (`:731`), `decode` (`:769`) and `read` (`:779`).
- `Input` (`:848`) is the byte reader.
- This is the code auditors trust, so it should be the easiest to read.
- `resolve_anchor` and `verify_with` are named by TRACE.md and possibly by the link checker, so
  `run.py --static` will tell you if a binding moves.
target: private modules behind history's unchanged root facade:
- `proof/codec.rs`: `bytes`, `decode`, `read` and `Input`;
- `proof/verify.rs`: `verify` and `verify_with`, with `verify_with` broken into named private step
  functions (anchor check, step walk, digest fold). Each step is an exact move of existing statements,
  and the order and early returns are unchanged.
- `proof/anchor.rs`: `resolve_anchor`.

Keep the method names and signatures. If a binding names `proof.rs` by path, update it in the same
commit.
done-when:
- no history function is over about 80 lines;
- `history/src/proof/tests.rs` still resolves its imports by reading;
- the gates pass.

## Later (do not start yet)

- **`keeper::Segments`** (`keeper/src/core.rs`, a 656-line `decide`): one handler module per
  `SegRequest`, with `decide` as a thin dispatcher. Waits for TERM-v1 c2 (terminal fence) to land.
- **`tests/log.rs` (3,684 lines) and `testkit/src/conformance/log.rs`:** split by topic. Waits for
  API-v1 c7, which rewrites the call sites.
- **`logkeeper::Log`:** being reshaped by API-v1 itself (role traits and the Writer capability). Not a
  Codex task.

## G6 Split `keeper::Segments`'s `decide` by request
status: landed 6f8afb9f
files: `keeper/src/core.rs` (1,341 lines), `keeper/src/lib.rs`
today: `Segments` (`core.rs:209`, 21 methods, 656 lines in one impl) holds a `decide(caller, now_ms, wall_us, request)`
that matches the 9 `SegRequest` kinds (Genesis, Append, Beacon, Fence, Repair, Query, Read, Describe, Trim) inline,
plus `Live` (`core.rs:55`) and the WAL event application. TERM-v1 c2 has landed and API-v1 changes no keeper code
(keepers see only Fence/Repair), so this is now free.
target: `keeper::core` becomes a private module tree: `core/mod.rs` keeps `Segments`, its state and a thin `decide`
that dispatches; one private module per request family (`genesis`, `append` (+beacon), `fence` (+repair),
`read` (query/read/describe), `trim`), each an `impl Segments` block with the handler moved verbatim; `live.rs` for
`Live`; `apply.rs` for WAL event application. `decide` stays pure (no I/O, no clock beyond its arguments). The keeper
crate's root facade is unchanged.
caution: `keeper-not-codec` crate-graph rule applies to `logkeeper_keeper::core`; `law_tests` and keeper unit tests
live beside it — keep their `use super::` paths resolving. Verus/link bindings: run `run.py --static`.
done-when: `decide` under ~60 lines; no core file over ~350 lines; gates pass.

> **API freeze (2026-12-04):** RTDB is migrating to 4251b865. Until it reports done, no public item of any
> Logkeeper crate may be removed, renamed or change signature. Additive and private-layout changes only.

## G7 Split `logkeeper::Log` by role
status: landed 26cafbe3
files: `src/log.rs` (2,849 lines), `src/recovery.rs`, `src/writer.rs`, `src/lib.rs`
today: `Log` (`log.rs:234`, 46 methods, ~2,300 lines in 2 impl files) implements all five API-v1 role traits
(`Heads`, `Reads`, `Writer` host, `Maintenance`, `Clock`) plus `seal_steps`, genesis `prepare`, install, fence and
recover, checkpoint building, orphan bookkeeping and witness, in one file.
target: private modules under `src/log/`, each an `impl Log` / trait-impl block moved verbatim:
`heads.rs` (create, adopt, seal, seal_steps, the `Heads` impl), `genesis.rs` (prepare, install,
sealed_predecessors, fence_unused, admit), `reads.rs` (`Reads` impl, read, feed, query, fresh, predecessor),
`maintenance.rs` (`Maintenance` impl: fence, trim, drop_segment, orphans), `clock.rs` (`Clock`/witness),
`checkpoint.rs` (checkpoint, committed_seal and their predecessor walk); `log/mod.rs` keeps `Log`, `Inner`,
construction and shared helpers. `writer.rs`'s `WriterHost` boundary stays (no `writer`→`log` cycle; crate-graph
R8b).
done-when: no file under `src/log/` over ~450 lines; `Log` keeps its public surface byte-identical; gates pass.

## G8 Split the client integration tests by topic
status: landed 5d7276f5
files: `tests/log.rs` (4,585 lines)
target: `tests/log/main.rs` with shared fixtures in `tests/log/support.rs` and one module per topic (e.g.
`genesis`, `seal_and_terminal`, `append_and_outcome`, `reads_and_feeds`, `fence_and_recovery`, `checkpoint`,
`drop_and_keys`, `witness`, `placement_and_hints`, `pool_move`). Move tests verbatim; every test keeps its name
(TRACE.md and VERIFY-DEBT.md cite them by name — update any path cited as `tests/log.rs::name` to the new module
path).
done-when: no test file over ~600 lines; the test name set is identical before and after (compare a
`grep -h 'fn ' | sort` of `#[tokio::test]`/`#[test]` functions); gates pass.

## G9 Split the conformance suite and the reference log
status: landed 3bc663a0
files: `testkit/src/conformance/log.rs` (2,048 lines), `testkit/src/reference.rs` (1,343 lines; `MemoryLog`, 24
methods, 1,018 lines)
target: `conformance/log/` with one private module per contract area (heads, terminal, writer, reads, checkpoint,
drop, witness), `run` and `LogHarness` unchanged at `logkeeper_testkit::conformance`; `reference/` with
`MemoryLog`'s role-trait impls one per module (`heads`, `reads`, `writer`, `maintenance`, `clock`) and the world
state in `reference/world.rs`. Public testkit surface (wave-5 facade) unchanged.
done-when: no file over ~500 lines; conformance case names unchanged (TRACE cites them); gates pass.

## G10 Stale-reference sweep after the crate-graph and API-v1 cutovers
status: landed 28cd3ba9
files: every `*.md` and Rust doc/comment in the repo, except dated historical records (`docs/CRATE-GRAPH.md` §2–§9,
`docs/endgame/drafts/`, `DECISIONS.md` history rows, `CHANGELOG*`, `VERIFY-DEBT.md` rows, `tools/crate-graph/` which
is vendored)
today: ~330 hits for retired paths and names: `stream::`, `next::log`, `src/stream/…`, `contract/src/next/…`,
`LogError`, `LogResult`, `LogApi`, `set_root_fetch`, `Unavailable` (as a log error), `Next::Cold`, `End{successor,
lost}`, plus pre-split file paths (`src/stream/log/keeper.rs`, `transport.rs`, `kwire/`, `tests/log.rs` before G8,
`reference.rs` before G9, `keeper/src/core.rs` before G6, `src/log.rs` before G7).
target: each live reference points at today's path or name (use `docs/CRATE-GRAPH.md` §10.9 and
`docs/endgame/API-v1.md` for the mapping); TRACE.md / IMPLEMENTATION.md / CONTRACT.md / SPEC.md / READMEs / operator
guide / rustdoc links all resolve. Text only: no code change. Add `tools/stale-refs.py` (python -I, no deps) that
greps for the retired set and fails on live hits outside the exempt list, and call it from `.githooks/pre-push`.
done-when: `tools/stale-refs.py` reports 0 live hits; gates pass.

## G11 A final-pass planner for VERIFY-DEBT
status: landed 95dcc721
files: new `tools/verify-debt/` (python -I, stdlib only), `.githooks/` untouched
today: build/test/prove are deferred; `VERIFY-DEBT.md` (Logkeeper, ~180 lines) and every commit's `Verify:` trailer
record what is owed, in free text. RTDB (`VERIFY-DEBT.md` "Per commit" lines) and Bijection (`VERIFY-DEBT.md`) keep
similar ledgers in their own formats.
target: `tools/verify-debt/plan.py --repo <path> --since <rev> [--format logkeeper|rtdb|bijection]` reads the ledger
and the `Verify:` trailers of every commit in `<rev>..HEAD`, normalises them into commands (cargo check/test/clippy
with package and test filters, Verus areas, Lean, link, TLC cfgs, e2e scenarios, lint/gates), dedups, orders them
cheap-to-expensive (check → clippy → unit tests → integration → chaos/fuzz → proofs → e2e), and groups them by commit
range so a failure can be bisected to the commits that owe it. Output: a markdown plan and a JSON plan; `--emit-sh`
writes a shell script that runs the plan with per-step logs and stops at the first failure. It must RUN NOTHING
itself (no cargo, no provers). Unit tests with fixture ledgers for all three formats (copy small real samples from
RTDB `VERIFY-DEBT.md` and Bijection's, read-only, via `git show origin/main:VERIFY-DEBT.md` in those repos at
/Users/sachaichbiah/code/rtdb and /Users/sachaichbiah/code/bijection).
done-when: plan.py produces a plan for Logkeeper since 8b0f5fa7 and for RTDB since 155dd9f37d with no unparsed rows
(or an explicit "unparsed" section listing them); its tests pass with `python3 -I -m unittest`; gates pass.

## G12 Fuzz targets for the new wire and seal formats
status: claimed codex-g12
files: `fuzz/fuzz_targets/` (new targets), `fuzz/Cargo.toml`, `proto/src/{hint.rs,wire/*}`, `contract/src/segment.rs`
today: SCALE-v1.1 and HEADS-v1 added new encodings with no fuzz coverage: `KeeperHint` v6 (state trailer),
`BucketSummary::{Leaf, Split}`, the 152-byte `BatchSeal` (`last ‖ previous_last ‖ previous ‖ chain ‖ commit ‖ sig`),
`SegRefusal::{Draining (17), Equivocated{held} (18)}`, wire VERSION 0xEE.
target: one fuzz target per new decoder (`hint_v6`, `bucket_summary`, `batch_seal`, `seg_refusal`), each: decode
arbitrary bytes without panic; if it decodes, re-encode and decode again to the same value (round trip); for
`batch_seal`, also check `span_valid`/`holds`/`links_onto`/`equivocates` never panic on decoded inputs. Add seed
corpora built from the encoders. Register them in `fuzz/Cargo.toml`. Do NOT run cargo fuzz (no builds).
done-when: four targets with seeds; gates pass.

## G13 Make the final-pass planner parse every ledger entry
status: claimed codex-g13
files: `tools/verify-debt/` (`plan.py`, `sources.py`, `commands.py`, their tests and fixtures)
today: `plan.py` leaves entries unparsed: 56 for Logkeeper (`--since 8b0f5fa7`) and 347 for RTDB
(`--repo /Users/sachaichbiah/code/rtdb --head origin/main --since 155dd9f37d --format rtdb`). Each unparsed entry is
a deferred check the final pass would silently skip.
target: run both commands (python only), read the "unparsed" sections, and extend the normaliser so every entry maps
to concrete commands (cargo check/test/clippy with package and test filters, Verus areas, Lean, link, TLC cfgs,
e2e scenarios, wiki/lint steps, crate-graph/stale-refs/persisted checks, terraform fmt/validate). Entries that are
genuinely not commands ("none (documentation)", "built: no" alone) are classified as "no check owed" explicitly,
not left unparsed. Add a fixture test per new pattern, using small real samples. Also run it on Bijection
(`--repo /Users/sachaichbiah/code/bijection --head origin/main --format bijection`, pick `--since` as the first
VERIFY-DEBT commit there) and include its patterns.
done-when: 0 unparsed entries for all three repos (or each remaining one listed in the README as a known gap with a
reason); `python3 -I -m unittest discover -s tools/verify-debt` passes; gates pass.
