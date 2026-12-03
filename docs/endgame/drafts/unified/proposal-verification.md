# Unified design proposal: the verification and composition lens

2026-12-03. Draft for the design pass. It does not change `SPEC.md`, which governs. Where this draft disagrees with `SPEC.md`, it is a proposal to change `SPEC.md`, and section 10 lists each one.

**The lens.** Each primitive is one proof unit: a narrow interface, one safety law, one liveness condition. The system's guarantees are composition theorems whose premises are primitive laws only. A mechanism that needs a proof citing the internals of two mechanisms is a *join* (the README's J-rows, `README.md:47-70`). The aim is to leave no join that cannot be restated as "law A plus law B gives theorem T".

**Citations.** `LK` is `/Users/sachaichbiah/code/logkeeper`, `RT` is `/Users/sachaichbiah/code/rtdb`. "Landed" means the file exists on the working tree today. "Planned" means it is named in `README.md` §C or §D but does not exist yet.

---

## 1. Result in one page

Six primitives, one of which (P4) is reduced to an assumed managed service with no proof of its own, and one of which (P6) is bought rather than built.

| # | Primitive | One law (safety) | Proof unit | Status |
| --- | --- | --- | --- | --- |
| **P1** | **Log** | One history per log; it grows only at the head, and every record in it was appended under the tenure in force by that tenure's key | LK `Kernel/*`, `Contract/*`, `Takeover/Guard`, planned `Virtual/*` | Mostly landed |
| **P2** | **Write-once names** | A name is bound to at most one content over all time; a removed name is never bound again | RT `Reclaim/Safety`, `Erase/Keys`; LK archive laws (planned) | Landed in parts |
| **P3** | **Fold** | `read(c) = fold(H[..c])`: any root at or below `c` plus the log slice above it gives the same state on any process | RT `Core/Fold`, `Recovery/*`, `Read/Fresh`, `Repr/Catalog` | Mostly landed |
| **P4** | **Register table** | Per-key linearizable compare-and-set. Nothing more | None: an assumption (`A-table`) | Managed (DynamoDB) |
| **P5** | **Reconciler** | Its effects are a subset of {P4 compare-and-set, P1 operations the log guards, P2 creates, P2 removals under a verified grant}. So it can add no safety obligation | One small generic module (new), plus landed policies | New shape, landed policies |
| **P6** | **Identity** | A channel's peer key belongs to a live certificate naming `{node, cell, pool, role}` and nothing else | None: an assumption (`A-auth`) | Off-the-shelf CA |

**Three changes from the coordinator's starting proposal**, all for proof economy:
1. **P2's law is write-once, not "deletion only by a current-tenure grant".** The grant rule is a composition (P1 + P3 + P2), proved once as T4. This keeps P2 small enough that object files, archive slices, hint objects *and erasure key generations* are all instances of it.
2. **P4's law is only compare-and-set.** "Hints are inert" and "at most one live incarnation per name" are composition theorems (T2, T7), not laws of the table. A table with two laws is two proof units pretending to be one.
3. **Time is not a primitive.** Signed time is a P1 operation (`stamp`), and every other timer is either a keeper-local guard inside P1 (`q_W`) or the clock assumption `A-clock` used by one composition (Λ, T9).

**What this buys.** Of the 24 J-rows, 6 disappear, 7 move inside one primitive (no longer cross-mechanism), and 10 become a composition theorem, a composition rule or a P5 instance, each citing only primitive laws. One (J17) was only naming. New proof surface is two small modules (`Reconcile`, `Names`) and the composition file. Retired or never-built proof surface includes the access and issuance kernel, the activation kernel's move theorem, the object loglet, and the placer's per-queue laws (section 8).

---

## 2. The primitives

Each primitive is given as: interface, law, liveness, dependencies, failure behaviour, proof unit.

### P1. Log

**Interface.**

| Operation | Meaning |
| --- | --- |
| `genesis(ensemble, params, writer_scope, reader_scope)` | Create the first segment of a log. Scopes are `{cell, pool}` |
| `claim(Quiet{q_W})` / `claim(Expect{p})` | Seal at a higher epoch; record the claimer's key digest in the tenure. Guarded or unguarded (`SPEC.md:376-396`) |
| `append(records)` | Commit at a quorum of the tail segment under the current tenure |
| `extend(next_genesis)` | Seal-and-extend onto a new segment (`SPEC.md:168-184`) |
| `trim(through)`, `end()` | Writer-only floor; terminal record |
| `read(range)`, `head_lin()` | Committed reads from keepers or the archive; linearizable head |
| `stamp(challenge)` | Signed time from an ensemble (`SPEC.md:654`) |
| `archive_cut()` | The confirmed archive cut, for `ack_after_archive` (`SPEC.md:202`) |

