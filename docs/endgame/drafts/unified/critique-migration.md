# Critique of the three unified proposals: the migration lens

2026-12-03. Design-pass critique. It changes nothing. `SPEC.md` governs.

**Lens.** How do we get from what exists today to each proposal? For each one: which landed code and proofs are reused, rewritten or thrown away; which planned steps (README §H) shrink, change or disappear; what order of steps gets there safely; and which steps are blocked on others.

**Paths.** `LK` is `/Users/sachaichbiah/code/logkeeper`, `RT` is `/Users/sachaichbiah/code/rtdb`. `MIN`, `OPS` and `VER` are the three proposals in this folder. `README` is `docs/endgame/README.md`.

---

## 0. Summary

1. **Most of what the proposals delete has not been built yet, so deleting it is cheap.** The EG wave launched today with only EG-W1 and EG-W2 running (`DECISIONS.md`, "Launch"). These do not exist yet: `rtdb-placement`, `rtdb-names`, `rtdb-access`, `rtdb-identity`, `rtdb-issuer` (RT `rust/crates/` has none of them); LK `src/pool/`; LK `src/stream/archive/`; LK Lean `Virtual/`; and the RT cell simulator (`rust/crates/simulation/src` has no `cell*`). The placer, its eight queues, the issuer and the loglet are therefore **plan deletions**. What changes is gates, controls and owner steps, not code.
2. **Throwing away landed assets is the real cost.** There are four of them:
   - the RT `directory` crate with its DynamoDB backend (`rust/crates/directory/src/dynamo.rs`, `dynamo/*`; about 7,300 lines in the crate);
   - the LK custodian and repair driver (`src/stream/repair/custodian.rs`, `daemon.rs`, `decide.rs`);
   - the verified RT tenure policy (`rust/crates/tenure/src/policy.rs:24-49`, `policy_rules.rs:50-75`, Lean `RTDB/Writer/Policy.lean:42-83`);
   - the RT key service trait and its qualification (`rust/crates/crypt/src/service.rs:12-25`).

   Here the proposals differ. MIN throws away the directory. OPS throws away the custodian and rewrites the key service. VER reuses all four.
3. **None of the three proposals touches LK switch S** (W1-8, W1-10), the critical path that is running now. Two of their ideas would reopen LK keeper code after S: MIN Q3, a keeper-visible `Yield`, and OPS §4.3, the dormant-tail terminal. Both should be rejected or deferred (C-MIGRATION-3, C-MIGRATION-5).
4. **There is one hard ordering problem, in MIN.** Its central deletion, computing location from the tenure key (MIN C4), needs W8-14, which lands near the end of EG-W8. Routing (EG-W5) and wake (EG-W9) must work before that (C-MIGRATION-1).
5. **All three miss a cutover plan** for cells that are deployed today (C-MIGRATION-15).
6. **One gap in the current plan surfaced, and only MIN names it.** After W8-14, a custody claim has no admissible certificate (C-MIGRATION-8).

**Recommended base for the unified design:** VER's primitive set and plan shape, plus four ideas from OPS and MIN. They are listed in §4, and §3 gives the migration order.

---

## 1. What exists today

