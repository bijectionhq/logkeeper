# Critique: can the unified kernel wave be executed?

Reviewer lens: whether the plan can be executed. Target: `verification/kernel/README.md` (the unified design), and the boundary documents its
wave cites (`1-authority.md` through `5-contract.md`). Snapshot: `/Users/sachaichbiah/code/lk-kernel-design`, detached at
`521ad12d`. Nothing was built. Every claim below was checked with `git`, `grep`, `sed` or `cat`
against the snapshot, the RTDB repository (`origin/main`, read-only) or the tool directory on the
design host. Line references are to the snapshot.

The design is sound as a target. The wave in section G cannot run as written. Four findings
block it. Each would stop or corrupt the wave in its first days, whatever the agents do. Twelve
more are important: each leaves a gate unrunnable, gives a file two owners, or leaves a
retirement with no owner.

Severity key:
- **blocking**: the wave cannot proceed, or `main` breaks, unless this is fixed first.
- **important**: a named gate or ownership rule fails. An agent will hit this.
- **minor**: wrong or vague text that does not stop work.

---

## Blocking

### X-1. The Rust cut-over spine cannot pass any per-branch gate (blocking)

**Claim in the design.** In G.1, every workstream passes `cargo test -p <crate>` for each crate it
touches. In G.3, W2 merges into `kernel/cutover` first, then W3, W4 and W6 in parallel, then W7.
W2's wire cut-over deletes `Seal`/`Sync`/`Append`/`Recover`/`Check`/`HeadShare`/`MarkReplay`/
`Consistency`/`SampleClock`/`StageOriginal`/`Damaged`/`Restore`/`Create` (G.2 W2). W4's H1 is a
"hard-cut-over commit" that changes `Leaf`, `Link`, `Genesis` and the encodings
(`3-history.md` §6 H1).

**Evidence.**
- 77 files under `src/` reference `wire::` or the deleted request variants
  (`git grep -l 'Request::\(Seal\|Sync\|Append\|Recover\|Check\|Create\|HeadShare\|MarkReplay\)\|Refusal::Stale\|wire::' src`).
  Every owner has some: W3 (`keeper/{mod,state,wal,checkpoint,ledger,...}.rs`), W4
  (`keeper/{chain,round,metrics}.rs`, `writer/{history,certify,authority}.rs`, `journal.rs`,
  `main.rs`, `commands/prove.rs`), W5 (`simulation/{mod,combined,recovery,guards}.rs`), W6
  (`proposer/**`, `writer/**`, `testing/**`, `timed.rs`) and W7 (`repair.rs`, `repair/**`,
  `clock.rs`, `simulation/{repair,reconfigure}.rs`).
- `history::Link` (`history/src/chain.rs:23`), `history::Member` (`history/src/genesis.rs:21`) and
  `history::Leaf` (`history/src/proof.rs:27`) are used throughout the root crate. W4 owns them.
  B.1 places the new `Link`, `Member`, `Genesis` and `Params` in `history/src/authority.rs`, which W2
  owns.
- W2's own grep gate, `git grep -n "Stale\|chain_head\|publication_cut\|sync_head_valid\|may_admit" src/stream/keeper src/stream/wire.rs`,
  hits 133 lines today. Most are in files W2 does not own: `state.rs` (40), `tests/chain.rs` (26),
  `chain.rs` (16), `round.rs` (13), `tests.rs` (10), `simulation/guards.rs` (7), `offline.rs` (4),
  and others. W2 cannot pass its own gate alone.

The first spine merge therefore leaves the root crate uncompilable until W3, W4, W6 and W7 have all
landed. No spine branch can show a green `cargo test` on its own. The only gate that can ever run
is the G.4 gate, at the end.

**Fix.** Use a strangler sequence instead of a serial spine. This can be combined with X-4.
1. W2 adds the kernel types, `authority.rs`, `kernel.rs` and a **new** wire module
   (`src/stream/kwire.rs` and a new codec, or a `wire::v2` submodule) *beside* the old ones. W4
   adds the new history types in new modules (`history/src/kernel/` or `history/src/v2/`) beside
   the old ones. Each lands with its unit tests and Verus areas while the old path still compiles.
2. W3, W4, W6 and W7 port their files to the new types, each on top of a compiling tree.
3. A single **switch** step (S) changes the dispatch to the new wire and deletes the old one. Give
   S to one owner, the integrator (W8), with a written list of every file it may edit.
4. Write each grep gate for the step that can make it empty. The `Stale`/`chain_head` grep
   belongs to S, not to W2.

