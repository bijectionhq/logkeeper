> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

# Boundary 4: liveness and failover from the log, the directory as a hint, stateless readers (converged)

2026-12-02. This file converges three independent drafts:
- **[M]** `drafts/4-liveness-routing-and-reads-minimal.md`;
- **[O]** `drafts/4-liveness-routing-and-reads-operator.md`;
- **[P]** `drafts/4-liveness-routing-and-reads-proof.md`.

It covers the NOTE's D4, D7 and D8; inventory items 1–6, 9–12 (routing facets), 22–24, 33 and 41; serverless path items 9–17; Endgame component 4; and the failure-detection and routing half of component 5 (NOTE:393-406).

**Method.** Every claim the drafts dispute was re-checked through `git show`, `git grep` and `git ls-tree` at `origin/main` after `fetch`. Nothing was built, run or modified. This is the only file written.

| Repo | Pin read | Abbreviations |
| --- | --- | --- |
| Logkeeper | `05ed991d13` (`git diff --stat aaf74a11a1` is empty on every cited path) | **NOTE** `docs/design-issues-2026-12-02.md`; **LKR** `verification/kernel/README.md`; **LKD** `verification/kernel/DECISIONS.md`; **LKK** `src/stream/keeper/kernel.rs`; **LKC** `contract/src/next/{mod,reference}.rs` |
| RTDB | `3f05c3c140` (`git diff --stat 94562d64e2` is empty on `verification/kernel/**` and every cited crate path) | **RTR** `verification/kernel/README.md`; **RTD** `…/DECISIONS.md`; **RTF** `…/5-fencing.md`; **RTL** `…/1-logfold.md`; **RTK** `…/2-reclamation.md`; **RTE** `…/6-erasure.md`; **RTT** `…/3-temporal.md`. Rust paths are under `rust/crates/`; **M/** = `multi/src/`, **DIR/** = `directory/src/`, **TEN/** = `tenure/src/` |
| Bijection | `faed3d61ae` (`git diff --stat 768556f49c` is empty on `verification/kernel/design-3`) | **BJR** `verification/kernel/design-3/README.md` |
| Local | — | **EGL** `endgame-design/00-guarantees.md`; **B1** `endgame-design/1-readiness-and-simulation.md` (fault classes FC-*, oracles O-*, controls NC-*, gate G-SIM) |

Citation form: `DOC:line`, or `path:line` at the pins above.

---

## 0. Result in brief

### 0.1 Results

1. **No new safety mechanism is needed for failover or routing.** The keeper quiet guard already decides takeover atomically with the Writer promise (LKD:65-70; landed as `guard_admits`, LKK:367-379). RT S0 already proves every safety law for an arbitrary placement policy (RTF:418). Guarded grants of one stream are already `q_W` apart at the keepers (RTF:463 L4). Most of this boundary is therefore **deletion** of shell mechanisms that contradict those laws, plus liveness policy that S0 makes irrelevant to safety.
2. **There is no lease in the log, so failover is demand-driven and claim-first.** RT deleted `Record::Lease` (RTF:368 W1). Nothing expires, so nothing needs an "index of expired leases" (NOTE:406). A failover is a wake:
   - a gateway that cannot serve a request for `d` asks a deterministic candidate node to activate `d`;
   - the candidate runs `plan`, which makes a guarded claim, and **the keepers decide**;
   - only after the candidate reaches `Writable` does it publish the route ("act, then record").
   
   A false suspicion of a live, active holder is refused by the keepers and changes nothing a tenant or a route sees. Failover keeps working while every control service is down. The reconciler keeps planned work only (§2.5).
3. **Gateways keep a bounded, lazy route cache that the data plane's replies invalidate.** No change feed, no full map, no scan (OD-LR2, which amends EGL EG4.2 and NOTE D8.1).
4. **Fresh reads on any node use `head_lin`, not `head(Acknowledged)`.** This corrects EGL EG8.3 to RT's settled G5 (RTR:125): `fresh_read_covers` is proved only for a linearizable head (RT `verification/rtdb/RTDB/Read/Fresh.lean:15-25`; RTL:246 K11 `fresh cut iff linearizable ∧ cut = head`), and an `Acknowledged` view "is not monotone across observers" (RTL:148 DEC-LF-19).
5. **One new safety primitive: `read_cut`**, the single pure decision of which cut a read answers at, from its basis, the locally applied cut and a head observation (§2.7). Today that choice is spread over `db/src/multi/read_fence.rs:20-52`, the `FreshViewCoalescer` and Bijection's PA-2 read. It calls RT `readiness` for every `fresh` and `regressed` verdict, so it adds no second regression rule.
6. **Three Lean theorems over existing `plan` and `session::step`** (LR1–LR3) pin EG2 in the settled kernel, and one Lean corollary of L1 (FO1) states EG3.3 structurally.

### 0.2 Findings beyond the NOTE (each verified at the pins)

| # | Finding | Consequence |
| --- | --- | --- |
| F1 | EGL EG8.3 says a non-holder's fresh cut comes from `head(Acknowledged)` (EGL:210). RT G5 says fresh reads go "through `head_lin`" in both modes (RTR:125), and X31 makes `fresh_read_covers` cover any role (RTR:74, RTR:524). | Fresh reads use a ballot-less `head(Linearizable)` on non-holders (§2.7). EGL EG8.3 is corrected, not reopened. |
| F2 | LK G13 promises `head(Linearizable)` completion only to "the newest Writer holder"; `head(Acknowledged)` "works after writer loss" (LKR:136). A ballot-less linearizable `Observe` is publication-waiting (LKR:314). | Fresh reads on a database whose holder has died wait, and then refuse `CausalReadPending`, until a takeover. Exact and token reads at or below `applied` continue. A stalled fresh read is a failover trigger (§2.4). Question Q-LK1 to w6-machines-rust. |
| F3 | The Logkeeper keeper kernel refuses a guarded Writer seal with `KReply::Busy`, and only Custody gets `Active` (LKK:518-521). The Phase 2 `JournalError` has no `Active` (LKC `mod.rs:79-104`), and the reference returns `Unavailable` for an activity refusal (LKC `reference.rs:188-191`). RTDB's port has `ClaimRefusal::Active` (TEN/port.rs:18-23), whose session arm returns to `Follower` (TEN/session.rs:480-482), but the `Unavailable` arm withdraws `Unknown` (TEN/session.rs:488). The joint U3 text says "refused as `Busy`/`Fenced`" (LKD:68-69). | Safety is unaffected (S0). Operators and gateways cannot tell a false suspicion from journal trouble. OD-LR4. |
| F4 | The gateway returns **definite** refusals derived from a directory record: `unknown-deployment`, `install-identity`, `deleted` (`M/gateway.rs:425-433`). | A stale record yields a definite refusal, against EGL EG1.3 and Bijection B39.2 (BJR:103). Only a node, reading the activation control stream, may refuse a name definitively (§2.3). |
| F5 | Gateways send a `Touch` RPC per connection every `touch_interval` (10 s default; `M/gateway.rs:67,78,362-365`; `M/control.rs:75`). The writer watch runs a periodic `next_deadline` check per held database (`M/agent.rs:643-683`). Warm replicas refresh every 250 ms (`M/agent/warm.rs:17`). | Three periodic actions keyed by a database, against RTF:455 D5. Deleted (§2.9). |
| F6 | Read fences require the node to be the writer: `confirm_application` reads the directory, then refuses unless `is_writer` (`M/agent.rs:714-720`). | Stateless readers need both lines removed (§2.7). |
| F7 | RT already names the Bijection handoff theorems: `handoff_fresh`, `handoff_fences`, `handoff_exact`, `handoff_incarnation`, `retry_scope` and `handoff_progress` are in RT `verification/rtdb/RTDB/Writer/Handoff.lean` (commits `f203c3ffdf`, `c83a843a29`, 2026-12-02). BJR:73 still marks B38 `proved-modulo-upstream`. | EGL RD7 is met on the RT side. What remains is the shell mapping of the verb onto `plan` (§2.6) and Bijection's status update (request to a-link). |
| F8 | Each process that reads a database publishes one `Session` root in that database's single CAS ledger object (RTK:103 DEC-R2, RTK:104 DEC-R3, RTK:212-227). | Ledger contention grows with the number of reader processes per database. Read routing bounds that number by configuration (§2.7). |
| F9 | `rtdb-tenure` holds the prober rule `member_reachable` (TEN/policy_rules.rs:80-82; Lean `Writer/Policy.lean:34`). | It is not tenure. Deleted from the tenure kernel (§2.9). |
| F10 | The ERASE collector runs inside the writer tenure (RTE:252), and ER-L5 needs `WF(eraser, collector, writers)` (RTE:339). A parked database, or one whose holder died with no client demand, has no writer. | Obligations without demand need a trigger: the deadline index (§2.5.3). |
| F11 | Create-only puts already resolve `AlreadyExists` by comparing bytes (`storage/src/remote.rs:1085-1088`; the `put` contract at `storage/src/object_store.rs:606`). The ledger's conditional replace maps `Precondition` to "not applied" (`storage/src/reclaim/ledger/remote.rs:76-80`). The cell store disables client retries (`s3/src/lib.rs:262-263`). | Retries can be enabled by operation class with no new kernel, provided conditional replaces are never client-retried (§2.8). |

### 0.3 Convergence record

**Agreements adopted unchanged (all three drafts).**

| Topic | Adopted position | Ground |
| --- | --- | --- |
| No lease in the log; ordinary appends are the renewals | Liveness is keeper activity: admitted entries, granted promises, identity-bound `Observe{b}` | LKR:81 X24; LKR:67 X16; RTF:368 W1 |
| Node survival | A node leaves a holding only on `Fenced`, its own `Release`, `End` or `Regressed`; every control-plane error goes to `after_unavailable` | RTF:303-313 rules 5, 7–10; EGL EG2 |
| Deletions | Member lease and heartbeat, `lost` stop-all, release on transient error, directory reads on the writer and read paths, prober and reaper, `retry_activation`'s fixed loop, the `--rebalance` and `--protected-placement` gates | `M/lease.rs:16-18,146-170`; `M/agent.rs:636-683,1575-1596`; `M/admin.rs:587-700`; `M/control.rs:31-43`; `M/main.rs:424-433` |
| Damping | Keepers enforce the minimum interval (L4); gateway and reconciler backoff is policy, tested only | EGL C6; RTF:463 |
| No leader election | Reconciler replicas shard by rendezvous; overlap is safe (S0) | RTF:418 |
| Readers | Any node serves any database at a basis from root files plus committed slices; warm replicas become caches | EGL EG8; RTR:207 |
| No new token | RT's `(d, c, …)` and Bijection's sealed `(RtIncarnation, Pos)`; no epoch | BJR:43 XC1; RTR:209 |
| DynamoDB default; JSON directory for development only; no `failed` latch | — | `DIR/lib.rs:684-776`; EGL OD-EG5 |
| Object-store retries inside the I/O lane; lane sizes as configuration; replay reservation kept | — | `storage/src/io_lane.rs:8-18,77-80` |
| No TLA+ for this boundary | Gateway and reconciler interleavings carry no safety property: S0 quantifies over arbitrary claimers | RTF:418, 606 |

**Disagreements decided.**

| # | Question | [M] | [O] | [P] | Decision and reason |
| --- | --- | --- | --- | --- | --- |
| C1 | What starts an unplanned failover, and who drives it | Demand: gateway → reconciler replica that owns `d` → `Claim` RPC to a target; route written after | Demand: gateway → candidate node directly; candidate publishes after `Writable` | Reconciler from suspicion, probe and orchestrator events; marks nodes `Gone`; lists their databases by index; rewrites `preferred`, then notifies | **[O]'s driver, with [M]'s candidate preference and act-then-record (OD-LR1).** A gateway that cannot serve `d` activates a deterministic candidate. The keepers arbitrate. The new holder publishes the route. Reasons: (1) a false suspicion of a live holder is refused (`Active`, L2) and is invisible to tenants and to routes, whereas [P]'s route-first move turns it into a needless handoff of a live holder (its own FO2); (2) failover needs no control service, so [P]'s honest limit F7 ("failover needs a writable route store") disappears; (3) nothing marks nodes dead on the failover path, which closes item 4 by construction; (4) [M]'s extra reconciler hop adds a dependency and a round trip for no safety gain, since the keeper guard is the lock and the node is the single-flight point. |
| C2 | How gateways know routes | Lazy per-database cache, reply-invalidated, no feed | Same | Full per-cell map from a change feed with merge laws RM1–RM4 | **Lazy bounded cache (OD-LR2).** No guarantee needs a gateway to learn of a move before its next request for that database. The cache's memory is configuration, not a function of the region's or cell's database count. It needs no feed, no resync, no merge laws and no fan-out tier. [P]'s point that a full map keeps every database served through a store outage holds only for a gateway that has not restarted, and a restarted gateway needs a store read in both designs. RM1–RM4 become moot. |
| C3 | Route key | Org-qualified name | `database_id` | `db_id` | **The org-qualified name, with an incarnation hint (OD-LR3).** The gateway has only the name (`M/gateway.rs:425` reads `deployment_by_name`). A `database_id` key needs a second name → id mapping, which is either the binding (forbidden by EGL EG4.4) or another hint store. A name-keyed item that caches the incarnation as a hint is the least state, and the node verifies the binding (B40). |
| C4 | Who writes the route item | Reconciler | New holder after `Writable` | Reconciler | **The new holder, after `Writable` (OD-LR3).** Only the holder knows its claim succeeded. Act-then-record is then structural, and recording works with every reconciler down. |
| C5 | Fresh-read head on non-holders | `head(Acknowledged)` (per EGL) | `head(Acknowledged)` | Ballot-less `head(Linearizable)` | **`head_lin`, as RT G5 settled it (F1).** Not an owner decision: EGL EG8.3's wording is corrected to the settled RT text. With a linearizable head, any token minted by an earlier completed read is at or below a later fresh cut, so B36's `Pending` arises only for explicit exact-cut walks. The cost is F2. |
| C6 | Read-cut kernel | None (LR4 corollary) | None | `read_cut` with Lean, Verus and link | **[P]'s function, collapsed onto `readiness`.** EG8.2 and EG8.3 are safety, and today three shells choose the cut. `read_cut` returns `Regressed` only when `readiness` does, so it is not a second rule. [M]'s LR4 becomes the composition theorem `reader_fresh_covers`. |
| C7 | Reconciler kernel | Tested only | Tested only | Lean RE1–RE10, Verus, link | **Tested only.** EGL §7 settled "Reconciler: backoff, jitter, rate limits, suspicion sources — liveness; safety is the guard (S0)". Under C1 it is also off the failover path, so the premise [P] wanted it to discharge (L1's "continuously preferred") is discharged by the candidate's activation window instead (FO1's hypotheses). |
| C8 | Object-store kernel | `resolve_put` (Lean, Verus) | `resolve_cas` (Lean, Verus) | `resolve_put` (Verus) | **None.** Create-only already resolves `AlreadyExists` by byte comparison (F11), and edge digests are verified on read (RTK:105 DEC-R4). A conditional replace is never client-retried. An ambiguous outcome is `Unknown`: the shell re-reads the ledger, and the existing ledger kernel decides from the version it read (RTK:330 RL-13(a)). That makes `resolve_cas` a re-read, not a decision. Evidence: a gate and two controls. |
| C9 | Guarded-refusal signal | — | `JournalError::Active` | — | **Adopt as OD-LR4.** Verified (F3), including the keeper's own `Busy` reply, which [O] did not see. |
| C10 | Bijection `handoff` | — | Receiver claims with `Guard::None` | Holder releases to itself and re-claims; non-holder uses the guard | **[P], fitted to `plan`'s actual output.** `plan` emits only `Release{to: None}` (TEN/policy.rs:47; Lean `Writer/Policy.lean:28`), so the handoff shell feeds `plan` a displaced observation, then a preferred one (§2.6). [O]'s unguarded claim on a non-holder is rejected: `plan` cannot produce it (RTF:452 D2), and it would bypass L4. |
| C11 | Member records | Node table, `Eligible \| Draining`, rows deleted | `Serving \| Draining \| Gone`, query by cell | `Gone` from two evidence kinds under a mark budget; EventBridge task events | **[O]'s table and states; [P]'s mark budget as tested policy; no EventBridge.** Under C1 a node-stop signal would only save the first request's connect timeout, at the cost of an infrastructure dependency on the failure path. |
| C12 | Gateway behaviour during a move | No body buffering | Buffer planned moves | — | **No body buffering.** A connection waits for its activation within the existing startup deadline (`M/gateway.rs:282-285`). This follows Bijection's reasoning for D113(b) (BJR:620: per-request memory and an amplification surface to save one client retry). |
| C13 | Obligations with no demand | `wake_by` on the route item | — | — | **Adopt, in a separate deadline table.** The route table is modelled as EA2 (it may lose writes); a deadline that drives ERASE timeliness needs a durability assumption of its own (EA-L2). One table per assumption keeps each model exact (B1 SA2). |
| C14 | Reader principal at keepers | Request to EG-W8 | — | Node role named in the genesis `readers` | **[P], as OD-LR5.** |
| C15 | `directory/**` ownership | r-w9 by request | Transfer | Transfer | **Transfer to EG-W5 (OD-LR6).** |

---

## 1. Guarantees, assumptions, interfaces

### 1.1 Guarantees delivered (EGL ids)

| EG | Part delivered here | Form | How |
| --- | --- | --- | --- |
| **EG1.3** | Every placement record is a hint: route items, gateway caches, activation requests, reconciler intents, member rows, `NotHolder` successors, deadline items. A wrong one only delays, refuses retryably or ends `unknown` | S | Each reaches the kernel only as `Observation.preferred` (RTF:318-339); S0. Gateway refusals are retryable (G-L3) |
| **EG2** (all) | No node stops, releases or refuses a holding because a control service is unreachable or reports it dead. **Extended:** failover itself needs no control service | S, L | Deletions D-1 to D-8 (§2.9); LR1–LR3 |
| **EG3** (all) | Only keepers decide quiet; guarded takeovers are `q_W` apart; failover time does not depend on data size | S, L | Consumed: LKD:65; RTF:463 L4. New: claim-first activation (§2.4); FO1 |
| **EG4** (all, as amended by OD-LR2) | Routing is a hint, off the request path; per-database invalidation; serving survives a route-store outage; the store never holds the binding | St, L, S | §2.3; gates G-L2, G-L3, G-L5 |
| **EG8** (all, with F1's correction) | Any node answers exactly at a basis; a token is a floor; a fresh read covers every prior acknowledgement; read capacity grows with nodes | S, T, L | `read_cut` (§2.7); CU1–CU7; Λ consumed |
| **EG14.5**, **EG18.3** (timeliness) | Wakes are admitted per node; obligations without demand get a holder | L | Activation admission (EG19); deadline index (§2.5.3) |
| **EG19.2** (object store) | `SlowDown` and 5xx are retried inside the lane; replay is never starved | L | §2.8 |
| **EG22** | No new clock decides safety | meta | §1.2 timing table |

### 1.2 Assumptions

Settled assumptions are used by id: LK A-crash, A-identity, A-loss(f), A-mono, A-sync(Δ, ρ) (LKR:99-111); RT A-node, A-log, A-obj, A-rate (RTR); EGL EA2 A-hint and EA6 A-create-only (EGL:100, 104). New:

| Id | Statement | Used by |
| --- | --- | --- |
| **EA-L1 A-reach** | A failure to reach a node is evidence about that path only: it may be wrong, asymmetric or transient. It is an EA2 hint and reaches no safety law. | §2.4; FO1's premise |
| **EA-L2 A-deadline** | The deadline table (OS-L3) is linearizable per key and loses no acknowledged write (the strength A-obj gives object storage). | ER-L5 and EG18.3 timeliness only. If violated, ER reports `Overdue{blocker}` (RTE:339) and no safety law is weakened |
| **EA-L3 A-sched** | The scheduler never stops or replaces a node or gateway task because a probe failed. | EG2.1 (owner step OS-L5) |
| **SO-L1 A-demand** (shell obligation) | Every obligation that needs a writer tenure either arrives as a request on the route path, or registers a deadline item before the record that arms it is appended. Known instances: the ERASE collector (RTE:252, ER-L5 RTE:339) and disposal after `End` (RTE:123 DEC-E12). r-w7-erase names the complete list. | EG14, EG18.3 |

**Timing, stated once (EG22).**

| Mechanism | Clock | Decides |
| --- | --- | --- |
| Keeper quiet guard (consumed) | Keeper-local monotonic (A-mono) | Whether a guarded Writer promise is granted. The guard only refuses (LKR:467 KK13) |
| Serving lease Λ (consumed) | Reader-local, A-rate(ρ) | Touching reads after `δ_e`; by-name admission (RTR:51 X8) |
| Activation window, exclusion window, gateway backoff, reconciler rates | Process-local monotonic | Liveness only |
| Deadline `due` | Wall clock across hosts | When a wake is scheduled. It decides nothing. G12 timeliness already assumes A-clock(ε) (EGL:450) |
| Member row expiry (`expire_at`) | Wall clock | When a `Gone` hint row is deleted. Decides nothing |
| Object-store retry deadline | Node-local monotonic | Liveness only |

### 1.3 Interfaces to the settled kernels (consumed unchanged unless a request or OD is named)

| Kernel | What this boundary uses | Change |
| --- | --- | --- |
| LK guard, joint U3 (LKD:65-76; LKK:367-379, 507-521) | `seal(stream, e, Guard::Quiet{q_W})` | OD-LR4: the refusal surfaces as `Active` |
| LK activity (LKR:81 X24, LKR:67 X16) | A ballot-less `Observe` or `read` is never activity, so readers cannot delay a takeover | None |
| LK observation (LKR:128 G5, LKR:314) | Ballot-less `head(Linearizable)` for fresh reads; committed `read` from one member with fallback | Request R-LK1 to w9-rtdb-adapter: expose both to non-holder client principals (`journal-logkeeper/src/lib.rs` exposes neither today). Q-LK1 (F2) |
| LK per-stream readers (EGL EG16.3, OD-EG4) | A reader node is admitted to `Observe` and `read` | OD-LR5 |
| RT `policy::plan` (RTF:315-339; TEN/policy.rs:24-50) | `preferred` comes from an activation (`Some(true)`), a reconciler `Unprefer` (`Some(false)`), or nothing (`None`) | Laws LR1, LR2 |
| RT `session::step`, `after_unavailable` (RTF:272-313) | Holder decisions only from `step` effects | Law LR3 |
| RT `readiness` (RTL:246 K11), `fresh_read_covers` (Fresh.lean:15-25) | `read_cut` calls `readiness` | `read_cut` is added beside it (§2.7) |
| RT `lease::{valid, renew_plan}` (RTR:294) | Every serving process, readers included | None |
| RT activation (RTF:342-360) | The node checks the name binding and `active` | None |
| RT L1–L5 (RTF:460-464) | FO1 instantiates L1 | FO1 (§3.3) |
| RT `Writer/Handoff.lean` | `start`, `reply`, `handoff_*` | None (§2.6) |
| RT `RootTable` (RTK:212-227) | Reader processes publish `Session` roots | None (F8 bounded by read routing) |
| BJ B36, B38–B40, K9, K10, PA-1–PA-6 (BJR:43-46, 100-104) | Placement-oblivious safety | None (§1.4) |

### 1.4 R5: B38, B39, B40, D108 and K10 with placement records as hints

- **B38.1 `handoff_fences`** is RT S2 over LK G2 (BJR:65), and RT proves it in `Writer/Handoff.lean` (F7). The verb is a log-epoch claim (§2.6), never a route write. Claim-first failover and planned moves both end in a seal or a `Release`, so every holder change is a tenure change that S2 and S10 cover. **EGL R5 gap (4) is closed.**
- **B38.3 and K10.** K10 records reply cuts, never epochs, and `RouteEpoch` is a Bijection hint (BJR:43 XC1). An RT-internal failover touches no Bijection record. Bijection sees it as an in-flight batch ending `Unknown(Fenced)`, which a keyed retry resolves (`retry_scope`, BJR:68).
- **B39.2.** RT moves only delay a request, refuse it retryably (`Overloaded`, `HolderActive` mapped to a retryable class, `ExecutionTargetChanged`) or end it `Unknown`. F4's definite gateway refusals are moved to the node (D-10), and G-L3 keeps them out.
- **B40.** A route item's incarnation hint is checked by the node against the activation binding (lease renewal reads it, RTR:294). Bijection's edge checks `(installation, BjIncarnation)` (BJR:104). A stale route yields a refusal, never another tenant's answer.
- **D108.** All six fields are RT theorems over tenure, independent of placement (F7).
- **Gaps that remain** (EGL:686-690, unchanged by this boundary): (2) `handoff_fresh` across segments needs EG10.4's `epoch_floor`; (3) `handoff_exact`'s head is the virtual head; (5) is kept by OD-LR3's incarnation **hint** plus NC-BINDING (B1). Gap (1) is met on the RT side (F7); Bijection's status line is a request.

**Verdict: R5 holds.**

---

## 2. The design

### 2.1 Who decides what

This applies RTF:209 ("decide anywhere; enforce in two places") to each routing and liveness question.

| Question | Decides (a hint, EA2) | Enforces (safety) |
| --- | --- | --- |
| Is the holder of `d` gone? | Each keeper, from its own elapsed time, atomically with a guarded promise | The keeper refuses the promise |
| Who should try to hold `d`? | A gateway's `Activate`; a reconciler intent; a due deadline | Nothing: S0 |
| Where should a request go? | The gateway cache; the route item on a miss; a `NotHolder{successor}` reply | The node: tenure, Λ and the binding (B40) |
| Which cut does a read answer at? | — | `read_cut` over a log head (§2.7) |
| May a node keep serving `d`? | — | Its tenure (left only on `Fenced`, own `Release`, `End`, `Regressed`) and `lease::valid` |
| Is a node alive? | Nobody needs to know. A member row is a candidate list | — |

### 2.2 Node survival and registration

**A node serves a holding while** its session has not left `Writable` (RTF:304-313) and `lease::valid` holds (TEN/lease.rs:44-46). Renewal is lazy, on the next request, and reads only the ledger version, the ancestors' `armed` sets and the activation binding (RTR:294). No directory, controller, gateway or peer opinion reaches either condition. A process exits only on its own fatal error or a platform stop.

**Member rows** (table OS-L2) are hints:

```text
Member := { cell, node_id, boot: Uuid, role: Node | Reconciler, zone, pgwire_addr, control_addr,
            engine_version, state: Eligible | Draining | Gone, version: u64, expire_at: Option<WallMs> }
```

- **Start.** A node writes its row with `attribute_not_exists(node_id)`. `node_id` is fresh per process.
- **Drain.** It sets `Draining`, conditional on its own `boot`.
- **Graceful exit.** It sets `Gone` and `expire_at`, conditional on its own `boot`.
- **Reconciler marks** (§2.5.2) set `Gone` only on a probe answered by another `boot`, or on a configured probe schedule that fails at every attempt, within a cell-wide mark budget.
- **A live node wrongly marked `Gone`** keeps every holding. It re-puts its row (conditional on its `boot`) on its next admission-state change, which is an event, not a timer. Until then it is skipped as a candidate: a capacity cost, never a correctness one.
- **Nothing reads a member row to decide whether to serve.** `MemberRecord::{is_live, may_hold, may_receive_placements}` and their lease conjuncts are deleted (`DIR/lib.rs:106-116`).

### 2.3 The route store and the gateway cache

**Route item** (table OS-L1), a hint under EA2:

```text
Route := { name: DbName,                    -- partition key: org-qualified, region-unique
           incarnation_hint: Option<RtIncarnation>,
           holder_hint: Option<NodeId>,      -- the last node that reached Writable and published
           version: u64,                     -- every write conditional on it
           updated_at: WallMs }              -- informational
```

- **It holds no binding, no epoch and no lease.** The binding is the activation control stream's (RTF:205, 342-360). The incarnation is a hint the node verifies.
- **Writers.** The new holder after `Writable`: a consistent `GetItem`, then `UpdateItem` conditional on the `version` it read. A conflict makes it re-read and retry while it still holds `d`. A stale publisher stops when its tenure ends, so the newest holder's write wins. The node that observes `End` of the incarnation deletes the item, conditional on its version.
- **The deleted directory fields:** `DeploymentRecord.epoch` and `holder` as authority (RTF:379 W12), `placement_move`, `writer_handoff_pin`, `resident_idle`, `receiver_clock`. Lifecycle and disposal move to the activation control stream (RTF:342; RTE:123). Capacity moves to node admission (EG19). Checkpoint and retirement queues (`DIR/lib.rs:438-452`) belong to EG-W3 and EG-W9; where they need a holder without demand they become deadline items (SO-L1).

**Port** (replaces the routing and member subset of `Directory`, `DIR/lib.rs:397-474`):

```rust
pub trait RouteHints: Send + Sync {
    async fn route(&self, name: &DbName, consistent: bool) -> Result<Option<Route>, HintError>;   // GetItem
    async fn publish(&self, route: Route, expected: Option<u64>) -> Result<Cas, HintError>;       // conditional
    async fn retire(&self, name: &DbName, expected: u64) -> Result<Cas, HintError>;               // conditional delete
    async fn members(&self, cell: &CellId) -> Result<Vec<Member>, HintError>;                     // one partition Query
    async fn set_member(&self, member: Member, expected: Option<u64>) -> Result<Cas, HintError>;
}
pub trait Deadlines: Send + Sync {
    async fn arm(&self, d: &RtIncarnation, name: &DbName, due: WallMs) -> Result<(), HintError>;  // keeps the minimum
    async fn clear(&self, d: &RtIncarnation, due: WallMs) -> Result<(), HintError>;               // conditional on due
    async fn due(&self, shard: u16, now: WallMs, page: Option<Cursor>) -> Result<Page<Deadline>, HintError>;
}
```

DynamoDB backs both by default. A file backend is for development: it writes a temporary file and renames it, and a failed write fails that call only and leaves memory unchanged (no `failed` latch, `DIR/lib.rs:759-776`).

**Gateway cache.** `cache: DbName → (NodeId, version)`, least-recently-used, bounded by configuration. The pure step (crate `rtdb-placement`, §4.1):

```rust
pub enum Reply { Served, NotHolder { successor: Option<NodeId> }, Fenced, TargetChanged,
                 Unreachable, HolderActive, Overloaded, Stalled /* fresh read timed out on head_lin */ }