| Asset | Where | Status |
| --- | --- | --- |
| Keeper guard, unguarded claims admitted unconditionally | LK `src/stream/keeper/kernel.rs:344-353` (`spec_writer_guard(None, _) = true`) | Landed, Verus |
| Refusal mapping, `Unauthorized` still mapped to `Unavailable` | LK `src/stream/proposer/mod.rs:258-263` | Landed. Changes at W1-8 (pre-S) |
| Custodian with custody ballots | LK `src/stream/repair/custodian.rs:1-40`; `Tenure::Custody` | Landed |
| Placement over a three-member roster | LK `src/stream/placement.rs` (611 lines) | Landed. Generalized to `n` at W7-1b |
| Roster enroll and certify | LK `src/stream/journal.rs:142-213` | Landed |
| Lean kernel, contract, takeover | LK `verification/lean/Logkeeper/{Kernel,Contract,Takeover,Time,Attest}` | Landed. No `Virtual/` yet |
| Tenure port: `Head{head, epoch, tenure: Option<TenureKind>, mine, ended}`, `Guard`, `claim_guarded`, `end` | RT `rust/crates/tenure/src/port.rs:5-74` | Landed |
| Log records `Claim`, `Release{to, retire}` | RT `rust/crates/types/src/kernel.rs:258-295` | Landed |
| Tenure plan: unguarded only for a release addressed to me or unaddressed, otherwise `Quiet`; claims only when `preferred` | RT `tenure/src/policy.rs:14-49`, `policy_rules.rs:50-75`; Lean `Writer/Policy.lean:42` (`claims_only_when_preferred_and_active`), `:51`, `:62` | Landed, Verus and Lean |
| Rendezvous `rank`, `warm_set` | RT `rust/crates/affinity/src/lib.rs:75-98` | Landed. Used by `multi` |
| One binary with modes `node` and `gateway` | RT `rust/crates/multi/src/main.rs:95-102`, `:272`, `:339` | Landed |
| Directory, DynamoDB backend, `DeploymentRecord` (`epoch` is the directory placement epoch, not the writer epoch) | RT `directory/src/lib.rs:195-215`, `dynamo.rs:160-170` | Landed. Reworked at W5-1 |
| Key service trait, `Qualification{durable, irreversible_destroy}` | RT `crypt/src/service.rs:12-25`; Lean `Erase/Keys.lean:68` | Landed |
| `one_active_incarnation`, over a log-shaped `History` | RT `verification/rtdb/RTDB/Multi/Activation.lean:75-85` | Landed |
| Deployed surface: router and binder tasks, `stopTimeout = 90`, directory tables, EFS vault | Bijection `external/control` (README §G, `:803-809`) | Live in preview cells |

---

## 2. Issues

Severity: **blocking** means the proposal cannot be migrated to as written. **Important** means it can, but only with a re-plan the proposal does not state. **Minor** means a cost the proposal understates.

### C-MIGRATION-1. MIN's computed location needs W8-14, which lands far too late

- **Proposal:** MIN (C4, §1.1 "observe returns the tenure key", §3.3 route store deleted).
- **Severity:** blocking.
- **Evidence:**
  - "Holder = `observe(d).tenure_key`" needs the sealed tenure to record the key digest. That is W8-14 (README:1024), which depends on W8-2, W8-6 and W6-3. W6-3 waits on LK R (W6-0).
  - The routing and wake steps that need a holder location come earlier: W5-1, W5-4 and W9-1 (README:1064, `H.4`).
  - Today `Head` carries a tenure kind, not a key (RT `tenure/src/port.rs:35-41`). LK `observe.rs` has no tenure field.
  - "Only widens a reply" understates the change. It touches the LK contract `View` (w5-contract-rust, Lean `Contract/*`), the RT port `Head`, and the adapter pin (w9-rtdb-adapter).
- **Scenario:** EG-W5 lands its router without a route store. A node that has failed over is findable only by trying every member in `rank` order, because no one can map a tenure to an address until W8-14. Alternatively, EG-W5 waits for EG-W8, which reverses the order in H.1 R1.
- **Fix:**
  - Use OPS's holder-written route hint (`put_if(route#inc, epoch ≥ stored)`, OPS §3.1 step 8) as the location source from W5-1 onwards. It needs nothing from LK.
  - After W8-14, MIN's "location from the log" may *replace* hint writes, but only if measurements show that cold-cache redirects are cheap enough. Treat it as an optional later step, not as the design.

### C-MIGRATION-2. MIN throws away the landed DynamoDB directory and the plan's test substrate

- **Proposal:** MIN (§1.2, "This deletes DynamoDB"; T4; Q1).
- **Severity:** important.
- **Evidence:**
  - The RT `directory` crate (about 7,300 lines, including `dynamo.rs`, `dynamo/slots.rs` and `dynamo/streams.rs`) is the landed store.
  - W5-1 (README:969) reworks it in place into `RouteHints` and `Deadlines`.
  - W9-3's gate runs `rtdb-names` against DynamoDB Local (README:1033).
  - CX-9 makes DynamoDB Local, MinIO and the S3 fake the code-gate substrate (README §G, "Code never waits for an owner step").
  - Owner steps OS-4 to OS-7 and OS-22 already describe the tables.
  - Name chains built on LIST plus `If-None-Match` have no model, proof or fake today.