### X-2. W1's Phase 1 Lean deletions break `main` and CI

**Claim in the design.** W1 is a proof-only branch that merges to `main` "once its gate is green"
(G.1). Its deliverables delete `JournalRefinement`, `StreamReconfiguration`, `StreamJournal`,
`StreamIO`, `StreamIOWitness`, `StreamWriter`, `StreamRecovery`, `StreamRpc`, `StreamHead`,
`StreamRead`, `StreamProposer`, `StreamAsync` and `StreamReplacement`. They also replace the
content of `Kernel.lean`, and they "generalize" `DurableAcceptor.lean` and `PrefixAgreement.lean`
in place (C.1, C.4, G.2 W1).

**Evidence.** Everything still on `main` depends on those modules until the Rust cut-over lands:
- Import chain: `Kernel.lean` ← `JournalRefinement` ← `PrefixAgreement` ← `DurableAcceptor` ←
  `StreamJournal` ← `StreamWAL` (each file's line 1). W3 keeps `StreamWAL.lean`, but it imports
  `StreamJournal`, which W1 deletes.
- The link registry `verification/link/specs.json` maps the shipped `rules.rs` and
  `writer/decision.rs` functions to `Logkeeper.StreamJournal.*`, `StreamIO.*`,
  `StreamReconfiguration.*`, `StreamWriter.*` and `StreamHead.*`. `Equivalences.lean:40,258` opens
  `StreamJournal PrefixAgreement JournalRefinement`. The old Rust stays on `main` until G.4, so these
  links must keep passing on `main` until then.
- `StreamTrace.lean:1` imports `StreamReplacement`. `run_stream_traces.py` replays the *current*
  simulator's keeper rows against it, and CI runs it (`.github/workflows/test.yml`, `--seeds 500`).
- `run_stream_io_controls.py:439-447` mutates `StreamIO`, `StreamWriter`, `StreamHead`,
  `StreamReplacement`, `StreamWAL`, `StreamRpc`, `StreamRead` and `StreamRecovery`. CI runs it.
- `119-stream-journal/run.py:165` requires 21 theorems in `StreamJournal.lean`, and lines 203-223
  mutate `StreamReconfiguration.lean`.
- The old `Kernel.lean` declares `namespace Logkeeper` / `namespace Kernel` (lines 3, 7). The new
  hierarchy uses the same `Logkeeper.Kernel.*` names. While both exist, the aggregator name
  `Logkeeper/Kernel.lean` and its declarations collide.

The global gate (`lake build`, `link/run.py`) therefore fails on W1's branch, or W1 never merges
until the cut-over. In either case, nobody can rely on "proof-only branches merge to main
independently".

**Fix.**
- **Phase 0 (W8.0).** Move the legacy model to `Logkeeper/Legacy/*.lean`, with namespace
  `Logkeeper.Legacy.*`. Change each import line and each fully qualified name in `specs.json`,
  `Equivalences.lean`, `StreamTrace.lean`, `run_stream_io_controls.py` and
  `119-stream-journal/run.py` in the same commit, with no change in verdicts. That frees
  `Logkeeper/Kernel.lean` for the new aggregator.
- **Phase 1.** W1 builds only *new* files. The new `Kernel/Quorum.lean` takes a copy of what it
  needs from `JournalRefinement` and `DurableAcceptor`. W1 does not edit any `Legacy/` file.
- **Retirement step R** (after the switch in X-1). One owner deletes `Legacy/`, the legacy link
  areas, the legacy trace rows and the legacy controls. Today no step in G.2 owns this (see I-5).

### X-3. Owner decisions must be settled before Phase 2, and G.2 contradicts F and G.3

**Evidence.**
- Section F, U1: "Blocked until decided: … keeper `Join`/`Accept` wire (W2)". G.2, W2: "Proceeds
  on U1, U5, U12–U14 (recommended)". The two sections disagree. W2's day-1 deliverable (the types
  `Ballot`, `Params`, `Link`, `Entry`, `KRequest`, `KReply`) fixes U1 (`Join{genesis}`), U5 (the
  `End` link), U10 (`Params`), U13 (the four-field ballot) and U14 (the tenure). W3, W4 and W6 then
  compile against those types. The types are not "local and revertible", which is how F defines
  "Proceeds regardless".