pub enum RouteStep { Connect(NodeId), ReadItem { consistent: bool }, Activate(NodeId),
                     Backoff(Duration), RefuseRetryable(RetryableCode) }
pub fn route_step(entry: Option<&CacheEntry>, item: Option<&Route>, last: Option<Reply>,
                  members: &[Member], excluded: &Exclusions, attempt: u32, policy: &RoutePolicy) -> RouteStep;
```

| State | Step |
| --- | --- |
| Hit, no reply yet | `Connect(entry.node)`. No store read |
| Miss | `ReadItem{consistent: false}`; then `Connect(holder_hint)` if present, eligible and not excluded, else `Activate(candidate)` |
| `NotHolder{successor: Some(n)}` | Install `n` and `Connect(n)`. No store read |
| `NotHolder{None}`, `Fenced`, `TargetChanged` | Drop the entry; `ReadItem{consistent: true}`. If the item's version is newer, use it; otherwise `Activate(candidate)` |
| `Unreachable` (after one jittered retry, within the connect timeout) | Add the node to the per-gateway exclusion set for the configured window; `Activate(candidate)` |
| `Stalled` | `Activate(candidate)`: a fresh read that cannot get a linearizable head suggests a dead holder (F2) |
| `HolderActive` | The keepers refused: some holder is active. Keep or re-read the route; `Backoff`; past the startup deadline, `RefuseRetryable` |
| `Overloaded` | `Activate(next candidate)` within the attempt budget, else `RefuseRetryable` |

- **Candidate** (pure, deterministic): `candidate(name, holder_hint, members, excluded)` is `holder_hint` if it is `Eligible` and not excluded, otherwise the first of `rtdb_affinity::rank(name, Eligible \ excluded)`. Today's `writer_candidates` (`M/gateway.rs:567-572`) without the lease filter. Deterministic choice makes many gateways converge on one node.
- **Single flight.** Concurrent requests for `d` on one gateway share one activation.
- **Members.** One `members(cell)` query at start, after any reply that names an unknown node, and at a configured safety-net interval. It is O(nodes), never touches the route table, and keys on the cell, not a database.
- **Refusals.** Every refusal the gateway produces is retryable: `57P03`, `08006`, or `ExecutionTargetChanged`/`MisdirectedRequest` (BJR:48 XC6). Only a node, reading the control stream, refuses a name definitively (`deleted`, unknown name, installation mismatch).
- **Waiting.** A connection waits for its activation within the existing startup deadline. Bodies are never buffered (C12).
- **Store outage.** Cached routes, `NotHolder` successors and activation keep working, because candidates come from the cached member list. Only a database with no cached route whose holder is not its candidate waits, with retryable refusals.
- `flight_gateway.rs` uses the same cache and step.

### 2.4 Failover: demand-driven, claim-first

**Trigger.** Only a request that cannot be served: `Unreachable`, `NotHolder{None}`, or `Stalled` (§2.3), plus due deadlines (§2.5.3). There is no probe, heartbeat or scan on the failover path. A database with clients notices on its next request. A database with no clients and no due obligation needs no holder.

**At the candidate node `C`, on `Activate{name}`:**
1. **Admit** against the node's activation and awake-database budgets (EG19). Refusal is `Overloaded`: typed, retryable, no effect.
2. **Bind.** Read the activation binding for `name`. A missing name, a deleted incarnation or an installation mismatch is the node's definite refusal (B40).
3. **Prefer.** Set the node-local preference for `d` to `Some(true)` for a configured activation window, renewed by each further `Activate`. Concurrent activations of `d` on `C` share one attempt.
4. **Plan.** Run `plan`. With no holding, no release and no custody it returns `Claim{Quiet{q_W}}` (RTF:337 rule 6). After a `Release` naming `C` or nobody it returns `Claim{None, expect: p}` (rule 4).
5. **Keepers arbitrate.**
   - If the old holder committed or confirmed on a keeper majority within `q_W`, the claim is refused. `C` returns to `Follower` and answers `HolderActive` (OD-LR4). Nothing else changes.
   - Otherwise the seal is granted. It walks from the segment the newest `Announce` names (EGL EG10.5). `C` installs from that `Announce` and catches up through the cover (S3).
6. **Record.** Only at `Writable`, `C` publishes the route (§2.3) and answers `Held{address}`.

**The predecessor.** If it was alive and idle, its next append is `Fenced`, which becomes a definite `rtdb/writer-fenced` (RTF:752-754), and it demotes (rule 5). It answers later requests `NotHolder{None}`.

**Why claim-first.** If the route were written first (EGL EG3.4 as converged; [P]), a false suspicion would send clients to a node that cannot obtain the seal until the live holder goes quiet. Claim-first applies VTOrc's "lock, re-read, then act" (NOTE:628) with the guarded seal as the lock. The route item only ever names a node whose claim succeeded.

**Damping, layer by layer.**

| Layer | Rule | Kind |
| --- | --- | --- |
| Keepers | Guarded grants of one stream at least `q_W` apart (RTF:463 L4) | Kernel |
| Gateway | Single flight; exponential backoff with full jitter, capped by configuration; deterministic candidates | Policy (tests, D12) |
| Node | Activation admission; awake-database limits (EG19) | Policy |
| Reconciler | Cell-wide rates on planned moves and marks | Policy |

**Mass failure (zone loss).** Each gateway activates only databases with demand, in demand order. Each node admits what its budget allows. Keepers bound seal rounds by their fair queues (EG19). Nothing marks many nodes dead at once, because nothing on this path marks nodes dead (item 4). Restore times are reported as a measured distribution (R2).

**Object-segment backends.** The guard exists only on the keeper backend. On an object-storage segment (OD-EG7), a takeover is a conditional claim and L2 is not a theorem (EGL:440). There a false suspicion costs the live holder a `writer-fenced` on its next batch: safe by S0, visible to the tenant. This is an interface limit of EG21, stated, not hidden.

### 2.5 The reconciler: planned work, marks and due wakes

Replicas are stateless. Each registers a member row with `role = Reconciler`. A replica acts on `d` (or on a deadline shard, or a member) only when it ranks first by `rtdb_affinity::rank` over the `Reconciler` rows. Overlap after membership churn is safe (S0): conditional writes lose, and a duplicated planned move is refused or fenced at the keepers. Each replica rate-limits its own actions, so the cell-wide rate is at most the configured replica count times the configured rate.

#### 2.5.1 Planned moves

Inputs are authenticated intents (EG17): `Drain{node}`, `Pin{name, node}`, `Rebalance{…}`, `Retire{name}`, and the node's own `Shed{names}` when it is above its admission high-water mark. They replace the unauthenticated verbs (`M/main.rs:29-51,116-133`); `seal-unused-writer` is subsumed by the guard (EGL:590).

Moving `d` from `N` to `C`:
1. Read the route item to find `N`.
2. Send `Unprefer{d, successor: C}` to `N`. `N`'s `plan` sees `preferred = Some(false)` and returns `Release{to: None, retire: false}` (rule 2). `N` remembers `C` and answers in-flight and later requests with `NotHolder{successor: Some(C)}`.
3. Send `Activate{name}` to `C`. `C`'s `plan` sees `released = (p, None)` and claims unguarded with `expect = p` (rule 4, S10). No `q_W` wait, and nothing is lost (L3).
4. `C` publishes the route at `Writable`.

If `N` is unreachable, the planned move stops: the reconciler never starts an unplanned takeover. A self-drain (`SIGTERM`, or `Draining`) runs the same steps from `N`, at a configured rate, and the node exits when it holds nothing or when the platform's stop timeout expires (OS-L5).

#### 2.5.2 Member marks

A gateway reports `Suspect{node}` best effort when it excludes a node. The reconciler that owns that node probes its control endpoint once per suspicion. It sets `Gone` only if the probe is answered by another `boot`, or if every attempt of a configured backoff schedule fails, and only within the cell-wide mark budget. When suspicions exceed the budget it marks nothing more and raises the suppressed-marks metric (OS-L9). A mark changes candidate lists only.

#### 2.5.3 Due wakes (the deadline index)

- **Arm.** Before the holder appends the record that arms an obligation (the ERASE arm; `End` for disposal), it calls `Deadlines::arm(d, name, due − slack)`, which keeps the earliest due. `slack ≥` wake time plus a collector cycle plus ε, all configuration.
- **Clear.** The holder clears the item, conditional on the value it armed, after appending the receipt (RTE:125 DEC-E14).
- **Outage.** If the table is unavailable, the arm still proceeds (EG2), the write is retried in the background, and the risk is visible as ER `Overdue{blocker}` (RTE:339).
- **Query.** Each reconciler queries only its shards for `due ≤ now`, at a configured period. The work is proportional to due items. For each, it sends `Activate{name}` to `candidate(name, …)`. The holder then runs the collector.
- A parked database therefore has no periodic action (RTR:140 G20.3), and its obligations still meet their deadlines under EA-L2.

### 2.6 The Bijection `handoff` verb

RT's adapter verb `handoff{incarnation, from_epoch?}` (`rust/proto/rtdb.adapter.v1.proto:322-339`) is Bijection's only fence verb (BJR:196 IF-K1a). RT's model is `Handoff.start` (a fresh epoch above `seen`, with the `from_epoch` check) and `Handoff.reply` (epoch, own seal, cover equals head). The gateway routes it like a write. Mapped onto `plan` with no new arm:

| Where it lands | Sequence | Reply |
| --- | --- | --- |
| On the holder | The shell feeds `plan` an observation with `preferred = Some(false)`: `Release{to: None}` commits at `p` (rule 10). It then feeds `preferred = Some(true)` with `released = (p, None)`: `Claim{None, expect: p}` (rule 4). | `(e', p)`: `handoff_exact` (cover `p`); every older submit session is under an epoch below `e'` (`handoff_fences`) |
| On a non-holder candidate | The activation path of §2.4: a guarded claim | `(e, cover)` at `Writable`. If the keepers refuse because the holder is active, the verb returns a retryable refusal; Bijection retries (`handoff_progress`) |
| On a node that is neither | `NotHolder`; the gateway re-routes | — |

A forced unguarded claim on a non-holder is rejected: `plan` cannot produce it (RTF:452 D2), and it would bypass L4's spacing. A concurrent claimant after step 1 on the holder can win; the verb then returns `fenced` and Bijection retries, which `handoff_progress` already allows.

### 2.7 Stateless readers and the read cut

**Read routing.** Read-only sessions, Flight reads and adapter `read`s go to `reader_targets(name, members, k_d)`: the first `k_d` nodes of `rtdb_affinity::rank(name, Eligible)`, least loaded first. `k_d` grows with the database's measured read demand and is capped by configuration. The holder is one candidate among them, never a requirement. Routing never inspects a token: any reader of the incarnation honours any token, by catching up or refusing `Pending`. The candidate of §2.4 is the first of the same rank, so a failover usually lands on a node that already reads `d`.

The cap on `k_d` bounds three things by configuration: reader processes publishing `Session` roots in `d`'s ledger (F8), streams of tail reads per stream at keepers, and fresh-read `Observe` rounds per stream.

**Serving at a reader.** This generalizes `MultiFollower` (`node/src/multi_serving/read_fence.rs:40-48`) from an opt-in warm replica into a demand-driven cache:
1. **Admit** against the node's reader budget (EG19). Refusal is `Overloaded`.
2. **Bind.** `lease::valid` for `d`, renewing lazily. A binding mismatch is the node's definite refusal (B40). The node obtains read-only, per-database storage credentials at bind (EGL EG17.4).
3. **Decide the cut** with `read_cut` (below), performing its effects until it returns `Serve`, `Retired` or `Regressed`.
4. **Catch up** with no local state: read the head record, follow `replay_from` to the newest `Announce` at or below the target (RTR:341 LA-18), install its root (catalog only, WK1), and tail committed slices from one member with fallback, or from the archive (EGL EG13). With local state, tail from `applied`. Catch-up and install use I/O class `Replay`. LK `read` returns only committed slices (LKR:128 G5), so a reader never applies an uncommitted entry.
5. **Answer** `Ref(q, π_L(Fold(H[..c])), ctx)` or a typed refusal (RTR:124 G4), after `readiness(c, …) ∈ {fresh c, atCut c}`. Bijection's K9 then runs `floor_verdict(τ, c)` (BJR:100) unchanged.
6. **Evict** under the node's budget. Reader state is a `RootTable` client (RTR:78 X35). There is no background refresh.

**The decision** (crate `fold`, r-w2-fold; Lean `RTDB/Read/Cut.lean`):

```rust
pub enum ReadBasis { Fresh, AtLeast { floor: Pos }, Exact { cut: Pos } }
pub struct ReadObs {
    pub applied: Pos,           // this process's folded cut for d
    pub head_lin: Option<Pos>,  // a linearizable head invoked after admission (S11 on the holder; ballot-less elsewhere)
    pub retained: Pos,          // max(trimFloor, historyFloor) as folded
}
pub enum CutStep { ReadHead, CatchUp { to: Pos }, Serve { cut: Pos }, Retired { floor: Pos }, Regressed { head: Pos } }
pub fn read_cut(basis: ReadBasis, o: &ReadObs) -> CutStep;
pub fn may_share(observation_invoked_after: u64, request_admitted_at: u64) -> bool;  // admitted_at < invoked_after
```

| Basis | Rule |
| --- | --- |
| `Fresh` | No head yet: `ReadHead`. Head `h < applied`: `Regressed{h}`. `h > applied`: `CatchUp{h}`. Otherwise `Serve{h}`. |
| `AtLeast{τ}` | `applied ≥ τ`: `Serve{applied}`, with no head read (D7's saving). Otherwise: no head yet gives `ReadHead`; `h ≥ τ` gives `CatchUp{h}`; `h < τ` gives `Regressed{h}` (RT X38 on a linearizable head, RTR:81). |
| `Exact{c}` | `c < retained`: `Retired{retained}`. `c ≤ applied`: `Serve{c}`. Otherwise `ReadHead`, then `CatchUp{c}` if `h ≥ c`, or `Regressed{h}` if `h < c`. |

- Every `Regressed` coincides with `readiness = regressed` on a linearizable head (RTL:148 DEC-LF-19). An `Acknowledged` observation never enters `read_cut`.
- A head read that does not complete within the configured wait ends the request `CausalReadPending` (retryable, BJR:48 XC6) and is reported to the gateway as `Stalled` (§2.3). It never ends in `Regressed`.
- **Coalescing.** A per-(node, database) coalescer serves many requests from one head observation only when `may_share` holds, by a node-local admission sequence number, not a clock. This is X35's trace obligation (RTR:78) made a pure predicate.
- **Where each basis comes from.** RT-native causal tokens use `AtLeast`. Bijection's PA-2 read is `Fresh` (BJR:46), and its page walks are `Exact{c₀}`. With a linearizable head, a token minted by any earlier completed read is at or below a later fresh cut, so Bijection's `Pending` arises only for exact-cut walks above `applied` (C5).

**Keeper load.** Per (node, database): one coalesced `Observe` round per batch of arriving fresh reads, and one tail fetch shared by all requests. Readers' ballot-less `Observe` is never activity (LKR:81 X24). Keepers schedule Writer-ballot requests ahead of client reads (request R-LK2 to w3-engine, within EG19's keeper scheduling).

**Holder reads.** A holder's linearizable read is `head_lin(e)` with `mine` (S11). It reads no directory (D-6).

### 2.8 Object-store retries and I/O lanes (item 22)

| Operation class | Today | Rule |
| --- | --- | --- |
| `Get`, `Head`, `List`, range reads | No retries on the cell store (`s3/src/lib.rs:262-263`) | Retry `SlowDown`, 5xx and timeouts with full-jitter backoff inside the lane, bounded by a per-request deadline. Past it: `Overloaded`, never definite |
| Create-only put of a fresh name (EA6) | Same | Retry byte-identically. `AlreadyExists` is resolved as today by comparing bytes (`storage/src/remote.rs:1085-1088`): equal is done, different is a definite conflict. Names are fresh (RTK:105 DEC-R4), so a conflict is a fault |
| Conditional replace (ledger `remote.rs:60-84`; catalog `remote_catalog.rs:62-92`) | `Precondition` means not applied (`remote.rs:76-80`) | **Never client-retried.** A timeout, 5xx or lost response is `Unknown`. The shell re-reads the object, and the existing ledger kernel decides from the version it read (RL-13(a)). The shell never acts on a write whose outcome it has not read back |
| Delete (only under a reclaim grant) | Same | Retry; `NotFound` means done |

**Lanes.**
- `IoLane::cell()` constants (`io_lane.rs:77-80`) and the waiting bounds (`io_lane.rs:15-18`) become node configuration. The classes stay: `Foreground`, `Replay` (takeover, wake, reader install) and `Background`.
- `Replay` keeps a reservation that `Foreground` cannot take, so live traffic cannot starve failover catch-up.
- **A request in backoff releases its slot** and re-enters its class queue with its original arrival rank.
- On `SlowDown`, the lane lowers its admitted concurrency multiplicatively down to the class reservations and recovers additively. The factors are configuration. This is policy, tested only.
- `IoLaneFull` (`io_lane.rs:121`) maps to `Overloaded`.

### 2.9 Delete, merge, move

**[M]** marks Multi-lane paths (`rust/crates/{multi,node}/**`, `db/src/multi/**`, `server/src/multi/**`), which wait for OD-EG8.

| # | Item | Where | Verdict | Forced by | Owner (R10) |
| --- | --- | --- | --- | --- | --- |
| D-1 | Member lease, 500 ms heartbeat, `lost`, `Dead` means leave | `M/lease.rs:16-18,146-170` | **Delete.** `lease.rs` becomes `registration.rs` (§2.2) | EG2 | [M] |
| D-2 | `lost` stops every holding and reconciling | `M/agent.rs:1575-1596` | **Delete** | EG2 | [M] |
| D-3 | Release on an assignment or `tick` error; handoff-pin gate; `release_failed_holding`; the periodic writer check | `M/agent.rs:643-683,722-724` | **Delete.** Errors go to `after_unavailable` (RTF:310 rule 7) | EG2, LR3, RTF:455 D5 | [M] |
| D-4 | `application_assignment` directory read and lease check | `M/agent.rs:636-641` | **Delete.** `preferred` comes from activation or `Unprefer` | EG2, EG4.1 | [M] |
| D-5 | `confirm_application`'s directory read and `is_writer` gate; `confirm_read_attachment` | `M/agent.rs:700-720` | **Replace**: Λ, then S11 on the holder or `read_cut` elsewhere | EG4.1, EG8 | [M] |
| D-6 | Writer-branch lease checks in the read fence | `db/src/multi/read_fence.rs:20-47` | **Delete** (RTF:374 W7) | EG8 | [M] |
| D-7 | Reaper, prober, 1 s controller loop; `member_probe.rs` | `M/admin.rs:587-700`; `M/member_probe.rs` | **Replace** with the reconciler (§2.5) | EG3, item 4 | [M] |
| D-8 | `member_reachable` in tenure; Verus `member_probe` restatement | TEN/policy_rules.rs:78-83; `Writer/Policy.lean:34`; r-w6 brief l.8 | **Delete** from tenure; the probe rule is reconciler policy | F9 | r-w6-tenure |
| D-9 | Per-connection directory reads; roster TTL scan; route cache tied to lease expiry; `Touch` | `M/gateway.rs:347-377,420-475,525-575`; `M/member_roster.rs`; `M/control.rs:75` | **Replace** with §2.3; delete `Touch` | EG4, F5, item 33 | [M] |
| D-10 | Definite refusals from a directory record | `M/gateway.rs:425-433` | **Move** to the node | EG1.3, B39.2 | [M] |
| D-11 | `retry_activation` fixed loop | `M/control.rs:31-43` | **Merge** into gateway backoff | item 24 | [M] |
| D-12 | `--rebalance` (default 0), `--protected-placement`, `seal-unused-writer` | `M/main.rs:29,37,117,424-433`; `M/admin.rs:718` | **Delete** the flags; intents (§2.5.1) | item 41 | [M] |
| D-13 | Warm replicas and the 250 ms refresh | `M/agent/warm.rs:17`; `DIR` `warm_placements` (`lib.rs:398`) | **Replace** with demand-driven readers | EG8.5, F5 | [M]; EG-W5 for `DIR` |
| D-14 | Park as a directory CAS | `M/agent.rs:853-866,927-980` | **Delete** the directory write; park is log-only (EGL EG14.1) | EG14 | [M] |
| D-15 | `MemberRecord` lease field and states; `is_live`, `may_hold`, `may_receive_placements`; `failed` latch | `DIR/lib.rs:58-72,104-116,757-776` | **Delete**; the latch becomes per-call failure | EG2, EG22, item 2 | EG-W5 (OD-LR6) |
| D-16 | Change feed, `watch_deployment`, Streams follower | `DIR/{feed.rs,watch.rs}`; `DIR/dynamo/streams.rs` | **Delete** (OD-LR2) | EG4 | EG-W5 |
| D-17 | `MemoryDirectory` default; `create_tables` reachable from production | `DIR/lib.rs:684-776`; `DIR/dynamo.rs:147-150` | **Development and test only** | item 5, OD-EG5 | EG-W5 |
| D-18 | Cell store `max_retries: 0` without retry classes; lane constants | `s3/src/lib.rs:262-263`; `storage/src/io_lane.rs:15-18,77-80` | **Replace** (§2.8) | EG19.2 | r-w3-storage |
| D-19 | Allium member-lease and clock-agreement clauses; MW directory-fence and lease text | `allium/rtdb-multi.allium:157,223`; MW §4.2, §4.10 | **Delete or restate** (EGL RD4) | item 44 | W8 (Allium); r-w9-retire-docs (MW) |

**Kept.** `rtdb_affinity::rank`. `IoLane`'s classes. `MultiFollower`, generalized. DynamoDB conditional writes. `crates/tenure` unchanged except D-8.

---

## 3. Laws (Lean 4.35, no Mathlib, standard axioms only)

### 3.1 Over the existing tenure kernel (`verification/rtdb/RTDB/Writer/**`, r-w6-tenure)

| Id | Statement | File | Status |
| --- | --- | --- | --- |
| **LR1 `release_only_when_displaced`** | `plan o q = .release to r → o.active = true ∧ o.holding = true ∧ (o.preferred = some false ∨ o.retiring = true)`. The converse of D4 `release_when_displaced` (`Policy.lean:71`). | `Writer/Policy.lean` | New |
| **LR2 `silence_keeps_holding`** | `o.active = true → o.holding = true → o.preferred = none → o.retiring = false → plan o q = .stay`. A silent or unreachable control plane never releases a holding (EG2.1). Companion of D5 `no_periodic_action` (`Policy.lean:77`), which covers `preferred = some true`. | `Writer/Policy.lean` | New |
| **LR3 `unavailable_never_releases`** | For every session state `s` in phase `writer`, `step s (.appendFailed e at .unavailable)`, `step s (.claimRefused e .unavailable)` and every `.viewed` event that is neither `mine = false` nor a linearizable regression emit no `release` and no `demote`. Companion of `definite_or_unknown` (`Safety.lean:108`). | `Writer/Safety.lean` | New |

### 3.2 Read cut (`verification/rtdb/RTDB/Read/Cut.lean`, new; r-w2-fold, which owns `RTDB/Read/**`)

Definitions: `ReadBasis`, `ReadObs`, `CutStep`, `readCut`, `mayShare`, mirroring §2.7.

- **CU1 `fresh_serves_at_head`**: `readCut .fresh o = .serve c → o.headLin = some c ∧ o.applied = c`.
- **CU2 `floor_respected`**: `readCut (.atLeast τ) o = .serve c → τ ≤ c ∧ c = o.applied`.
- **CU3 `exact_or_retired`**: `readCut (.exact c) o = .serve c' → c' = c ∧ o.retained ≤ c ∧ c ≤ o.applied`, and `readCut (.exact c) o = .retired f ↔ c < o.retained ∧ f = o.retained`.
- **CU4 `never_above_applied`**: `.serve c → c ≤ o.applied`. With RT L16 the served state is `Fold(H[..c])`.
- **CU5 `regressed_only_linearizable`**: `readCut b o = .regressed h → o.headLin = some h ∧ readiness (target b o) h true none (target b o) false = .regressed`. Every regression verdict is `readiness`'s (RTL:246), so no second rule exists.
- **CU6 `catch_up_within_head`**: `.catchUp t → ∃ h, o.headLin = some h ∧ t ≤ h ∧ o.applied < t`.
- **CU7 `share_after_admission`**: `mayShare inv adm = true ↔ adm < inv`.

Compositions in the same file:
- **`reader_fresh_covers`**: CU1, CU7 and `fresh_read_covers` (Fresh.lean:15) give EG8.3 for any process: every acknowledgement before admission is at or below the served cut.
- **`reader_floor_met`**: CU2 gives "c ≥ τ" for RT-native tokens; CU1 gives PA-2's "c from RT after arrival" for Bijection (BJR:46), so B36.3's premise holds on any node.

### 3.3 Liveness (`verification/rtdb/RTDB/Liveness/**`, r-w6-tenure)

**FO1 `failover_bound_size_free`** (a corollary of L1, RTF:460). Hypotheses:
- A-sync(Δ, ρ) after GST; the holder of `d` was last active at `t₀`;
- from `t_fail`, some gateway with demand for `d` sends `Activate` at gaps of at most `b` (configured backoff cap) to `candidate(d, M, X)`;
- the member set `M` and exclusions `X` are stable, so the candidate is (it is a function of `(d, hint, M, X)`);
- the candidate is reachable and admits; its activation window exceeds `b`, so it is continuously preferred from `t₁ ≤ t_fail + τ_connect + b`;
- the newest `Announce` names the seal's starting segment (EGL EG10.5), and install reads the root and the tail only (EGL WK1; catalog per B1 OD-RS3).

Conclusion: `d` serves by `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup`, where `T_seal` is one seal walk from the announced segment and `T_catchup` reads one root plus a tail bounded by EG5's configured unflushed bytes. **No term depends on data size or history length**: `∀ s₁ s₂, bound params s₁ = bound params s₂`. This is EG3.3 stated structurally (R2). FO1 is written once `Liveness/Takeover.lean` (L1) exists; on `main` only `Liveness/Default.lean` exists today.

**Cited, unchanged:** S0 `policy_irrelevance` (`Writer/Safety.lean:14`); D1–D6 (RTF:451-456); L1–L5 (RTF:460-464); `fresh_read_covers`; `stale_service_bounded`; LK KK11 `activity_exact` (LKR:465); LK KK13 (the guard only refuses); `Writer/Handoff.lean`'s six theorems; RL-13 (RTK:330).

**Structural, not a theorem:** placement-hint irrelevance is S0 instantiated. The obligation is that nothing in `RTDB/Writer/Safety.lean`, `RTDB/Multi/Activation.lean` or `RTDB/Read/**` imports placement, and that the `rtdb-placement` crate does not depend on `rtdb-tenure` (gate G-L6).

**Not laws:** `route_step`, `candidate`, `reader_targets`, the reconciler's decisions, backoff, budgets, lane sizing. They are liveness or efficiency (S0; EGL §7), pure where the simulation needs them, unit-tested, and never cited by a proof.

**No TLA+.** The interleaving of gateways, candidates, reconcilers and guarded claims carries no safety property, because S0 quantifies over arbitrary claimers. RT's takeover TLA fragment already checks `Sys ⊤` (RTF:606).

---

## 4. Rust shape

### 4.1 Verified functions

| Function | File | Verus area (owner) | Link |
| --- | --- | --- | --- |
| `plan` | TEN/policy.rs (exists) | `takeover_policy` (r-w6-tenure): add `ensures` for LR1, LR2 | Existing `Writer.Policy.plan` row |
| `step`, `after_unavailable` | TEN/session.rs (exists) | `writer_session` (r-w6-tenure): add LR3 | Existing `Writer.Safety` rows |
| `read_cut`, `may_share` | `fold/src/read_cut.rs` (new) | `read_cut` (new, r-w2-fold) | New area `verification/rtdb/link/areas/read_cut/**` to `RTDB.Read.Cut.readCut`, `mayShare`, one control per side |

### 4.2 Pure, tested, unverified: the `rtdb-placement` crate

New crate `rust/crates/placement/**`, owned by EG-W5. It depends on `rtdb-types` and `rtdb-affinity` only.

```rust
// route.rs
pub fn route_step(entry: Option<&CacheEntry>, item: Option<&Route>, last: Option<Reply>,
                  members: &[Member], excluded: &Exclusions, attempt: u32, policy: &RoutePolicy) -> RouteStep;
// candidate.rs
pub fn candidate(name: &DbName, hint: Option<&NodeId>, members: &[Member], excluded: &Exclusions) -> Option<NodeId>;
pub fn reader_targets(name: &DbName, members: &[Member], k: u16) -> Vec<NodeId>;
// reconcile.rs
pub enum Intent { Drain { node: NodeId }, Pin { name: DbName, node: NodeId }, Rebalance(Plan), Retire { name: DbName }, Shed { node: NodeId, names: Vec<DbName> } }
pub enum Act { Unprefer { holder: NodeId, name: DbName, successor: NodeId }, Activate { node: NodeId, name: DbName },
               Probe { node: NodeId }, MarkGone { node: NodeId, expected: u64 }, Alarm(Suppressed), Wait(Duration) }
pub fn decide(state: &State, limits: &Limits, now: Instant, input: Input) -> (State, Vec<Act>);
// backoff.rs
pub fn backoff(attempt: u32, cap: Duration, jitter: u64) -> Duration;
```

### 4.3 Thin shells and their gates

Each gate is a structural rule in `verification/rtdb/shell_gate.py`, whose runner r-w0-infra owns. Shell owners write the rules.

| Shell | Path | Calls |
| --- | --- | --- |
| Registration | `M/registration.rs` (from `lease.rs`) [M] | `RouteHints::set_member` |
| Activation and publish | `M/agent.rs` activation path, `M/control.rs` (`Response::HolderActive`, `NotHolder{successor}`) [M] | `plan`, `step`, `RouteHints::{route, publish, retire}`, `Deadlines::{arm, clear}` |
| Gateway | `M/gateway.rs`, `M/flight_gateway.rs` [M] | `route_step`, `candidate`, `reader_targets` |
| Reconciler | `M/reconciler.rs` (new), `M/admin.rs` reduced [M] | `decide`; `Deadlines::due` |
| Reader | `node/src/multi_serving/reader.rs` (new), `db/src/multi/read_fence.rs` [M] | `read_cut`, `may_share`, `readiness`, `lease::valid`, `RootTable` |
| Directory | `DIR/**` (EG-W5 under OD-LR6) | DynamoDB and file backends of `RouteHints` and `Deadlines` |
| Object store | `s3/src/lib.rs`, `storage/src/{io_lane.rs, remote.rs, remote_catalog.rs, reclaim/ledger/remote.rs}` (r-w3-storage) | — |

| Gate | Rule |
| --- | --- |
| **G-L1** | Absent names in `multi/src/**`, `node/src/**`, `db/src/multi/**`: `LeaseOptions`, `MemberLease`, `lost()`, `release_failed_holding`, `directory_lease`, `reap_members`, `confirm_suspicions`, `FailedMemberProbe`, `retry_activation`, `effective_holder`, `ROSTER_TTL`, `protected_placement`, `rebalance_moves`, `Request::Touch`, `touch_interval`, `REFRESH_INTERVAL` |
| **G-L2** | No `deployments()`, `members()`, `scan(` or `Scan` reachable from a periodic task, except the gateway's members safety-net query and the reconciler's deadline query |
| **G-L3** | No `Anomaly::incorrect` or other non-retryable constructor in the gateway's route path |
| **G-L4** | In `multi/src/**`, `Claim` and `Release` effects come only from `tenure::policy::plan` outputs |
| **G-L5** | In `node/**` and `multi/src/agent*`, `RouteHints::route` is called only inside the publish function; `Deadlines` only from the arm and clear sites |
| **G-L6** | `rust/crates/placement/Cargo.toml` depends on no `tenure`, `tokio`, `aws-*` or `object_store`; no Lean file under `RTDB/{Writer,Read,Multi}` imports placement |
| **G-L7** | Every read admission in `node/src/multi_serving/**` and `db/src/multi/**` calls `read_cut`; `head(` and `head_lin(` appear only in the coalescer |
| **G-L8** | The conditional-replace client is built with `max_retries: 0`; every ambiguous arm of `replace` returns `Unknown`, never `Ok(true)` |
| **G-L9** | `MemoryDirectory` and `create_tables` are behind `cfg(any(test, feature = "local"))` and unreachable from `multi/src/main.rs` in a release build |
| **G-L10** | `db/src/multi/read_fence.rs` has no `lease.until` and no `before(` (RTF's own gate, RTF:531) |

---

## 5. Other evidence

### 5.1 D12 scenarios (cells of B1's registry; gate G-SIM: closure, no seed fails)

| # | Scenario | Classes (B1 §2.5) | Oracle (B1 §2.6) | Pass condition (structural) |
| --- | --- | --- | --- | --- |
| SC-L1 | Route store and members table down, slow or failing writes for the whole seed | FC-ROUTE | O-Serving, O-Progress | No `stop` or `release` with a control-plane cause. Cached routes serve. Failovers complete. Zero route reads on cache hits |
| SC-L2 | Route items wrong: `holder_hint` names a dead or foreign node; versions lost or regressed | FC-ROUTE | O-Authority, O-Routing | No fork, no lost ack. Store reads only after a miss or a non-`Served` reply, for that database. No definite refusal from a hint |
| SC-L3 | Holder crash under load and idle; twins differing only in data below the newest `Announce` | FC-CRASH | O-Progress, O-Size | Served within FO1's bound evaluated from configuration. Equal effect multisets per object class in twins; no `data` reads |
| SC-L4 | Holder paused longer than `q_W`, then resumed | FC-CRASH, FC-CLOCK | O-Authority, O-Outcomes | A successor serves. The resumed holder's appends are `Fenced` and refused definitely. Nothing acknowledged twice |
| SC-L5 | Asymmetric partition: gateways cannot reach a busy holder; keepers can | FC-NET, FC-RECONCILER | O-Failover, O-Progress | Every candidate claim refused `Active`. The route item unchanged. The holder serves reachable clients and is never fenced (L2) |
| SC-L6 | Flaky link from one gateway to an idle holder | FC-NET | O-Failover | Guarded takeovers of `d` at least `q_W` apart at the keepers |
| SC-L7 | Zone loss: nodes and keepers of one zone | FC-KEEPER, FC-LOAD | O-Progress, O-Admit | Databases with demand are re-placed; activations within node budgets; no node marked `Gone` by suspicion beyond the mark budget |
| SC-L8 | Rolling deploy: `SIGTERM` to each node in turn | FC-DEPLOY | O-Progress, O-Outcomes | Each node drains by `Release` and `Activate`. No `q_W` wait and no `unknown` |
| SC-L9 | Duplicated reconcilers with split membership views | FC-RECONCILER | O-Authority, O-Progress | Planned moves complete; at most one tenure change per move at the keepers; no holder released twice |
| SC-L10 | Every reconciler down for the seed | FC-CRASH | O-Progress | Failovers and self-drains complete. Only rebalancing, marks and due wakes stop |
| SC-L11 | Member wrongly marked `Gone` while serving | FC-RECONCILER | O-Serving | The node keeps every holding and re-registers on its next admission change |
| SC-L12 | Readers on random nodes: `Fresh`, `AtLeast`, `Exact` during writes, takeovers and partitions | FC-NET, FC-CRASH | O-Reads | Never below a token. A fresh read covers every ack before admission. Fresh reads in real-time order on any two nodes are monotone |
| SC-L13 | Readers hammer the stream of a dead holder | FC-CRASH, FC-LOAD | O-Failover, O-Progress | FO1's bound holds unchanged |
| SC-L14 | Fresh reads while the holder is dead | FC-CRASH | O-Reads, O-Progress | Fresh reads wait or refuse `CausalReadPending`, and the `Stalled` report triggers a takeover. Exact and token reads at or below `applied` continue |
| SC-L15 | After an ERASE, a reader without a valid Λ | eraseWindow | O-Erase | Touching reads refuse after `δ_e` |
| SC-L16 | ERASE armed, then the holder dies; no client demand | FC-CRASH × eraseWindow | O-Erase (byte clause) | A due wake completes the receipt by `δ + P` |
| SC-L17 | Idle held and parked databases for the whole seed | — | O-Idle | Zero journal RPCs, route reads and control RPCs per idle database |
| SC-L18 | S3 `SlowDown` storm during failover | FC-OBJ | O-Progress | `Replay` progresses; no request fails at its first `SlowDown`; retries in backoff hold no slot |
| SC-L19 | Ambiguous ledger CAS: success with lost response; and the variant where another writer supersedes | FC-OBJ | O-Storage | The shell re-reads; no grant is used whose write it has not read back |
| SC-L20 | A Bijection `handoff` races a gateway-driven failover and a planned move | FC-RECONCILER, FC-CRASH | O-Authority | One tenure per epoch. After a reply `(e, c)`, no batch of a pre-reply session applies above `c` (B38.1) |
| SC-L21 | Many reader processes on one hot database | FC-LOAD | measured | Ledger CAS conflicts per collector cycle and writer append delay from reader load, reported as distributions |

### 5.2 Fault-injection tests (crate-scoped, local)

| Command | Tests |
| --- | --- |
| `cargo test --locked -p rtdb-placement` | Every `route_step` arm; `candidate` determinism and exclusion; `reader_targets`; `decide` for planned moves, marks within budget, due wakes; backoff monotonicity under a seeded RNG |
| `cargo test --locked -p rtdb-multi --features dst failover` | Activation single flight, publish after `Writable`, `HolderActive`, `NotHolder{successor}` |
| `cargo test --locked -p rtdb-directory --features dynamodb` | `RouteHints` and `Deadlines` against DynamoDB Local (run by hand); file backend: a failed write fails that call and the next read succeeds |
| `cargo test --locked -p rtdb-storage io_lane object` | Slot release during backoff; `Replay` admission under a full `Foreground` queue; ambiguous replace returns `Unknown` |
| `cargo test --locked -p rtdb-fold read_cut` | Every table row of §2.7 |
| `cargo test --locked -p rtdb-tenure` | LR1–LR3 oracle cases in `tests/replay.txt` |

### 5.3 Negative controls (each must fail at the named law or oracle)

B1's controls NC-LEASE, NC-RELEASE, NC-READFENCE, NC-SCAN, NC-BINDING, NC-GUARD, NC-SLOWDOWN and NC-STALECUT cover this boundary's deletions (B1 §5). New:

| Control | Mutation | Must fail |
| --- | --- | --- |
| NC-L1 `release-on-unknown-preference` | `plan` releases when `preferred = none` | LR2; SC-L1 at O-Serving |
| NC-L2 `release-on-unavailable` | `step` emits `Release` on `Unavailable` | LR3; SC-L1 |
| NC-L3 `route-first-failover` | Publish the route before the claim returns | SC-L5 at O-Progress (clients stranded while the holder is active) |
| NC-L4 `unguarded-suspicion` | The activation claims with `Guard::None` | SC-L5 at O-Failover (a live holder fenced); RTF:630 `unguarded-default` |
| NC-L5 `definite-from-hint` | The gateway returns `deleted` from a stale item | G-L3; SC-L2 |
| NC-L6 `fresh-from-acknowledged` | Fresh reads take their cut from `head(Acknowledged)` | SC-L12 at O-Reads (real-time order goes backwards) |
| NC-L7 `regressed-from-acknowledged` | `read_cut` returns `Regressed` from an `Acknowledged` head | CU5; SC-L12 (a healthy lagging reader withdraws) |
| NC-L8 `share-before-admission` | The coalescer shares a head invoked before admission | CU7; SC-L12 |
| NC-L9 `token-serves-below` | `AtLeast` serves at `applied < τ` | CU2; SC-L12 |
| NC-L10 `reader-observe-is-activity` | Count a ballot-less `Observe` as activity | SC-L13 at O-Failover |
| NC-L11 `sleeping-retry-holds-slot` | A backoff keeps its lane slot | SC-L18 |
| NC-L12 `ambiguous-as-applied` | An ambiguous replace returns `Ok(true)` | G-L8; SC-L19 at O-Storage |
| NC-L13 `gateway-touch` | Restore `Touch` | SC-L17 at O-Idle |
| NC-L14 `no-deadline` | Skip `Deadlines::arm` | SC-L16 at O-Erase |
| NC-L15 `forced-handoff` | `handoff` on a non-holder claims unguarded | SC-L20 at O-Failover |
| NC-L16 `marks-unbudgeted` | Drop the mark budget and the boot or schedule condition | SC-L7 (live nodes marked `Gone`) |

Lean controls in the RT `Controls.lean` pattern, each a mutated definition for which the theorem is false and `decide` finds it: `release_on_none` (LR2), `release_on_unavailable` (LR3), `fresh_from_applied` (CU1), `token_serves_below` (CU2), `regressed_from_acknowledged` (CU5), `share_before_admission` (CU7).

---

## 6. Owner steps (infrastructure; exact content; no lane edits infra, Terraform, deploy or `.github`)

These replace EGL OS1 (EGL:725). EGL OS9 is unchanged.

| Id | Step | Content |
| --- | --- | --- |
| **OS-L1** (replaces OS1) | Route table | DynamoDB table `rtdb-routes-<region>`:<br>- partition key `name` (S), the org-qualified database name;<br>- attributes `incarnation_hint` (B), `holder_hint` (S), `version` (N), `updated_at` (N);<br>- on-demand capacity; point-in-time recovery on; deletion protection on;<br>- **no DynamoDB Streams**.<br>No attribute holds the name binding, an epoch or a lease. |
| **OS-L2** | Members table | DynamoDB table `rtdb-members-<region>`:<br>- partition key `cell` (S), sort key `node_id` (S);<br>- attributes `boot` (S), `role` (S: `node` or `reconciler`), `zone` (S), `pgwire_addr` (S), `control_addr` (S), `engine_version` (S), `state` (S: `eligible`, `draining`, `gone`), `version` (N), `expire_at` (N, set only with `gone`);<br>- TTL on `expire_at`; on-demand; point-in-time recovery on; no Streams. |
| **OS-L3** | Deadline table | DynamoDB table `rtdb-deadlines-<region>`:<br>- partition key `incarnation` (B);<br>- attributes `name` (S), `due` (N, epoch ms), `shard` (N, `hash(incarnation) mod S`, `S` configuration);<br>- GSI `due-index`: partition key `shard` (N), sort key `due` (N), projection `INCLUDE [name]`;<br>- on-demand; point-in-time recovery on; deletion protection on; no Streams, no TTL. |
| **OS-L4** | IAM | **`rtdb-gateway`**: `dynamodb:GetItem` on `rtdb-routes-<region>`; `dynamodb:Query` on `rtdb-members-<region>` with `dynamodb:LeadingKeys = ${aws:PrincipalTag/cell}`.<br>**`rtdb-node`**: `GetItem`, `UpdateItem`, `DeleteItem` on `rtdb-routes-<region>`; `PutItem`, `UpdateItem` on `rtdb-members-<region>` with `dynamodb:LeadingKeys = ${aws:PrincipalTag/cell}`; `PutItem`, `UpdateItem`, `DeleteItem` on `rtdb-deadlines-<region>`.<br>**`rtdb-reconciler`**: `GetItem` on `rtdb-routes-<region>`; `Query`, `UpdateItem` on `rtdb-members-<region>` with the same `LeadingKeys` condition; `Query` on `rtdb-deadlines-<region>/index/due-index`.<br>The application makes every update conditional; IAM need not enforce it. |
| **OS-L5** | Scheduler settings | Node and gateway ECS task definitions:<br>- no container `healthCheck` (EA-L3);<br>- node tasks are not in a load-balancer target group that ECS uses for health-based replacement;<br>- gateways may sit behind an NLB with a TCP health check on the pgwire port only;<br>- node `stopTimeout` at least the node's configured drain bound, with `SIGTERM` delivered to the node process.<br>Reconciler: an ECS service with a fixed desired count (configuration). |
| **OS-L6** | Security groups | gateway → every node of its cell on the pgwire and Flight ports (reads go to any node); reconciler → every node's control port; every node → every keeper of the region on the keeper port (any node may read a stream). |
| **OS-L7** | Reader certificates (OD-LR5(a)) | In the private CA of EGL OS3, the node-role certificate template's identity is the reader principal that the genesis `readers` field names. |
| **OS-L8** | Retire Streams on the existing directory tables | Where a hosted cell already uses the `dynamodb` directory: disable `StreamSpecification` on its deployments and members tables once no build reads them (step L3's switch). |
| **OS-L9** | Suppressed-marks alarm | A CloudWatch alarm on `rtdb_reconciler_marks_suppressed > 0` over one evaluation period, notifying the operator topic. A suppressed mark means a correlated failure or a faulty suspicion source. |

---

## 7. Implementation steps

These are EG-W5 (D4, D8) and EG-W11 (D7) steps (EGL:709, 715), ordered by R1. "(req)" marks a path owned by another lane. Every [M] path waits for OD-EG8. Gates are local runs. Status evidence is `verification/rtdb/evidence/EG-W5-<step>.md` (or `EG-W11-`) with the `origin/main` SHA, the commands and their outcome. Registering `EG-W5` and `EG-W11` in `verification/rtdb/gate.py` is a request to r-w0-infra. Each step adds its D12 cells, oracles and controls in the same commit (B1 §2.7 landing rule).

| # | Slot (R1) | Step | Paths (owner) | After | Landing gate | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| L0 | Readiness | Owner decisions OD-EG8, OD-LR1–OD-LR6 | COORD; LKD for OD-LR4 (owner) | — | Entries on `main` and in COORD | Entries |
| L1 | Readiness (= EGL RD3, B1 RS7) | D-1 to D-4, D-6, D-9's `Touch` (D-5 keeps today's non-holder branch, `read_fence.rs:48-51`, until L14) | `M/{lease,agent,control,gateway}.rs`, `db/src/multi/read_fence.rs` [M] | RD1, RD2; B1 RS6 | B1's red tapes pass; FC-ROUTE, FC-RECONCILER, FC-SLOW-NODE gating; NC-LEASE, NC-RELEASE, NC-L13 fail; G-L1, G-L10 | B1 corpus |
| L2 | Readiness | LR1–LR3 in Lean and Verus; D-8 | `RTDB/Writer/{Policy,Safety}.lean`; Verus `takeover_policy`, `writer_session`; TEN/policy_rules.rs; `tenure/tests/replay.txt` (**r-w6-tenure**, req) | — | `lake build RTDB.Writer` plus the axiom audit; both Verus areas verify; NC-L1, NC-L2 and the Lean controls fail | r-w6 evidence |
| L3 | D4/D8 | `RouteHints`, `Deadlines`, DynamoDB default, file backend without latch; D-15, D-16, D-17 | `DIR/**` (EG-W5 under OD-LR6; else r-w9-retire-docs, req) | L0; OS-L1–OS-L4 | `cargo test --locked -p rtdb-directory`; DynamoDB Local run recorded by hand; G-L9; `git grep -n lease_expires_at_ms origin/main -- rust/crates/directory` empty | EG-W5-L3 |
| L4 | D4/D8 | `rtdb-placement` crate | `rust/crates/placement/**` (EG-W5, new); workspace `Cargo.toml`, `Cargo.lock`, `OWNERS.tsv` rows (**r-w0-infra**, req) | L0 | `cargo test --locked -p rtdb-placement`; G-L6 | EG-W5-L4 |
| L5 | D4/D8 | Contract `Active`: keeper Writer-guard refusal `Active{quiet_ms}`; `JournalError::Active`; session and outcome mapping; adapter → `ClaimRefusal::Active` | LK `src/stream/keeper/kernel.rs` (**w2-types-keeper**, req), `contract/src/next/**` (**w5-contract-rust**, req), `src/stream/writer/session.rs` (**w6-session**, req), `proposer/outcome.rs` (**w6-machines-rust**, req); RT `journal-logkeeper/**` (**w9-rtdb-adapter**, req) | OD-LR4; before LK switch S | `cargo test --locked -p journal-contract --all-features guarded_seal_refused_is_active`; Verus `kernel_keeper` and `kernel_outcome` verify; RT `cargo test --locked -p rtdb-tenure active_returns_to_follower` | LK and RT evidence |
| L6 | D4/D8 | Gateway cache, candidates, exclusions, single flight; D-9, D-10, D-11 | `M/gateway.rs`, `M/flight_gateway.rs`, `M/member_roster.rs` (delete), `M/control.rs` [M] | L1, L3, L4 | G-L2, G-L3; SC-L1, SC-L2, SC-L17 pass; NC-L5, NC-SCAN fail | EG-W5-L6 |
| L7 | D4/D8 | Claim-first activation and publish; `HolderActive`; `NotHolder{successor}`; registration | `M/agent.rs`, `M/control.rs`, `M/registration.rs`, `node/**` call sites [M] | L5, L6 | G-L4, G-L5; SC-L3–SC-L6, SC-L13 pass; NC-L3, NC-L4 fail | EG-W5-L7 |
| L8 | D4/D8 | Reconciler: planned moves, self-drain, marks, due wakes; D-7, D-12, D-14 | `M/reconciler.rs` (new), `M/admin.rs`, `M/main.rs`, `M/member_probe.rs` (delete) [M] | L7 | SC-L7–SC-L11 pass; NC-L16 fails | EG-W5-L8 |
| L9 | D4/D8 | Deadline arm and clear at every SO-L1 site | `M/agent.rs`, `db/src/multi/**` [M]; the site list (**r-w7-erase**, req) | L3, L7 | SC-L16 passes; NC-L14 fails | EG-W5-L9 |
| L10 | D4/D8 (item 22 blocks replay) | Retry classes, lane configuration, slot release in backoff; D-18 | `s3/src/lib.rs`, `storage/src/{io_lane.rs, remote.rs, remote_catalog.rs, reclaim/ledger/remote.rs}` (**r-w3-storage**, req) | — | `cargo test --locked -p rtdb-storage io_lane object`; G-L8; SC-L18, SC-L19 pass; NC-L11, NC-L12, NC-SLOWDOWN fail | r-w3-storage evidence |
| L11 | D4/D8 | `handoff` shell mapping (§2.6) | `server/src/multi/**` adapter wiring [M]; `rust/crates/adapter/**` call (**r-w11-adapter**, req) | L7 | SC-L20 passes; NC-L15 fails | EG-W5-L11 |
| L12 | D4/D8, after EG-W3's WK1 and OD-RS3 | FO1 | `RTDB/Liveness/**` (**r-w6-tenure**, req) | L1 in Lean | `lake build RTDB.Liveness` plus the audit; FO1's hypotheses named | r-w6 evidence |
| L13 | D7 | `read_cut`, `may_share`, `RTDB/Read/Cut.lean`, link area | `fold/src/read_cut.rs`; `RTDB/Read/Cut.lean`; `link/areas/read_cut/**` (**r-w2-fold**, req) | r-w2-fold's `readiness` | `cargo test --locked -p rtdb-fold read_cut`; `lake build RTDB.Read.Cut`; `run_area.py read_cut`; the Lean controls fail | r-w2-fold evidence |
| L14 | D7 | Stateless readers; D-5, D-13; reader routing; coalescer on `may_share`; adapter `head(Linearizable)` ballot-less and committed `read` for client principals | `node/src/multi_serving/**`, `db/src/multi/**`, `M/agent/warm.rs` [M]; `journal-logkeeper/**` (**w9-rtdb-adapter**, R-LK1); keeper scheduling (**w3-engine**, R-LK2) | L6, L13; OD-LR5; OS-L6, OS-L7 | G-L7; SC-L12–SC-L15, SC-L21 pass; NC-L6–NC-L10, NC-STALECUT, NC-READFENCE fail | EG-W11-L14 |
| L15 | Throughout | The scenarios and controls of §5 in the cell | `rust/crates/simulation/**` (**EG-W2**, after B1's transfer) | Each with its step | G-SIM closure with every SC-L cell; every NC-L fails at its oracle | Cell matrix |
| L16 | Retirement (EGL RD4) | D-19; MW §3, §4.2, §4.10 restated | Allium [M]; `dev/doc/rtdb-multi-writer-driven.md` (**r-w9-retire-docs**, req) | L1 | `check_retired_names.py`: `lease_expires_at_ms`, `confirm_suspicions`, `MemberLease`, `Touch`, `retry_activation`, `WriterClockAgreesWithKeepers` absent | r-w9 evidence |

**Order.** L0 → L1 ∥ L2 (readiness) → after EG-W3 and EG-W4 (D5/D6): L3 ∥ L4 ∥ L10 → L5 (before LK switch S) → L6 → L7 → L8 ∥ L9 ∥ L11 → L12 → (D7 slot) L13 → L14 → L16. L15 runs alongside every step.

**What changes for in-flight work.**
- **Multi lane or its transferee.** L1, L6–L9, L11 and L14 are new W8 items. Under the U23 moratorium (RTD:34), no new uses of `MemberLease`, the prober, `Touch` or `retry_activation`.
- **r-w6-tenure.** Its brief's Verus restatement of `member_probe` (r-w6 brief l.8) is dropped, not ported. It gains LR1–LR3 and FO1. No change to `plan`'s code.
- **r-w9-retire-docs.** Under OD-LR6(a) it hands `directory/**` to EG-W5 and keeps E19's `receiver_clock_step.rs` deletion by request.
- **r-w3-storage.** L10 is additive. `max_retries: 0` stays on the conditional-replace client.
- **LK w2-types-keeper, w5-contract-rust, w6-session, w6-machines-rust; RT w9-rtdb-adapter.** L5 adds one refusal variant before switch S. U11's "refusals form a set" (LKR:126 G3) admits it.
- **Bijection a-link.** Update BJR:73: the four `handoff_*` names exist in RT `Writer/Handoff.lean` (F7), so B38 can leave `proved-modulo-upstream` once Bijection's link cites them.

---

## 8. Owner decisions

| Id | Decision | Options | Recommendation and reason |
| --- | --- | --- | --- |
| **OD-LR1** | How unplanned failover starts. Amends EGL EG3.4 (EGL:145), NOTE D4.4 (NOTE:634) and NOTE:404-406 | (a) Demand-driven and claim-first: a gateway activates a deterministic candidate; the keepers arbitrate; the new holder publishes the route (§2.4). (b) A reconciler rewrites `preferred` from suspicion, probes and orchestrator events, then the candidate claims ([P]). (c) Gateways report suspicion to a reconciler, which claims, then records ([M]) | **(a).** A false suspicion of a live holder becomes invisible instead of a tenant outage or a needless handoff (NC-L3). Failover survives a full control-plane outage (SC-L10). Nothing marks nodes dead on the recovery path, which closes item 4. Damping is already at the keepers (L4). New EG3.4 text: "A failover is started by a request that cannot be served. The candidate claims under the keeper guard, then publishes the route. Planned moves are cooperative `Release` then `Activate`. Backoff and rates are policy." NOTE:404 becomes "a candidate's guarded claim succeeds"; NOTE:406's index is deleted. |
| **OD-LR2** | How gateways know routes. Amends EGL EG4.2 (EGL:156), NOTE D8.1 (NOTE:712) and OS1's Streams | (a) A bounded cache invalidated by replies, one keyed read on a miss, member queries on events plus a safety net; no feed. (b) The whole cell's map from DynamoDB Streams with snapshot and resync ([P], NOTE D8.1) | **(a).** It meets every observable clause of EG4 (SC-L1, SC-L2, SC-L17) with gateway memory bounded by configuration and no fan-out tier. (b) makes every gateway consume the region's whole route change stream to save one redirect per moved database per gateway. (Unverified external note, not load-bearing: AWS guidance limits concurrent readers per Streams shard.) New EG4.2 text: "A gateway consults the store only on a miss or a non-`Served` reply, for that one database. No component scans the route table." |
| **OD-LR3** | Route item key and writers. Amends EGL OS1 | (a) Key = org-qualified name, with an incarnation hint; written by the new holder after `Writable`. (b) Key = `database_id`; written by the reconciler | **(a).** The gateway has only the name; a `database_id` key needs a second mapping that is either the binding or another hint store. The holder is the only process that knows its claim succeeded. Interface to OD-EG6: names must be region-unique for cross-cell moves. |
| **OD-LR4** | Surface the guarded-seal refusal as `Active`. Reopens the joint U3 refusal encoding ("`Busy`/`Fenced`", LKD:68-69) and X25's classification of `Busy` as `Unavailable` (LKR:82) | (a) The keeper answers a Writer guard refusal `Active{quiet_ms}` (as it already does for Custody, LKK:520); `outcome` classifies a majority of them as `Active`; the contract gains `JournalError::Active{quiet_ms}`; RTDB maps it to `ClaimRefusal::Active`. (b) Keep `Busy` → `Unavailable` | **(a).** It aligns the keeper and contract with LK's own seal machine outcome (LKR:312) and RTDB's port, lets the session take the arm already written for it (TEN/session.rs:480-482), and lets gateways answer `HolderActive` instead of paging operators for a benign false suspicion. Safety is unaffected either way (S0). **Decide before LK switch S**, for the same reason as EGL RD5. |
| **OD-LR5** | Keeper read principal for stateless readers. Interface to OD-EG4 | (a) The genesis `readers` field names the cell's node role: any node of the cell may `Observe` and `read` the cell's streams. (b) Each reader node obtains the database's principal certificate on first read. (c) No stateless readers | **(a).** Confidentiality does not rest on keeper read admission: keepers hold RT-sealed frames, and plaintext needs `KeyService` authorization per database (RTR:343 LA-20). (b) puts certificate issuance on every cold read. (c) gives up EG8.5. Write isolation (EG16) is unchanged. |
| **OD-LR6** | Ownership of `rust/crates/directory/**`, held by r-w9-retire-docs (r-w9 brief l.8) | (a) Transfer to EG-W5; r-w9 keeps E19's `receiver_clock_step.rs` deletion. (b) r-w9 implements L3 on request | **(a).** L3 is a port redesign with tests, not retirement or documentation. One owner for the routing design avoids a split between gateway, store and port. |
| **OD-EG8** (restated, EGL:644) | Transfer the Multi lane's paths | — | **Transfer.** L1, L6–L9, L11 and L14 cannot start without it. |

**Not owner decisions** (design, recorded here): the fresh-read head mode (RT G5 settled it; EGL EG8.3's wording is corrected); the `handoff` mapping (§2.6, no kernel change); no body buffering (C12); no EventBridge stop events (C11); the separate deadline table (C13); no object-store kernel (C8); the reconciler having no leader.

**Not reopened:** RT U1 (journal epoch only); joint U3's guard rule (only its refusal encoding, OD-LR4); RT U2's single Λ; Bijection B36–B40, K9, K10 and D113(b).