- **Scenario:** eg-multi-route must build a new S3 chain library, a LIST-based deadline scan and an S3 member registry. It then re-qualifies FC-REGISTRY on MinIO, rewrites four owner steps in Bijection's `external/control`, and deletes `directory/**`. This work buys a change of substrate, which MIN itself calls interchangeable (Q1: "the design is the same either way").
- **Fix:** keep one DynamoDB table, the coordinator's candidate 3, as OPS and VER do. Reuse the `directory` crate's DynamoDB client under W5-1. Record MIN's S3 chain as the fallback substrate behind the same `put_if` port, and adopt it only if Q1 measurements favour it.

### C-MIGRATION-3. The wake claim kind: `Yield` duplicates a landed record, and unaddressed unguarded claims race

- **Proposal:** MIN (`Yield{cover}`, C7, Q3); OPS (§3.1 step 5, Q1); VER (§6.3 step 3, `claim(Expect{p})` on a fallback wake).
- **Severity:** important.
- **Evidence:**
  - The record already exists. `Entry::Release(Release{to, retire})` is in RT `types/src/kernel.rs:270-295`, and the tenure plan already consumes it: `Observation.released`, `plan` at `tenure/src/policy.rs:24-49`, `choose` at `policy_rules.rs:50-75`. Lean laws `Writer/Policy.lean:51` (`unguarded_only_with_cause`) and `:62` (`expect_iff_released`) cover it.
  - So OPS Q1 is already answered by landed code, and MIN's `Yield` is a rename.
  - Keepers admit an unguarded Writer claim with no condition (LK `keeper/kernel.rs:344-353`).
- **Scenario:** with ingress on every node (MIN and OPS), two ingresses with different member caches send `Activate{d}` to `c1` and `c2`. Both observe an unaddressed release and both claim unguarded. `c2` seals at a higher epoch after `c1` has installed. `c1` is fenced, and its clients see `Fenced`. This is not a safety break, but it is a duel the placer used to prevent. The "cannot flap" property (SPEC:386-388) holds only for guarded claims.
- **Fix (no new record, no keeper change):**
  - **Wake always uses a guarded claim.** A parked database has been idle far longer than `q_W`, so the keepers grant at once. Guarded takeovers are spaced `q_W` apart, so a second concurrent waker is refused `Active`. A wake within `q_W` of a park waits at most `q_W`.
  - **Unguarded claims only for an addressed release**, `Release{to: Some(c)}`. This covers planned moves and `SIGTERM` drains, with `c` chosen as the `rank` successor.
  - This reuses `choose` unchanged.
  - Reject MIN Q3, the keeper-visible `Yield`. It reopens the keeper guard after S (`Takeover/Guard.lean:186`, Verus `kernel_keeper`).

### C-MIGRATION-4. A claim without a placer contradicts a landed Lean law, and VER says that law is reused unchanged

- **Proposal:** VER (§8.1 "Writer/{…Policy…} reused, no change"; §6.3 wake by fallback). MIN and OPS also, implicitly.
- **Severity:** minor.
- **Evidence:** `Writer/Policy.lean:42` `claims_only_when_preferred_and_active` requires `o.preferred = some true`. `preferred` comes from the route item written by the placer (`tenure/src/policy.rs:33-34`). A fallback wake or a rendezvous candidate has no `preferred`.
- **Fix:** reinterpret the input instead of rewriting the law. `Observation.preferred := Some(true)` exactly when the node received `Activate{d}` from an ingress or a deadline. The Verus function and the Lean theorem stay unchanged, and only the shell's input binding changes (r-w6-tenure, W1-7). State this in the unified design so that W1-7 and W5-4 do not each invent a different meaning.

### C-MIGRATION-5. OPS deletes the custodian, but the plan's deletion of live reconfiguration depends on it

- **Proposal:** OPS (§4.3 dormant tail; §5 "Custodian … Deleted").
- **Severity:** blocking as written. Important if the dormant tail is deferred.
- **Evidence:**
  - W6-9, which deletes the live-reconfiguration family (J24), depends on W6-6, the custodian over `StartExtend` (README:989-992).
  - W7-1c uses the custodian and the pool manager to extend *every* segment on a lost keeper (README:1000).
  - LK must run without RTDB, and streams with no RTDB holder still need a custodian.
  - Parked databases that exist when the dormant tail lands have head segments on keepers. Converting them needs a custody claim, which is the custodian again.
  - The dormant tail is a new segment terminal. It changes W6-1's types, W6-2's wire and Lean kernel, W6-3's `Virtual` (VS laws), and the forget rule (KK23, AR2, T5). It also needs W7-3, the archive, before any keeper can forget a parked segment.