- G.2, W2 deletes `MarkReplay` (blocked on U7), `SampleClock`/`StageOriginal` (blocked on U2) and
  `Create`, which keyed opening's `namespace_genesis` needs (blocked on U8). G.3 says that while
  U7 and U8 are undecided, those APIs "stay as deprecated shells over the new kernel". A bookmark
  shell has nothing to stand on: E5 deletes the bookmark from `Trim`, `Sync`, the view and the WAL.
  `ReplayBookmark` appears today in `wire.rs`, `codec.rs`, `keeper/{rules,state}.rs`,
  `proposer/mutation.rs` and `writer/mod.rs`.
- U1(b) slims the leaf to a digest (E18 deletes `Leaf.timing`), and W4's format cut-over proceeds
  on U1. But F lists "`Leaf.timing` removal" as blocked on U2. While U2 is open, W4's H1 has no
  consistent target.
- The W3 gate requires `git grep "stage_round…"` to be empty under `src/stream/keeper`.
  `stage_round` is part of the timed path (U2). The W3 row itself says "S0's timed … parts are
  blocked on U2". The gate cannot pass while U2 is open.

**Fix.** Add a launch checkpoint to G.3: **Phase 2 does not start until the owner has recorded U1,
U5, U10, U13 and U14.** For U2, U7 and U8, the owner picks one option before launch:
- (a) decide them, so that W2, W3, W4 and W6 delete everything in one cut-over (recommended,
  because the cut-over is a hard one and shells cost more than deletion);
- (b) carry the legacy features into the new kernel as explicit, specified fields, which also
  means proving the bookmark, which no guarantee needs;
- (c) leave the legacy wire variants in place, and postpone the switch (X-1 step 3) until the
  decision.

Then rewrite every gate that names a U-blocked symbol so that it is conditional on that decision.

### X-4. OWNER DECISION: the `kernel/cutover` integration branch breaks a standing owner rule

**Evidence.** G.1 merges every Rust branch into the long-lived integration branch `kernel/cutover`,
which reaches `main` only at G.4. The owner's standing rule (relayed 2026-11-25, recorded in the
session memory `pin-only-main-commits.md`) is: "No long-lived side branches as integration points.
Land work on `main`, then delete the branch." The rule came from an incident: RTDB pinned a
Logkeeper commit that lived only on an integration branch and did not build. RTDB `origin/main`
currently pins Logkeeper `6029404645…` (`rust/Cargo.toml:59-60`), so `main` may move without
breaking RTDB.

**Options.**
- (a) Keep `kernel/cutover`, as an explicit exception to the rule.
- (b) Strangler on `main` (X-1). New modules land on `main` additively, each with a green `main`
  gate. The switch (S) and the retirement (R) are two final commits on `main`. RTDB re-pins only
  after R.
- (c) One agent does the whole Rust cut-over on one short-lived branch.

**Recommend (b).** It keeps the owner's rule, gives every step a gate that can run, and removes
X-1.

---

## Important

### I-1. The test gates omit the Cargo features the tests need

**Evidence.** `src/stream/mod.rs:5,12,16` gates `codec`, `testing` and `transport` behind the
features `stream` and `testing`. `simulation/semantic.rs:10` imports `crate::stream::testing::FaultJournal`
and uses `serde`, which is optional (`Cargo.toml:15-16`). `keeper/mod.rs:1445-1446` compiles
`simulation` under `cfg(test)` alone. The repository's own command is
`cargo test --locked --features testing --lib stream::keeper::simulation` (`README.md:63`).

The following gates have no `--features testing` or `--all-features`, so they fail to compile or
select nothing:
- W2: `cargo test --lib stream::keeper::kernel`
- W3: `cargo test --lib stream::keeper`, `cargo test --release --lib simulation::crash`, and the
  seeded runs
- W6: `cargo test --lib -- stream::writer stream::proposer`, and `seeded_`
- W7: `cargo test --lib -- stream::repair stream::placement`
- G.4: `cargo test --release --lib seeded_`, `cargo test --release --lib simulation::crash`

**Fix.** Add `--locked --features testing` to every root-crate command. Also require each gate to
print a non-zero test count; an empty filter passes silently. Append `-- --test-threads=1` where
the simulator expects it (`README.md:63`).

### I-2. W6's conformance gate cannot run, and W6 writes into W5's files

**Evidence.** The W6 gate is "`cargo test -p journal-contract --all-features conformance` against
`Cluster::in_memory` and `Cluster::start`". `journal-contract` cannot depend on `logkeeper`,
because `logkeeper` depends on it (`Cargo.toml:19`). Conformance against `Cluster` runs today from
the root crate: `src/stream/testing/cluster.rs:698` calls `journal_contract::conformance::run`, and
`writer/tests/mod.rs:1597` does the same. W6 also places "Conformance C1–C7 … in the contract
suite", that is `contract/src/conformance/**`, which W5 owns (`contract/**`).