**Law L1 (one tenure).** For each log there is one committed history. It only grows at the head (records below a trim are forgotten, never changed). Every record in it was committed under the tenure in force at its commit, over a channel whose peer key matches that tenure's recorded digest.

**Liveness.** A record commits if a majority of the tail segment's ensemble is reachable and the tenure's holder keeps sending. A claim succeeds if a majority is reachable and, for a guarded claim, each of them has seen no tenure activity for `q_W`.

**Depends on.** Keepers on local NVMe (the cost floor); P6 for channel identity; P2 for its own cold tier (archive slices and witnessed hint objects); a keeper-local monotonic clock for `q_W` only.

**Failure behaviour.** Below a majority: appends and claims stop for that segment's logs, archived positions survive (`SPEC.md:225`). A wrong hint object costs one extra round (`README.md:51`). Refusals are typed and definite only when no keeper may have accepted (J16; LK `Contract/Refinement.lean:209` `definite_classification`).

**Proof unit (reuse).**
- Landed: one history and stability, LK `Kernel/System.lean:259` (`committed_stable`), `:268` (`Chosen.prefix`), `:423` (`issued_only_after_seal`); refinement to the contract, `Contract/Refinement.lean:158` (`kernel_refines_contract`); the guard window, `Takeover/Guard.lean:186` (`guarded_writer_quiet_window`) and `Kernel/Laws.lean:594` (`competing_writer_promise_requires_idle`); custody confinement, `Kernel/Laws.lean:279`; trim, `Kernel/Laws.lean:297`; signed time, `Time/Stamp.lean:73` (`stamp_bound_sound`); declared loss, `Attest/Salvage.lean:109`.
- Planned (already in the plan, unchanged): `Virtual/*` VS0–VS12, VR1; KK-A1–A6 over scopes; AR1–AR5 (`README.md:438-455`).
- RTDB's view of L1 is one premise, `A-log`, discharged by CAP1 over VR1 (`README.md:452-455`), and consumed by RT `Writer/Safety.lean:21` (`one_effective_tenure`) and `:30` (`acks_survive_takeover`).

**Why it is one primitive and not two (log + authority).** Authority and order are the same fact in the keeper step: `FenceAdmits ∧ GuardAdmits ∧ key match` are conjuncts of one grant (`README.md:442`, KK1′). Splitting them would recreate the join that OD-SP1 removed (J2, J3, J10).

### P2. Write-once names

**Interface.** `create(name, bytes) → Created | Exists(digest)`; `get(name)`; `list(prefix)`; `remove(name, &VerifiedGrant)`.

**Law L2 (write-once).** Over all time, each name is bound to at most one content. After `remove`, the name is never bound again.

**Instances.** Data files and catalog pages (RTDB), archive slices and witnessed hint objects (LK), and **erasure key generations** in the key vault. Key generations fit the same law: `RT verification/rtdb/RTDB/Erase/Keys.lean:68` (`key_never_recreated`) is L2 for the vault, and LK's "never re-created after forgotten" (G7, `README.md:401`) is L2 for segments.

**Liveness.** A create completes if the store is reachable and the caller's session is in scope.

**Depends on.** The managed object store (`If-None-Match: *`), STS sessions scoped by pool prefix (`SPEC.md:534`), P6. The vault instance depends on KMS.

**Failure behaviour.** Store down: creates and cold reads stop; P1 commits continue until `U` refuses (`SPEC.md:691`).

**Proof unit (reuse).** RT `Reclaim/Safety.lean:15` (`grant_iff_unreachable`), `:76` (`granted_never_rereferenced`); `Erase/Keys.lean:68`; planned CO-1 `no_overwrite_reachable` (`README.md:470`). The physical guarantee (the backend honours `If-None-Match`) is assumption `A-obj`, as today.

### P3. Fold

**Interface (pure).** `absorb(live, batch)`; `admit(Announce)` with `image_complete`; `install(root, suffix)`; `publish(catalog, Publication) → Applied | Refused`; `read_cut(basis, head)`; `plan_unreachable(catalog, ledger)`; `trim_bound(announces)`.

**Law L3 (fold exactness).** For any committed history `H` and cut `c`: for every root `r` admitted at or below `c`, `install(r, H(r.through, c]) = fold(H[..c])`. The function is pure, so the same inputs give the same answer on any process.

**Liveness.** None of its own: it is total and terminating. Its inputs' availability is P1's and P2's.

**Depends on.** Nothing at run time. Its inputs come from P1 (log slices) and P2 (files and pages).

**Failure behaviour.** Refuses (`install_refuses_cleanly`), never answers wrongly.