- **Scenario:**
  - If the custodian is dropped, W6-9 has no driver of `StartExtend`. The live-reconfiguration family, a moratorium target since W1-0, then cannot be deleted.
  - If the dormant tail is added after W6-1 lands, eg-seg reopens VS1-VS12 and the TLA restatement (W6-7, W2-4).
- **Fix:**
  - Keep the custodian as a reconciler policy, as MIN and VER do.
  - Defer the dormant tail into the loglet slot (W9-2, W10). It is a one-object loglet and has the same migration position.
  - If the owner wants it earlier, decide its terminal shape **before W6-1 starts**, so that E1's types carry it. It is cheap now and expensive later.

### C-MIGRATION-6. OPS's holder-written route hint is the right migration path, but it reverses three planned clauses

- **Proposal:** OPS (§2 P4 "`route#` written by the holder", T2).
- **Severity:** important. This is a re-plan to state, not a defect.
- **Evidence:**
  - W5-1 says "no `publish` for nodes; placer-only writer" (README:969).
  - SPEC §9.1 says nodes write nothing (SPEC:480-484).
  - OS-4 grants table writes to `rtdb-placer-*` only (README:819).
  - The landed `DeploymentRecord.epoch` is the "directory placement epoch", not the writer epoch (RT `directory/src/lib.rs:200`).
- **Scenario:** a lane follows W5-1 as written and deletes node publish paths. Under the unified design they would come back at W5-4.
- **Fix:** restate W5-1 before eg-multi-route starts it:
  - the route item's `epoch` is the LK tenure epoch;
  - `put_if(epoch ≥ stored)` by the holder;
  - OS-4's IAM grants nodes `UpdateItem` with a `LeadingKeys` condition per cell.

  G-L9 is unaffected. Together with C-MIGRATION-1, this is the location mechanism.

### C-MIGRATION-7. Key generations as objects in the data bucket conflict with OD-ST9 and the landed qualification

- **Proposal:** OPS (M7, T8); VER (vault as an instance of P2).
- **Severity:** important (OPS); minor (VER).
- **Evidence:**
  - OS-8 keeps versioning `Enabled` on `rtdb-data` with a noncurrent expiry (README:823, OD-ST9 (b)). A delete there leaves a noncurrent version until it expires.
  - EA17 and the landed `Qualification{irreversible_destroy}` (RT `crypt/src/service.rs:12-25`) refuse such a medium.
  - OS-10's vault is EFS with backups disabled.
- **Scenario:** an erasure "deletes" the key object. The key bytes survive as a noncurrent version for `noncurrent_days`, and the erasure receipt is false.
- **Fix:**
  - Keep the `KeyService` trait and its qualification.
  - Implement it as a library over KMS plus a **dedicated unversioned, unreplicated, unbacked prefix or bucket**: MIN's P4 Key, §1.4.
  - Extend `qualification()` to check that bucket's versioning and replication (W7-2, W8-10).
  - VER's L2 framing holds only with this qualification as a stated premise of T8.

### C-MIGRATION-8. After W8-14, a custody claim has no admissible certificate (OPS and VER omit this; only MIN names it)

- **Proposal:** OPS, VER, and SPEC itself. MIN's steward role (MIN §3.4, T7) addresses it.
- **Severity:** blocking for any design that keeps the custodian.
- **Evidence:**
  - SPEC §10.3 admits a claim "only to a certificate inside `writer_scope`" (SPEC:552-553).
  - The custodian claims custody ballots (LK `repair/custodian.rs`, `Tenure::Custody`), and it is not a member of any pool.
  - W8-14 (README:1024) switches the scope check on in one pinned step.
- **Scenario:** W8-14 lands. A keeper is lost. Every custody claim on a parked head is refused `Unauthorized`. Parked heads on the lost keeper can no longer be sealed, and the next keeper loss on those segments makes them unwakeable.
- **Fix:**
  - Add a cell-scoped `steward` role to W8-14's `authorized(ctx, b, g)`. A `Custody` ballot is admitted for `role = steward` in the genesis cell, and a `Writer` ballot for `writer_scope`.
  - Keep custody confinement (`Kernel/Laws.lean:279`: custody tenures cannot append data).
  - Add NC-SP1-STEWARD-WRITES (a steward appends data) to W8-14's controls.