**Fix.** Change the gate to `cargo test --locked --features testing --lib -- stream::writer::tests::conformance`
(or whichever root-crate test calls `conformance::run` on both cluster kinds). Give the C1–C7 case
definitions to W5, as `contract/src/conformance` cases that W6 requests. W6 only wires them up in
`testing/cluster.rs`.

### I-3. The boundary step tables give different owners from G.2, and the deliverables point to them

**Evidence.** G.2 tells the agents to implement "B4 S0–S11", "B3 H0–H8" and "B5 K1–K10" "with this
design's names". Those tables assign files differently from G.2:
- `3-history.md` §6:
  - H5 owns `src/stream/{wire.rs,codec.rs}`, `keeper/rules.rs` and `check_journal_wire.py`, which
    G.2 gives to W2.
  - H6 owns `writer/reconfigure.rs` (W6).
  - H7 owns `simulation/*`, `run_stream_traces.py`, `check_stream_trace.lean` and the 119 TLA
    files, which G.2 splits between W3, W5, W7, W8 and W1.
  - H8 owns TJ and FI (W8).
- `4-durability.md` §6:
  - S4 owns `link/{specs.json, Equivalences.lean, controls.json, …}` (W8).
  - S8 owns `DurableAcceptor.lean` and `StreamIO.lean` (W1).
  - S9 owns `transport.rs` (W2) and `testing/cluster.rs` (W6).
  - S10 owns `simulation/playback.rs`, `StreamTrace.lean` and `run_stream_traces.py` (W8).
- `5-contract.md` §6:
  - K6 owns the whole link registry, `translate.py` and `verus/run.py` (W8).
  - K7 owns `writer/{mod,head,read}.rs`, `proposer/outcome.rs` and `testing/fault_journal.rs` (W6).
  - K8 owns `simulation/repair.rs` (W7).
  - K10 deletes `Kernel.lean` and `JournalRefinement.lean` (W1).

An agent that follows its cited steps will edit files another agent owns.

**Fix.** Add a table to G.2 that maps each boundary step ID to its W, keeping only the files G.2
gives that W. Mark steps that belong to another W as "not yours" (for example K6, K7, K8 and K10
for W5). State that G.2 supersedes every boundary §6 ownership column.

### I-4. Ownership overlaps that G.2 does not resolve

Each of these needs an edit beyond the four registration-line kinds G.1 allows:

| Path | G.2 owner | Also edited by | Why |
| --- | --- | --- | --- |
| `tests/cli.rs` | W8 | W4 | The W4 gate is an end-to-end `journal init → … → verify` test "in `tests/cli.rs`". |
| `Liveness/Machine.lean` | W7 | W1 | C.4: `StreamProposer`/`StreamAsync` "merge into `Liveness/Machine.lean`". B2's `Liveness/Machine` "extends `StreamProposer.Schedule`" (`2-takeover.md:424`), which W1 deletes. |
| `Attest/{Certificate,Chain}.lean` | W4 | W1 (source) | C.4: `StreamReconfiguration` certificates and genesis are "restated as HC1/HV14". W1 deletes the file and W4 restates it, but no order is given. |
| `119-stream-journal/run.py` | W1 | W3 | `run.py:226-236` builds `117-shared-wal/SharedWAL.lean` and `WALBridge.lean` (both W3). Retiring `WALBridge` (E40) means editing W1's `run.py`. |
| `keeper/durability.rs` (`SyncMode`), `transport.rs` + `transport/tests.rs`, `testing/cluster.rs`, `simulation/network.rs` | W3, W2, W6, W3 | all three | U19 (`Fsync` behind `testing`): `SyncMode` appears in all of these files (`git grep SyncMode src`). The W2 and W3 rows both claim the work. |
| `keeper/chain.rs` | W4 | W2 | D.1: `kernel.rs` "absorbs … `chain.rs` predicates". |
| `history/src/stamp.rs` | W4 | W7 | The `time_stamp` Verus area (W7) needs `verus_spec` attributes in this file. |
| `history/src/{chain,genesis,proof}.rs` types | W4 | W2 | B.1 places `Link`, `Member` and `Genesis` in `authority.rs` (W2). They exist today in W4's files. |
| `tests/testing_harness.rs` | W8 | W4, W6 | It uses `verified_failure_domains` (E9, W4) and `timed_original_capacity` (E1, W6). |
| `keeper/mod.rs` `SealPolicy`, `writer/mod.rs`, `testing/cluster.rs:508` | W3, W6, W6 | both | E11. Deleting the keeper half breaks W6's files until W6 lands. |