**Proof unit (reuse).** Landed: RT `Core/Fold.lean:20` (`fold_append`), `:51` (`replay_from_exact`); `Recovery/Install.lean:125` (`replay_suffix_from_checkpoint`), `:88` (`install_refuses_cleanly`); `Recovery/Image.lean:77` (`certified_restore`); `Read/Fresh.lean:15` (`fresh_read_covers`); `Repr/Catalog.lean:167` (`publish_fn_sound`). Planned: FL-1–FL-5, CB-1–CB-6, PL-1–PL-3, CU1–CU7, TM-1, TM-2 (`README.md:461-470`). Compaction, the catalog, lookups and time maps are all inside P3.

### P4. Register table

**Interface.** `get(k)`, `put_if(k, expected_version, v)`, `delete_if(k, expected_version)`, and one secondary index for due deadlines.

**Law (assumption `A-table`).** Each key is a linearizable register with compare-and-set. No cross-key atomicity is assumed.

**Key classes.** Routes, members, deadlines, name lifecycle. They share the interface and the store, and differ only in which compositions may read them (rule R2, section 3).

**Liveness.** The managed service is reachable.

**Depends on.** The managed table only.

**Failure behaviour.** Reads fall back to bounded caches; writes wait. Serving, commits and failover continue (`SPEC.md:687-695`).

**Proof unit.** None. It is an assumption, and only T7 (names) cites it. Every other theorem must hold with P4 values replaced arbitrarily (T2).

### P5. Reconciler

**Interface.** `observe() → Obs`; `plan(Obs) → [Act]` (pure); `act(Act)` (idempotent, rate-limited per class).

**Law L5 (no new authority).** Every `Act` is one of: a P4 compare-and-set; a P1 operation (`claim`, `extend`, `trim`, `end`, `append` of a record the holder judges); a P2 `create`; a P2 `remove` under a `VerifiedGrant`. No `Act` writes anything else.

**Consequence.** A reconciler's safety is inherited: any safety theorem of the system holds for every interleaving of `act`s, because it already holds for arbitrary callers of those operations (LK S0 quantifies over arbitrary claimers, `README.md:504`). So no policy needs a safety proof.

**Liveness.** Under a quiescent environment, a policy whose `plan` is idempotent and whose acts are rate-limited converges in a number of rounds bounded by configuration. This is tested by the simulation (O-Churn), not proved.

**Instances.** The placer, the keeper pool manager, the custodian, the per-holding tenure agent (`plan` in RT `rust/crates/tenure/src/policy.rs:24`), the collector, the archive uploader, the flush policy and the serving watchdog.

**Depends on.** P4 for observations; P1, P2 for acts.

**Failure behaviour.** Down: no new wakes, moves, extends after keeper loss, or collections. Serving and failover continue.

**Proof unit.** A new, small `Reconcile.lean` in RT (one generic theorem: an effect set closed under L5 preserves any invariant preserved by arbitrary callers of P1, P2, P4), plus the landed policy laws: LK `Takeover/Decide.lean:358` (`no_duel`), `:265` (`no_useless_seal`); RT `Writer/Policy.lean:42`, `:71`, `:77` (`no_periodic_action`).

### P6. Identity

**Interface.** `present(cert)`; `verify(chain) → {node, cell, pool, role, not_after}`; `renew()`.

**Law (assumption `A-auth`).** A channel's peer key is held by the subject of an unexpired certificate under the region root. A certificate names `{node, cell, pool, role}` and never a database.

**Liveness.** Renewal succeeds while the CA is reachable; running nodes serve through a CA outage for the remaining `T_cert` (`SPEC.md:542-548`).

**Depends on.** A CA (managed) and its key store.

**Failure behaviour.** No new certificates. Running nodes serve until expiry, and release before it (`SPEC.md:548`).

**Proof unit.** None beyond the assumption. The pool-scope check that a certificate admits is P1's (KK-A at keepers), P2's (session policy) and the key service's. RT `Access/*` (planned, `README.md:473`) shrinks to SC-P1 and BR1″ as compositions (section 8).

---

## 3. Composition rules

Each rule is a structural gate, checkable by `git grep` like `README.md:558-578`.

| Rule | Statement | Gate (sketch) |
| --- | --- | --- |
| **R1 Authority** | Only P1 decides who may write or remove. No kernel takes a P4 value as a premise of a write | No P4 client crate in `tenure`, `fold`, `reclaim`, `index`, LK `src/stream/keeper` (extends G-SP2, G-SP4) |
| **R2 Hints** | P4 is read by routing, placement and lifecycle only. Only T7 (names) cites a P4 value in a safety proof | `rtdb_names` and route types appear only in `names/**`, `placement/**`, `multi/src/{router,placer}.rs` (extends G-SP4) |
| **R3 Durable bytes** | Durable state is in P1 or P2. Every process except keepers keeps none that safety needs | No local persistence outside caches and spill in `node`, `multi`, `maintenance` |
| **R4 Background** | Every loop that acts without a client request is a P5 instance: pure `plan`, acts from L5's set | Each loop module calls only `plan` and the act port (extends `README.md:536-557` shells) |
| **R5 Refuse first** | Every effectful operation takes an `&Admitted` | G-SC4 (existing) |
| **R6 One decider per count** | Each count (nodes, workers, keepers, routers) has one P5 policy or one external target tracker, never two | J21, NC-TWO-DECIDERS (existing) |