### C-MIGRATION-9. Buying the CA is on the critical path, and the code still needs a port and a fake

- **Proposal:** all three (MIN P5, OPS P6, VER P6). VER §8.3 also retires the `rtdb-identity` crate.
- **Severity:** important.
- **Evidence:**
  - W8-4 → W8-5 → W8-6 → W8-14 → {W8-15, W9, W11-2, W12-1} (README:1014-1024).
  - Nothing of `access`, `identity` or `issuer` has landed, so deleting the issuer costs no code.
  - CX-9 requires code gates to run on local fakes.
  - W8-6 needs an obtain, renew and present loop in the agent and in workers.
  - OS-2, OS-3 and OS-9 (README:817-824) define the PKI and the STS trust in Bijection's `external/control`.
  - MIN Q2 (can the CA plus IAM restrict `{pool, role}`?) is unresolved. If the answer is no, an issuer comes back.
- **Scenario:** `rtdb-identity` is deleted as VER proposes. W8-6 then has nothing to call in the simulator, and FC-ISSUER × serving cannot run deterministically.
- **Fix:**
  - Keep `rtdb-identity` as a thin port (`obtain`, `renew`, `verify` returning `{node, cell, pool, role}`) with a deterministic fake and one adapter (AWS Private CA or SPIRE).
  - W8-4 shrinks to `authorize` by scope.
  - W8-5 becomes the adapter, plus the attestation function if Private CA is chosen.
  - Answer MIN Q2 before W8-4 launches, and rewrite OS-2, OS-3 and OS-9 as owner steps in the same decision.
  - MIN's pool task roles in place of STS sessions shrink W8-9. Take them only if the answer to Q2 does not need STS for scoping.

### C-MIGRATION-10. Removing the router tier and changing the verdicts breaks the Bijection client contract

- **Proposal:** MIN (§3.3, 6 → 4 verdicts, every node routes); OPS (T6, ingress as a node mode). VER keeps the router as a mode.
- **Severity:** important (MIN); minor (OPS).
- **Evidence:**
  - The verdict vocabulary is consumed across repositories: W8-12, b-w7's SNI addressing and its `rtdb/overloaded` mapping (README:1022), and OS-23.
  - OS-17 and OS-18 describe router → node security groups and services (README:833-834).
  - One binary with modes is **already landed** (RT `multi/src/main.rs:272`, `:339`), so candidate 5 costs nothing.
- **Scenario:** MIN's verdicts land at W5-3. b-w7, built against the six-verdict router fixture, then maps `Retry{dimension}` and `Gone{rescope}` wrongly. Dedicated-pool isolation (OPS Q4) is still undecided while nodes of the default pool forward ciphertext for dedicated pools.
- **Fix:**
  - Keep the router as a mode of the landed binary (VER Q3).
  - Merge verdicts only through a request to b-w7, landed before W8-12.
  - Decide later whether to drop the separate router service. That is a deployment change (OS-17), not a design change.

### C-MIGRATION-11. Deleting the placer re-qualifies controls that guard known failure modes

- **Proposal:** MIN (no placer); OPS (no wake, failover, standby, park or drain queues).
- **Severity:** important.
- **Evidence:**
  - The `rtdb-placement` crate is not landed, so no code is lost.
  - W5-2, W5-4, W5-5 and W9-1 carry these controls: NC-QUEUE, NC-WAKE-GUARDED, NC-STANDBY-SAMEZONE, NC-STANDBY-CONCENTRATE, NC-SP2-NOFALLBACK, NC-PROTECT and NC-TWO-DECIDERS. They also carry FC-LOAD and FC-SCALE × deploy (README:970-973, :1031).
  - NC-QUEUE encodes Neon's starvation lesson (A5:76, :600).
  - OS-20 removes `suspend_scale_in` only after FC-SCALE evidence.
- **Scenario:** the queues are deleted together with their controls. The wake-storm and failover-storm case (OPS Q5) is then never shown to pass on node admission alone, and OS-20 can never be closed.
- **Fix:**
  - Re-state each control against `activate`:
    - NC-WAKE-UNADMITTED: a wake bypasses node admission;
    - NC-ACTIVATE-UNADDRESSED-DIRECT: the race in C-MIGRATION-3;
    - NC-FAILOVER-STARVED: wakes consume the share that node admission reserves for failover.
  - Gate the deletion of the cell-wide wake limit on FC-LOAD passing with it removed.
  - Keep `moves` and `due` as reconciler classes, each with its own budget (VER §10 item 2).