**Fix.** For each row, name one owner in G.2 and make the other workstream file a request with
it. The `SyncMode` row and the shared-types row belong to step 1 of the X-1 fix, with one owner
(W2 for the types, W3 for `SyncMode`).

### I-5. Several retirements have no owner

"A path not listed belongs to W8" (G.1), but none of W8's deliverables covers the following:
- `.github/workflows/test.yml`:
  - its Verus step lists `stream_chain stream_keeper stream_proposer stream_wal stream_writer`;
    two of these areas are retired;
  - its TLA loop includes `replacement`, which E38 deletes;
  - its Lean job runs `run_stream_io_controls.py` over legacy modules and replays only 500 seeds.

  After the cut-over, CI would fail or check retired code.
- The link registry's legacy areas `stream_keeper` and `stream_writer`. W8.0 splits them into
  `areas/<area>/`, but nobody deletes them when W2 and W6 retire the Verus areas.
- `verification/lean/run_stream_io_controls.py` and `verification/lean/stream-async.md`.
- `verification/opening-range/RangeTransfer.tla` (E4).
- Deployment configuration for the moved quota (E31):
  - `deploy/terraform/logkeeper-cluster/variables.tf:128-143` (`stream_quota_bytes`);
  - `deploy/tests/bootstrap.sh:85`;
  - `deploy/README.md:69`.

  `Limits` uses `serde(deny_unknown_fields)` (`keeper/rules.rs`, `struct Limits`), so these
  configs stop parsing once the field moves.
- Prometheus alerts and the Grafana board (`deploy/prometheus/logkeeper-alerts.yml`,
  `deploy/grafana/logkeeper.json`): `logkeeper_streams_degraded`, `logkeeper_corrupt_total` and
  `logkeeper_ledger_incomplete_streams` change meaning under E14 and E15.
- E10 targets `verified_ensemble`, which does not exist in Logkeeper (`git grep` is empty). It is
  RTDB's (`journal-logkeeper/src/history.rs:426`). Move it to G.5.

**Fix.** Add a retirement workstream R, owned by W8, after the switch. Its deliverable is the list
above plus every `Legacy/` item from X-2. Its gate is a name-absence grep over the whole tree, the
updated CI matrix, and `deploy/tests/*.sh` passing.

### I-6. The Verus and link targets for whole functions are larger than the toolchain supports today

**Evidence.**
- The existing areas verify **scalar factor functions only**. `keeper/rules.rs` verifies `may_seal`,
  `live` and similar functions, while `decide` sits under `#[cfg(not(verus_keep_ghost))]` (from
  `rules.rs:160` on). Harnesses include production files by `#[path]` as standalone modules
  (`verus/stream_keeper/proof.rs:3`), with `--no-external-by-default` and no crate dependencies.
- The kernel types reach unsupported types:
  - `Identity(Bytes)` (`contract/src/lib.rs:35`) and `Genesis(Bytes)` (`lib.rs:74`);
  - records held as `Arc<parking_lot::RwLock<Payload>>` (`keeper/state.rs:357`);
  - `history/src/merkle.rs` imports `sha2` and `crate::` types (lines 7-11).

  `kernel_keeper` (KK1–KK15 as `ensures` on the whole `step`) and the `history_*` areas need
  vstd-only types, plus an uninterpreted stand-in for every hash.
- The link translator extracts "the single result postcondition" of scalar functions
  (`link/README.md`, "Stream journal"). D.4 asks for whole-function links: `link_keeper_step`,
  `link_seal_advance`, `link_holder_advance` and `link_gate_advance`. The W2 gate accepts
  "`link_keeper_step` (or scalar fallbacks)", which no one can check objectively.
- B.2's `Join` rule computes `H(genesis) = stream` inside `step`. C.2 forbids `Kernel/*` from
  importing `Attest.Crypto`, and NX1 fails the build if it does.

**Fix.**
- Run a W8.0 spike of one or two days: a `verus_spec` on a toy `step` over a two-variant enum with
  a `Vec<[u8; 32]>`, translated and linked end to end. Record the result.
- From the spike, fix a closed list of links per area for this wave, choosing whole or scalar per
  link before launch. Make that list the gate.
- Require all kernel types to be vstd-compatible: `Identity` becomes a fixed-width id or an opaque
  index, payload bytes stay out of `step`, and hashes are uninterpreted `spec fn`s.