---

## 4. Composition theorems

These are the system's guarantees. Each cites only primitive laws and named assumptions.

| # | Theorem | Premises | EG | Reuses |
| --- | --- | --- | --- | --- |
| **T1** | **One write authority.** Batches of an incarnation commit only under its newest tenure, by that tenure's key | L1 | EG1 | RT `Writer/Safety.lean:21`, `:30`; LK `Kernel/System.lean:259` |
| **T2** | **Hints are inert.** Every theorem except T7 holds with P4 values replaced arbitrarily | R1, R2, L5 | EG4 | Planned TR3 `Trace.hints_inert` (`README.md:476`) |
| **T3** | **Exact reads at a cut, from any node.** `read(c)` equals `fold(H[..c])` or refuses | L1, L2, L3 | EG8 | `Read/Fresh.lean:15`; planned CU1–CU7 |
| **T4** | **Removal is safe.** An object is removed only if unreachable from every root in H at or above the trim bound | L1 (grant epoch is the tenure's; key is the tenure's), L3 (`plan_unreachable`), L2 (a removed name is never re-bound, so never re-referenced) | EG6 | `Reclaim/Safety.lean:15`, `:76`; planned GR1, GR2 |
| **T5** | **Forget is safe (J6).** A forgotten segment lies below the older recovery root, so no install, replay or walk needs it | L1 (forget conjuncts), L3 (`trim_bound`, K = 2) | EG13 | Planned KK23, AR2; RT G6 |
| **T6** | **Failover is safe and bounded.** Safety is T1. The bound has no data-size term | L1 (guard), L3 (install from top page), P5 liveness | EG3 | Planned FO1 (`README.md:472`) over landed `Takeover/Guard.lean:130` |
| **T7** | **One live incarnation per name.** At most one incarnation of a name has an un-`End`ed log | A-table (CAS), L1 (`End` is terminal) | EG1 (names) | RT `Multi/Activation.lean:81` (`one_active_incarnation`), reused with the registry CAS as the transition |
| **T8** | **Erasure.** After key generation `k` is removed, no copy under `k` is readable | L2 (vault instance), the inventory | EG18 | `Erase/Physical.lean:16`, `:109`; `Erase/Keys.lean:68` |
| **T9** | **Λ-dependent reads stop within Λ of fencing** | L1 (`head_lin`), A-clock | EG22 | `Serve/Lease.lean:40` (`stale_service_bounded`) |
| **T10** | **Serving does not depend on the control plane.** The serving and failover paths reference only P1, P2, P3, P6 | The dependency table (section 7) as a structural gate | EG2 | Gates G-SP2, G-SP4 |
| **T11** | **Bounded by configuration.** Holder memory, keeper state per stream, failover, wake and fork cost have no data-size term | L3 (`tail_bounded`), L1 (quota per segment) | EG3, EG5, EG13, EG14 | Planned TB-1, PW2, FO1; O-Size twins |

**T7 in full** (the only theorem that cites P4):
- `create(name, inc)`: `put_if(name, absent | Dropped → Live(inc))`, then `genesis(inc)`.
- `drop`: `put_if(Live(inc) → Dropping(inc))`; `end(inc)` on P1; `put_if(Dropping(inc) → Dropped)`.
- Invariant: if `name ↦ Live(i)` or `Dropping(i)`, every other incarnation of `name` has an `End`ed log. `Dropped` is reached only after `end` commits, and only `Dropped | absent` admits a create. Linearizability per key (A-table) plus L1's terminal `End` give the preservation step; `one_active_incarnation` gives the induction.

---

## 5. Every current mechanism as a composition

`SPEC.md` §3 components and every named mechanism. "Kind" is one of: primitive internal, composition, P5 policy, deleted, merged, deferred.

### 5.1 Components