### C-MIGRATION-12. Putting one reconciler engine across both repositories couples their release trains

- **Proposal:** VER (§10 item 1: engine in LK, RTDB adds policies); MIN (T10: pool manager in an RTDB-side reconciler).
- **Severity:** important.
- **Evidence:**
  - Pinning rule: RTDB pins only pushed LK `main` SHAs (README H.1).
  - One owner per file: eg-pool owns LK `src/pool/**`, and eg-multi-route owns RT `placer.rs` (README H.2).
  - LK must run without RTDB.
- **Scenario:**
  - With VER's engine in LK, every change to RT placement or lifecycle policy that touches the engine waits for an LK `main` push and an RT pin bump.
  - With MIN's pool manager in RTDB, Logkeeper has no keeper automation of its own.
- **Fix:**
  - Share the **shape**, not a process: one rule (observe, pure `plan`, act from the allowed effect set) and one structural gate.
  - Each repository keeps its own small engine: LK for keepers and custody, RT for placement, deadlines and lifecycle.
  - Merge into one deployed process later only if a deployment wants it.

### C-MIGRATION-13. VER's names theorem cannot simply instantiate `one_active_incarnation`

- **Proposal:** VER (T7, §8.2 `Multi/Names.lean`).
- **Severity:** minor.
- **Evidence:** `History` in `Multi/Activation.lean:75-79` is the log-shaped `changeStep` with `.sealed head` and epochs, and the theorem uses `change_linearizes`. A per-key compare-and-set register is a different transition system. The induction itself is trivial. The work is the register model, together with `End` from L1.
- **Fix:**
  - Write `Names.lean` with its own register trace (three transitions, one invariant) and cite A-table.
  - Retire `Activation.lean` whole with the activation streams (G-SP3), not "partly reused".
  - Budget it as new work in r-w6-tenure's or eg-multi-route's set. `Activation.lean` is excluded from eg-multi-agent (README H.2).

### C-MIGRATION-14. VER's generic reconciler theorem costs more than "one theorem"

- **Proposal:** VER (L5, `System/Reconcile.lean`).
- **Severity:** minor.
- **Evidence:**
  - "Any invariant preserved by arbitrary callers of P1, P2, P4 is preserved by a reconciler" needs a system model that quantifies over arbitrary callers of all three.
  - LK's S0 quantifies over arbitrary *claimers* only (README:504).
  - RT `System/Multi` exists, but it is not stated over arbitrary P2 and P4 callers.
- **Fix:**
  - Enforce L5 first as VER's own rule R4, a `git grep` gate on loop modules. That is cheap and catches the real regression.
  - Add one Lean lemma per effect class only where a theorem actually cites the reconciler: T6's liveness, and the drop completion in T7.

### C-MIGRATION-15. No proposal says how deployed cells reach the new design