- Move the `H(genesis) = stream` check to the shell. `step` receives only the decoded `Params` and
  members (G7 already says the ID is computed "before any I/O").

### I-7. The kernel state's representation, and the identical-retry check, are contradictory

**Evidence.**
- B.2 gives `σ.log: Seq<Entry>` with `Entry = Record(LeafDigest) | Link`, and `step` over
  `(Life, KRequest, Ctx)`. B.1 and F state "kernel record entries are leaves".
- G6 says trim discards records but keeps leaves. A literal in-memory `log` therefore grows by
  32 bytes per record for ever.
- The production keeper does not hold the log: records live in packs (`keeper/state.rs:352-358`),
  leaves live in the on-disk ledger, and `decide` receives disk reads through a view (`rules.rs:1`).
- B4 decides that the identical-retry check **reads pack bytes**: "Comparing digests would put
  A-crypto into G3, which GL §1 forbids for the kernel" (`4-durability.md:116`). Its `plan_round`
  is pure over `(Images, PackView, LeafView)` (`4-durability.md:249`).
- So W2's `step`, which compares leaves, and W3's planner, which compares packs, would implement
  different retry rules. The `step` signature also does not match the planner that calls it (I3,
  DUR).

**Fix.**
- Before W2 starts, decide on one representation: Lean `Keeper.step` over the full `Seq Entry`.
  Rust `kernel::step` takes `(σ_meta, LogView, req, ctx)`, where `LogView` answers `len`, `entry_at`
  and `same_payload(i, bytes)`. The Verus spec treats `LogView` as a ghost `Seq`.
- Settle the retry rule: payload bytes, keeping A-crypto out of G3 as B4 argues, or digests, which
  needs an amendment to the A.1 rule. Record the choice as a design decision in section 0.

### I-8. Gates that cannot run, or cannot be checked objectively

- **Power-cut qualification** (W3, G.4: "passes on both Rex hosts (M1, M4)"). No script exists in
  the repository; `git grep -l power-cut` finds only design prose. The procedure
  (`deploy/README.md` "Qualify fsync"; TJ §15.1, `target-journal.md:1687-1700`) needs an
  independent observer and an abrupt reset of the host, and it was written for AWS XFS NVMe hosts.
  A Codex agent running on the host cannot reset that host. **Fix:** make it a human-run release
  qualification outside the merge gate. The merge gate is W3's automated crash-point enumeration
  (`simulation::crash`) plus the reply-before-sync negative build under fault injection.
- **Negative-control families with no runner.** ND1–ND19, NV1–NV23, NC1–NC30, NR1–NR10 and the Lean
  controls in W1 are each listed as "fail". Only Verus controls (`area.json`) and link controls
  (`controls.json`) have a runner today. **Fix:** every control must be an entry in a runner
  (`area.json`, `controls.json`, `run_*_controls.py`, or a `#[test] #[should_panic]` simulation
  control with a stable name), and the gate is that runner's exit code.
- **The W2 gate `check_journal_wire.py`** compares `wire.rs` with TJ's tables
  (`check_journal_wire.py:64` reads `verification/target-journal.md`). W8 owns TJ and rewrites it in
  Phase 3. W2's gate therefore fails until Phase 3. **Fix:** W2 owns the TJ wire tables (§§ that
  `check_journal_wire.py` parses) as a registration-like edit, or the check moves to step S.
- **`lake build` does not check modules that are not registered.** `lakefile.toml` declares the
  library `Logkeeper` with no `globs`, so `lake build` builds only modules reachable from
  `Logkeeper.lean`, which W8 owns. W3 has no explicit `lake build` target. Its `Kernel/Durable/*`
  modules are unchecked until W8 imports them. **Fix:** set `globs = ["Logkeeper.+"]` in Phase 0,
  and make `audit_axioms.py` walk the files on disk, not the import graph.
- **G.4 says "all 18 areas"**, but `time_stamp` is blocked on U2 and G.3 allows it to move to a
  follow-up wave. **Fix:** make G.4 list its areas explicitly, conditional on U2.
- **Gates with no command:**
  - W7: "`(Observation, Decision)` replay equals Lean `decide`" names no script.
  - W4: "0 disagreements over at least 10⁵ mutants" does not say what the reference is (Lean
    `Attest/Exec` would need a `[[lean_exe]]`, which W8 owns).
  - W7: "`Repairer::pass` under 300 lines" does not say how lines are counted.

  **Fix:** name the script, the lake executable and the counting rule for each.