| Component (`SPEC.md:88-100`) | Becomes | Kind |
| --- | --- | --- |
| Keeper | P1 implementation | Primitive |
| Node | P1 client + P3 + P5 tenure agent; stateless (R3) | Composition |
| Worker | P3 merge + P2 creates; result enters only through a holder's P1 append | Composition |
| Router | `route_step` over P4 route keys and node verdicts; a mode of the one binary | Composition (no safety role) |
| Placer | P5 policy "placement" | Merged into the reconciler |
| Issuer | P6, off the shelf | Deleted (bought) |
| Name registry | P4 key class `name/*` + T7 | Merged into P4 |
| Route store | P4 key class `route/*` | Merged into P4 |
| Members, deadlines tables | P4 key classes `member/*`, `due/*` | Merged into P4 |
| Object storage | P2 backend | Primitive |
| KMS | P6 backend; P2 vault backend | Primitive backend |
| Pool manager (`SPEC.md:229`) | P5 policy "keepers" | Merged into the reconciler |
| Custodian (`SPEC.md:232`) | P5 policy "parked heads" | Merged into the reconciler |

### 5.2 Mechanisms

| Mechanism | Composition | Safety cites |
| --- | --- | --- |
| Segments, `Extend`, chain seal (`SPEC.md:142-184`) | Inside P1 | L1 (VS1–VS12) |
| Witnessed hint objects (J5) | P1 internal, stored as P2 creates | L2; VS7 |
| Trim, archive, forget (`SPEC.md:206-225`) | P3 `trim_bound` → P1 `trim` → P1 archive (P2 creates) → P1 forget | T5 |
| `ack_after_archive` | P1 `append` acknowledged when `archive_cut() ≥ pos` | L1 |
| Flush cut and `Announce` (`SPEC.md:279-290`) | P3 `absorb`/freeze → P2 creates → P1 `append(Publish…, Announce)` admitted by P3 | L2, L3 |
| Compaction (`SPEC.md:309-316`) | Worker: P2 reads, P3 merge, P2 creates. Holder: P3 `publish` judgement, P1 append | L1, L2, L3 |
| Collector (`SPEC.md:348-355`) | P5 instance in the holder: P3 `plan_unreachable` → grant signed by tenure key → P2 `remove` | T4 |
| Reads at a cut, fresh reads (`SPEC.md:318-329`) | P1 `head_lin` or token floor → P3 `read_cut` over P2 pages and P1 slice | T3 |
| Λ serving lease | P1 `head_lin` + A-clock | T9 |
| Signed time | P1 `stamp` on the anchor journal | LK `Time/Stamp.lean:73` |
| Claim, guard, failover (`SPEC.md:374-428`) | Section 6.1 | T1, T6 |
| Gray-failure watchdog (J22) | P5 tenure agent input `stalled`; release is a P1 op | T1 (release is always safe) |
| Planned move, drain (`SPEC.md:430-436`) | Section 6.4 | T1 |
| Park, wake (`SPEC.md:440-466`) | Sections 6.2, 6.3 | T1, T5, T11 |
| Fork, restore (`SPEC.md:331-346`, `:578-583`) | Section 6.5 | T3, T4, T7 |
| Drop | Section 6.7 | T7 |
| Erasure (`SPEC.md:357-366`) | Section 6.6 | T8 |
| Standby hint (`SPEC.md:414`) | **Computed, not stored**: `rendezvous(d, members \ zone(preferred))[0]` | None (T2) |
| Rendezvous fallback over members | P4 `member/*` read + `rendezvous` | None (T2) |
| Route preamble and verdicts (J4) | Node replies to `route_step`; hint | None (T2) |
| Admission and refusals (`SPEC.md:598-619`) | R5; `limits_nested` checked at load | TB-2 (non-safety) |
| Fair share (DRR) | Local scheduling inside P1 keepers and nodes | None |
| Scaling deciders, deploy drains (`SPEC.md:630-644`) | External target tracking (counts) + P5 placement policy (drains) | None (R6) |
| Node certificates, renewal | P6 | A-auth |
| Pool isolation (`writer_scope`, `reader_scope`) | P1 genesis fields checked against P6 subject; P2 session prefix; vault by pool | L1 (KK-A), A-auth |
| Live reconfiguration family (J24) | P1 internal; deleted at W6-9 as planned | — |
| Object-storage log backend (OD-EG7) | **Deferred** | — |
| Many cells, region placer, cross-cell move | **Deferred**; `cell` stays in scopes so no migration later | — |

---

## 6. Sequences as compositions

Notation: each step names its primitive operation. "Safe by" names the law that makes a crash or duplicate after that step harmless.

### 6.1 Unplanned failover

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Router: preamble to P4 `route.preferred` fails, or `NotHolder{None}`, or `NotServing{stalled}` | T2 |
| 2 | Router: `Activate{d}` to the computed standby, else next by `rendezvous(d, P4 member/*)` | T2 |
| 3 | Candidate (P5 tenure agent): two-path check, `admit`, then P1 `claim(Quiet{q_W})` | L1: keepers decide; `Active` is a refusal with no effect |
| 4 | On grant: P1 `read` from the newest `Announce`, P3 `install`, catch up | L3 |
| 5 | Serve | T1 |
| 6 | Background: P5 placement records `route.preferred := self` by P4 `put_if` | T2 |