- **Proposal:** all three.
- **Severity:** important.
- **Evidence:**
  - Preview cells run router and binder tasks and directory tables with `DeploymentRecord`s (README §G, `:803-809`; OS-12b's `rtdb_activation` journal).
  - The plan's own switch steps (W1-6, W3-8, W8-14) are pinned one-step cutovers.
- **Scenario:** names live in `DeploymentRecord`s. W9-3's registry starts empty, and every existing database is `NotFound` by name.
- **Fix:** state one of these, per cell, as an owner step:
  - (a) preview cells are rebuilt at the EG switch, with no data carried over; or
  - (b) a one-time import writes `name# → Live(inc)` from each `DeploymentRecord` before W9-3's gate, and the `directory` legacy tables are deleted after OS-22.

  Whichever is chosen, the simulator must replay it once (FC-REGISTRY with a pre-filled table).

### C-MIGRATION-16. OPS's self-drain must fit the landed stop timeout

- **Proposal:** OPS (§4.5); MIN (§4.4, T9).
- **Severity:** minor.
- **Evidence:**
  - `stopTimeout = 90` is set at Bijection `hosting_rtdb_runtime.tf:419` (README:807). ECS caps it at 120 s.
  - OS-20 lifts `suspend_scale_in` only after FC-SCALE evidence.
- **Fix:**
  - Each drained holding appends `Release{to: rank successor}`: one append, and the successor makes an unguarded claim (C-MIGRATION-3).
  - Gate the deletion of task protection on FC-SCALE × deploy, with the drain measured against 90 s at the largest configured holdings per node.

### C-MIGRATION-17. OPS's zone-out per-zone cap re-opens the placement proofs

- **Proposal:** OPS (§6.3: "a per-zone cap of 2 is allowed while a zone is out").
- **Severity:** minor.
- **Evidence:** W7-1b restates `place`, `spare` and `replacement` over `n` with a per-zone cap, under Verus `stream_repair` NR1-NR10 (README:1001). A cap that depends on time and zone health is a new input to a verified function.
- **Fix:** if it is adopted, fold it into W7-1b now, as a `cap(zone_healthy)` parameter with its own control. Otherwise keep the holder-local `ack_after_archive` half of the rule, which needs no placement change.

---

## 3. Migration estimate per proposal

### 3.1 Landed code and proofs

| Landed asset | MIN | OPS | VER |
| --- | --- | --- | --- |
| LK keeper guard, kernel, contract Lean | Reused. The contract `View` widens for the tenure key (C-1). Q3 would rewrite the guard | Reused. Dormant tail adds a terminal to the planned `Virtual` (C-5) | Reused |
| LK custodian and repair driver | Reused as the `custody` policy | **Thrown away** (C-5) | Reused as a policy |
| LK `placement.rs` | Reused | Reused. Now also called by RT wakers for the slot genesis, which is a new cross-repo call | Reused |
| RT tenure policy (Verus and Lean) | Rewritten around `Yield` (C-3) | Reused (Q1 is already landed) | Reused with input reinterpretation (C-4) |
| RT `Release` and `Claim` records | Duplicated by `Yield` | Reused | Reused |
| RT `affinity::rank` | Reused, central | Reused | Reused |
| RT `directory` (DynamoDB) | **Thrown away** (C-2) | Reused as the one table, with the route epoch changed (C-6) | Reused as the one table |
| RT `crypt` key service | Rewritten as a library over KMS and a dedicated prefix | Rewritten as data-bucket objects (C-7) | Reused |
| RT `multi` binary modes | Reused | Reused | Reused |
| RT `gateway`, `session`, `member_roster`, `member_probe`, `control::retry_activation` | Deleted (already planned) | Deleted (already planned) | Deleted (already planned) |
| RT `Multi/Activation.lean` | Deleted | Deleted | Claimed as partly reused; really rewritten (C-13) |
| RT `Reclaim/*`, `Erase/*`, `Core/Fold`, `Recovery/*` | Reused | Reused | Reused |

### 3.2 Planned steps (README §H)

| Step | MIN | OPS | VER |
| --- | --- | --- | --- |
| W1, W2 readiness | Unchanged | Unchanged | Unchanged |
| W5-1 route hints | Deleted (no table) | Restated: the holder writes the hint | Kept |
| W5-2 placement crate and queues | Shrinks to `route_step` plus `rank` | Shrinks to `route_step` plus `rank` | Shrinks to one queue with per-class budgets |
| W5-4 claim at a candidate | Becomes `activate` | Becomes `activate` | Kept, plus the fallback |
| W5-5 placer, drains | Deleted | Shrinks to `moves`, deadlines, lifecycle | Becomes a reconciler policy |
| W6-6 custodian over `StartExtend` | Kept | **Conflicts** (C-5) | Kept |
| W6-1 to W6-3 chain | Unchanged | Changed (dormant terminal) | Unchanged |
| W7-4 pool manager | Moves to RT (C-12) | Becomes a reconciler policy | Moves into the LK engine (C-12) |
| W8-4, W8-5 issuer | Deleted (CA) | Deleted (CA) | Deleted (CA); keep the port (C-9) |
| W8-9 STS sessions | Deleted (task roles) | Kept | Kept |
| W8-10 key service | Rewritten | Rewritten | Kept |
| W8-14 tenure key | Kept, **plus steward** (C-8) | Kept; steward missing | Kept; steward missing |
| W9-1 placer queues, task protection | Deleted | Deleted | Shrinks |
| W9-3 name registry | Rewritten on S3 | Kept (one table) | Kept, plus `Names.lean` |
| W10, W12 | Deferred | Deferred (W9-2 becomes the dormant tail) | Deferred |

**Net migration cost, from lowest to highest: VER, then OPS, then MIN.** VER throws away no landed code. OPS throws away the custodian and reopens the segment kernel. MIN throws away the directory and reverses the W5/W8 order.

---

## 4. A safe order to the unified design

The order follows README H.1 R1. Only the content of each step changes.

| Order | Step | Blocked on | Why safe |
| --- | --- | --- | --- |
| 0 | **Decisions before the affected lanes launch:** CA choice and MIN Q2 (before W8-4); the steward role in W8-14 (C-8); the route epoch is the writer epoch and the holder writes the route (before W5-1); dormant tail yes or deferred (before W6-1); router stays a mode (before W5-3); cutover choice (C-15) | Owner | No lane has started these steps |
| 1 | EG-W1, EG-W2 readiness, LK S, LK R | As planned | No proposal touches them |
| 2 | W5-1 one table: routes (holder writes, epoch-conditioned), members, deadlines; names reserved for W9-3 | W5-0c | Reuses `directory` DynamoDB code |
| 3 | W5-2 `route_step` plus `rank`. W5-4 `activate`: guarded by default, unguarded only after an addressed `Release`; `preferred := Activate received` (C-3, C-4) | W5-1, W1-8 | Landed `choose` unchanged; the keepers decide |
| 4 | W5-5 reduced to reconciler classes `moves`, `due`, `lifecycle`, each with its own budget; controls restated (C-11) | W5-4 | Acts only through `Release` requests, `Activate` and the table |
| 5 | EG-W6 as planned, with the custodian at W6-6, then W6-9 | LK R | J24 order preserved |
| 6 | EG-W7: pool manager in LK; the custodian as its policy; `ack_after_archive` | W6-6 | LK runs alone |
| 7 | EG-W8: identity port plus CA adapter (W8-4, W8-5 shrunk); W8-6; **W8-14 with steward**; W8-15 | W6-3 | One pinned switch, as planned |
| 8 | EG-W9: admission; park = flush, two `Announce`s, `Release`; wake = guarded `activate`; names on the one table, with `Names.lean`. Task protection removed after FC-SCALE (C-16) | W8-6, W5-5 | No placer on the wake path, which deletes the stated limit at `SPEC:466` |
| 9 | Optional: location computed from the tenure key (MIN C4), replacing hint writes if measurements support it | W8-14 | Hints are inert, so either source is safe |
| — | Deferred: W10 loglet, or the dormant tail in its slot; W12 many cells | — | — |

---

## 5. Best ideas to keep

**From MIN:**
- The **steward role** for custody claims under OD-SP1. It closes a gap that SPEC §10.3 and the other two proposals leave open (C-8).
- **Key as its own primitive** on a dedicated unversioned prefix: the correct answer to EA17 under OD-ST9 (C-7).
- **Wake, failover, drain and move share one path**, `Activate` to `rank` order, with the keepers deciding.
- **Pool task roles** in place of STS, if MIN Q2 allows them.
- A reconciler with **one queue and a token bucket per policy**.
- Location computed from the log, but as a later optional step (§4, order 9).

**From OPS:**
- **R4:** the request path uses only P1, P2, P3, P6 and cached P4 reads. It is the best single statement of EG2.
- **The holder writes its own route hint**, conditional on its epoch. It is the migration-friendly location source (C-1, C-6).
- **The standby is derived by rendezvous**, not stored. It deletes the `standby` queue and NC-STANDBY-CONCENTRATE's writer.
- **Self-drain on `SIGTERM`.**
- The **holder-local degraded acknowledgement** for zone plus one.
- The failure-catalogue rejection test, §6.1.

**From VER:**
- **P2's law as write-once only**, with the grant rule as composition T4.
- **P4's law as compare-and-set only**, with "hints are inert" (T2) and names (T7) as theorems.
- **Composition rules as `git grep` gates.**
- The **J-row ledger.**
- The **proof-surface reuse and retire table.**
- **Wake falls back to rendezvous when placement is down**, which deletes `SPEC:466` with the least plan disruption.
- **Keep the router as a binary mode.**

**Shared by all three and free to take:**
- Defer the loglet and many cells, which deletes W10, W12, OS-24 and OS-27 from the near plan.
- Buy the CA, keeping the port (C-9).
- One binary with modes, which is already landed.
