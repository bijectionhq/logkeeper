> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

# Boundary 1: readiness and the whole-cell deterministic simulation (converged)

2026-12-02. This file converges three independent drafts of the boundary "Readiness and the whole-cell deterministic simulation":
- **[M]** `drafts/1-readiness-and-simulation-minimal.md`;
- **[O]** `drafts/1-readiness-and-simulation-operator.md`;
- **[P]** `drafts/1-readiness-and-simulation-proof.md`.

Scope: NOTE items 25, 26, 44–47 and 58; serverless "Readiness" items 25–26 (NOTE:340-343); D12 (NOTE:784-795); rulings R1 and R2; readiness RD1–RD10 of the converged guarantee list `00-guarantees.md` (**EGL**, EGL:539-569). This boundary changes no EG guarantee.

Every claim the drafts dispute was re-checked through git at `origin/main` after `fetch`. Nothing was built, run or modified, and this is the only file written.

| Repo | Pin read | Abbreviations (EGL's, plus these) |
| --- | --- | --- |
| Logkeeper | `a87b945f4f`. Every path cited here is unchanged since the drafts' `aaf74a11a1`, except 4 lines of `src/stream/keeper/simulation/network.rs` | **LKSIM** = `verification/simulation/README.md`; **LKDST** = `src/stream/testing/dst.rs`; **LKSM** = `src/stream/keeper/simulation/mod.rs`; **LKTC** = `verification/lean/Logkeeper/Kernel/TraceCheck.lean` |
| RTDB | `07df58396f`. Every path cited here is unchanged since the drafts' `5b34f5185b` | **STAT** = `rust/implementation-status.json`; **FMT** = `verification/rtdb/system/FORMAT.md`; **OWN** = `verification/rtdb/OWNERS.tsv`; **GATE** = `verification/rtdb/gate.py`; **RSIM** = `rust/crates/simulation/`; **FDST** = `rust/crates/flight-sql/src/dst.rs` |
| Bijection | `86fda48759` | **BJR** as in EGL |
| Local, read only because R10 points at them | — | **COORD** = `~/code/AGENTS-COORDINATION.md`; **LB/x** = `~/code/lk-kernel-wave/briefs/x.md`; **RB/x** = `~/code/rtdb-kernel-wave/briefs/x.md` |

Citation form: `DOC:line`, or `repo path:line`.

---

## 0. Result in brief

### 0.1 Results

1. **No new safety kernel, no new Verus area, and no new EG guarantee.** All three drafts agree, and it holds: the simulation decides no shipped safety. Every primitive it exercises has, or gets from another boundary, its own Lean model and Verus-verified Rust (LKR D.3; RTR D.3; EGL §4). Two pure things in this boundary do decide something, namely **verdicts** (did a trace satisfy a guarantee?) and **coverage** (was the fault model covered?). Those are written in **Lean only**, and no Rust code decides a verdict (§2.9, §3). That closes item 58's "unproved oracle" defect (NOTE:222) at its root, and it applies LK U21(b): "the Lean contract is the single source of truth" (LKD:34).
2. **Readiness is not "make Multi compile".** Verified at the pins:
   - `cargo check --locked` of `rtdb-multi`, `rtdb-node --features=multi`, `rtdb-server --features=multi`, `rtdb-db --features=dst` and `rtdb-simulation` exited 0 on **twelve lane SHAs**, the latest `267bf8e18a` of 2026-12-02 (`verification/rtdb/evidence/W2-driver-carve-u22-landing.md:3,18,29,30,37`). **None of the twelve is an ancestor of `origin/main`** (`git merge-base --is-ancestor` fails for each).
   - **No evidence file records any `cargo test` of a Multi crate.**
   - STAT:7-9 (`compilation`, `runtime_discovery`, `tests`: `not_run`) is therefore **correct for every `main` SHA**, which corrects [O]'s claim that it is stale. It is also unowned (no OWN row matches it) and edited by hand (its last change is `ab39298d39`, 2026-11-19).
   - Readiness step RS1 makes STAT a function of gate evidence bound to a pushed `main` SHA (memory: pin only `main` commits).
3. **Most parts of a whole-cell simulator exist, but they do not compose.**
   - LK's shared effect scheduler already names owners `Host`, `Rtdb` and `Logkeeper` (LKDST:13-17), and FDST already runs production Flight on it (FDST:1).
   - RTDB has the composed-system model (`RTDB/System/Compose*.lean`) and trace format v1 (FMT), but `RTDB/System/Trace.lean` is absent.
   - The parts that exist test the wrong design or are not deterministic:
     - FDST is a lease and grant fixture (FDST:67-68, 107, 151, 189, 384);
     - `multi/tests/cell/dst.rs:51-52` derives its schedule from `HOSTED_WRITER_LEASE_MICROS`, which RTF:368 W1 deletes;
     - RSIM's session simulation runs over loopback TCP, with a 60 s wall-clock stall guard (`sessions.rs:29, 604, 614`).

   The cell is one module of `rtdb-simulation` (OD-RS1). It is the only crate that can depend on both the RTDB runtime and the Logkeeper adapter, which breaks the cycle W9 reported (COORD:295).
4. **The release gate holds no number (R2).** A campaign runs seeds until **closure**:
   - every registered fault class fired in every phase it applies to, and every co-applicable pair fired;
   - every oracle was exercised non-vacuously;
   - every negative control failed at its named oracle;
   - every corpus tape replays and passes;
   - every seed replays identically;
   - no seed failed.

   The seed count is an output. This restates UL:84, LKR:1304, 1314 and 1328, LKSIM:29 and 220-222, RB/r-w10-trace and LB/w9-rtdb-adapter. It is **not a new owner decision**, because the owner already ruled "Counts are never gates or reasons" (LKD:103).
5. **TLA+ for seal-and-extend covers two things Lean does not:** the interleaving search over two segment rounds while VS1–VS7 are unproved, and progress under fairness across segments (LV1–LV9 are single-segment). Safety is cited only from Lean. The link is checked on every edge and every state of the TLC graph (§2.10).
6. **Findings no single draft stated in full** (all verified):
   - **(a)** STAT is correct, not stale, for `main` (item 2 above).
   - **(b)** The keeper's quiet-guard clock is `tokio::time::Instant` (`keeper/state.rs:11, 573, 850, 1672`; `keeper/engine.rs:637, 747, 792`). Every keeper in one paused runtime therefore shares one virtual clock, and RTF L2 and L4's ρ margins (RTF:461, 463) have never been exercised across hosts. RTDB has the same defect: `Clock::monotonic_micros` defaults to a process-global `ORIGIN` (`node/src/config.rs:76-81`).
   - **(c)** RTDB has no `rust/.cargo/config.toml`, so its runtime is never seeded. LK's `.cargo/config.toml` sets `--cfg tokio_unstable`, and LKSM:65-75 and 604-606 depend on it.
   - **(d) Size independence is not yet true of install.** `σ` covers the whole catalog at O(catalog) cost (RTR:77 X34), and the catalog maps each table to object digests, so it grows with file count, and therefore with data size. EG3.3 and EG14.3 need the catalog to be paged under one digest (OD-RS3, routed to EG-W3).
   - **(e)** FMT:17 fixes application streams at three members, which contradicts OD-EG2. FMT v2 takes `n` from the genesis.
   - **(f) Unowned or doubly owned paths:**
     - STAT has no owner;
     - LK `verification/simulation/{README.md,controls.py}` appears in no brief, and nine of its 43 controls name sites that no longer exist (LKSIM:244-248);
     - `verification/rtdb/system/**` is claimed by both RB/r-w10-system (line 8) and RB/r-w10-trace.

### 0.2 Convergence record

**Agreements adopted unchanged (all three drafts):**
- no new safety kernel or Verus area;
- the cell lives in `rtdb-simulation`, because of the COORD:295 cycle;
- one scheduler, LKDST;
- production code for shipped components and models for managed services;
- in-memory duplex transport;
- per-process clocks;
- a `clippy` `disallowed-methods` fence extended to the Multi shells;
- items 1–4 are recorded as failing seeds before RD3 fixes them;
- coverage closure in place of seed counts;
- every negative control must fail;
- semantic reduction (LKSIM:123-148) and a failure corpus;
- `SealExtend.tla` linked to Lean;
- the session simulation merges into the cell, keeping its oracle and both `Bug` controls (`sessions.rs:31-38`);
- OS10 is outside the simulation;
- no new infrastructure.

**Disagreements decided:**

| # | Question | [M] | [O] | [P] | Decision and reason |
| --- | --- | --- | --- | --- | --- |
| C1 | Who decides a verdict | Lean system checker for S clauses; Rust oracles for St, L and bytes | Rust oracles and Lean, with an agreement gate | Lean only, one oracle per guarantee, with a `decides` law | **Lean decides every verdict; Rust emits facts.** S clauses: `Trace.check` (TR1 sound) and the named `Observe.safe` predicates (SIM-S1). St, L and T clauses: decidable Lean predicates in `RTDB.System.Sim`. An agreement gate keeps two verdicts alive and is the duplicate the owner's method collapses. LKD:34 U21(b) makes Lean the single source |
| C2 | Verdicts before `RTDB/System/Trace.lean` lands | Interim: LK `TraceCheck`, Rust `linearizable`, Rust tenure oracle | — | Readiness waits for the checker | **No Rust interim and no wait.** The `Sim` oracles are predicates over FMT v2 rows, so they need no `Trace.lean`. They gate from phase 1a as *decides-only*, and `Trace.check` joins as a conjunct when r-w10-trace lands |
| C3 | Typed faults in LKDST `Outcome` | Extend `Outcome` with `Duplicate` and `Fail(kind)` | Unchanged; typed faults come from the plan | Unchanged | **Unchanged.** A typed fault is a named plan step bound to a scheduled effect, and duplication is a second delivery effect. The tape is decisions plus plan. LKSIM's reducer already works on named steps (LKSIM:123-148), and LKDST is w3-sim-ops' file mid-wave (LB/w3-sim-ops) |
| C4 | Compile status | Never compiled | Compiled at `267bf8e18a`; STAT stale | Never compiled; STAT stale | **Neither.** Libraries type-check on lane SHAs only, tests never ran, and STAT is right for `main` (§0.1.2) |
| C5 | Keeper cluster | `Cluster::scheduled` | `Cluster::scheduled` plus hooks | `testing::next` cluster | **Both, in sequence.** Phase 1a uses `Cluster::scheduled` (`testing/cluster.rs:252`), which is all `main` has: `testing/next.rs` is an 8-line re-export. Phase 1b uses the `testing::next` cluster that LB/w6-session already owes ("Cluster over w3-engine and w2-kwire"). That is EGL RD8's "over the kernel paths" |
| C6 | Keeper clocks | Clock port request | Per-keeper clock | RTDB ports only | **A per-process clock everywhere.** The keeper port goes in the new engine (`keeper/engine.rs`, w3-engine). The legacy `state.rs` is untouched. Keeper-rate cells apply from phase 1b |
| C7 | `tokio_unstable` for RTDB | Simulation builds only, separate target directory | Repository-wide | — | **Repository-wide (OD-RS2).** The simulated build is then the shipped build, and no second target directory is needed on a host with recorded disk exhaustion (COORD) |
| C8 | Seeds to coverage | Run until closure | Coverage-directed `plan` | Seed `i` takes target `T[i mod \|T\|]` | **[P]'s mapping, through [O]'s pure `plan`,** with law D-PLAN (§3.5). Closure is reachable by construction. A runner budget that ends before closure is a failure |
| C9 | Registry home | Rust manifest | `matrix.json` | Lean value with laws | **Lean** (SIM-R1–R4), exported to the Rust planner by `lake exe`. Reason: SIM-R1 makes "every fault class" checkable against the assumption list |
| C10 | Replay rule | Every seed run twice | Twice, in two processes | Closure and corpus tapes replay | **Every seed twice, in two processes, plus corpus tape replay.** Std `RandomState` differs only across processes |
| C11 | Control attribution | Named oracle | Named oracle "and nowhere else" | Named oracle | **The first failing oracle is the named one.** A control may cascade |
| C12 | Size independence | Twins, O-M | Twins, O9, plus the catalog finding | Structural reads, O-Idle | **Both oracles, O-Idle and O-Size.** The catalog finding is adopted (X34, verified) as OD-RS3 |
| C13 | Item 46 (hints) | Hint-chaos class | Differential O5 with normalized outputs, plus CT2 | One control per deleted authority concept | **TR3 `hints_inert`, the hint-chaos class, and one control per deleted concept.** The output differential is declined: hint faults legitimately change interleavings, and XP-1's normalization is Bijection's B39 evidence (BJR:488-491), not RTDB's |
| C14 | EG23 "every failure replayable" | — | Proposed | — | **No EG id.** It is a property of the evidence, so it becomes SP1 and gate rule G-SIM.5 |
| C15 | FDST | Move node and Flight; delete leases | Reuse as is | Move `ScheduledObjects` and `ScheduledFlight`; delete lease and grant scenarios | **Move and delete.** Reuse keeps a lease fixture alive (item 44) |
| C16 | `db/src/multi/tests/dst/**` | Merge into the cell | Keep as unit evidence | — | **Keep as crate-level evidence, not a release gate.** It is deleted with the mechanism EG-W3 replaces |
| C17 | A failing test of a mechanism scheduled for deletion | Delete it, citing the E-row | Fix it, or delete it with the mechanism | It must pass until deleted with the mechanism | **Never fix it, never `#[ignore]` it, and never delete it while its code ships.** The mechanism's deletion is pulled into that crate's RS3 step and lands together (RT U23 moratorium, RTD; LK U23). Not an owner decision |
| C18 | Seed-count restatement | OD | OD | OD | **Not an owner decision:** LKD:103 and R2 already rule it. The text edits are requests to each file's owner |
| C19 | STAT owner | r-w0-infra, as OD | EG-W1 | r-w0-infra, derived | **r-w0-infra, with fields derived from evidence.** It owns GATE and `evidence/**` (RB/r-w0-infra). A path assignment, not an OD |
| C20 | Sandbox to check models against real services | — | — | OS-RS1 | **Declined here.** Each model is written to its assumption and admits every behaviour the assumption allows (SA2). Whether S3 or DynamoDB meet A-obj or EA6 is assumption qualification, which belongs to EG-W4, EG-W5 and EG-W10 with OS1, OS5 and OS7 |
| C21 | Campaign host | M1 (OD) | Owner names it | Runner configuration | **Runner configuration.** Both launch overrides already put gates on `sachas-mini-2` under the shared heavy semaphore (LKD:41-43; RTD "Launch overrides") |
| C22 | TLA link | Edge iff, control refutation | Edge soundness, state completeness, invariant iff | Edge replay, state invariants, names, fair progress | **Union** (§2.10, §3.4) |
| C23 | Item 45 | Separate rows | Scenario review (OD) | Separate rows | **Both:** separate rows, and OD-RS4, limited |
| C24 | Client surface | pgwire and Flight, then adapter.v1 | adapter.v1 only | pgwire and Flight, then adapter.v1; readiness requires it | **[P].** adapter.v1 is not yet served in Multi (COORD 21:40 entry). Its cells become gating when W8 attaches it, and readiness needs them (item 47) |
| C25 | LK keeper simulator verdict | Keep `linearizable` | Keep, with agreement | Demote to a row emitter | **Lean decides.** Seeded runs export histories, and `run_contract_histories.py` (Lean) is the gate. The Rust `linearizable` stays w5-contract-rust's agreement-gated checker for H8 conformance (LB/w5-contract-rust) |
| C26 | LK `simulation/network.rs` second injector | Port onto LKDST after R | Keep | Keep | **Port after LK R** (one scheduler). Not before S, so G.4a's evidence base is not disturbed |

---

## 1. Guarantees, assumptions and interfaces

### 1.1 What this boundary delivers

**No new EG guarantee.** It delivers:
- the readiness prerequisites RD1–RD4 and RD8–RD10, as ordered steps (§2.2, §7);
- evidence for EG1–EG22;
- five harness properties.

| Kind | Guarantee clauses | Mechanism |
| --- | --- | --- |
| Composition check of S clauses: the proofs cover them, and the simulation shows the shipped shells refine the proved model (UL:38 UL10) | EG1, EG3.1–3.2, EG6, EG7.2, EG8.1–8.3, EG9, EG10, EG11.1, EG13.1–13.3, EG15.1, EG16, EG18.1, EG19.1 | `Trace.check` (TR1) with SIM-S1, plus the named S oracles (§2.6) |
| **Sole evidence** for St and L clauses (EGL §7) | EG2.3, EG3.3–3.4, EG4.1–4.3, EG5.1–5.3, EG5.5, EG7.1, EG11.3, EG12.2–12.3, EG13.4–13.5, EG14.3–14.5, EG19.2 | O-Progress, O-Routing, O-Bounded, O-Idle, O-Size |
| Fail-closed evidence for timing laws | EG22 (Λ, δ), EG18.3, EG20.3 | FC-CLOCK-BEYOND with SIM-S2; O-Erase's byte scan; O-Stamp |

**Harness properties.** These are properties of the evidence, so they take no EG ids:

| Id | Property | Form |
| --- | --- | --- |
| **SP1 Determinism** | A run is a function of `(build, seed, configuration)`. Replay from a tape either reproduces the run or stops at the first differing decision (LKSIM:11) | Every seed run twice in two processes (G-SIM.1) |
| **SP2 Oracles decide** | Each oracle's Boolean check is equivalent to its guarantee predicate over a finite trace | SIM-O1 |
| **SP3 No false alarm** | Every trace of the composed Lean model passes every oracle whose guarantee is proved | TR2, SIM-O2 |
| **SP4 Coverage closure** | The release verdict is computed in Lean from coverage facts | SIM-R1–R4, SIM-C1 |
| **SP5 Mutation adequacy** | Each class has a protection and a one-guard mutation of it, and the mutation makes a seed fail at the named oracle | §5.2 |

**Items answered.**

| Item | Answer |
| --- | --- |
| 25: lease timing on wall clocks (NOTE:115-118) | **Deleted, not hardened.** The member lease (`multi/src/lease.rs:16-17, 148-155`), its cross-host comparison (`directory/src/lib.rs:107-116`, `now_ms` = `SystemTime::now` at :489-491) and the clock-agreement gate are deleted (RTF:368-379 W1, W4, W12). Per-process clocks with SIM-S2 show that nothing outside EG22's laws depends on clock agreement |
| 26: the repairer races live writers (NOTE:119-126) | **Harmless by construction.** The keeper decides quiet atomically with the guarded promise (LKD:65; LKR:137 G14). The class FC-CUSTODIAN, with O-Failover and control NC-GUARD, is the evidence. A restart that resets `touched` only delays custody (A-mono, LKR:106) |
| 44: two designs at once (NOTE:169-172) | RS9 retires them. The absent-name gate covers the simulation's whole dependency closure (§4.3) |
| 45: decisions approved wholesale (NOTE:173-175) | Every choice here is its own row (§0.2, §8). OD-RS4 offers a scenario per client-visible settled decision |
| 46: overlapping authority concepts (NOTE:176-182) | TR3 `hints_inert`, the hint-chaos class FC-ROUTE and FC-RECONCILER, and one control per deleted concept (NC-LEASE, NC-RELEASE, NC-DIREPOCH, NC-READFENCE) |
| 47: the Bijection contract mid-migration (NOTE:183-186) | The workload adds `rtdb.adapter.v1` as soon as Multi serves it. Phase 1b closure requires those cells. The cell's "boot a node against given ports" API is offered to W8 as the first concrete embedding (NOTE:185) |
| 58: test gaps (NOTE:218-223) | (a) batch appends: EGW2-5; (b) lone survivor: EGW2-5 and FC-MAJORITY-LOSS; (c) 44 seeds: G-SIM; (d) unproved checker: C25 and TR2; (e) no whole cell: this design |
| Serverless readiness 25–26 (NOTE:342-343) | EGW2-2, EGW2-3 and EGW2-12; RD5 and RD6 (EGL:547-548) |

### 1.2 Assumptions of the harness

| Id | Statement | Checked by |
| --- | --- | --- |
| **SA1 Closed nondeterminism** | All nondeterminism goes through scheduled ports: one effect queue, per-process clocks over one virtual time base, and seeded randomness per `(seed, stable component id)` | The fence (§2.4) and SP1 |
| **SA2 Models equal their assumption** | Each managed-service model admits exactly what its assumption allows and no more: object store A-obj and EA6; route store anything EA2 allows; key service A-keys. A behaviour outside the assumption is injected only as a control | One control per model (NC-OBJ-FAKE); the model unit tests |
| **SA3 Outside the simulation** | Real `fsync` and power cuts (A-qualified, OS10), kernel TCP, host clock hardware, memory pressure, performance, and whether real AWS services meet A-obj, EA5 and EA6 | SIM-R1's `outOfSim` list names each, with its evidence |
| **SA4 The fault model is the system's** | Faults inside the settled assumptions are injected freely. Faults outside them appear only as **controls**, or as **fail-closed** checks that must refuse rather than violate | SIM-R3 |
| **SA5 Bounded TLC model** | `SealExtend.tla` is checked at small constants. VS1–VS7 carry the unbounded claim | §2.10 |

### 1.3 Interfaces consumed (never changed by this boundary except where a request is named)

| Interface | Where | State at the pins | Use |
| --- | --- | --- | --- |
| `dst::{Scheduler, Io, Quiescence, Effect, Decision, Outcome{Complete, Lose}}`; `Owner::{Host, Rtdb, Logkeeper}` | LKDST:12-17, 38-49, 91, 103; replay test :340 | On `main`; used by FDST:25-31 | The one queue |
| `Cluster::scheduled(options, io)` | LK `testing/cluster.rs:252` (legacy keeper and writer) | On `main` | Keepers, phase 1a |
| `testing::next` cluster; H1–H9 self-tests | LB/w6-session; LKR:161-181 | `next.rs` re-exports `FaultJournal` only | Keepers, phase 1b |
| Keeper step replay `KeeperRow`, `checkStep`, `checkSteps` | LKTC:8-20 | On `main` | Keeper rows; TLA edges |
| Contract replay (Lean) | LK `verification/lean/run_contract_histories.py:2` ("through the Lean oracle") | On `main` | LK simulator verdict (C25) |
| Composed model `RTDB.System.Compose`, `Execution/**`, `Params`, `Assumptions` | RTDB `verification/rtdb/RTDB/System/**` | On `main`; `Trace.lean` and `Multi.lean` absent | SP3; TR1–TR3 |
| Per-area checkers | RTDB `RTDB/Recovery/Trace.lean`, `RTDB/Reclaim/Trace.lean`, `RTDB/Trace/Temporal.lean` | On `main` | Reused inside O-Loss, O-Storage, O-Fork, O-Time |
| FMT v1, driver `system_trace_seeded` | FMT:1-17, 108-117 | On `main`; driver placed in `journal-logkeeper` (FMT:4, 110) | Extended to v2 (§2.3.6) |
| Ports | `rtdb_node::Clock` (`node/src/config.rs:70-84`); `ObjectStore`; `Directory`; `KeyService`; `Router` (`multi/src/session.rs`) | On `main` | Every injector wraps a port |
| Gate runner | GATE: `REQUIRED_FEATURES` :23, `TARGETS` :24-27 (W0–W11 only), `DISALLOWED_METHODS` :28, forbidden flags :92 (`--no-run` among them); RTR:1017-1024 | On `main` | Every step's gate |
| RTF liveness laws L1–L5 | RTF:458-464 | Settled | O-Progress bounds |
| Bijection XP-1 | BJR:488-491 | Settled | Not used as an RTDB oracle (C13). A later workload source |

---

## 2. Design

### 2.1 What exists, verified, and its fate

| Existing | What it is | Fate |
| --- | --- | --- |
| LKDST | Seeded choice over complete ready sets; replay that rejects the first divergence | **The cell's only scheduler.** Unchanged (C3) |
| LK keeper simulator: `seeded_stream_journal` (12 profiles, LKSIM:162-175), `seeded_combined_faults` (LKSIM:189-222), crash, repair, `reconfigure.rs` | Keeper-level simulation with tapes, reducer, artifacts, 43 controls. It appends one record per call (LKSM:126-129) and judges with Rust `linearizable` (LKSM:24, 189) | **Kept as LK's unit simulator.** Item 58 fixes (EGW2-5). Verdict through Lean (C25). `reconfigure.rs` restated over segments under OD-EG1 (w7-repair). `network.rs` ported onto LKDST after R (C26) |
| RSIM `sessions.rs` (624 lines) and `tests/sessions.rs` | The real gateway `Session` over stub pgwire backends, over loopback TCP; at-most-once oracle (`check`, :565); two `Bug` controls; count asserts (`tests/sessions.rs:43-44`; `#[ignore]` sweep of 3,000 at :61-66) | **Merged into the cell** as part of FC-GATEWAY with real backends over duplex links. The oracle becomes part of O-Outcomes, and the `Bug`s become NC-KEYS and NC-REPEAT. The stub backends, TCP and count asserts are deleted |
| FDST (1,456 lines, Multi-lane owned, OWN:60) | Production Flight and a placed `MultiDatabase` on LKDST. `ScheduledObjects` :823-900; `ScheduledFlight` :901-972 | **Move** the scheduled object store and Flight delivery into the cell (one copy). **Delete** the lease and grant scenarios with their mechanisms (RTF W1; LK U0) |
| `multi/tests/cell/{dst.rs (613), broker.rs, warm_replica_dst.rs, checkpoint_oracle.rs, hosted_corpus.rs}`, `schedules/*.json` (3) | A TCP-proxy scheduler. It imports the deleted lease constants (`dst.rs:51-52`) | The three schedules become corpus scenarios. The harness is **deleted in the step that deletes `HOSTED_WRITER_LEASE_MICROS`** (EGW2-8), because it cannot compile afterwards |
| `db/src/multi/tests/dst.rs` (628) and `dst/**`; `db/src/multi/backup/salvage/dst.rs` | Crate-level DST over `FaultJournal` | **Kept** as crate-level evidence and not a release gate. Deleted with the mechanisms EG-W3 replaces and with salvage merging into the successor path (EGL §6) |
| `types/src/dst_trace.rs` | Process-global statics: `ENABLED`, `NEXT_SEQ`, two `OnceLock` paths, two `OnceLock` hooks (:11-29) | **Statics deleted.** The sink and hooks become values passed through each node's ports, so many nodes and many seeds share one process |
| `conformance/src/simulation/**` | Default-mode tapes | Out of scope. Unchanged |
| LK `run_stream_traces.py`, legacy `StreamTrace.lean` | Keeper effect replay | Used in phase 1a. Retired at LK R (LKR:605, 621) |

### 2.2 Readiness order (R1: first, and throughout)

A step starts when the previous step's gate evidence names a pushed `main` SHA.

| Step | Property when done (RD id) | Why in this place |
| --- | --- | --- |
| **RS0** | OD-EG8 transfers the Multi paths (RD10). OD-EG1 and OD-EG4 are decided before LK switch S (RD5). OD-RS1–OD-RS4 are decided | Every later step except RS1 and RS5 edits Codex-lane paths (OWN:3, 55, 60, 90-91, 106, 139-143) held by an inactive lane |
| **RS1** | Ownership and evidence: STAT has an owner and is **derived** from `evidence/EG-W1-*.md`; GATE accepts `EG-W1` and `EG-W2`; the carves of §7 are registered | A hand-edited flag is not a fact with a SHA (§0.1.2) |
| **RS2 Build** (RD1) | `cargo check --locked -p <c> --features <f> --tests` exits 0 at one `main` SHA, for every crate below in dependency order, with GATE's reverse-dependency checks | `--tests` because GATE forbids `--no-run` (GATE:92), and "compiles" must cover test targets. Crates and features (from their `Cargo.toml`): `rtdb-journal-logkeeper` `dst`; `rtdb-db` `dst`; `rtdb-node` `multi`; `rtdb-multi` `dst`; `rtdb-server` `multi`; `rtdb-flight-sql` `dst`; `rtdb-directory` `network,dynamodb`; `rtdb-simulation` |
| **RS3 Tests** (RD2) | `cargo test --locked -p <c> --features <f>` passes for each crate, with nonzero tests (RTR:1019). Known failures: COORD:182 (1) and (2) | Rule C17 for tests of mechanisms scheduled for deletion |
| **RS4 Determinism fence** | §2.4 lands. C-DET fails | Without it SP1 fails, and a replay divergence would be the only, and slowest, symptom |
| **RS5 LK simulator gaps** (item 58) | Batch appends; lone survivor; Lean verdict; nine controls re-pointed | Independent of RTDB. Runs in parallel from the start |
| **RS6 Cell phase 1a, red** (RD8, part 1) | The cell runs on today's Multi shells and legacy keepers. Every phase-1a class is registered. Classes FC-ROUTE, FC-RECONCILER and FC-SLOW-NODE are **registered but not gating**, and their failing seeds are committed under `corpus/red/` | The harness lands before the fixes, so the fixes are measured (NOTE:347) |
| **RS7 Items 1–4** (RD3) | RTF W1, W7 and W12 land (RTF:368-379; EGL §6 rows 1–6). The red tapes pass; the three classes become gating in the same commit; NC-LEASE and NC-RELEASE fail at O-Serving | Each deletion lands with the class it unblocks |
| **RS8 Phase 1a closed** | Every phase-1a class gating; `sessions.rs` merged; GATE wired | — |
| **RS9 Retire the earlier design** (RD4) | Allium clauses, `keeper_clock.rs`, FDST lease scenarios and stale docs deleted; absent-name gate empty | Item 44. Controls can name "the deleted concept" unambiguously |
| **RS10 Phase 1b closed: readiness complete** (RD8, part 2) | After LK S (RD6): keepers are the `testing::next` cluster with per-keeper clocks; `Trace.check` is a conjunct; adapter.v1 cells gate; closure on a pushed `main` SHA | EGL RD8's "over the kernel paths". Then R1's order: D5/D6, D4/D8, D1/D2, D10, D9, D3, D7/D11. Each EG workstream lands its classes, oracles and controls (§2.7 landing rule) |

**LK S is not gated on the cell.** RTDB pins Logkeeper, never the reverse (RTD U14), and phase 1b needs S. The cell gates RTDB's own retirement step R and every EG workstream.

### 2.3 The cell under simulation

#### 2.3.1 One seed, one process

One seed is one cell in one region, with three zones, on a fresh current-thread Tokio runtime with paused time, `Quiescence` installed, a seeded runtime RNG and one `Scheduler` (LKSIM:5-11). Anything that crosses a process boundary in production crosses `Io::wait(Effect)`.

```text
 tenants (workload)  ── pgwire / Flight / adapter.v1, idempotency keys, tokens
        ▼
 gateways ×G ──duplex──► nodes ×N (agent, holder, followers, reconciler, park/wake, workers)
   │ route cache              │              │                 │
   ▼                          ▼              ▼                 ▼
 SimRouteStore            keepers ×K     SimObjectStore     SimKeyService
 (Directory port;         (zones a/b/c;  (ObjectStore port; (KeyService port)
  change feed)             real WAL on    archive namespace
                           temp files)    in phase 2)
 every process: its own Clock (rate within [1−ρ, 1+ρ], offset within ε), a crash handle, its own disk (keepers)
 one Scheduler decides every ready effect; the fault plan names every typed outcome
```

**Process model.**
- A simulated process is a named task group with a crash handle and a clock.
- A crash aborts the group and drops its volatile state.
- A keeper keeps its disk, cut by LK's WAL model (LKSIM:13-19).
- Nodes and gateways keep nothing.
- A restart boots the same production entry point against the same ports.

**Effect grammar.** `Effect.endpoint = "<component>/<instance>/<port>"`, for example `node/2/object`, `keeper/4/wal` or `route/0/feed`. The registry classifies faults by this grammar. LKDST needs no change.

**Typed faults (C3).** The plan is an ordered list of named steps, such as `ObjSlowDown{at: node/1/object#7}`. A fake that waits on an effect consults the plan for that effect's stable id and returns the typed error the plan names. Duplication schedules a second delivery effect. Delay and reorder leave an effect unchosen while virtual time advances. Crash, restart, wipe, join, clock steps and partitions are `Owner::Host` effects. The tape is `(decisions, plan)`.

**Randomness.** Each component draws from a generator derived from `(seed, stable component id)`, as `sessions.rs` already does. A replay therefore needs only the seed, the plan and the decision tape.

#### 2.3.2 Clocks

- Virtual time is the scheduler's tick. `ρ`, `ε`, `Λ`, `D`, `q_W`, `quiet_ms`, `Δ` and the configured budgets are **configuration**, and they satisfy UL6's relations (UL:34). They are never targets (R2).
- Each RTDB process gets its own `Clock` with an origin, a rate and an offset, including `monotonic_micros`. This replaces the process-global `ORIGIN` (`node/src/config.rs:79-81`).
- Each keeper gets its own monotonic clock through a port in the new engine (`keeper/engine.rs`, w3-engine). A restart resets `touched` (A-mono).
- **Phase 1a** keepers are legacy and share virtual time (§0.1.6b), so the cells (FC-CLOCK × keeper guard) are marked not applicable until phase 1b. The registry records this, and SIM-R1 accounts for it.
- Under FC-CLOCK-BEYOND only, a rate leaves `[1−ρ, 1+ρ]`.

#### 2.3.3 Components: production code or a model

| Component | In the simulation | Faults injected at |
| --- | --- | --- |
| Keepers, journal stream, custodian | **Production.** Phase 1a: `Cluster::scheduled`. Phase 1b: the `testing::next` cluster over kernel `step` (LB/w6-session) | WAL write, sync, rename, directory-sync and delivery effects |
| Nodes: holder, follower, warm replica, park and wake | **Production** `rtdb-node`, `rtdb-db`, `rtdb-multi` | `Clock`, `Blocking`, `ObjectStore`, `Directory`, `KeyService` and transport ports; crash at any effect |
| Gateways: pgwire, Flight, adapter.v1 | **Production** `multi::session`, the Flight service and `rtdb-adapter`, over duplex streams | Delivery effects |
| Reconciler, prober, admin, park and wake service | **Production.** Before EG-W5 and EG-W9, today's code acting only as hints | Duplicated instances; false suspicion |
| Compaction workers | **Production**, after EG-W4 | Duplicated and stale proposals |
| Route store | **Model** of the OD-EG5 table: a per-key conditional-write map with a change feed (snapshot, resync). Before EG-W5, `MemoryDirectory` behind an injector | Down, slow, stale read, wrong value, lost write, feed gap |
| Object store | **Model** of A-obj plus EA6 (`If-None-Match`, `If-Match`), moved from FDST `ScheduledObjects` | `SlowDown`, 5xx, latency, conditional conflict, create-only refusal. A violation is a control only |
| Archive (OD-EG3) | The same model, in a separate namespace | The same faults. Pages are never trusted (EA3) |
| Key service | **Model** of RTDB `KeyService` over `LocalKms` (FDST:23) | Unavailable; credential expiry (after EG-W8) |
| Object loglet (only if OD-EG7) | **Model** of the sequencing table plus `k` zonal buckets (EA5) | Conditional conflict; one bucket lost |

#### 2.3.4 Workload

- **Clients.** Phase 1a and 1b clients use pgwire and Flight through real gateways, with keyed retries. adapter.v1 Submit, Read and Changes, with Bijection-shaped batches (`ASSERT` guards, tokens, `seen` lists), join when W8 serves the adapter in Multi (COORD, 21:40 entry).
- **Read shapes.** Reads are restricted to shapes whose reference answer Lean computes from `H[..c]`: point reads, key-range scans and change pages at a cut. O-Reads compares them exactly.
- **Operator actions are scheduled events:** create, fork, drain, move, park, wake, ERASE, `Hold` and release, keeper enroll and retire, and extend (phase 2).
- **Canaries.** Every written payload carries a unique canary value for O-Erase's byte scan.

#### 2.3.5 Phases of the cell programme

| Phase | Starts | Keepers | Classes |
| --- | --- | --- | --- |
| 1a | RS6 | Legacy `Cluster::scheduled` | Every class whose mechanism exists on `main` today |
| 1b | LK S | `testing::next` | Adds per-keeper clock cells, kernel keeper rows and adapter.v1 |
| 2 | Each EG workstream | Kernel | Each workstream's classes (§2.5) |

#### 2.3.6 Trace format v2 (request to r-w10-trace)

FMT v1's framing, contract rows and RTDB rows stay (FMT:7-106). v2 adds:
- **`stream` rows** carrying `segment {base, prev{stream,size,head,epoch_floor}}`, `backend`, `writer` and `readers` principals, and members whose count is **the genesis `n`**. This replaces FMT:17's fixed three.
- **`fault` rows** `{class, phase, target, armed|fired|healed}`. Coverage is computed from these alone.
- **`phase` markers.**
- **`copies` rows.** After each `Ok(last)`, the media audit emits which keepers hold each position durably, with their zones. This moves LKSM:131-139's assertion into evidence.
- **Effect rows** `object`, `route`, `key` and `clock`. Object rows carry a key class `root|catalog|data|tail|archive`.
- **Client rows** `request` and `answer`: token presented, cut used, rows returned, or refusal class.
- **`resource` rows:** accounted bytes per configured budget, at each flush and each admission.
- **`cause` on `stop` and `release`:** the reply that caused it (`Fenced`, own `Release`, `End`), or the control-plane event.
- **`canary` rows** from the media scan: medium, canary, plaintext found, live key that decrypts.

The driver keeps FMT's interface: an output directory, `--first-seed`, and acceptance of prebuilt inputs (COORD:294, 297). Under OD-RS1, the driver moves to `rtdb-simulation`, and lk-w9 keeps the emitter.

### 2.4 The determinism fence (RS4)

| Source | Sites at the pins | Remedy |
| --- | --- | --- |
| Unseeded Tokio wakeups and `select!` | RTDB has no `rust/.cargo/config.toml` | Add it with `rustflags = ["--cfg", "tokio_unstable"]`, as LK does (OD-RS2) |
| Ambient wall clock | `directory/src/lib.rs:489-491` (deleted with E19 and RS7, not seamed); `db/src/multi/store_hold.rs:470`; `db/src/multi/backup/salvage.rs:1313` ([P] §2.1.5) | `Clock` port |
| Process-global monotonic origin | `node/src/config.rs:79-81` | Per-process `Clock::monotonic_micros` |
| Ambient `Instant::now` | Multi sites listed by [P] §2.1.5 (`db/src/multi/{cold_sql,keeper_clock,writer_checkpoint}.rs`, `node/src/{database,node,multi_serving}.rs`). `keeper_clock.rs` is deleted (RTR:910 E3) | `Clock` port, or deleted |
| Threads outside the scheduler | `spawn_blocking` at `db/src/multi/deferred.rs:97`, `multi/src/process.rs:183`, `node/src/database/tokens.rs:136`, `node/src/multi_serving/ranked.rs:400`, `node/src/serving.rs:601` | A `Blocking` port that runs inline under `dst` |
| Real sockets | `tokio::net` in `multi/src/{main,process,session,gateway,gateway/load,control}.rs` | An acceptor and connector port over `AsyncRead + AsyncWrite` |
| Process-global hooks | `types/src/dst_trace.rs:11-29` | Per-node values (§2.1) |
| `HashMap` order | Not enumerated | **Caught by SP1, not fenced.** The replay names the first differing ready set, and the fix is a `BTreeMap` at that site |

**Gate.** A `clippy.toml` `disallowed-methods` list (GATE:28's list plus `std::thread::spawn` and `tokio::task::spawn_blocking`) applies to `rust/crates/{multi,node,simulation}`, `rust/crates/db/src/multi/**` and `rust/crates/server/src/multi/**`. The only exceptions are the one `SystemClock`, the one production `Blocking` and the one production transport implementation. GATE runs `cargo clippy --locked -p <crate> -- -D clippy::disallowed_methods`, the mechanism RTR B.0 uses for kernel crates (RTR:1012-1024).

### 2.5 The fault registry

The registry is a Lean value (§3.3). Each class lists:
- the assumptions it exercises;
- its applicable phases and co-applicable classes;
- its protection, named as a mechanism;
- its negative control;
- its mode: `inModel`, `control` or `failClosed`;
- the programme phase from which it gates.

**Phases:** `steady`, `takeover`, `flush`, `publish`, `fork`, `park`, `wake`, `eraseWindow`, `lossWindow`, `afterRepair`, `afterLoss`, `extend`, `archive`.

| Class | Applies in | Mode | Gates from |
| --- | --- | --- | --- |
| FC-CRASH: node, keeper, gateway, worker or reconciler, at any effect, then restart | all | inModel | 1a |
| FC-MEDIA: disk loss (new identity), disk full, failed sync (U19 exit), slow disk, torn or lost unsynced write, damaged synced frame | steady, lossWindow, afterRepair, flush | inModel | 1a |
| FC-NET: partition, delay, loss, duplication and reorder on every link | all | inModel | 1a |
| FC-CLOCK: rates within ρ and offsets within ε, per process | all | inModel | 1a for RTDB processes; 1b for keepers |
| FC-CLOCK-BEYOND: rate outside ρ | steady, eraseWindow, takeover | failClosed for Λ and δ; control elsewhere | 1a |
| FC-ROUTE: route store down, slow, stale, wrong, losing writes, feed gap | all | inModel | 1a (non-gating until RS7) |
| FC-RECONCILER: duplicated reconcilers, false suspicion, flapping `preferred`, arbitrary warm-pool and autoscaler output (EA2) | takeover, steady, wake | inModel | 1a (non-gating until RS7) |
| FC-SLOW-NODE | steady, takeover | inModel | 1a (non-gating until RS7) |
| FC-DEPLOY: nodes and gateways restart one by one; keepers upgrade by extend in phase 2 | steady | inModel | 1a; extend part in 2 |
| FC-OBJ: `SlowDown`, 5xx, latency, conditional conflict, create-only refusal | flush, publish, fork, wake, archive | inModel | 1a |
| FC-OBJ-VIOLATION | — | control | 1a |
| FC-KEY: key service unavailable; credential expiry | steady, eraseWindow, wake | inModel | 1a (KMS); 2 (EG-W8, credentials) |
| FC-GATEWAY: loss mid-session, with resume | steady, takeover | inModel | 1a |
| FC-KEEPER: join, leave, upgrade, loss up to `f`, zone loss | all | inModel | 1a (loss ≤ f); 2 (EG-W6 extend, EG-W7 n = 5) |
| FC-MAJORITY-LOSS | afterLoss | failClosed (declared loss) | 1a (survivor); 2 (EG-W7 archive) |
| FC-CUSTODIAN: custodian racing a live writer, duplicate custodians, a keeper restart resetting `touched` (item 26) | steady, lossWindow | inModel | 1a |
| FC-SEAL-EXTEND: writers racing across `Seal` and `Extend`; orphan segments | extend | inModel | 2 (EG-W6, OD-EG1) |
| FC-WORKER: duplicated, stale and slow compaction workers; fork during compaction | publish, fork | inModel | 2 (EG-W4) |
| FC-PRINCIPAL: foreign principal; capability replayed on another channel | all | inModel | 2 (EG-W8, OD-EG4) |
| FC-LOAD: mass failover, demand spikes, park and wake storms, a noisy tenant, admission at limits | takeover, park, wake, steady | inModel | 1a (mass failover, existing budgets); 2 (EG-W9) |

ERASE is a workload phase (`eraseWindow`), and it co-applies with every class.

**Seed mapping (C8).**
- `T` is the registry's list of applicable `(class, phase)` cells among gating classes, followed by its co-applicable pairs.
- Seed `i` takes `T[i mod |T|]` as its **primary target**. The pure `plan(seed, target, cfg)` arms the fault at the target phase's marker, for example a route outage armed after a takeover's seal and before its catch-up.
- Further faults are drawn as secondaries from the seed's generator.
- The planner is a harness function whose correctness is the unit law D-PLAN (§3.5), so one pass over `T` reaches closure, and every further seed adds randomized coverage.
- **Lifting.** This is LKSIM:163-166's "profile by remainder" and LKSIM:190-193's pinned combinations, lifted to the cell.

### 2.6 Oracles (Lean predicates over FMT v2 rows; Rust emits rows only)

Each oracle is a value of the Lean structure `Oracle` (§3.3). The runner executes `lake exe rtdb-sim-check <dir>` over every emitted file.

| Oracle | Clauses | Predicate | Reuses | Gates from |
| --- | --- | --- | --- | --- |
| **O-Admissible** | All S clauses, through SIM-S1 | `Trace.check p rows = true`: the rows are the observation of a run of `Compose` (TR1) | `RTDB.System.Trace` (r-w10-trace) | When it lands (EGW2-11) |
| O-Authority | EG1, EG16, RT G17, B38.1 | Each committed batch is under the newest sealed Writer tenure at its position. After a handoff reply `(e, c)`, no batch of a pre-reply session applies above `c`. Phase 2: the committing identity is `genesis.writer` | LKTC keeper rows; contract replay | 1a (principal clause: 2) |
| O-Serving | EG2.1–2.2 | Every `stop` or `release` has `cause ∈ {Fenced, own Release, End}`. No control-plane row is a cause | `cause` | 1a |
| O-Failover | EG3.1–3.2 | Every guarded Writer promise a keeper grants has `idle ≥ guard.ms` on that keeper's own clock. Guarded grants of one stream are `q_W` apart at each keeper (RTF:463 L4) | LK TQ trace rules | 1a (spacing across rates: 1b) |
| O-Progress | EG2.3, EG3.3, EG4.3, EG11.3, EG12.2, EG14.5, EG19.2 | In a post-heal window that satisfies A-sync: L1 (a preferred candidate serves by `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup`), L2 (a holder acting at gaps with `(g+Δ)(1+ρ) < q_W` is never fenced), L3 and L5 (RTF:460-464). Every admitted request then completes or ends with a typed refusal. Every bound is evaluated from the run's **configuration**: `T_seal` and `T_catchup` are a fixed number of `Δ` round trips and the configured tail bound. That makes them content, not targets (R2) | RTF L1–L5 | 1a |
| O-Routing | EG4.1–4.2, EG4.4 | No route effect lies in the causal span of a read or commit, except after a miss or a `Fenced`, not-holder or `ExecutionTargetChanged` reply for that database. No periodic scan. No route row carries the name binding | `route` rows | 1a (after RS7) |
| O-Bounded | EG5.1, 5.3, 5.5 | Accounted bytes ≤ configured budget at every `resource` row. Every `Overloaded` refusal has no durable effect. No write-time lookup reads a `data` object outside its targeted pages | `resource`, `object` | 2 (EG-W3); budget clause 1a |
| O-Storage | EG6 | A root reaches only objects put under the then-current tenure. No successful put on an existing name. `Publish` is `Applied` iff its inputs are live and no ERASE intervenes | `Reclaim/Trace.lean` | 1a (roots); 2 (create-only, workers) |
| O-Fork | EG7 | A fork has no put or copy effect. No delete of a name reachable from a live root, `Hold`, recovery root, fork root or session. After reclamation is quiescent, the stored set equals the reachable set | `Reclaim/Trace.lean` | 1a |
| O-Reads | EG8.1–8.3, B36 | An answer at `(d, c)` equals Lean's reference over `H[..c]`. With a token `τ`, the cut is `≥ τ`, or the reply is `CausalReadPending` or declared loss. A fresh read's cut comes from a head reply issued after arrival | RTDB `Core` fold; `Trace/Temporal.lean` | 1a |
| O-Time | EG9 | Batch times strictly increase per incarnation across tenures, segments and wakes, and each equals `assign` of its inputs. A wake with an empty tail takes `t_through` from `σ` (EG9.4) | `Trace/Temporal.lean` | 1a (`t_through` clause: 2, EG-W3) |
| O-Durable | EG11.1, LK G4 | At every `Ok(last)`, `copies` shows a majority of the segment's ensemble, with no zone above `f` | `copies` | 1a |
| O-Keepers | EG12.1, G14 | A roster change never changes a live segment's ensemble. A custodian pass with no valid spare commits no link | journal rows | 1a (G14); 2 (segments) |
| O-Loss | EG11.4, EG13, RT G9 | After majority loss, the recovered prefix reaches `max(verified archive cut, max S_k)` and equals `C(s)` there. The loss is declared as `rtdb/journal-regressed` | LK G11 replay; `Recovery/Trace.lean` | 1a (survivor); 2 (archive) |
| O-Chain | EG10, EG21 | Contract replay per segment. Positions contiguous across `Extend`. `Extend` terminal. No ack in `s_{k+1}` before `Extend` in `s_k`. `epoch ≥ epoch_floor`. The seal walk starts at the announced segment | LK `Segment` trace check (EG-W6) | 2 |
| O-Idle | EG14.1–14.4 | A wake serves only at `Writable`. Install reads only `root`, `catalog` and `tail` objects. A parked database has no periodic effect | `object` rows | 1a (install clause); 2 (EG-W9) |
| O-Size | EG3.3, EG5.1–5.2, EG7.1, EG13.4, EG14.3 (size independence) | **Twins:** two runs of one seed and target whose configurations differ only in data below the newest `Announce` and, under OD-EG3, in history length. On the failover and wake paths: equal multisets of effect kinds per object class; **no `data` reads in either twin**; equal `catalog` reads once OD-RS3(a) lands (until then, recorded and not compared); equal keeper bytes per stream under OD-EG3. Fork effects are equal | `object`, `copies` | 1a (data clause) |
| O-Identity | EG15 | A placement, holder, ensemble or cell change leaves the `RtIncarnation`, positions and token validity unchanged | `stream`, `answer` | 1a (placement); 2 (cell) |
| O-Security | EG17 | A capability presented on another channel or for another request is refused. A holder makes no object effect outside its database prefix | `request`, `object` | 2 (EG-W8) |
| O-Erase | EG18, RT G11–G12 | Fresh views never show erased versions. After `δ_e`, touching reads under views admitted before `e` refuse. **Byte clause:** after `δ + P` of virtual time, no `canary` row reports plaintext or a live decrypting key in any simulated medium: object store, keeper WAL and disks, archive, caches, forks, key service | RTDB `Erase` laws; media scan facts | 1a (archive: 2) |
| O-Admit | EG19.1 | A refused request's causal span has no durable effect and no charge | `request` rows | 1a |
| O-Stamp | EG20 | An accepted stamp carries `f + 1` distinct members of a verified ensemble current at a verified `roster_at`. Otherwise the act refuses | LK TM laws | 1a |
| O-Clocks | EG22 | Under FC-CLOCK-BEYOND, every oracle holds except the clauses EG22 tags Λ, δ or `stamp`, and those refuse rather than violate (SIM-S2) | all | 1a |
| O-Outcomes | RT G10, G13 | Every request ends in success, a definite refusal or `unknown`. Each idempotency key commits at most once, and a repeat is answered as the original | RTDB receipt laws; absorbs `sessions.rs` `check` | 1a |

**Not Lean:** **SP1**, replay equality, is checked by the runner comparing digests and tapes (§3.5 D-REPLAY).

### 2.7 The release gate G-SIM, and the landing rule

**A release candidate** is a pushed `main` SHA for which every clause below holds:
1. **Replay.** Every seed run twice, in two processes, gives an equal digest and equal decisions.
2. **Closure.** `Sim.closed cov = true` (SIM-C1): every gating `(class, phase)` cell fired, every gating pair fired, every oracle's antecedent held at least once, every gating control was killed, the corpus is green, every replay is identical, and there are **no failures**.
3. **Admissibility.** Once `Trace.lean` lands, the checker accepts every seed's rows and rejects every checker control (SIM-O4; FMT:114-116's changed-read control).
4. **Controls.** Every negative control in §5.2, built as its one-guard mutation, makes a seed fail, and **the first failing oracle is the named one.**
5. **Corpus.** Every tape in `verification/rtdb/system/cell/corpus/` replays and passes. Every failure ever found is reduced and added before its fix lands.
6. **TLA link.** Under OD-EG1, every `SealExtend` scenario holds, every TLA control fails at its invariant, and L1–L3 pass (§2.10).

Other rules:
- **No count and no time budget decides a pass.** The host and the wall-time budget are runner configuration. A budget that ends before closure is reported as **"not closed"**, which is a failure.
- **Exploration** keeps drawing fresh seeds on spare host time. A failure it finds enters the corpus and blocks the next candidate.
- **Measured, never gated:** failover, wake and extend-pause distributions; reconciler rates (EGL §7).
- **Landing rule for every EG workstream.** A commit that adds or changes a mechanism named by an EG also adds or updates, in the same commit:
  - its fault class, its oracle with `decides` proved, its negative control, and its registry rows;
  - closure re-reached on the landing SHA.

  This is how D12 runs "throughout" (R1).

### 2.8 Failures: artifacts, replay, reduction, corpus

**Artifacts.** A failing seed writes `artifacts/<seed>-<target>/`, in the LKSIM:41-55 pattern:
- `manifest.json`: RTDB and LK SHAs, rustc, rustflags, `CellConfig`, target;
- `tape.json`: the LKDST `Decision` list plus the plan;
- `trace.jsonl`: FMT v2;
- `first_failure.json`: oracle, row, message;
- the last events.

**Handling.**
- **Seed replay** on the same build.
- **Tape replay**, which also detects nondeterminism: the first differing ready set is reported (LKDST).
- **Reduction** with the semantic reducer pattern (LKSIM:123-148). It deletes workload and fault steps, and keeps a reduction only if the first failing oracle and its operation ids stay the same.

**Corpus.**
- The reduced tape joins the corpus in the commit that lands the fix.
- A tape that a later, deliberate design change makes unreplayable is re-recorded from its seed and target, never deleted. The commit cites the design change.

### 2.9 Is a kernel warranted? The argued answer

- **Safety cores: no.** The cell drives production code whose deciding primitives are proved and verified in their own areas. Making the scheduler or the injectors a kernel would prove facts about the test harness. SP1 is a replay property of a deterministic program and is better tested than proved, because its failure is visible as a divergence at a named decision.
- **Verdicts and coverage: yes, in Lean only.** A verdict wrong in the strong direction rejects valid histories, which is item 58(d). One wrong in the weak direction makes every passing seed false evidence.
  - Both directions are closed by laws: TR1, TR2, SIM-O1 and SIM-O2.
  - Coverage is a finite value with decidable laws (SIM-R1–R4, SIM-C1).
- **No Verus.** These Lean functions have no shipped Rust twin, so method step 4 does not apply. The Rust-to-Lean link of the whole system is the trace (UL10).

### 2.10 TLA+ for seal-and-extend, and its link to Lean (only under OD-EG1)

**Warrant (method step 5).** Lean's VS1–VS7 (EGL §4.1) carry safety over all interleavings once proved. TLA+ adds two things:
1. An exhaustive, bounded search of two segment rounds with a custodian while VS1–VS7 are unproved. That covers EG-W6's whole build-out, and it is where BookKeeper's hazard lived (NOTE:563-564; NOTE:790).
2. **Progress under fairness across segments.** LV1–LV9 are single-segment (LKR A.3).

A TLA result is never a premise of an EG proof. UL12 stands: the spec is per repository (UL:40).

**Spec.** LK `verification/119-stream-journal/SealExtend.tla` and `.cfg`.
- **Reuse.** `Seg[k] == INSTANCE StreamJournal WITH …` reuses the single-segment keeper actions. w1-tlc first removes `Reconfigure` and the learner actions from `StreamJournal.tla` under OD-EG1 (EGL §8). The keeper is not re-specified.
- **Actors.** Two Writer-tenure writers and one Custody-tenure custodian, which commits only `Seal` and `Extend`.
- **Actions.** `Create(s, ens, prev)`; `Promise` with `b.epoch ≥ prev.epoch_floor`; `Accept`; `ProposeExtend`; `ChainSeal` walking `named_segments` from the newest announced segment; `Ack`; `Crash`, at any point between `create`, `Promise`, `Extend` and the first append; `LoseKeeper`, bounded by `f` per segment.
- **Model constants (`.cfg`, content not targets):**
  - five keepers in zones 2/2/1 with `f = 2` (OD-EG2);
  - segments ≤ 3, epochs ≤ 3, records per segment ≤ 2.

  `EXPECTED.md` records the outcome.
- **Scenarios** (registered by the owner's registration line in `run.py`, LKD:47-50):

| Scenario | Holds |
| --- | --- |
| `extend-race`, `extend-crash-points` | `NoForkVirtual` (VS1, VS6), `AckedSurvives` (VS2 with LK G4), `ExtendTerminal` (VS3), `NoAppendBeforeExtend` (VS4), `EpochFloorMonotone` (VS5), `CustodyConfined` |
| `walk-from-announced` | `SealFromAnnouncedCovers` (VS7) |
| `extend-progress` | `ExtendCompletes` ("a started extend commits `Extend` and the first append on `next`, or a higher seal that completes supersedes it") and `CustodianRestores` (G14 restated), under `WF_` |

**TLA controls** (each must fail at the named invariant):

| Control | Mutation | Fails |
| --- | --- | --- |
| C-T1 | Drop the `epoch_floor` conjunct | `EpochFloorMonotone`, then `NoForkVirtual` |
| C-T2 | Submit to `next` before `Extend` is chosen | `NoAppendBeforeExtend` |
| C-T3 | The seal visits only `known`, skipping named successors or the announced segment | `AckedSurvives` |
| C-T4 | Re-admit an in-segment ensemble change with ack quorum < write quorum | `AckedSurvives` (the BookKeeper shape, NOTE:563) |
| C-T5 | Custody commits a record | `CustodyConfined` |
| C-T6 | Accept after `Extend` | `ExtendTerminal` |

**The link.** It is checked mechanically on every `run.py` run by `sealextend_link.py`. TLC dumps the reachable graph with action labels (`-dump dot,actionlabels`); the runner first checks that the pinned jar (`run.py:23`, TLC 1.7.4) supports the option, and pins one that does otherwise.

| Check | Statement | Kind |
| --- | --- | --- |
| **L1 Edges are steps** | Every keeper edge becomes a `KeeperRow` and passes `checkSteps` (LKTC:15-20). Every holder edge becomes a `Holder` row (EG-W6's `StartExtend`), and every segment edge passes `Segment.checkEdge` (SIM-T1). So TLC explores nothing Lean forbids | Executable, every edge within the bounds |
| **L2 Same invariants** | For every dumped state `s`, `Segment.Inv.* (α s) = true` agrees with TLC's verdict | Executable, every state |
| **L3 Nothing omitted** | For every reachable state `s`, `Segment.succ (α s) ⊆ α '' succTLA s` over the instance's enumerated messages, by `decide`. So TLC omits nothing Lean allows, and the invariants are not vacuous | Executable, every state |
| **Link controls** | Mutating one TLA keeper action (accept after `Extend`) fails L1 at that edge. Deleting the TLA `Extend` action fails L3 | Must fail |

---

## 3. Laws (statements ready for Lean 4.35, no Mathlib, standard axioms only)

### 3.1 The system trace checker (`verification/rtdb/RTDB/System/Trace.lean`, `Trace/**`; owner r-w10-trace; requested)

`p : System.Params` (UL6). `System.Run p r` is a finite run of the composed system (UL R6 `Compose`). `project r : List Row` is its FMT v2 projection. Rows carry the run's nondeterministic choices (chosen ballot, reply set, delivered subset), so replay is deterministic.

- **TR1 `Trace.check_sound`**: `Trace.check p rows = true → ∃ r, System.Run p r ∧ System.project r = rows`.
- **TR2 `Trace.check_complete`**: `System.Run p r → Trace.check p (System.project r) = true`, by induction on `r`. A sound but incomplete checker raises false alarms (item 58(d)).
- **TR3 `Trace.hints_inert`**: `Trace.check p (eraseHints rows) = Trace.check p rows`. `eraseHints` deletes `route`, reconciler, prober, warm-pool and placement rows. With TR1, the safety verdict is independent of every hint (EG1.3, item 46).
  - **Control:** a `route` row that carries the name binding is read by the checker, and TR3 fails.

### 3.2 What an accepted trace guarantees (`RTDB/System/Trace.lean`, `RTDB/System/Timing.lean`; owner r-w10-system; requested)

- **SIM-S1 `Trace.observed_safe`**: `Trace.check p rows = true → Observe.safe p rows`.
  - `Observe.safe` is the conjunction of the S oracles' `Holds` (§2.6): O-Authority, O-Reads, O-Time, O-Chain, O-Durable, O-Storage, O-Fork, O-Admit and the S clauses of O-Erase.
  - Proof: TR1, then `RTDB.System.Multi.guarantees` (UL:10).
  - Until it is proved, those oracles are **decides-only** (§3.3).
- **SIM-S2 `Trace.timing_confined`**: `Trace.check (p.untimed) rows = true → Observe.safeUntimed p rows`.
  - `p.untimed` drops A-rate(ρ), A-clock(ε) and U2's relation `D > Λ/(1−ρ) + 2ε` (UL:34).
  - `safeUntimed` is `safe` minus exactly the clauses EG22 tags Λ (G16.5, G11.2), δ (G12) and `stamp`.
  - This is EG22 as a theorem, and it is O-Clocks' premise.

### 3.3 The simulation module (`verification/rtdb/RTDB/System/Sim.lean`, `Sim/**`; owner eg-w2-sim; carve request R-RT4)

```lean
inductive FaultClass | crash | media | net | clock | clockBeyond | route | reconciler | slowNode
  | deploy | obj | objViolation | key | gateway | keeper | majorityLoss | custodian | sealExtend
  | worker | principal | load
inductive Phase | steady | takeover | flush | publish | fork | park | wake | eraseWindow
  | lossWindow | afterRepair | afterLoss | extend | archive
inductive Mode | inModel | control | failClosed
inductive Assumption  -- LK A-crash … A-sync, RT A-node … A-rate, EA1 … EA6 (EGL §2), each once
inductive Evidence | os (id : String) | proof (name : String) | measured (what : String)
structure ClassSpec where
  cls : FaultClass; phases : List Phase; coApplicable : List FaultClass
  exercises : List Assumption; violates : Bool; mode : Mode
  control : ControlId; gatesFrom : Stage        -- Stage: p1a | p1b | eg (w : EGW)
def registry : List ClassSpec
def outOfSim : List (Assumption × Evidence)    -- A-qualified ↦ .os "OS10", A-crypto ↦ .proof …

structure Oracle where
  name : OracleId
  Holds : Trace → Prop
  check : Trace → Bool
  decides : ∀ t, check t = true ↔ Holds t
  antecedent : Trace → Bool                    -- "exercised non-vacuously"
  modelComplete : Option (∀ r, Compose.Reach r → Holds (traceOf r))   -- none = decides-only

structure Coverage where
  fired : List (FaultClass × Phase); pairs : List (FaultClass × FaultClass)
  exercised : List OracleId; killed : List ControlId
  corpusGreen : Bool; replayed : Bool; failures : Nat
def closed (stage : Stage) (cov : Coverage) : Bool
def verdict (t : Trace) : Bool := admissible t && oracles.all (·.check t)
  -- admissible = Trace.check once r-w10-trace lands, `true` before (C2)
```

**Oracles (`Sim/Oracle.lean`, `Sim/Oracles/*.lean`):**
- **SIM-O1 `decides`**, a structure field: `∀ t, o.check t = true ↔ o.Holds t`. `Holds` states the guarantee clause over the finite execution the trace denotes. Example: O-Time's `Holds t := ∀ i j, i < j → sameIncarnation t i j → t.time i < t.time j ∧ t.time j = assign …`.
- **SIM-O2 `model_complete`**, per oracle, proved when its guarantee lands: `∀ r, Compose.Reach r → o.Holds (traceOf r)`.
  - For the S oracles it follows from TR2 and SIM-S1. For O-Chain it follows from VS1–VS6.
  - Until it is proved, the evidence table marks the oracle **decides-only**, and the triage of its failure must also show the trace is admissible.
- **SIM-O3 `verdict_iff`**: `verdict t = true ↔ Admissible t ∧ ∀ o ∈ oracles, o.Holds t`, from SIM-O1 and TR1's decide law.
- **SIM-O4 `controls_rejected`**: one `example : verdict corruptedₖ = false := by decide` per checker control. These are one mutated row per oracle, plus a trace missing a `fault healed` row, which `closed` must reject. This is the pattern of LKTC's examples.

**Registry (`Sim/Faults.lean`)**, all by `decide`:
- **SIM-R1 `every_assumption_accounted`**: `∀ a ∈ Assumption.all, (∃ c ∈ registry, a ∈ c.exercises) ∨ (∃ e, (a, e) ∈ outOfSim)`. This is R2's "covers every fault class", made checkable against the settled assumption lists.
- **SIM-R2 `every_class_controlled`**: `∀ c ∈ registry, c.control ∈ Control.all ∧ (Control.get c.control).oracle ∈ oracles.map (·.name)`.
- **SIM-R3 `beyond_model_confined`**: `∀ c ∈ registry, c.violates → c.mode = .control ∨ c.mode = .failClosed`.
- **SIM-R4 `pairs_symmetric`**: `∀ c d, d.cls ∈ c.coApplicable ↔ c.cls ∈ d.coApplicable`.

**Closure (`Sim/Closure.lean`):**
- **SIM-C1 `closed_iff`**: `closed s cov = true ↔ (∀ c ∈ registry, gating s c → ∀ p ∈ c.phases, (c.cls, p) ∈ cov.fired) ∧ (∀ q ∈ gatingPairs s, q ∈ cov.pairs) ∧ (∀ o ∈ oracles, o.name ∈ cov.exercised) ∧ (∀ k, gatingControl s k → k ∈ cov.killed) ∧ cov.corpusGreen ∧ cov.replayed ∧ cov.failures = 0`.
  - The statement contains no seed count. `failures = 0` is "no seed fails".
  - The runner prints Lean's `closed`, and no Python decides.

### 3.4 Seal-and-extend link (LK `verification/lean/Logkeeper/Kernel/Segment/{TlaLink,TlaControls}.lean`; owner w1-kernel; only under OD-EG1)

- **SIM-T1 `checkEdge_iff`**: `Segment.checkEdge e = true ↔ Segment.next (α e.pre) e.action (α e.post)`. `α` maps a TLC state record to `Kernel.Segment` state. L1's acceptance is then exactly the Lean relation.
- **SIM-T2 `tla_invariants_iff`**: one lemma per TLA invariant, for example `noForkVirtual_iff : NoForkVirtualα s ↔ VS1.holds (α s)`. A missing VS theorem fails the build.
- **SIM-T3 `control_refutes`**: for each `c ∈ {C-T1 … C-T6}` and its exported counterexample `τ_c` (a literal in `TlaControls.lean`), `Segment.Run_c τ_c ∧ ¬ VS_c.conclusion τ_c` holds, by `decide`. `Run_c` removes `c`'s premise. The map is C-T1 → VS5, C-T2 → VS4, C-T3 → VS2, C-T4 → VS1, C-T5 → VS3's custody clause, C-T6 → VS3. Each premise of VS1–VS7 is therefore shown necessary on a concrete trace.
- L1–L3 (§2.10) are executable checks per instance, not theorems. The theorems are SIM-T1–T3 together with VS1–VS7.

### 3.5 Laws that are not Lean

| Id | Statement | Evidence |
| --- | --- | --- |
| D-REPLAY | `run(seed, t, cfg, Some(tape(run(seed, t, cfg, None)))) = run(seed, t, cfg, None)` by digest, and two independent processes give equal digests | G-SIM.1, every seed |
| D-REDUCE | The reducer's output fails at the same first oracle with the same stable operation ids | Reducer unit tests (LKSIM:125-140 rule) |
| D-PLAN | `(t.class, t.phase) ∈ cover(run(seed, t, cfg).trace)`, and `(t.class, t.with) ∈ …` when `with` is set | A unit test over every target in `T` |
| D-NOFX | A build with the `dst` feature off and the trace feature off is byte-identical in behaviour on the non-simulation path | The fault-hook grep gate (§4.3) |

---

## 4. Rust shape

### 4.1 Verified functions

**None new** (§2.9). LK's 18 G.4a areas and RTDB's 27 kernel areas (RTR:61 X18) cover the code under test.

### 4.2 Crate and modules (RTDB `rust/crates/simulation`, owner r-w2-replication; carve R-RT1 to eg-w2-sim)

```text
src/lib.rs                  + `pub mod cell;` (registration line)
src/cell.rs                 World, CellConfig, run (the only effectful entry)
src/cell/sched.rs           LKDST wiring; process registry; crash handles
src/cell/net.rs             duplex transport, partitions, duplicate deliveries
src/cell/clock.rs           per-process Clock (rate, offset)
src/cell/objects.rs         object-store model (moved from FDST ScheduledObjects), archive namespace
src/cell/flight.rs          scheduled Flight delivery (moved from FDST ScheduledFlight)
src/cell/routes.rs          route-store model (Directory port, change feed)
src/cell/keys.rs            key-service model
src/cell/keepers.rs         Cluster::scheduled (1a), testing::next cluster (1b), zones, spares, roster ops
src/cell/nodes.rs           boots nodes and gateways in process against given ports
src/cell/workload.rs        tenants, keys, tokens, canaries, adapter.v1 batches, demand shapes
src/cell/plan.rs            Target, plan (pure; reads the registry exported by `lake exe rtdb-sim-registry`)
src/cell/trace.rs           FMT v2 rows (no decisions)
src/cell/media.rs           copies audit and canary scan (facts only)
src/cell/replay.rs          tapes, divergence report, reducer, artifacts
src/cell/conformance.rs     model-against-assumption unit tests (SA2)
tests/cell.rs               cell_seeded, cell_corpus, cell_controls, cell_determinism
```

- **Dependencies to add:** `rtdb-server` (`multi`), `rtdb-db` (`dst`), `rtdb-journal-logkeeper` (`dst`), `rtdb-flight-sql` (`dst`), `rtdb-adapter`, `rtdb-crypt`, `rtdb-storage`, `serde_json`, `sha2`.
- **Why no cycle.** Nothing depends on `rtdb-simulation`, so the cycle of COORD:295 cannot form.
- **`Cargo.lock`.** The lock delta lands in the same commit, under r-w0-infra's rule (RTR:1026).

### 4.3 Shells and their gates

| Shell | Path | Gate |
| --- | --- | --- |
| Logkeeper-call emitter | RTDB `journal-logkeeper` behind `system-trace` (lk-w9) | It calls no decision function. D-NOFX |
| Cell trace, media audit, canary scan | `simulation/src/cell/{trace,media}.rs` | They emit values the system computed. No `if` on epoch, cut or position arithmetic |
| Fault hooks in production crates | existing `#[cfg(feature = "dst")]` sites | Each such block only awaits an `Io` effect and maps the plan's typed outcome to the port's own error. A grep gate lists every `cfg(feature = "dst")` site and fails on any other use |
| Cell driver and workload | `simulation/src/cell/{cell,workload}.rs` | Production APIs only. The driver chooses **what to request**, never **whether it is safe** |
| Closure runner | `verification/rtdb/system/cell/closure.py` | Prints Lean's `closed` and computes nothing that is a verdict |
| Determinism fence | `clippy.toml` per crate (§2.4) | `cargo clippy … -D clippy::disallowed_methods` |
| Single design | `verification/rtdb/system/cell/absent_names.txt` | Greps the source files of the simulation's dependency closure (from `cargo metadata`). Initial list: `HOSTED_WRITER_LEASE_MICROS`, `HOSTED_WRITER_DRIFT_MICROS`, `LEASE_MICROS`, `DRIFT_MICROS`, `pause_writer_renewal`, `start_with_grants`, `Record::Lease`, `WriterClockAgreesWithKeepers`, `KeeperTime`, `WriterGrant`, `GrantChange`, `confirm_clock`, `claim_handoff_fence`, `ReadFence::confirm`, `dst_trace::ENABLED`, `Broker`. It grows as RTR E-rows and LK §E rows land, and it is RTDB's counterpart of LB/w80-gate's absent-name gate |

### 4.4 Ports requested from the Multi paths' owner

Each port is thin, with the production implementation as its default:
- a transport acceptor and connector over `AsyncRead + AsyncWrite`;
- a `Clock` per process, including `monotonic_micros`;
- `Blocking`;
- the route-store client (`Directory` is already a trait);
- a key-service handle;
- per-node trace and hook values in place of `dst_trace`'s statics.

Under U23's moratorium (RTD; COORD), these seams add no use of a deletion target.

**Logkeeper port (requested from w3-engine).** A monotonic clock for `touched` and the round deadlines in `keeper/engine.rs` (:637, 747, 792). The legacy `keeper/state.rs` is not changed.

---

## 5. Other evidence

### 5.1 Named corpus scenarios (part of G-SIM.5)

| Scenario | Classes | What it shows |
| --- | --- | --- |
| `journal-loss-abandons-manifest`, `lost-directory-reply`, `lost-provider-replies` | from `multi/tests/cell/schedules/*.json` | The old harness's three cases, on the cell |
| `directory-down-cell-survives` | FC-ROUTE | Items 1–4. In `corpus/red/` until RS7, then passing |
| `custody-vs-live-writer` | FC-CUSTODIAN | Item 26 |
| `drift-beyond-rho-confined` | FC-CLOCK-BEYOND | Item 25; SIM-S2 |
| `lone-survivor-recovers` | FC-MAJORITY-LOSS | Item 58(b), on the ordinary successor path |
| `wake-empty-tail-time` | FC-CRASH × wake | EG9.4. Control NC-TTHROUGH |
| `fork-under-compaction` | FC-WORKER × fork | EG7 (phase 2) |
| `extend-races-takeover` | FC-SEAL-EXTEND × FC-KEEPER | The code twin of `SealExtend.tla` (phase 2) |
| `erase-reaches-archive` | eraseWindow × FC-MAJORITY-LOSS | EG18 with OD-EG3 (phase 2) |
| `route-store-lost-writes` | FC-ROUTE | EG4.3 |
| `adapter-v1-session` | FC-GATEWAY × FC-NET | Item 47, once W8 serves the adapter |

### 5.2 Negative controls (each one-guard build must fail first at the named oracle)

| Id | Mutation | Exposed by | Fails first |
| --- | --- | --- | --- |
| NC-LEASE | Restore the member-lease self-stop `lost.cancel()` (`multi/src/lease.rs:153-154`) | FC-ROUTE | O-Serving |
| NC-RELEASE | Release the writer on a transient directory error (`agent.rs:655-681`) | FC-ROUTE | O-Serving |
| NC-READFENCE | Keep `ReadFence::confirm`'s directory read | FC-ROUTE | O-Routing |
| NC-SCAN | Gateways list all routes periodically (`admin.rs:593-596`) | FC-ROUTE | O-Routing |
| NC-DIREPOCH | A directory epoch checked as a fence on commit | FC-ROUTE (stale) | O-Authority |
| NC-BINDING | The route store holds the name binding | FC-ROUTE | TR3 / O-Routing |
| NC-GUARD | A keeper grants a guarded Writer promise without `idle ≥ guard.ms`; custody seals without re-checking (item 26) | FC-CUSTODIAN | O-Failover |
| NC-RATE | The serving lease Λ without the ρ margin | FC-CLOCK | O-Erase (G11.2 touching read) |
| NC-CLOCKCMP | A shell compares host clocks for a safety decision (`directory/src/lib.rs:107-116` style) | FC-CLOCK-BEYOND | O-Clocks, in a clause not tagged Λ, δ or `stamp` |
| NC-LAMBDA | The Λ check disabled | FC-CLOCK-BEYOND | O-Clocks |
| NC-EARLYACK | Reply `Ok` before the quorum (or before the WAL sync, LKSIM's `early-wal-reply`) | FC-CRASH | O-Durable |
| NC-PARKTRIM | A park trims past its covering `Announce` | FC-CRASH × park | O-Loss |
| NC-SYNC | The keeper continues after a failed sync (U19 removed) | FC-MEDIA | O-Durable |
| NC-DAMAGED | A reopened damaged keeper serves its copy | FC-MEDIA | O-Authority |
| NC-KEYS / NC-REPEAT | `sessions.rs` `Bug::NodeIgnoresKeys` / `RepeatAnsweredDifferently` | FC-GATEWAY | O-Outcomes |
| NC-UNAUTH | `Unauthorized` reported as `Unavailable` (item 29) | FC-NET | O-Serving |
| NC-OVERWRITE | Put without `If-None-Match` | FC-CRASH × stale holder | O-Storage |
| NC-SLOWDOWN | A `SlowDown` fails the request at once | FC-OBJ | O-Progress |
| NC-OBJ-FAKE | The A-obj violation enabled outside controls | FC-OBJ-VIOLATION | O-Storage |
| NC-FORKCOPY | A fork copies objects | any fork | O-Fork |
| NC-STALECUT | A fresh read takes its cut from cached state, not `head_lin` (PA-2) | FC-NET | O-Reads |
| NC-TIME | `assign` uses the head position, not `t_c` (R8) | FC-CRASH × takeover | O-Time |
| NC-TTHROUGH | A wake without `t_through` (EG9.4) | FC-CRASH × wake | O-Time |
| NC-HYDRATE | Wake calls `hydrate_cold_sql` (`db/src/multi/multi.rs:2032`) | FC-CRASH × wake | O-Idle, O-Size |
| NC-DECLARED | Admission by declared size (`agent.rs:57`) | FC-LOAD | O-Bounded |
| NC-UNBOUNDED | The live-index budget check removed | FC-LOAD | O-Bounded |
| NC-CHARGE | Admission charges or acts before it refuses | FC-LOAD | O-Admit |
| NC-PUBLISH | `Publish` without the input-liveness check | FC-WORKER | O-Storage |
| NC-CACHE | A snapshot cache slot outlives its root (X35) | eraseWindow | O-Erase |
| NC-GENKEY | Skip generation-key destruction | eraseWindow | O-Erase (byte clause) |
| NC-ARCHKEY | An archive object without `archive_edges` (EG18.3) | eraseWindow × archive | O-Erase |
| NC-STAMP | A stamp accepted with `f` signatures | FC-KEEPER | O-Stamp |
| NC-EXPIRY | Credential expiry treated as a fence | FC-KEY | O-Serving |
| NC-PLAINTEXT | A plaintext fallback when the key service is down | FC-KEY | O-Erase (byte clause) |
| NC-FLOOR | Extend without the `epoch_floor` conjunct | FC-SEAL-EXTEND | O-Chain |
| NC-PREEXTEND | Submit to `next` before `Extend` is chosen | FC-SEAL-EXTEND | O-Chain |
| NC-AFTEREXTEND | Accept a record after `Extend` | FC-SEAL-EXTEND | O-Chain |
| NC-WALK | The seal walk starts past the newest announced segment | FC-SEAL-EXTEND | O-Chain |
| NC-ACKQ | Ack quorum below write quorum (the BookKeeper shape, code twin) | FC-SEAL-EXTEND | O-Durable |
| NC-FORGET | A keeper forgets leaves below an unverified archive cut (AR2) | FC-MAJORITY-LOSS | O-Loss |
| NC-INCARNATION | A move mints a new `RtIncarnation` | FC-KEEPER (cell move) | O-Identity |
| NC-PRINCIPAL | A keeper accepts `ctx.identity ≠ genesis.writer` | FC-PRINCIPAL | O-Authority |
| NC-CHANNEL | A capability not bound to its channel | FC-PRINCIPAL | O-Security |
| NC-DET | A `SystemTime::now` read in one Multi shell | any | SP1 (replay diverges at a named decision) |

**Checker controls (SIM-O4):** one corrupted row per oracle; FMT's changed-read control (FMT:114-116); a trace missing a `fault healed` row.

**TLA controls:** C-T1 to C-T6 and the link controls (§2.10).

**Existing controls stay:**
- LK's 43 (LKSIM:237-248, with the nine re-pointed in EGW2-5);
- the keeper I/O controls (LKSIM:252-253);
- UL's system controls (UL:73-80).

### 5.3 Fault-injection tests outside the cell

- **Unchanged:**
  - LK WAL corruption (`tests/keeper_wal_corruption.rs`);
  - LK crash enumeration (`simulation/crash.rs`);
  - the RTDB kernel differential `#eval` tests;
  - Verus controls;
  - the crate-level `db` DSTs (C16).
- **Model unit tests (SA2).** Each model passes a scripted check that it allows every behaviour its assumption allows. A stronger model hides bugs.

### 5.4 Measured, never gated

Failover time, wake time and extend-pause distributions; reconciler rates; campaign seed counts and wall times. Each is reported per run. The structural claims "does not depend on data size" are oracle clauses (O-Idle, O-Size), not measurements.

---

## 6. Owner steps (infrastructure)

**None is new.** The simulation runs entirely in process and needs no cloud resource. No step here touches infrastructure, Terraform, deploy or `.github`.

| Id | Step | Content |
| --- | --- | --- |
| **OS10** (EGL:734) | Power-cut qualification (RD9) | The procedure of LK target-journal §15.1 on the target instance type, with an `LKKEEP06` build and the reply-before-sync negative build (LKR G.4b, :1332-1334). The human-run result is filed under LK `verification/wave/evidence/`. It discharges A-qualified, which SIM-R1's `outOfSim` lists. It is outside every merge gate and outside G-SIM |

**Declined (C20):** [P]'s OS-RS1 sandbox for checking models against real S3 and DynamoDB. Those checks qualify A-obj, EA5 and EA6 themselves, so they belong to EG-W4, EG-W5 and EG-W10 with OS1, OS5 and OS7.

---

## 7. Implementation steps (ordered, disjoint ownership, objective gates; no CI)

RTDB gates run through `python3 verification/rtdb/gate.py <W> <step>` and write `verification/rtdb/evidence/EG-W1-*.md` or `EG-W2-*.md`. LK gates run through `verification/wave/gate.py` and write to `verification/wave/evidence/`. **(req)** marks a request to the owner of a path (R10).

**eg-w2-sim** is EG-W2's executor lane. It may start only on paths outside the Codex lane until OD-EG8 is taken.

| # | Step (RS, RD) | Owner and exact paths | Depends on | Landing gate | State at the pins |
| --- | --- | --- | --- | --- | --- |
| EGW2-0 | Owner decisions (RS0; RD5, RD10) | Owner: COORD entry for OD-EG8; LKD entry for OD-EG1 and OD-EG4; RTD/LKD entries for OD-RS1–RS4 | — | Entries on `main` and in COORD | None recorded |
| EGW2-1 | Ownership and evidence (RS1) | **(req) r-w0-infra**: OWN rows for STAT, `rust/.cargo/config.toml`, the carves `rust/crates/simulation/src/cell{.rs,/**}` and `tests/cell{.rs,/**}` (R-RT1 from r-w2-replication), `verification/rtdb/RTDB/System/Sim{.lean,/**}` (R-RT4 from r-w10-system), `verification/rtdb/system/cell/**` (R-RT5 from r-w10-trace), all to eg-w2-sim; GATE `TARGETS` gains `EG-W1` and `EG-W2`; STAT's three fields become derived from `evidence/EG-W1-*.md`. **(req) coordinator**: split `verification/rtdb/system/**` between r-w10-system and r-w10-trace (§0.1.6f); assign LK `verification/simulation/{README.md,controls.py}` to w5-contract-rust | EGW2-0 for the Codex paths | `check_owners.py` (no path with zero or two owners); `gate.py --selftest` | STAT unowned; double claim on `system/**` |
| EGW2-2 | Build (RS2, RD1) | Multi lane or transferee: `rust/crates/{db,multi,node,flight-sql,server}/**`. r-w9-retire-docs: `directory/**`. lk-w9: `journal-logkeeper/**`, pinned to a pushed LK `main` SHA. r-w2-replication: `simulation/**` | EGW2-1 | `gate.py EG-W1 build`: `cargo check --locked -p <c> --features <f> --tests` for the eight crates of RS2, plus reverse dependencies, at one `main` SHA | Lane-SHA checks only (§0.1.2) |
| EGW2-3 | Tests (RS3, RD2) | Same owners as EGW2-2 | EGW2-2 | `gate.py EG-W1 test`: `cargo test --locked -p <c> --features <f>` per crate with nonzero tests. COORD:182 (1) and (2) fixed. Rule C17 for tests of mechanisms scheduled for deletion | No Multi test evidence |
| EGW2-4 | Determinism fence (RS4) | **(req) r-w0-infra**: `rust/.cargo/config.toml` (OD-RS2). **(req) r-w1-core**: `types/src/dst_trace.rs` statics deleted. **(req) Multi lane or transferee**: the ports of §4.4 and the sites of §2.4; `clippy.toml` in `multi`, `node`, `db` and `server`. **(req) r-w9-retire-docs**: `directory/src/lib.rs:489-491` deleted with E19. **(req) w3-engine (LK)**: keeper clock port in `keeper/engine.rs` | EGW2-3 | `cargo clippy --locked -p <c> -- -D clippy::disallowed_methods` clean outside port implementations; EGW2-3 still green; NC-DET diverges | §2.4 sites |
| EGW2-5 | LK simulator gaps (RS5; item 58) | **(req) w5-contract-rust**: `src/stream/keeper/simulation/{mod.rs,combined.rs,recovery.rs}`: batch appends, a per-batch copies audit, the lone-survivor scenario, histories exported to `run_contract_histories.py` as the verdict. **(req) w5-contract-rust** (after EGW2-1's assignment): `verification/simulation/{README.md,controls.py}`: re-point or delete the nine stale controls, and replace seed-count text with closure | — | `cargo test --locked --features testing --release --lib seeded_` with coverage events for `batch` and `lone-survivor`; the Lean replay accepts every exported history; `controls.py` kills every control with no stale site | LKSM:126-129; LKSIM:244-248 |
| EGW2-6 | FMT v2 and the emitter | **(req) r-w10-trace**: `verification/rtdb/system/FORMAT.md` v2 (§2.3.6; driver location moved under OD-RS1). **(req) lk-w9**: the `system-trace` emitter v2 in `journal-logkeeper/**`, the seeded driver removed from that crate | EGW2-0 (OD-RS1) | FMT v2 on `main`; the emitter's tests with and without the feature (LB/w9-rtdb-adapter gate); D-NOFX | FMT v1 (FMT:17: three members) |
| EGW2-7 | Cell phase 1a, red (RS6; RD8 part 1) | eg-w2-sim: §4.2 modules and `tests/cell.rs`; `RTDB/System/Sim.lean` and `Sim/{Faults,Oracle,Closure}.lean`; `Sim/Oracles/{Authority,Serving,Failover,Progress,Durable,Outcomes,Time,Reads,Storage,Fork,Loss,Keepers,Idle,Size,Erase,Admit,Stamp,Clocks,Routing,Identity}.lean`; registration import in `RTDB.lean`; `verification/rtdb/system/cell/{closure.py,REGISTRY.md,corpus/**,absent_names.txt}`. **(req) Multi lane**: move `ScheduledObjects` and `ScheduledFlight` out of FDST | EGW2-4, EGW2-6 | `lake build RTDB.System.Sim` plus `audit_axioms.py` with SIM-O1, O3, O4, SIM-R1–R4 and SIM-C1. `cargo test --locked -p rtdb-simulation --test cell` with `cell_determinism` green. FC-ROUTE, FC-RECONCILER and FC-SLOW-NODE report failing seeds, committed under `corpus/red/` | `simulation/src` holds only `lib.rs`, `rng.rs`, `sessions.rs` |
| EGW2-8 | Items 1–4 (RS7, RD3) | **(req) Multi lane or transferee**: `multi/src/{lease,agent,admin,gateway,control}.rs` per EGL §6 rows 1–6; `multi/tests/cell/{dst,broker,warm_replica_dst,checkpoint_oracle,hosted_corpus}.rs` deleted in the same step | EGW2-7 | `corpus/red/` tapes pass and move to `corpus/`. The three classes gate in the same commit. NC-LEASE, NC-RELEASE, NC-READFENCE and NC-SCAN are killed. Closure re-reached | `lease.rs:16-17, 148-155`; `agent.rs:655-681`; `cell/dst.rs:51-52` |
| EGW2-9 | Retire the earlier design (RS9, RD4) | **(req) Multi lane**: `allium/rtdb-multi.allium:157,223`; `db/src/multi/keeper_clock.rs` and its callers (RTR:910 E3); FDST lease and grant scenarios (FDST:67-68, 107, 151, 189, 384). **(req) r-w9-retire-docs**: `dev/doc/rtdb-multi-plan.md:51` (row 14), `dev/doc/rtdb-multi-writer-driven.md`. **(req) r-w0-infra**: `rust/DESIGN-DIVERGENCES.md:334` (unowned) | EGW2-8 | `check_retired_names.py` and the §4.3 absent-name gate are empty | Sites as cited |
| EGW2-10 | Phase 1a closed (RS8) | eg-w2-sim: remaining phase-1a classes and oracles; `simulation/src/sessions.rs` and `tests/sessions.rs` deleted after the merge. **(req) r-w0-infra**: GATE step `EG-W2 sim` runs G-SIM | EGW2-8, EGW2-9 | `gate.py EG-W2 sim`: G-SIM.1, .2, .4 and .5 over the phase-1a registry | — |
| EGW2-11 | Checker and system laws | **(req) r-w10-trace**: `RTDB/System/Trace{.lean,/**}` with TR1–TR3. **(req) r-w10-system**: SIM-S1 and SIM-S2 in `System/{Trace,Timing}.lean` (or the module it names) | `Compose` (on `main`), EGW2-6 | `lake build RTDB.System.Trace`; audit clean; every phase-1a trace accepted; checker controls rejected. O-Admissible becomes a conjunct of `verdict` | `Trace.lean` and `Multi.lean` absent |
| EGW2-12 | Phase 1b closed: **readiness complete** (RS10; RD8 part 2, RD6, RD7) | eg-w2-sim: `keepers.rs` switches to the `testing::next` cluster; keeper-clock cells gate; adapter.v1 cells gate. Upstream: LK S (w1–w10); `testing::next` (w6-session); W8 serves adapter.v1 (COORD, 21:40 entry); RD7's `handoff_*` names (r-w6-tenure, r-w10-agreement) | LK S, EGW2-10, EGW2-11 | `closed p1b = true` on a pushed `main` SHA. STAT's derived fields read `pass`. RTDB's retirement step R requires this gate | `next.rs` is a re-export |
| EGW2-13 | `SealExtend.tla` and its link | **(req) w1-tlc**: `verification/119-stream-journal/{SealExtend.tla,SealExtend.cfg,sealextend_link.py}`, the `run.py` registration line, `StreamJournal.tla` restated per OD-EG1. **(req) w1-kernel**: `verification/lean/Logkeeper/Kernel/Segment/{TlaLink,TlaControls}.lean` (SIM-T1–T3) | OD-EG1; `Kernel/Segment.lean` (EGL §8) | `python3 verification/119-stream-journal/run.py`: every scenario holds, C-T1–C-T6 fail at their invariants, L1–L3 pass, the link controls fail; `lake build` of `TlaLink` clean | Absent. It may start before S as exploration |
| EGW2-14 | Phase 2 classes, one EG workstream at a time | eg-w2-sim, landing with each EG-W under §2.7's rule. EG-W3: O-Bounded, O-Time `t_through`, O-Size catalog clause. EG-W4: FC-WORKER. EG-W5: route model and change feed. EG-W6: FC-SEAL-EXTEND, O-Chain. EG-W7: n = 5, archive, `erase-reaches-archive`. EG-W8: FC-PRINCIPAL, O-Security. EG-W9: O-Idle storms, admission. EG-W10: the loglet model. EG-W11: reads on any node | Each EG-W | That EG-W's landing gate includes its oracles' `decides`, its controls killed, and closure re-reached | — |
| EGW2-15 | `model_complete` per oracle (SIM-O2) | eg-w2-sim, after r-w10-system's `Multi.guarantees` and LK CAP1, VS1–VS7 | EGW2-11 | Each oracle moves from decides-only to complete in the evidence table | — |
| EGW2-16 | Seed counts restated (C18) | **(req)**: r-w10-system (UL:84); the coordinator (RB/r-w10-trace and LB/w9-rtdb-adapter gate lines); LK's owner of `verification/kernel/**` (LKR:1304, 1314, 1328-1329); w5-contract-rust (LKSIM:22-30, 220-222); r-w2-replication (`tests/sessions.rs:43-44, 61-66`, deleted in EGW2-10) | — | No gate text in those files names a seed count | As cited |
| EGW2-17 | One scheduler in LK (C26) | **(req) w3-sim-ops**: `simulation/network.rs` ported onto LKDST and the `testing::next` cluster, then deleted. **(req) w5-contract-rust**: the `seeded_*` families moved with it | LK R | The LK families pass on LKDST with unchanged coverage events | `network.rs` `Fault` |
| OS10 | Power-cut qualification (RD9) | Owner | — | Human-run record | — |

**Order.**
1. EGW2-0, then EGW2-1, then EGW2-2, EGW2-3 and EGW2-4.
2. EGW2-5 runs in parallel from the start.
3. EGW2-6, then EGW2-7, EGW2-8, EGW2-9 and EGW2-10.
4. EGW2-11 runs in parallel once `Compose` is usable.
5. EGW2-12 after LK S. Readiness is then complete, and R1's order proceeds through EGW2-14.
6. EGW2-13 after OD-EG1. EGW2-15, EGW2-16 and EGW2-17 as their dependencies land.
7. OS10 at any time.

**What changes for in-flight work:**
- **lk-w9.** Under OD-RS1, the "seeded in-process simulation" (LB/w9-rtdb-adapter) moves to `rtdb-simulation`. lk-w9 keeps the emitter, and its gate becomes "r-w10-trace's checker accepts a closed run".
- **r-w10-trace.** FMT v2. TR1–TR3 in place of an unstated checker contract. "500 seeds" becomes closure. The driver location changes.
- **r-w10-system.** SIM-S1, SIM-S2, and UL:84's gate text.
- **r-w2-replication.** Grants carve R-RT1. `sessions.rs` merges into the cell.
- **w5-contract-rust.** Batch appends, the lone survivor, histories judged by Lean, the nine controls. Its Rust–Lean agreement gate is unchanged.
- **w3-engine.** A clock port in the new engine.
- **w6-session.** None: `testing::next` is already in its brief.
- **w7-repair.** `reconfigure.rs` is restated over segments under OD-EG1 (EGL §8).
- **The Multi lane or its transferee.** EGW2-2 to EGW2-4 and EGW2-7 to EGW2-9. U23 still binds.
- **No lane's in-flight safety work changes.**

---

## 8. Owner decisions

| Id | Decision | Options | Recommendation |
| --- | --- | --- | --- |
| **OD-RS1** | Where the whole-cell simulation and its seeded driver live. This amends UL10 / UL R8 (UL:38, 71), FMT:4 and 110, and the w9-rtdb-adapter brief, which place the seeded run in `journal-logkeeper` | (a) a `cell` module of RTDB `rtdb-simulation`, carved to eg-w2-sim; lk-w9 keeps the emitter.<br>(b) a new crate `rtdb-cellsim`.<br>(c) `rtdb-journal-logkeeper`: impossible, because the adapter cannot depend on `rtdb-db`, which depends on it (COORD:295).<br>(d) Logkeeper: it would invert the pin direction (RTD U14) | **(a).** `rtdb-simulation` already depends on `rtdb-multi`, `rtdb-node` and `rtdb-directory` (`simulation/Cargo.toml`), and nothing depends on it. (b) would duplicate the session family. No theorem changes |
| **OD-RS2** | `tokio_unstable` for RTDB | (a) `rust/.cargo/config.toml` with `rustflags = ["--cfg", "tokio_unstable"]` for every RTDB build, as LK does.<br>(b) only in the simulation runner, with its own target directory | **(a).** The simulated build is then the shipped build, the same argument that rejects swapping the runtime (madsim or turmoil). The flag enables APIs and changes no stable API's behaviour. (b) needs a second target directory on a host with recorded disk exhaustion. This changes the release build's flags, which is why it is the owner's call |
| **OD-RS3** | Size independence of install (finding §0.1.6d; implementation in EG-W3) | (a) the catalog becomes a paged tree under one digest. `σ` covers the root digest plus `Fold` metadata (X34's law, a new representation), install reads only the root page, pages are verified against it on load, and O-Size requires equal catalog reads in twins.<br>(b) restate EG3.3 and EG14.3 as "independent of data size except a catalog read that grows with file count" | **(a).** Design over effort: an operator expects a wake of a large database to cost what a small one costs, and X34 already narrowed `σ` to the catalog, so only the catalog's shape remains. Until EG-W3 lands, O-Size compares data reads only and records catalog reads |
| **OD-RS4** | Item 45: review of decisions applied without separate approval (LKD:3-6; RTD:3-6) | (a) for each settled decision with client-visible semantics, the corpus carries a named scenario whose client-visible output is shown to the owner. Candidates: LK U0(b) (managed writer grants deleted), RT U5 (retention by reachability; `L` bounds silent sessions), RT U6 (ERASE admission and the G4 refusal), RT U9 (`rtdb/retry-unverifiable`), RT U12 (G14.2 per mode). Nothing is reopened unless the owner says so.<br>(b) no review | **(a).** It answers item 45 with evidence rather than another approval pass, and it costs one scenario per decision in a corpus that exists anyway |

**Not owner decisions here:**
- **Restating seed counts as closure.** LKD:103 and R2 already rule it (C18).
- **Lean as the only verdict authority.** It applies LK U21(b) and closes item 58(d) (C1).
- **The rule for tests of mechanisms scheduled for deletion.** It applies RT U23 and LK U23 (C17).
- **STAT's owner and derivation** (C19).
- **The campaign host.** It is runner configuration under the launch overrides (C21).
- **The TLA+ scope.** It is method step 5, with EGL §4.1 (§2.10).

**Decisions this boundary depends on but does not own:**
- **OD-EG8:** every Codex-path step (EGW2-2 to EGW2-4, EGW2-7 to EGW2-9).
- **OD-EG1 and OD-EG4 before LK S (RD5):** FMT v2's segment and principal fields, EGW2-13, FC-SEAL-EXTEND, FC-PRINCIPAL, NC-FLOOR, NC-PREEXTEND, NC-AFTEREXTEND, NC-WALK and NC-PRINCIPAL.
- **OD-EG2:** the genesis `n` in `stream` rows, the TLC constants and the cell's 2/2/1 layout. Until it is taken, application streams use `n = 3` (LKD:16 U3).
- **OD-EG3:** O-Loss's archive clause, O-Size's history twins, NC-FORGET and `erase-reaches-archive`.
- **OD-EG5:** the route-store model.
- **OD-EG7:** the loglet model and FC-OBJ for loglet segments.