No P4 write, CA call or registry read is on steps 1–5. Bound: `SPEC.md:428`, no data-size term (T6).

### 6.2 Park

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Holder: flush cut, P2 creates, P1 `append(Publish…, Announce A₁)`, P1 `append(Announce A₂)` | L2, L3 |
| 2 | P1 `trim(A₁)` (K = 2) | T5 |
| 3 | P1 release (`claim` by the next holder will be `Expect{self}`) | L1 |
| 4 | P5 placement: P4 `put_if(route.state := Parked)` | T2 |

While parked: nothing acts per database. The keepers policy (P5) extends the head segment off a lost keeper, event-driven, by P1 `extend` under custody (LK `Kernel/Laws.lean:279`).

### 6.3 Wake

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Router miss or `due/*` item → P5 placement picks a node by headroom | T2 |
| 2 | P4 `put_if(route := {preferred, Placed})` | T2 |
| 3 | Node: P1 `claim(Expect{p})`, walking from the witnessed hint | L1; VS12 bounds the walk |
| 4 | P1 `read` two-record tail; P3 `install` from the top page | L3; T11 |
| 5 | Serve | T1 |

Step 3 does not depend on step 2: a node that claims without a route is safe (T2) and is recorded later. This lets a wake proceed by the rendezvous fallback when placement is down, which removes the stated limit at `SPEC.md:466` (proposal, section 10, item 4).

### 6.4 Planned move within a pool

1. P5 placement: P4 `put_if(route.preferred := c)`.
2. Holder: on `Unprefer`, P1 release.
3. `c`: P1 `claim(Expect{p})`.

If step 2 never happens, nothing else does; the move never becomes a takeover (`SPEC.md:436`). **Pool move:** step 2 is preceded by P1 `extend` naming the new pool in `writer_scope`, by the current holder. **Cell move:** deferred.

### 6.5 Fork and restore

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Parent holder ensures an `Announce` at `s` (flush or wake) | L3 |
| 2 | P1 `append(Fork{child, s})` on the parent | L1 |
| 3 | P1 `genesis(child)` with image = parent top digest | L2 (pages are shared, never changed) |
| 4 | Fork to a name: T7 `create` | T7 |
| 5 | Release of parent files: child's ledger lists reached ancestors; parent's collector pulls (P5) | T4 (FP-1–FP-4, planned) |

**Restore** = fork at the cut (1–3), then P1 `end(inc)`, then P4 `put_if(name: Live(inc) → Live(inc'))`. T7 holds because `end` precedes the compare-and-set.

### 6.6 Erasure

1. Holder: P1 `append(ERASE …)`; P3 applies its logical meaning (RT X6, X7).
2. P5 key policy: P2 `remove(key_gen, grant)` in the vault, after every rewrite under the new generation is in P1/P2.
3. Receipt issued after every inventory row is confirmed, including replica vaults.

Safe by T8. The only erasure-specific timer is `δ` (`SPEC.md:661`).

### 6.7 Drop

1. P4 `put_if(Live(inc) → Dropping(inc))`.
2. Any in-scope node: P1 `claim` if needed, then P1 `end(inc)`. Fresh reads see `End` through `head_lin` (T3).
3. P4 `put_if(Dropping(inc) → Dropped)`. A crash between steps is finished by a P5 lifecycle policy that re-runs the idempotent step for any `Dropping` key.
4. Bytes: crypto-shred the incarnation's key generations (6.6); P2 objects become collectable.

---

## 7. Dependency table

`●` hard dependency (safety or progress stops), `○` progress only, blank none.

| Needs → / Path ↓ | P1 keepers | P2 object store | P3 | P4 table | P5 reconciler | P6 CA |
| --- | --- | --- | --- | --- | --- | --- |
| Commit (awake) | ● | ○ (until `U`) | ● | | | ○ (until `T_cert`) |
| Read at head / at a cut | ● (slice) | ● (pages) | ● | | | ○ |
| Failover | ● | ● (install) | ● | ○ (router cache only) | | ○ |
| Wake | ● | ● | ● | ○ (proposal: fallback) | ○ | ○ |
| Park | ● | ● | ● | ○ | ○ | ○ |
| Fork | ● | ● | ● | ○ (name) | | ○ |
| Create, drop, restore | ● | | | ● (T7) | ○ | ○ |
| Keeper replacement | ● | ○ (archive) | | | ● | ○ |
| Erasure | ● | ● (vault) | ● | | ● | ○ |

**Primitive-to-primitive.** P1 → P2 (cold tier), P6. P2 → P6 (sessions). P3 → none. P4 → none. P5 → P1, P2, P4. P6 → none. The graph is acyclic, and no arrow points at P5 or P4 from a serving path (T10).