- **Conditional gates.** W3 "(after W5, W7 land their halves)" and W5 "(every simulator seed once
  W6 lands)" cannot be checked when the branch merges. **Fix:** move these clauses to the S or G.4
  gate.

### I-9. Host, toolchain and evidence are not specified for the Rex hosts

**Evidence.**
- G.4 hardcodes `tools=/Users/sachaichbiah/code/codesign-agents/tools`. That directory exists on the
  design host (`sachas-mini-2`): it holds the Verus `0.2026.11.20.9da409b` archives,
  `z3-4.16.0-arm64-osx-15.7.3` and the `verus` launcher. G.1 runs every build on the Rex hosts,
  where this review could not confirm the tools exist.
- TLC needs Java and the jar that `study_tools.py` downloads.
- The session memory for the M1 host records that builds there go through
  `~/code/codesign-agents/guarded-cargo.py` under `mise exec cmake@3.31.12`, and that integrated pins
  did not compile on 2026-11-25 because the commits carried `[skip ci]`. The snapshot HEAD itself is
  `[skip ci]`.
- Eight worktrees, each with its own `target/`, Lean `.lake` and Verus scratch space, are not
  allocated to any host. No disk budget is given.

**Fix.** Add a G.0 "host sheet" to the plan, containing:
- which W runs on which host;
- the tool paths on each host, with a `verus --version`, `lake --version` and `java -version`
  check as the first command of every agent;
- a shared `CARGO_TARGET_DIR` per host;
- whether the guard wrapper is used.

Require an **evidence bundle** for every gate: the commit SHA, the host, each command, its exit
code and its log under `.results/`, committed or attached to the merge. Agents running with
`--dangerously-bypass-approvals-and-sandbox` otherwise report their own success with nothing to
check it against. Forbid `[skip ci]` on wave commits, or run the CI matrix on a Rex host as part of
G.4.

### I-10. The G.4 merge gate depends on the largest proofs, and their arithmetic needs a library the package lacks

**Evidence.**
- `verification/lean/lake-manifest.json` has `"packages": []`: there is no Mathlib or Batteries.
- The liveness statements use the real-valued clock bound `(g+Δ)(1+ρ) < quiet_ms` and rate bounds
  `[1−ρ, 1+ρ]` (`2-takeover.md:109,118`), and no number domain is chosen for them.
- The proof load is several times the current 7,090 lines of Lean: DUR, `impl_refines`, CR1, CK2
  "unbounded", HM/HV and LV1–LV9. G.4 makes the Rust cut-over's merge wait for all of it: "every
  link", "`lake build`", and CAP1–CAP3 via W8's `Guarantees.lean`.

**Fix.**
- State that ρ is in parts per million, as `Nat`, and that times are `Nat` milliseconds, so that
  `omega` and `decide` suffice. Alternatively, add Batteries as an explicit, pinned dependency;
  this is a scheduling choice.
- Split G.4:
  - **G.4a (switch/merge)** needs the Rust tests, the kernel Verus areas, the links of the areas
    touched, the simulations and trace replay, plus the KK/KL safety theorems.
  - **G.4b (evidence complete)** needs DUR, CR1/BR, liveness and CAP1–CAP3, and closes the FI rows.

  The design's guarantees stay the same. Only the order of evidence changes.

### I-11. OWNER DECISION: what "end to end" covers

**Evidence.** The owner's request asks to "implement all these things end to end". G.5 puts the
whole RTDB adapter outside this wave, together with the RTDB doc corrections (U16) and the test
audit (U21). Those cover `head(mode)`, `end`, `Ended`, `Unauthorized`, `Reader`, `trust_base`,
`Fenced.tenure`, `Params`, and the removal of the bookmark, keyed opening and `Timing`. RTDB calls
the deleted APIs today: `mark_replay`/`trim_with_bookmark` appear in
`db/src/{journal,multi}.rs` and `journal-logkeeper/src/lib.rs`, and `open_keyed` appears in
`journal-logkeeper` and five `server/src/multi/activation*` files. The design task treats RTDB as
read-only.

**Options.**
- (a) Logkeeper only: the wave ends at a pinned `main` SHA, as G.5 says.
- (b) Add a W9 for the RTDB adapter on RTDB's own branch, gated by RTDB's tests against the pinned
  Logkeeper SHA.
- (c) Like (b), but W9 starts against the X-1 step-1 types, so the API shape is tested before the
  switch.

**Recommend (c)** if the owner means RTDB Multi working end to end. It finds adapter-level API
mistakes while the Logkeeper switch can still change. Otherwise choose (a), and say so in the
launch brief.