---

## 8. Proof surface: reused, new, retired

### 8.1 Reused (no change beyond what is already planned)

LK `Kernel/*`, `Contract/*`, `Takeover/{Guard,Decide}`, `Time/Stamp`, `Attest/*`; planned `Virtual/*`, KK-A. RT `Core/Fold`, `Recovery/*`, `Read/Fresh`, `Repr/Catalog`, `Writer/{Safety,Policy,Tenure,Handoff}`, `Serve/Lease`, `Reclaim/*`, `Erase/*`; planned FL, CB, PL, CU, TM, GR, FP, FO1, PW1–PW3.

### 8.2 New

| Module | Content | Size |
| --- | --- | --- |
| RT `System/Reconcile.lean` | L5's generic theorem | One theorem over the effect set |
| RT `Multi/Names.lean` | T7, instantiating `Multi/Activation.lean:81` | One invariant, three transitions |
| RT `System/Unified.lean` | T1–T11 as one composition file citing only P-laws | Restates `RTDB.System.Multi.guarantees` premises |

### 8.3 Retired or never built

| Item | Where | Why |
| --- | --- | --- |
| `Access/Issue.lean` IS1″, IS5, BR2 as proofs | Planned, `README.md:473` | Bought CA (P6); IS1″ becomes a CA template check; SC-P1 and BR1″ become T-compositions over KK-A and session policy |
| `rtdb-issuer`, `rtdb-identity` crates | `README.md:552` | P6 off the shelf |
| A-MOVE `move_keeps_binding` | Planned, `README.md:472` | No binding moves (OD-SP3); trivially true, delete |
| `Multi/Activation.lean` activation-specific parts (`ack_after_binding`, `publish_without_end`) | RT `Multi/Activation.lean:101`, `:118` | No activation streams (OD-SP3). `one_active_incarnation` is kept and reused |
| `Loglet/Object.lean` LO1–LO4; Verus `loglet_object`; the object-loglet timing law | Planned, `README.md:450` | Deferred (candidate 6) |
| Placer per-queue laws, `standby` queue, standby re-pick | `README.md:256`, W5-2, W5-5 | One prioritized queue; standby computed |
| Region placer, cross-cell move proofs and gates | W12-1, W12-2 | Deferred (candidate 7) |

---

## 9. J-rows under the primitive set

| J | Fate | Why |
| --- | --- | --- |
| J1 vocabulary | **Replaced** by section 2's table | Authority = L1; everything else is a P4 hint or a P6 fact |
| J2 standby leaf | **Gone** (OD-SP2) | Failover is P1 `claim` + T2 |
| J3 route feed, issuer view | **Gone** | P6 reads no route; P4 has no feed |
| J4 preamble | **Inside the router composition**, no safety role | T2 |
| J5 hint objects | **Inside P1** (uses P2) | VS7 |
| J6 chain vs root and trim | **Composition T5** | L1 + L3 |
| J7 park and wake | **Composition** (6.2, 6.3) | T1, T5, T11 |
| J8 admission | **Rule R5** + configuration check | Non-safety |
| J9 journals per cell | **Inside P1** (genesis parameter) | — |
| J10 genesis principals | **Gone**: P1 scopes + P6 subject | KK-A |
| J11 TLA for extend | **Inside P1** | Unchanged |
| J12 fresh head | **Composition T3** | L1 + L3 |
| J13 reconciler and placer | **P5** | L5 |
| J14 paged catalog | **Inside P3** | — |
| J15 worker scaling | **Gone** (external target tracking, R6) | — |
| J16 refusal classes | **Inside P1** interface | `definite_classification` |
| J17 identifiers | Naming only | — |
| J18 principal landing order | **Inside P1** plan (W8-14) | — |
| J19 binder | **Gone** (OD-SP3) | T7 |
| J20 issuer scope | **Gone** (P6 bought) | — |
| J21 one decider | **Rule R6** | — |
| J22 gray failure | **P5 instance** + L1 | Release is always safe |
| J23 grants | **Composition T4** | L1 + L2 + L3 |
| J24 reconfiguration migration | **Inside P1** | — |

Count: gone 6 (J2, J3, J10, J15, J19, J20); inside one primitive 7 (J5, J9, J11, J14, J16, J18, J24); composition theorem, rule or P5 instance 10 (J1, J4, J6, J7, J8, J12, J13, J21, J22, J23); naming 1 (J17). Total 24.

---

## 10. Proposed changes to `SPEC.md`

Each is a proposal for the owner, not a decision.

1. **One reconciler with policies** (candidate 1). The placer, the keeper pool manager and the custodian become policies of one P5 engine. The engine lives in LK (Logkeeper must run without RTDB); RTDB adds its placement and lifecycle policies. Policies stay in the repository whose laws they use.
2. **One prioritized queue with per-class rate limits** (candidate 2, `SPEC.md:766`). Classes keep separate token buckets so that a wake storm cannot starve due deadlines or drains; priority only orders within the budget.
3. **One register table** (candidate 3), with four key classes and rule R2.
4. **Wake may fall back to rendezvous when placement is down.** Section 6.3 shows the claim is safe without the route write. This removes the stated limit "parked databases stay parked while the placer is down" (`SPEC.md:466`), at the cost of a possibly less balanced pick. It still needs the table for members, or the router's cached member list.
5. **The standby is computed, not stored.** Drops the `standby` attribute's writer and its re-pick queue. Rendezvous spreads standbys across nodes by construction, so NC-STANDBY-CONCENTRATE becomes a property of the hash.
6. **Off-the-shelf CA** (candidate 4). SPIFFE/SPIRE or AWS Private CA issuing short-lived node certificates with `{node, cell, pool, role}` in the URI SAN.
7. **One binary with modes** (candidate 5): `keeper` stays LK's binary; `node`, `worker`, `router`, `reconciler` are modes of one RTDB binary.
8. **Defer the object-storage log backend** (candidate 6) and **defer many cells** (candidate 7). Keep `cell` in `writer_scope` now, so no data migrates later.
9. **Keep the router as a mode** (candidate 8). See section 11.

---

## 11. Trade-offs, stated plainly

| Choice | Gives | Gives up |
| --- | --- | --- |
| P2 law is write-once only | One law covers files, archive, hints and keys | The grant rule must be proved as a composition (T4), not assumed |
| P4 as an assumption with no proof | No proof work for routes, members, deadlines | T7 rests on a managed service's linearizability (A-table); a DynamoDB anomaly could create two live incarnations of a name. The log still has one writer per incarnation |
| Names in the same table as hints | One store, one client, one outage class | One key class is not a hint. R2 must be enforced by gates, or a future change may cite a route value in a proof |
| One reconciler | One engine, one shape theorem, one rate limiter | One process's bug or crash stops placement and keeper repair together; mitigated by running it per cell with several replicas whose acts are idempotent |
| One prioritized queue | Fewer moving parts | Needs per-class budgets anyway, or low classes starve. The saving is in code, not in configuration |
| Off-the-shelf CA | Deletes the issuer, its KMS integration and its proofs | Vendor coupling; attestation is the vendor's (SPIRE node attestors or IAM); per-certificate cost scales with nodes × renewals (independent of databases); verify pricing and limits before deciding |
| Computed standby | No standby writes or queue | Warm caches are lost whenever membership changes the hash; a standby cannot be steered away from a hot node except by excluding it from members |
| Wake by fallback | Wake survives a placer outage | Picks are not headroom-aware; bounded by node admission (`admit(Wake)`), which still refuses |
| Defer loglet | Removes LO1–LO4 and one timing law | Parked databases keep a head segment on keepers. Per-stream keeper state is bounded by configuration, but the count of parked heads grows with the number of databases, which is a cost, not a correctness issue |
| Defer many cells | Removes the region placer and cross-cell moves | A cell is the blast radius for every database until W12 |
| Keep the router | Pool is resolved before any node is reached; nodes stay pool-confined | One more tier to scale (stateless) |

---

## 12. Open questions

1. **Is A-table acceptable as the only premise of T7?** The alternative is a name log on the anchor journal, which OD-SP3 rejected as the binder. This draft keeps OD-SP3 and states the premise.
2. **Where does the P5 engine live?** In LK (so Logkeeper runs alone) or in a tiny shared crate both repositories depend on.
3. **Drop the router (candidate 8)?** Under this lens it changes no proof. The open cost is operational: a client must reach a node of the right pool, which needs either a per-pool endpoint (exposes the pool in DNS) or a pool-agnostic first hop, which is the router. Recommend keeping it as a binary mode.
4. **Should the archive hint objects move into P4?** It would delete one P2 instance, but make P1 depend on RTDB's table. This draft says no.
5. **Can Λ go?** If every read that depends on the node's view also checks `head_lin`, T9 and A-clock leave the read path. That costs one keeper round per such read. Measure before deciding.
6. **Wake by fallback (proposal 4):** is an unbalanced pick during a placer outage acceptable, given node admission still refuses?
7. **CA choice:** SPIRE (self-run, attestation-rich) or AWS Private CA short-lived mode (managed, IAM-based). Both satisfy A-auth; the difference is operations and cost.
8. **TR3 `hints_inert` scope.** T2 needs the trace checker to substitute arbitrary P4 values. Confirm the planned `Trace/**` can express that, or state T2 as a structural gate only.