### I-12. Phase 1 has dependencies that the G.3 graph does not show, and the machine links have two authors

**Evidence.**
- **W1's TLC gate.** It includes `custody` "(with W7's spec)" and `theft` "(with W4's spec)", so it
  cannot pass before W7 and W4 deliver those specs.
- **W4 depends on W3.** `Kernel/Interface.lean` (W1) exports "I-Leaves (from DU17)" (B.8 I2). DU17
  lives in `Kernel/Durable` (W3). Attest (W4) therefore depends on W3 through W1. G.3 shows no such
  edge.
- **W3 depends on W1.** `Kernel/Durable/{Gate,Disk}` are stated over `Life σ`
  (`4-durability.md:193`), which is defined in W1's `Kernel/Keeper.lean`. G.3 shows Gate and Disk
  as independent.
- **Two authors per link.** W1 writes `Kernel.Seal.advance`, `Kernel.Holder.*`,
  `Kernel.Observe.advance` and `Kernel.Outcome.classify` in Phase 1 and merges them to `main`. W6
  writes the Rust machines in Phase 2 and must prove `link_*` equivalences against W1's definitions
  (D.4). Two independent authors will not produce definitions that translate to the same terms.
  W6 has no right to change W1's merged Lean.

**Fix.**
- On day 1, W1 publishes `Kernel/Entry.lean` and the `Keeper.lean` types, which W3 and W7 import.
- Add the W3 → W1 Interface → W4 edge to G.3.
- Move W1's TLC `custody` and `theft` scenarios to W7 and W4 (each owns its own `.tla` module and
  its `run.py` scenario entry as a registration line), or out of W1's gate.
- Give each machine's Lean definition and its Rust `spec_*` to **one** owner. W6 then owns
  `Kernel/{Seal,Holder,Observe,Outcome}.lean`, and W1 consumes them in `Kernel/Impl.lean`.
  Alternatively, state that a link author may change the Lean definition if W1's laws still prove.

---

## Minor

- **M-1.** G.1 lists "an area list entry in `verus/run.py`" as a registration line, but `run.py`
  discovers areas by `AREAS.glob("*/area.json")` (`run.py`, main). The area list that does need
  editing is in `.github/workflows/test.yml` (I-5).
- **M-2.** D.4 `contract_spec` promises "eight scalar links" and names seven.
- **M-3.** G.1 branches every workstream from `origin/main`, but Rust branches need W2's types.
  W1, W3, W4, W5 and W7 each have both a proof-only part and a Rust part, which merge to different
  targets, so each needs two branches. Say so, or use the strangler (X-4 b), where every branch
  starts from `main`.
- **M-4.** The 10,000-seed trace replay in G.4 is 20 times what CI runs (500). No time budget is
  given. Give one, or shard the seeds across hosts.
- **M-5.** For a Holder with a Writer tenure, LV1 claims that "`Holder` … decrease[s] a lexicographic
  measure". Such a Holder accepts `Submit` indefinitely. The measure can only be per operation, so
  the Verus `decreases` laws for `kernel_holder` should be stated per event or per operation, not
  for the machine as a whole.
- **M-6.** D.3 says FI "counts five areas, and eight exist on disk". This is correct
  (`formal-inventory.md:24`; there are 8 area directories). Keep the claim, but W8's Phase 3 must
  recount after R (I-5), not after the switch.

---

## Summary of required changes before launch

1. Replace the serial Rust spine with strangler, switch (S) and retirement (R) steps on `main`
   (X-1, X-4 owner decision, I-5).
2. W8.0 moves the legacy Lean model to `Legacy/` with a verdict-preserving rename. W1 builds only
   new files (X-2).
3. Owner checkpoint: U1, U5, U10, U13 and U14 before Phase 2; U2, U7 and U8 decided or explicitly
   deferred along with the switch (X-3).
4. One ownership table that supersedes the boundary §6 tables, and resolves the overlaps listed in
   I-3 and I-4.
5. Gates that can run: `--features testing`, runner-registered controls, explicit lists of areas
   and links, `lake` globs, a fixed choice of whole or scalar link per area, and power-cut
   qualification moved outside the merge gate (I-1, I-2, I-6, I-8).
6. Settle the kernel's log representation and its retry rule before W2 starts (I-7).
7. A host sheet and evidence bundles (I-9). Split G.4 into G.4a and G.4b (I-10). The owner decides
   the scope of "end to end" (I-11). Fix the Phase 1 dependency edges and give each machine link
   one author (I-12).
