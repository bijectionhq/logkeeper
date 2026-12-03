> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

# Endgame guarantees, converged (EG1 onward)

2026-12-02. This file converges three independent drafts:
- **[M]** `drafts/00-guarantees-minimal.md`;
- **[O]** `drafts/00-guarantees-operator.md`;
- **[P]** `drafts/00-guarantees-proof.md`.

Every claim the drafts dispute was re-checked through git at `origin/main` after `fetch`. Nothing was built, run or modified, and this is the only file written.

| Repo | Pin read | Abbreviations |
| --- | --- | --- |
| Logkeeper | `aaf74a11a1` (the cited docs are unchanged since `c9b1008347`) | **NOTE** = `docs/design-issues-2026-12-02.md`; **RES** = `docs/research/serverless-database-design-inspirations.md`, `RES/notes/<file>`; **LKR** = `verification/kernel/README.md`; **LKD** = `verification/kernel/DECISIONS.md` |
| RTDB | `94562d64e2` (the cited docs are unchanged since `5b3227b9e7`) | **RTR** = `verification/kernel/README.md`; **RTD** = `verification/kernel/DECISIONS.md`; **RTF** = `…/5-fencing.md`; **RTT** = `…/3-temporal.md`; **RTE** = `…/6-erasure.md`; **UL** = `…/UNIFIED-LEAN.md` |
| Bijection | `768556f49c` (design-3 is unchanged since `dc45124b3c`) | **BJR** = `verification/kernel/design-3/README.md`; **BJD** = `verification/kernel/DECISIONS.md`; **BJ-ERASE** = `verification/lean/Bijection/Laws/Holds/Erase.lean`; **BJ-SEC** = `llm-wiki/wiki/storage-engine-contract.md` |

Citation form: `DOC:line`. The NOTE has not changed since the drafts were written: its last commit is `3491db3b`.

---

## 0. Result in brief

1. **Most of the endgame is already settled kernel content. The code contradicts it.** All three drafts agree, and the repositories confirm it:
   - the journal epoch is the only safety fence (RTD:12 U1; LKR:125 G2);
   - takeover is decided by the keeper quiet guard (LKD:65; RTF:42);
   - the storage root is `Announce` in `H` (RTR:207);
   - compaction proposes and the writer accepts (RTR:57 X14);
   - retention is reachability (RTD:16 U5);
   - erasure is already crypto-shredding by key generation (RTE:30-31; RTE:112 DEC-E1);
   - the placement and authority rule is "decide anywhere, enforce in two places" (RTF:209).

   The shells break these laws. Examples are the 2 s member lease that cancels every holding (RT `rust/crates/multi/src/lease.rs:17,153-154`) and the directory's `failed` latch (RT `rust/crates/directory/src/lib.rs:759-776`). Multi has never compiled or run its tests (RT `rust/implementation-status.json:7-9`).
2. **Four new safety cores are forced:**
   - the **segment chain** (D1, EG10);
   - **per-stream authority at keepers** (D10.3, EG16);
   - **archive cuts with keeper forgetting** (D2, EG13);
   - the **loglet contract for a second backend** (D3, EG21).

   Everything else is either a new representation under a settled equivalence law (D5 under RT G4) or liveness policy that RT S0 already proves irrelevant to safety (RTF:36-49).
3. **Five places where the NOTE conflicts with a settled design**, each resolved in §3:
   - D2.3: keepers trim records after upload;
   - D6.2: content-addressed names;
   - D7.1: an epoch in the token;
   - "two authority concepts";
   - the commit-time rule.
4. **Three findings that no draft stated in full:**
   - **(a) Keeper footprint grows with history length today.** Keepers keep a leaf digest for every record below the floor forever (LKR:129 G6, LKR:213). "The log tier retains only writes since the last flush" (NOTE:373) is therefore false while G6 stands. OD-EG3 fixes it.
   - **(b) A segment walk from the stream's origin grows with the number of moves.** Failover and wake must start the walk from the segment named by the newest `Announce` (EG10.5, EG14).
   - **(c) The time of the last batch may be missing from `σ`.** RT's `σ` metadata list names receipts, `intake_hw`, `historyFloor` and `armed` (RTR:77 X34), not the time of the last batch. A holder that wakes from a root with an empty tail needs that time for `assign` (EG9).

---

## 1. Convergence record

### 1.1 Agreements adopted unchanged (all three drafts)

| Topic | Adopted position | Ground |
| --- | --- | --- |
| Fencing | Log epoch only; every placement record is a hint | RTD:12 U1; RTF:209; BJR:102 B38.1 |
| Node survival | No release, stop or self-termination on a control-plane fault | RTF:460-461 L1, L2; RTR:133 G13 `after_unavailable` |
| D4.6 lease renewals | Not needed. No lease record exists; `Accept` and identity-bound `Observe{b}` are activity | RTF:71, 42; RTR:338 LA-15; LKR:81 X24 |
| D6.2 byte identity | Not adopted. RT keeps answer determinism and fresh names | RTR:778 ("outputs are fresh names"); RTR:528 RL-2 |
| D7.1 epoch in the token | Not adopted. Tokens carry `(incarnation, position)` | BJR:43 XC1; RTR:209 Token |
| Erasure meaning | RT ERASE unchanged. Crypto-shredding is RT's generation rotation | RTD:18 U7; RTE:30-31, 112 |
| LK U18 | Concerns history signing keys, not data | LKD:31; RTR:343 LA-20 |
| Signed clock provider | The journal ensemble, whatever a database's backend | LKR:135 G12; LKR:372-378 B.7 |
| Readiness first | Build, tests and D12 before any EG work | RT `implementation-status.json:7-9` |
| Five voters | Recommended as an owner decision | NOTE:587; LKD:16 U3 |
| Seal-and-extend | Recommended as an owner decision | NOTE:552-572 |
| Fork | A new root, with no copy | RTR:126 G6; RTE:42 H3 |

### 1.2 Disagreements decided

| # | Question | [M] | [O] | [P] | Decision and reason |
| --- | --- | --- | --- | --- | --- |
| C1 | Directory store | None: rendezvous plus a holder hint from `Claim` in `H` | DynamoDB route table per cell | DynamoDB directory per region, conditional writes, reconciler | **A managed route-hint table, per region (OD-EG5).** RT's policy takes a `preferred` input from placement (RTF:319, 333-334, 451-456). Rendezvous re-places a share of databases on every node-set change, and an autoscaled warm pool changes the node set constantly (NOTE:732). Drain, pin and rebalance need per-database overrides. Reading `Claim` from `H` to route puts keepers on the routing path. Per region, because cross-cell moves (EG15) and a regional controller (NOTE:330) need one place to look. Its outage costs only route misses (EG4), so it does not widen the serving blast radius. |
| C2 | Archive uploads (D2.2) | Decline | Adopt, keepers trim after the archive | Adopt; reject keeper-local trim | **Adopt uploads, keep record trim Writer-only, and let keepers forget leaves and ended segments below a verified archived cut (OD-EG3).** Record trim stays tied to RT's `trim_bound`: a trim never passes the last covering announce (RTR:126 G6). That rule is why D2.3's keeper-local trim is rejected. But G6's "links and leaves are kept" (LKR:129) grows keeper state with history length (LKR:213), which contradicts NOTE:373 and NOTE:416. [M]'s objection that A-loss(f) already covers durability is true inside the model. It misses keeper footprint, and item 14 (no backup beyond a region) (NOTE:83). |
| C3 | `Discard` under D1 | Delete | Keep | Delete | **Delete.** `Discard` removes a vote inside a live segment (LKR:79 X22). A segment that ends with `Extend` commits nothing more (EG10.3), so no member needs a departure state. |
| C4 | Terminal link | One `End{successor: Option}` | (not decided) | Separate `Extend{next}` plus the existing `End` | **A separate `Extend{next}`.** RT publishes a lossless successor only after the predecessor has `End`ed (RTF:42, 85 F-15), and it reads `View.ended` (LKR:128 G5). Overloading `End` would change the meaning of G8 (LKR:131) and RT A3. A separate kind leaves G8 and U5 (LKD:18) intact. |
| C5 | Per-stream authority | `Ctx.scope` from a certificate extension | Writer principal in the genesis | `Genesis.writer` plus a keeper conjunct | **The genesis names the writer principal (OD-EG4).** The keeper already holds the genesis. The check is an equality on `ctx.identity` (LKR:81 X24), so no signature enters `step`. Verifiers can check it from the chain. It needs no CA-side stream map that must track dynamically created streams. The genesis already binds `creator` (LK `history/src/kernel/types.rs:48-55`), so the new field is a sibling. |
| C6 | Failover damping (D4.7) | Guard suffices | Reconciler holds a minimum interval | Keepers enforce it (RT L4) | **Keepers enforce it.** Guarded grants are `q_W` apart (RTF:463 L4; LKR:137 G14). Reconciler backoff is policy and tested only (§6). |
| C7 | Decide OD-EG1 before or after LK switch S | After R | After R | Before S | **Decide before S. The work order is unchanged.** `Reconfigure`, `Learn` and `Discard` have already landed in Phase 2 code (LK `history/src/kernel/types.rs:72`, `src/stream/keeper/kernel.rs:24-27,112`). Switching S onto them makes them live, and they would then need a second switch and a second retirement. That repeats the two-designs hazard of item 44 (NOTE:169). Phase 2 types should gain `Extend` and `Genesis.prev` additively now (§8, OD-EG1). |
| C8 | Object loglet (D3) | Defer | Adopt | Adopt, build after D9 | **The contract guarantee now (EG21). Build it in D3's slot of R1 (OD-EG7).** Moving tenants waits on measurement (NOTE:528). Reason: the seam costs nothing once segments exist, and the note's goal of no fleet sized for cold tenants (NOTE:272) needs it. The journal ensemble floor stays (EG20). |
| C9 | Locality key | Do not reserve | Defer; decide whether to reserve | Reserve, unused | **Owner decision OD-EG9.** Recommendation: fix its meaning now, as an optional declared table property in Bijection's schema, with no RTDB change. An unused field with no fixed meaning is not separable. A field with a fixed meaning is. |
| C10 | Timing laws | Five | (rules only) | Exactly two settled | **One table (EG22).** Two cross-host clock laws decide safety: the serving lease Λ and the erasure deadline δ. `stamp` is A-clock for Bijection B3 only. The quiet guard uses local monotonic time only. Credential expiry bounds exposure only. |
| C11 | Admission kernel | None | None | Verus-only `admit` (AD1, AD2) | **No kernel; a pure function plus a gate.** "Refuse has no effect" is structural: admission precedes every port call, the same pattern as B40's single decision (BJR:104). Limits are configuration. Charging is Bijection's (BJR:103 B39.2). |
| C12 | Cross-cell move | Park then wake, under G16 | Cross-journal segments | Region-scoped activation | **Both, in one owner decision (OD-EG6).** A new `RtIncarnation` expires every token and cursor (BJR:49 XC7), so a move must keep it. Segments must be able to cross journals, and the name binding must not be per cell. |
| C13 | Scaling one database | Not an EG (section) | (section) | EG21 | **Not an EG.** Serial equivalence is settled RT G2 (RTR:122). §9 keeps the interfaces. |
| C14 | "Routine operations need no operator" ([O] EG19) | — | EG | — | **Merged** into EG12 (keepers) and EG3 (failover). The rest is tests only (§6). |
| C15 | Bijection CL7 | Still a gap | Seals under unit keys | Placeholder field retention | **Both readings are CL7, and the gap is closed.** BJ-SEC:590-611 states CL1/CL7 retirement across engine copies, and the adapter seals protected records under unit keys (BJ-SEC:610-615). BJ-ERASE:92-260 states CL7 placeholder retention, which closes BJD:92's gap. |

---

## 2. Assumptions

Settled assumptions are cited by id: LK A-crash, A-store, A-identity, A-qualified, A-loss(f), A-domain, A-writers, A-mono, A-keys(f), A-crypto, A-anchor, A-clock(ε) and A-sync(Δ, ρ) (LKR:99-111); RT A-node, A-log, A-obj, A-keys, A-crypto, A-auth, A-det and A-rate(ρ) (RTR, UL:32). New ones:

| Id | Statement | Used by |
| --- | --- | --- |
| **EA1 A-seg** | A segment's ensemble, `Params` and backend are fixed at its genesis. A-loss(f) applies per segment until the virtual stream's floor and a verified archive both pass the segment's end. | EG10–EG13 |
| **EA2 A-hint** | Directory, route cache, reconciler, prober suspicion, warm pool and autoscaler outputs may be absent, stale, duplicated or wrong, within authenticated principals. This is RT S0's arbitrary policy as an input assumption (RTF:43-44). | EG1–EG4 |
| **EA3 A-archive** | The archive store is linearizable per key (as A-obj). No archive object is trusted: every page is checked against leaves under a verified cut (LKR:360 `verify_archive`, `page_matches`). | EG13 |
| **EA4 A-writers per stream** | Writers are honest for **their own streams** only. This weakens LK A-writers (LKR:105), under which one compromised writer voids G1–G9 for every stream (NOTE item 10). | EG16 |
| **EA5 A-loglet-obj** | Only if OD-EG7 is taken. A commit is a linearizable conditional write per segment key in the sequencing table, and bytes are durable once written to `k` independent zonal buckets. `k` is configuration and at least two. | EG21 |
| **EA6 A-create-only** | The object store refuses a create-only put on an existing name. This strengthens A-obj with S3 conditional writes (NOTE:605). | EG6 |

---

## 3. Guarantees

Forms: **S** safety, **L** liveness (under A-sync after GST), **St** structural (checked by gate, test and simulation), **T** timing law.

### EG1. One write authority per database: the log epoch (S)

- **Statement.**
  1. Batches of incarnation `d` commit only under the newest sealed Writer tenure of `d`'s virtual log (EG10).
  2. The incarnation a name denotes is decided only by a conditional append on the activation control stream, which is itself epoch-fenced.
  3. Every other record that names a holder is a hint: directory or route entries, `preferred`, placement pins, member liveness, rendezvous, K10 `RouteEpoch`, and credentials. A wrong hint can only delay a request, refuse it retryably, or end it `unknown`.
- **Assumptions.** Within the settled fault models; EA2. No clock.
- **Observers.** Clients (no forked or lost commit); Bijection B38.1 and B39.1 (BJR:102-103); operators (tooling cannot corrupt).
- **Owner.** RTDB `rtdb-tenure` over LK G2. The RTDB Multi shells lose every fencing role (§5).
- **Answers.** Items 1–6, 21, 25, 27, 44–46; D4.1; the Authority rule (NOTE:412).
- **Interface.** It is RT U1 (RTD:12), S0, G17 (RTR:137) and the two enforcement points (RTF:209). The NOTE's "two concepts" becomes: the **log epoch, applied per stream, data and control streams alike**, and the **storage root**. The serving lease is a beyond-model timing law (EG22), not an authority (OD-EG10).

### EG2. Serving does not depend on the control plane (L, S)

- **Statement.**
  1. (S) No node stops, releases or refuses a holding because a directory, controller, gateway or prober is unreachable, slow, failed or reports it dead.
  2. (S) A writer leaves its tenure only on a definite `Fenced` (LKR:125 G2.5), its own `Release`, or `End`. `Unavailable`, `Busy` and every control-plane error go to `after_unavailable` and lead to retry, never to release.
  3. (L) A holder with an unfenced tenure, and a reachable majority of its current segment and object store, keeps completing reads and writes while every control service is down.
- **Assumptions.** EA2; A-loss(f) on the current segment. No clock.
- **Observers.** Tenants (no cell-wide outage from a directory blip); operators.
- **Owner.** RTDB Multi paths (OD-EG8).
- **Answers.** Items 1–4, 16, 29, 30; serverless item 16 (NOTE:323); D4.2, D8.3.
- **Interface.** RT L2 (RTF:461), G13 `after_unavailable` (RTR:133), W12 (RTF:379); LK G13 (LKR:136). It adds no law. It is a set of deletions (§5).

### EG3. Failover from the log only, damped by keepers; failover time does not depend on data size (L, S)

- **Statement.**
  1. (S) Only keepers decide that a holder is quiet, atomically with a guarded Writer promise (`idle_ms ≥ q_W`, LKD:65). A detection anywhere else is a hint.
  2. (S) Two guarded takeovers of one database are at least `q_W` apart at the keepers (RTF:463 L4). This is D4.7's minimum interval, enforced without a controller.
  3. (L) Suppose a holder stops at `t₀` and a candidate is continuously preferred from `t₁`. The candidate serves by `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup` (RTF:460 L1).
     - `T_seal` is one chain seal, which starts its walk at the newest announced segment (EG10.5).
     - `T_catchup` reads the root and the unannounced tail, both bounded by configuration (EG5).
     - **So failover time does not depend on data size or history length.**
  4. (L) A reconciler records `preferred` after re-reading the route record's version (lock, re-read, act). It applies per-database backoff with jitter and a cell-wide rate on re-placements. Its errors cost only `Active` refusals and redirects (S0).
- **Assumptions.** A-mono at keepers (safety part, TQ*); A-sync(Δ, ρ) for 3–4. `QUIET ≥ 4·q_W` (RTR:337 LA-14).
- **Observers.** Tenants (a node loss is a bounded pause; in-flight requests end `unknown` and resolve by keyed retry, RTR:130 G10); operators (no flapping, no cascades); Bijection T-serve's `H` (BJR:85).
- **Owner.** RTDB `tenure::policy::plan` (RTF:319-340) and the Multi reconciler; LK guard (landed type).
- **Answers.** Items 4, 15, 23–27, 41; D4.1–D4.7 (D4.5's "target seconds" restated per R2).
- **Interface.** RT G14.2 Multi (RTR:134), D1–D6 (RTF:451-456); LK G13, G14 (LKR:136-137). **Correction to the NOTE.** There is no "lease in the log" (NOTE:404) and no "index of expired leases" (NOTE:406). RT deleted `Record::Lease` (RTD:26 U15). The reconciler acts on suspicion hints, and the keeper guard arbitrates.

### EG4. Routing is a hint, off the request path (St, L)

- **Statement.**
  1. (St) No read, commit or consistent read consults the route store. Freshness comes only from the log (`head_lin` or `head(Acknowledged)`, RTR:125 G5, X31) or from a presented token.
  2. (St) A gateway consults the store on a route miss, or after a `Fenced`, not-holder or `ExecutionTargetChanged` reply, and then for that one database. It keeps the map in memory from a change feed with snapshot and resync. No component scans the whole table periodically.
  3. (L) While the store is down, every database with a cached route keeps serving. Only new placements wait.
  4. (S) The route store never holds the name binding (EG1.2).
- **Assumptions.** EA2.
- **Observers.** Tenants (connection latency does not depend on the directory); operators (the directory is not on call).
- **Owner.** RTDB Multi (gateway, directory, admin), under OD-EG8. The table is owner step OS1.
- **Answers.** Items 5, 6, 9–11, 33, 36, 41; serverless items 9–12 (NOTE:307-314); D8.1–D8.4.
- **Interface.** RT W7, W12 (RTF:379); BJ B40 and the usher's `stale_route_refresh` (BJR:103-104); PA-2 (BJR:46).

### EG5. Holder resources are bounded by configuration, not by database size (St, S)

- **Statement.**
  1. (St) A holder's memory per database is bounded by configured limits: the live index (size and age), unflushed bytes, the block cache, and the root. It does not depend on total data or history length.
  2. (St) One flush writes only what was absorbed since the previous one. A full image follows a size-ratio policy, never a record count.
  3. (S) When flushing or compaction falls behind, a write gets a typed, retryable refusal that commits and charges nothing (RTR:133 G13, RTR:140 G20; BJR:101 B37 `Overloaded`).
  4. (S, inherited) Every answer from any mix of live index, filters, page reads and files equals the answer from `Fold(H[..c])` (RTR:124 G4).
  5. Write-time lookups of prior versions use the live index, then file filters, then targeted page reads. They never load the database.
- **Assumptions.** A-det, A-obj; configured budgets.
- **Observers.** Tenants (no size cliff); operators (sizing by count of awake databases, not bytes).
- **Owner.** RTDB storage engine: r-w5-compaction (`index`, `maintenance`), r-w3-storage (`storage`, `s3`), and `db/src/multi/**` (Multi lane).
- **Answers.** Items 22, 37, 60–64; D5.1–D5.5; holder memory and checkpoint rows (NOTE:508-509).
- **Interface.** RT G4, G8 (an incremental flush is a new `Announce`, admitted through `fold::admit`, with no new recovery path), G13, G20. This is a representation change under settled laws. It adds no law.

### EG6. Storage state is a fold of the log; workers propose; a stale writer cannot change state (S)

- **Statement.**
  1. The storage root at `p` is the root named by the newest `Announce ≤ p` plus `Publish` entries through `p` (RTR:207; CL-19).
  2. A compaction from anywhere enters only through a `Publish` that the holder appends. It is `Applied` iff its inputs are live at its position and no ERASE on its table lies between its base and its position. Otherwise it is `AlreadyApplied` or a typed refusal that changes nothing.
  3. A lost, duplicated, slow or stale worker wastes work only. It cannot fence, block or corrupt the writer.
  4. Objects written by a fenced holder never become reachable. Roots enter only through `H` (EG1) and the ledger CAS fenced by the installed epoch (RT RL-13, RTR:57 X14).
  5. **New: every object write is create-only** (EA6). A stale writer therefore cannot overwrite a name that a root reaches. Digests on edges (RTR:970 U5) detect an overwrite but do not prevent one, and G6 promises that nothing reachable is destroyed.
- **Assumptions.** A-det, A-obj, EA6.
- **Observers.** Clients (compaction never changes answers); operators (a compaction failure costs only work).
- **Owner.** RTDB (r-w5-compaction `publish`; r-w3-reclaim; create-only as an `ObjectStore` port obligation in r-w3-storage). Bucket policy is owner step OS5.
- **Answers.** Items 21, 43, 61, 62; D6.1, D6.2 (amended); D10.2's "stale writer cannot write to storage".
- **Interface.** RT G4, G6, G7, G8.2; RL-1, RL-2 (RTR:528); CL-12, CL-14, CL-18. **D6.2 is amended.** Outputs are deterministic (A-det), but names stay fresh per job (RTR:778). A content-derived name can be recreated after reclamation granted it, which would break RL-2 and CL-18.

### EG7. Forks copy nothing; holds and pins have no lifetime (S)

- **Statement.**
  1. A fork is a new incarnation whose root references the parent's live files through a `Fork` owner. No object is copied, so fork cost does not depend on data size.
  2. No name reachable from a live root, a `Hold`, a recovery root, a fork root or a session is destroyed. A long-lived pin is a `Hold`, released only by its owner. It is never a timed lease.
  3. Unreachable is the only deletion rule, so a failed fork leaves no orphans.
- **Assumptions.** A-obj, A-keys.
- **Observers.** Bijection (Gap 1, item 49); tenants; operators.
- **Owner.** RTDB r-w3-reclaim; fork wiring in Multi paths.
- **Answers.** Items 43, 49, 53; D6.3.
- **Interface.** RT G6, G7, G15, RK (RTR B.5), X37 fork domains, J9 (`Hold.until` in history time), U5 (RTD:16).

### EG8. Exact reads at a basis from any node; a token is a floor (S, L)

- **Statement.**
  1. (S) Any authorized node answering at `(d, c)` returns `Ref(q, π_L(Fold(H[..c])), ctx)` or a typed refusal (RTR:124 G4). It builds the answer from the root's files plus committed log slices through `c`, read from any segment member or from the archive (LKR:128 G5 `read`).
  2. (S) A read presenting a token at `c` answers at a cut `≥ c`, waits, or refuses `CausalReadPending`. It never answers below `c`, except on a declared-loss refusal (BJR:100 B36; IF-K1e).
  3. (S) A fresh read's cut comes from a log head read issued after arrival (BJR:46 PA-2). On a non-holder this is `head(Acknowledged)`, which covers every prior acknowledgement without the writer (LKR:128).
  4. (T) A node answers a touching read only while it holds a valid serving lease (EG22). A stateless reader inherits this.
  5. (L) Read capacity for one database grows with serving nodes. Warm replicas are a cache, not a role.
- **Token.** RT's logical token `(d, c, …)` (RTR:209), carried by Bijection as `seal((scope, RtIncarnation), LabelId ‖ Pos)` (BJR:100). **No epoch.**
- **Assumptions.** A-det; LK G5; A-rate and A-clock for clause 4 only.
- **Observers.** Clients (read-your-writes on any node); Bijection K9 (B32–B37).
- **Owner.** RTDB (r-w2-fold `readiness` and `changes`, r-w4-query; Multi serving paths). Bijection K9 is unchanged.
- **Answers.** Items 6, 17, 52, 63; D7.1–D7.3; the Readers component (NOTE:393-397).
- **Interface.** RT G4, G5, G11.2; BJ B36, XC1, PA-1–PA-6. The NOTE's "never from a lease" (NOTE:396) holds for freshness and fails for erasure (clause 4).

### EG9. System time strictly increases per database across tenures, segments, backends and wakes (S)

- **Statement.**
  1. `t_i = assign(Λ, t_{i−1}, req)` (RTT:304-305). For an observed request, `t_i = max(o, t_{i−1} + 1 tick)`, where a tick is 1 µs (`Ts(i64)`, RTT:145) and `t_{i−1}` is the time of the previous **batch** (`t_c`, RTR X43), not the log head.
  2. An explicit time is admitted iff `t_{i−1} < r ≤ bound Λ o` and `r < tMax`. A hint is stepped and clamped. `tMax` is never assigned.
  3. The first time in a new tenure exceeds the time at its cover (RT S5).
  4. **New obligation.** `t_through`, the time of the last batch at or below an `Announce`, is part of the `Fold` metadata that `σ` certifies. A wake with an empty tail then has `t_{i−1}` without reading data (EG14). X34's list (RTR:77) does not name it.
- **Assumptions.** None for safety. Accuracy within ε uses A-clock and the writer's `stamp` check, which bears no safety load (RTR:334 LA-11).
- **Observers.** Writers, auditors (`FOR SYSTEM_TIME AS OF`), Bijection (exact-cut reads).
- **Owner.** RTDB r-w4-temporal (`assign`); r-w2-fold (`σ` metadata).
- **Answers.** The Time rule (NOTE:413); items 25, 55; R8.
- **Interface.** RT G1 (RTR:121), U4 (RTD:15), TS1–TS10. EG10 keeps it, because RTDB sees one stream.

### EG10. One fenced history per database across segments: the virtual log (S)

**Owner decision OD-EG1.**

- **Statement.**
  1. **One history.** A database's log is a chain of segments `s₀, s₁, …`. Each is a Logkeeper stream with a fixed ensemble, `Params` and backend (EA1).
     - Segment `k` ends with at most one committed `Extend{next}` link at `at = size_k`, under a sealed ballot.
     - Positions are contiguous: `base_{k+1} = base_k + size_k`.
     - The committed virtual sequence is prefix-closed and gap-free, and nothing is rewritten, rewound or reused across seals, extends, backend changes, crashes and partitions. This is LK G1 lifted.
  2. **Fencing across segments.** A returned chain seal covers every prior acknowledgement in every segment reachable from where it started. After it returns, nothing commits under a lower ballot in any segment of the chain. This is LK G2.1–G2.2 lifted.
  3. **Terminal extend.** After a committed `Extend`, nothing commits in that segment except `Seal` links.
  4. **No orphan acknowledgement, and monotone epochs.**
     - A record of `s_{k+1}` is acknowledged only after `Extend` has committed in `s_k`.
     - `s_{k+1}`'s genesis binds `prev = {stream, size, head digest, epoch_floor}`.
     - Every ballot `s_{k+1}` accepts has `epoch ≥ epoch_floor`.
  5. **Locate cost.** A chain seal starts at the newest segment named by verified evidence, which is the segment the newest covering `Announce` records. The walk therefore does not depend on how many segments came before.
  6. **One signed history.** The Merkle chain runs over virtual positions. A verifier checks `genesis.prev` at each boundary, so LK G10's no-fork and inclusion proofs cross boundaries.
- **Assumptions.** LK A-crash, A-store, A-identity, A-writers (EA4), A-loss(f) per segment (EA1); A-obj for an object segment (EA5). No clock.
- **Observers.** RTDB (one `FencedLog`, RTF PO1–PO5); verifiers (RT G18); Bijection through `handoff_fences` (BJR:65).
- **Owner.** Logkeeper.
- **Answers.** Items 12, 13, 35, 38, 57; D1.1–D1.3; D3.3; the keeper fleet item 5 (NOTE:290).
- **Interface.**
  - LK G1, G2, G4, G7, G8 and G10 hold per segment and compose. G8 and U5 are unchanged, because `End` still means retire or delete.
  - RT A-LA1 and J35 ("RT position `p` = LK record `p`", BJR:43) are restated over virtual positions in the W9 adapter. RTDB's API is unchanged.
  - RT `Announce` gains the segment that holds `through`, the locate hint for clause 5 (r-w2-fold, with w9-rtdb-adapter).
  - Bijection `handoff_fresh` (BJR:64) needs clause 4's monotone epochs across segments.

### EG11. Acknowledged means quorum-durable across failure domains, on every backend (S, L)

- **Statement.**
  1. (S) `Ok(last)` means every record through `last` is durable on a majority of its segment's ensemble, with no zone holding more than `f` members (LKR:127 G4, LKD:17 U4). No backend acknowledges earlier (EG21).
  2. (S, configuration) **Every stream defaults to `n = 5`, laid out 2/2/1 across three zones (OD-EG2).** `n` is a genesis parameter, so existing streams reach it at their next extend.
  3. (L) Writes continue through the loss of any two keepers, or of one zone.
  4. (S) Beyond A-loss(f), the only path is declared loss (RTR:129 G9; LKR:134 G11; EG13). Nothing is invented, and writes stop.
- **Honest limit.** With 2/2/1 and U4, a lost zone cannot be refilled inside the two surviving zones: they may hold at most 2 + 2. The ensemble stays at four of five until the zone returns. U4 is right to refuse the alternative. A region with four zones may use 2/1/1/1, which heals. That is an infrastructure choice (OS2).
- **Assumptions.** A-loss(f), A-domain, A-store, A-qualified. Power-cut qualification is owner step OS10.
- **Observers.** Tenants; operators (a single keeper loss is routine).
- **Owner.** Logkeeper. The genesis default is in w9-rtdb-adapter.
- **Answers.** Items 12, 15, 18–20; D2.1, D2.4, D3.4.
- **Interface.** LK U3 (LKD:16) is reopened. UL6's `System.Params` drops the 3/5 split (UL:34). U19 (LKD:32) answers items 18–19.

### EG12. Keepers manage themselves; roster churn never changes a live segment (S, L)

- **Statement.**
  1. (S) Enrolling, retiring, upgrading, wiping or losing a keeper changes the roster (U17 records) and never the ensemble of an existing segment. A lost disk answers only under a new identity (LKR:101 A-identity). A WAL I/O error exits the keeper (U19).
  2. (L) A live writer, or the custodian for an idle stream, restores full redundancy by **extending** onto a domain-valid ensemble. With no valid spare the stream is `Degraded` (LKR:137 G14).
  3. (L) Keepers join and leave with no operator step. New and moved streams spread by rendezvous over the roster. Rebalancing is a policy that issues extends. An upgrade is an extend onto upgraded keepers, so formats change per segment.
  4. Allowlist and limit changes replace no keeper.
- **Assumptions.** A-identity, A-domain, A-sync.
- **Observers.** Operators. Clients see a write pause of one seal round per move.
- **Owner.** Logkeeper (w7-repair custodian, w4-shells journal tool). Instances, ASG, protection and metrics are owner steps OS2 and OS8.
- **Answers.** Items 15–17, 26, 32, 35, 38–40; keeper fleet items 1–7 (NOTE:284-297); D2.4.
- **Interface.**
  - LK G14 is restated as "by `Extend`". The custodian's Custody tenure commits only `Seal` and `Extend` (G9, KK8 restated).
  - U14 and the guard are unchanged. U15's deletion of `rebalance` as a keeper primitive stands (LKD:28).
  - U17 survives. The enrolling principal is a class in G9.
  - The journal stream is itself a virtual stream. It gains a roster snapshot record, so it can extend and trim without losing roster verifiability.

### EG13. A majority loss loses at most the suffix above the newest verified archive or survivor cut; keeper state does not grow with history (S, St)

**Owner decision OD-EG3.**

- **Statement.**
  1. (S) Any keeper holding a committed, certified slice may upload it with its cut to the archive. After majority loss of a segment's ensemble, everything at or below `max(newest verified archive cut, max S_k)` is recovered exactly. The declared loss is the suffix above it.
  2. (S) The archive is trusted for nothing: every page is checked against leaves under the anchor (EA3).
  3. (S) **Record trim stays Writer-only.** The floor moves only under the sealed Writer ballot (LKR:129 G6), bounded by RT's `trim_bound` (RTR:126 G6). Upload never trims records.
  4. (St) **Keeper state is bounded.** A keeper may forget leaves below `min(floor, verified archived cut)`. It may forget an ended segment (`Extend` or `End` committed) once its whole chain and leaves are in a verified archive and a successor's `genesis.prev` binds it. Keeper state per stream then does not depend on history length.
  5. (L) Recovery after majority loss is the ordinary successor path (`ofArchive`, `ofSurvivor`). It needs no hand-run salvage.
- **Assumptions.** EA3; A-keys(f), A-crypto, A-anchor.
- **Observers.** Tenants (bounded, declared, visible loss: `rtdb/journal-regressed`); operators (a regional backup, item 14); auditors.
- **Owner.** Logkeeper (upload output beside `attest` in w3-engine; AR1 in w4-history). RT r-w2-fold (`ofArchive` exists); r-w7-erase (inventory row). The bucket is owner step OS6.
- **Answers.** Items 13, 14, 58; D2.2; D2.3 (amended); NOTE:373 ("retains only writes since the last flush").
- **Interface.**
  - Extends LK G11 with archive cuts.
  - Restates LK G6's "links and leaves are kept" as "kept until a verified archive covers them".
  - Restates LK G10's "proofs stay valid across trim and `End`" as "valid against keepers or the archive".
  - Replaces X15's `Departed{chain}` as locate's source with the archive.

### EG14. Idle costs only bytes; wake time does not depend on data size (S, St, L)

- **Statement.**
  1. (S) A park writes an `Announce` at the head, trims through it, and commits `Release{to: None, retire: false}`. It never discards an acknowledged record (RT G3, RL-9; LK G6).
  2. (S) A wake claims a fresh epoch, installs from the newest `Announce`, catches up through the cover, and serves only at `readiness = Writable` (RT G8, S3, L16).
  3. (St) A wake reads the root and the bounded tail. It never loads data files into memory, the opposite of `hydrate_cold_sql`. **Wake time does not depend on data size.**
  4. (St) A parked database has no holder, and no component does any periodic action for it (RTR:140 G20.3; RTF:455 D5). With EG13.4, its keeper state does not grow with its size or its history.
  5. (L) Wakes are admitted against cell limits (EG19) by a park-and-wake service with its own rate limits.
- **Assumptions.** A-obj, EA3; A-sync for clause 5.
- **Observers.** Tenants (idle cost is object bytes); operators (the cost floor is the warm pool plus the regional keeper floor, EG20).
- **Owner.** RTDB (tenure and fold; park and wake in Multi paths). Logkeeper (forget, EG13). The warm pool is owner step OS9 (`external/control` is read only).
- **Answers.** Items 17, 61; D9.1, D9.2; the Idle cost rule (NOTE:416); keeper fleet item 6 (NOTE:291).
- **Interface.** RT G3, G8, G20.3, `trim_bound`; LK G6 as restated by OD-EG3; WK1 `install_reads_root_only` (§4.5).

### EG15. Identity is placement-free (S)

**Owner decision OD-EG6.**

- **Statement.**
  1. None of the following changes a database's `RtIncarnation`, positions, history digests, tokens or cursors: a placement change, a holder change, an ensemble or backend change, a wake on another node, or a move between cells.
  2. A cross-cell move is a park followed by a wake in the target cell, and an extend onto the target's keepers.
  3. The name binding changes only through RT G16's conditional control append: restore, declared-loss successor, or fork.
  4. After a reported relocation, the predecessor's pre-reply submit sessions are fenced (BJR:102 B38.3).
- **Assumptions.** Within the settled models; A-obj.
- **Observers.** Tenants: no `Expired{InstallationRestored}` because an operator rebalanced cells (BJR:49 XC7). Operators: a cell is a failure boundary, not a capacity boundary (NOTE:417).
- **Owner.** Logkeeper (segments that cross journals); RTDB (G16 activation scope); Bijection K10 is unchanged.
- **Answers.** Beyond-one-cell items 19–21 (NOTE:328-333); item 53.
- **Interface.**
  - RT G16, G17 (RTR:136-137).
  - Bijection B38, B39, B40 and XC7. K10 refuses another `RtIncarnation` unless it goes through `rebase` (BJR:49), which is why a move must keep the incarnation.
  - **Needs:**
    - (a) a successor genesis bound to the target journal's `roster(roster_at)`, with every journal of a region verified under its configured anchor set;
    - (b) activation control streams scoped per region shard, not per cell.

### EG16. Per-stream authority at keepers (S)

**Owner decision OD-EG4.**

- **Statement.**
  1. For stream `s`, a keeper admits `Promise`, `Accept`, `Fetch`, `Trim` and `Join{Create}` under a Writer ballot only when `ctx.identity` equals the writer principal named in `s`'s genesis.
  2. Under a Custody ballot, it admits them only from the `repairers` class, which commits links only.
  3. `Observe` and `read` are admitted for the writer principal, repairers, and reader principals the genesis names.
  4. Every refusal is the definite `Unauthorized`.
  5. A principal compromised for database `d` cannot seal, append to, trim, extend, end or read any other database's stream.
- **Assumptions.** EA4; A-crypto for transport identity.
- **Observers.** Tenants (isolation); auditors; Bijection A-principal D115 (BJR:81), which becomes checkable at the keeper.
- **Owner.** Logkeeper: a conjunct in `kernel::step` (`authorized`, LK `src/stream/keeper/kernel.rs:335`). RTDB: the keyed genesis builder (U8(d)) in w9-rtdb-adapter takes the database principal.
- **Answers.** Item 10; serverless item 24 (NOTE:337); D10.3.
- **Interface.**
  - LK G9 narrows from global classes to per-stream principals.
  - X24's `authorized` gains `b.tenure = Custody ∨ ctx.identity = genesis.writer`. The check is an equality, so no signature enters `step` (LKR:52 X1).
  - G7's `StreamId` changes with the genesis field. That is free, because no production stream exists (NOTE:10).

### EG17. No shared secret; a compromised process reaches only what it holds (S)

- **Statement.**
  1. All internal traffic is mutually authenticated and encrypted: directory, control, gateway to node, node to node, Flight, and keeper.
  2. Capabilities are signed asymmetrically per issuer role, bound to the TLS channel and the request. A capability presented on another channel or for another request is refused.
  3. No symmetric key is shared across roles or processes.
  4. Object-storage credentials are scoped to one database's prefix and issued at bind. The blast radius of a leaked credential is that database. Credential expiry bounds exposure and is never a fence: staleness is handled by EG6.4–EG6.5.
- **Assumptions.** RT A-auth (made true by this), A-crypto. Clocks bound exposure only (EG22).
- **Observers.** Tenants and security auditors; the owner (blast radius).
- **Owner.** RTDB Multi (`multi/src/capability.rs`, `control.rs`, `gateway.rs`, `directory/src/network.rs`); Bijection (B27.4, B40, K8 `bind`, unchanged). PKI, IAM and the bucket policy are owner steps OS3 and OS5.
- **Answers.** Items 7–9, 11 (keys), 21, 23; serverless items 23–24; D10.1, D10.2 (narrowed), D10.4.
- **Interface.** RT G19 (RTR:139), A-auth; Bijection B40 and D115.

### EG18. ERASE keeps its meaning, and its bytes leave every copy (S, T)

- **Statement.**
  1. **The meaning is RT's, unchanged.**
     - Fresh views see erased versions as never written.
     - Views admitted before `e` answer until `δ_e`, and afterwards refuse touching reads (RTR:131 G11; X3, X6, X27).
  2. **The mechanism is RT crypto-shredding** (RTE:30-31; RTD:18 U7):
     - a fresh data key per unit, wrapped under a key generation;
     - an ERASE arms `δ = w + D`;
     - tainted units are rewritten and the rest are re-wrapped under a fresh generation;
     - the clip makes the old generation unreachable, and reclamation destroys it.
  3. By `δ + P`, nothing in the inventory yields erased material (RTR:132 G12). The inventory gains every place endgame bytes can live: every segment on every backend, ended segments not yet forgotten, keeper WALs, archive objects (EG13), in-domain backups, sharing forks (X37) and process caches (X35). They hold only RT-sealed frames (RTR:343 LA-20).
  4. Independent exports are outside erasure (RTD:19 U8).
- **Assumptions.** A-keys, A-crypto; A-clock(ε) and A-rate(ρ) for the deadline only (EG22).
- **Observers.** Data subjects and tenants through Bijection; auditors (receipts in `H`).
- **Owner.** RTDB r-w7-erase. Bijection owns custody units. Key supply is the platform's (OS4).
- **Answers.** Item 51; the Erasure rule, including backups and forks (NOTE:414); R4.
- **Interface.** RT G11, G12, ER-1–ER-22, DEC-E1 (RTE:112). One new edge supplier, `archive_edges(slice): Obj(archive) → Key g_seal(p)`, must satisfy ER-1. See §10 R4 for LK U18 and Bijection CL7.

### EG19. Admission is bounded on every shared dimension, with typed, effect-free refusals (S, L)

- **Statement.**
  1. (S) A request that would exceed a configured limit is refused, typed and retryable, before any effect, and is charged nothing. The dimensions are:
     - awake databases per node, measured by state, not declared size;
     - wakes in flight;
     - forks;
     - connections;
     - unflushed bytes per holder;
     - keeper bytes and streams per tenant;
     - object-store requests per node.
  2. (L) Under contention, a tenant within its share is delayed only by its own load. Object-store `SlowDown` and 5xx are retried with backoff inside the I/O lane and never fail a request at once.
- **Assumptions.** A-node; A-sync for clause 2.
- **Observers.** Tenants (a predictable `Overloaded`); operators (no cell-wide brownout).
- **Owner.** RTDB Multi with engine budget hooks; r-w3-storage (`io_lane`, `s3`); Logkeeper keeper scheduling and `Params.quota_bytes`; Bijection refusal classes (unchanged).
- **Answers.** Items 22, 34, 36, 37; D9.3, D10.5.
- **Interface.** RT G13, G20; LK X25 (`Full` decided by the holder); BJ B37, B39.2, XC6.

### EG20. Signed time does not depend on a database's loglet or on pool scaling (S for its consumer)

- **Statement.**
  1. `stamp(challenge)` is served by the region's journal ensemble, never only by a database's segment. `f + 1` distinct members of a verified ensemble, signing with roster attestation keys, bound true time (LKR:135 G12; LKR:372-378).
  2. A verifier accepts members of the journal ensemble current at a verified `roster_at`. A fresh challenge per use makes retired keys irrelevant.
  3. An act that needs true time and finds no verified ensemble refuses. It never falls back to an unsigned clock.
- **Consequence.** A region that serves timed originals always has a journal ensemble. That ensemble is the irreducible keeper floor, whatever OD-EG7 decides.
- **Assumptions.** A-clock(ε), A-keys(f), A-crypto.
- **Observers.** Bijection funded acts (B3, J20; LKD:97), G12's only safety consumer. RTDB uses `stamp` for accuracy only (RTR:334 LA-11).
- **Owner.** Logkeeper.
- **Answers.** Keeper fleet item 8 (NOTE:298); R6.
- **Interface.** LK G12, U2b, J19, J20.

### EG21. Every log backend meets one contract (S)

- **Statement.**
  1. A segment's backend is fixed at its genesis (EA1). Every backend meets LK G1–G8 and G10 per segment, by refining `Contract.Spec` (LK U21; UL CAP1).
  2. No backend acknowledges before quorum durability across domains.
  3. An object-storage segment (OD-EG7) acknowledges only after two things: its bytes are in `k` zonal buckets, and the conditional commit of `(epoch, at)` in the sequencing table has succeeded. Conditional writes fence it.
  4. A database changes backend only at a segment boundary (EG10).
- **Assumptions.** EA5 for an object segment.
- **Observers.** RTDB (one port); tenants (a cold tier with no fixed cost and higher commit latency, by choice).
- **Owner.** Logkeeper (a new loglet lane if OD-EG7 is taken).
- **Answers.** Fundamental limits row 2 (NOTE:280); D3.1–D3.4.
- **Interface.**
  - LK B.6 `Contract.Spec`; RT A-log (discharged by CAP1, UL:32).
  - RT G14.2's Multi bound is a theorem only on the keeper backend, where the guard exists. On an object segment, takeover is a conditional claim and G14.2 is "eventually", the same split RT makes per mode (RTD:23 U12).
  - The signed clock comes from EG20.

### EG22. Clocks decide no safety outside declared timing laws (S, meta)

- **Statement.** No clause of EG1–EG21 depends on a comparison of clocks across hosts, except the laws below.

| Law | Assumption | What it decides | Settled source |
| --- | --- | --- | --- |
| Serving lease Λ | A-rate(ρ), A-clock(ε) | Beyond the fault model: closes a mistakenly declared predecessor's acks (G16.5), and gates touching reads after `δ_e` (G11.2) | RTD:13 U2; RTF:43-44 P1 |
| Erasure deadline `δ = w + D`, re-arm | A-clock(ε), A-rate(ρ), `D > Λ/(1−ρ) + 2ε` | G12 timeliness | RTR:71 X28; RTE ER-6–ER-8 |
| `stamp` | A-clock(ε) per attester | Bijection B3 true time | LKR:135 G12 |
| Keeper quiet guard | A-mono: local elapsed time only, no cross-host comparison | Liveness and damping. Its safety part is G14.3's custody spacing (TQ*). The guard only refuses (KK13) | LKR:113-118, 467 |
| Credential expiry | A-clock | Exposure only. It is never a fence | EG17 |

- **Owner.** All three repositories, through their clock fences: LK A.1 rule (LKR:113-118), RT clock confinement (RTR:182).
- **Answers.** Items 9, 25, 55; the Time row (NOTE:413).

---

## 4. Forced kernel content (summary for the kernel pass)

Each item is one Lean definition (Lean 4.35, no Mathlib), one Rust copy verified by Verus, a link, and a thin shell behind a grep gate. Settled kernels are reused unchanged unless a row says otherwise.

### 4.1 Log area: the segment chain (Logkeeper, new; forced by EG10, EG12, EG15)

- **Values.**
  - `LinkKind::Extend { next: StreamId }` replaces `Reconfigure` (LK `history/src/kernel/types.rs:67-79`).
  - `Genesis` gains `prev: Option<{stream, size, head, epoch_floor}>`. `base` is derived.
- **`valid_next`.**
  - `Extend` keeps the epoch, has `at = |records|`, and is followed only by `Seal`.
  - The `Reconfigure` clauses go: one slot, distinct members, and `domain_ok` on the link. `domain_ok` is checked on the genesis (U4).
- **Promise.** It gains the conjunct `b.epoch ≥ genesis.prev.epoch_floor`.
- **`named_segments(known, replies)`** replaces `named_ensembles` (LKR:78 X21). `Seal` and `Observe` reach a majority of each segment named after `known`. This is BookKeeper's "fence the last two segments" (NOTE:563-564), derived from the loop that already makes `Seal` safe.
- **Holder `StartExtend(ensemble)`.**
  - `create(next)`, then `Promise b` on `next`, then propose `Extend{next}` on the current segment.
  - Submit goes to `next` only after `Extend` is chosen.
  - The move sub-state and its barrier go.
- **Custody** admits only `Seal` and `Extend`.
- **Laws.**
  - VS1 `virtual_one_history`;
  - VS2 `seal_covers_chain`;
  - VS3 `extend_terminal`;
  - VS4 `no_orphan_ack`;
  - VS5 `epoch_floor_monotone`;
  - VS6 `chain_no_fork`, which is G10 composed with `chain_ok`;
  - VS7 `walk_from_announced`, the EG10.5 start point.

  These extend K7 `Streams.project_run` (LKD:89).
- **TLA+, method step 5.** `SealExtend.tla` covers two writers and a custodian, `Extend` racing a takeover, and crashes between `create`, `Promise`, `Extend` and the first append. Its invariants are `NoForkVirtual`, `AckedSurvives` and `NoAppendBeforeExtend`. Lean's per-step laws do not cover the interleaving of two segment rounds. Its traces are replayed by LK's Lean trace checker (D12.2).

### 4.2 Access area (Logkeeper, extended; forced by EG16)

- `authorized(ctx, b, genesis) = b.identity = ctx.identity ∧ role_allows(ctx.class, b.tenure) ∧ (b.tenure = Custody ∨ ctx.identity = genesis.writer)`.
- The same conjunct applies to `Join{Create}`. Read admission uses `{writer} ∪ readers ∪ Repairer`.
- **Law KK-A `foreign_principal_refused`:** `σ' = σ` and the reply is `Unauthorized`. It has one negative control.

### 4.3 Archive area (Logkeeper, extended; forced by EG13)

- **AR1 `archive_bound`**: a record at or below a verified archive cut equals `C(s)` there. It follows from G10, so the uploader is not a premise.
- **AR2 `forget_safe`**: forgetting leaves or an ended segment below a verified archived cut changes no `verify_*` result over the union of keepers and archive.
- `salvage` takes `max(archive cut, max S_k)`.
- AR1 and AR2 go in `history_rules`.

### 4.4 Loglet area (Logkeeper, new; only if OD-EG7; forced by EG21)

- `step_obj: (Item, Req, durable_in) → (Item, Reply)`.
- **LO1** `loglet_refines_contract`.
- **LO2** `ack_after_k_zones`.

### 4.5 RTDB areas (settled; small additions)

- **Tenure and activation:** unchanged (RTF §2).
- **Fold:**
  - `Announce` gains the segment that holds `through` (EG10.5);
  - `σ` metadata gains `t_through` (EG9.4);
  - structural law **WK1 `install_reads_root_only`**: `install` takes the catalog and the tail, and no data file (EG14.3).
- **Reclaim:**
  - `ObjectStore` port obligation `put_create_only` (EG6.5);
  - an `archive_edges` supplier (EG18).
- **Temporal:** `assign` is unchanged.

### 4.6 Not kernels

These are pure where the simulation needs them, tested, and never cited by a safety proof (RT S0):
- the reconciler;
- rendezvous;
- rebalancing;
- warm pool;
- autoscaling;
- the compaction schedule;
- backoff;
- the park and wake service;
- admission limits (C11);
- capability encodings;
- upload scheduling.

---

## 5. Readiness (R1: first, and throughout)

| # | Prerequisite | Evidence (local runs, no CI) | Owner (R10) |
| --- | --- | --- | --- |
| RD1 | RTDB Multi compiles. `implementation-status.json` moves `compilation`, `runtime_discovery` and `tests` off `not_run` (RT `rust/implementation-status.json:7-9`). The owner of each crate runs `cargo check --locked -p <crate>` for `multi`, `directory`, `db`, `server`, `node` and `journal-logkeeper` | Local logs, keyed by commit | Multi lane, or its transferee (OD-EG8); r-w lanes for their crates |
| RD2 | RTDB Multi passes its existing tests on that build (`cargo test --locked -p <crate>`) | Same | Same |
| RD3 | Items 1–4 are closed: RT W1, W7 and W12 land in the shells (RTF:368-379). They break S0 and need no new design. Without this, autoscaling makes things worse (NOTE:347) | Simulation classes "directory down, slow, stale" and "slow node" | Multi lane |
| RD4 | The earlier design is retired: the Allium lease and clock-agreement clauses (RT `allium/rtdb-multi.allium:157,223`) and the MW lease text (item 44) | Absent-name grep gate | W8 (Allium), r-w9-retire-docs |
| RD5 | **The owner decides OD-EG1 and OD-EG4 before LK switch S.** Both change Phase 2 types that have landed (C7). Phase 2 types add `Extend`, `Genesis.prev` and `Genesis.writer` additively; S switches onto them | LKD entry | Owner; then w2-types-keeper |
| RD6 | Both kernel waves reach S and R (LKD:36 U23). RTDB pins a pushed LK `main` SHA after R (RTD:25 U14) | `origin/main` SHAs | LK w1–w10, w80; RT r-w0–r-w11 |
| RD7 | The Bijection `handoff_*` theorems are named in RTDB, so B38 stops being `proved-modulo-upstream` (BJR:73) | Lean names | r-w6-tenure, r-w10-agreement |
| RD8 | **D12 whole-cell simulation, phase 1**: UL10's system trace (RTDB Multi over in-process keepers, UL:38) runs over the kernel paths, with LK simulator batch appends (item 58) | Lean trace replay; every fault class below; no seed fails | r-w10-trace, r-w10-system; LK w3-sim-ops; Multi lane for fakes |
| RD9 | Power-cut qualification on the target device (A-qualified, LKR:102; item 20) | Human-run record | **Owner step OS10** |
| RD10 | The Multi lane's paths have an active owner (OD-EG8) | `AGENTS-COORDINATION.md` entry | Owner |

**D12 runs throughout (EG-W2).** Phase 2 adds the route store, gateways, reconciler, object store with faults, archive, key service, segment extends, park and wake. The **gate is structural (R2): the simulation covers every fault class below, and no seed fails.** Each class has a negative-control seed that must fail when its protection is removed. The fault classes:
- crash at any instruction, and restart;
- disk loss (a new identity), disk full, failed sync (U19 exit), slow disk;
- partition, delay, loss, duplication, reordering;
- clock rates within ρ. Drift beyond ρ is injected only for the Λ and δ laws, to show they fail closed, and elsewhere to show that safety is unaffected;
- the route store down, slow, stale, wrong, or losing writes;
- duplicated reconcilers and false suspicion;
- object store `SlowDown`, 5xx, latency and conditional-write conflicts. An A-obj violation is injected only as a control;
- key service unavailable; credential expiry;
- gateway loss;
- keeper join, leave, upgrade, loss up to `f`, zone loss, and majority loss with archive recovery;
- writer races across `Seal` and `Extend`; orphan segments;
- duplicated and stale compaction workers;
- mass failover; demand spikes; park and wake storms.

UL's "500 seeds (10,000 at release)" (UL:84) and NOTE D12.3's "millions" (NOTE:795) are restated as this coverage gate.

---

## 6. Delete or merge (no guarantee forces them)

Rows that settled designs already schedule (RT E1–E38, LK §E) are not repeated unless the endgame extends them.

| Mechanism | Where | Verdict | Forced away by | Owner |
| --- | --- | --- | --- | --- |
| Member lease (2 s), 500 ms heartbeat, `lost` cancels and stops every holding | RT `multi/src/lease.rs:17,153-154`; `agent.rs:1575-1596` | Delete | EG2, EG3 | Multi lane |
| Writer release on a transient directory or keeper error | RT `agent.rs:655-681` | Delete | EG2 (`after_unavailable`) | Multi lane |
| Suspicion prober and `Dead` marking as authority | RT `admin.rs:624,637-690` | Demote to a reconciler hint | EG3 | Multi lane |
| `ReadFence::confirm` directory read | RT `agent.rs:636-641,714-719` | Delete | EG4, EG8 (`head_lin`) | Multi lane |
| Uncached per-connection directory reads; full scans every second | RT `gateway.rs:318-358`; `admin.rs:593-596`; `member_roster.rs:12`; `dynamo.rs:899-981` | Replace with a cached map plus change feed | EG4 | Multi lane |
| `retry_activation` fixed loop | RT `control.rs:29-43` | Merge into reconciler backoff | EG3 | Multi lane |
| `--protected-placement`, `--rebalance` defaulting to zero | RT `main.rs:430`; `admin.rs:589-590` | Delete the flags; the reconciler is always on | EG3 | Multi lane |
| Directory epoch, placement pins and holder as authority | RTF:62, 379 | Restate as `preferred` hints | EG1 | Multi lane |
| `MemoryDirectory` as the default, with whole-state JSON rewrite and `failed` latch | RT `directory/src/lib.rs:684-776` | Development option only | EG4, OD-EG5 | r-w9-retire-docs owns `directory/**`; the Multi lane switches callers |
| Plaintext directory protocol | RT `directory/src/network.rs:1-6` | Replace with mTLS | EG17 | same |
| One HMAC cell secret; 30 s unbound control grants; replayable Flight proofs | RT `capability.rs:17-92`; `control.rs:206-213` | Replace | EG17 | Multi lane |
| Unauthenticated operator verbs (`drain`, `pin-engine`, `unquarantine`, `roll-engine`, `seal-unused-writer`) | RT `main.rs:94,116-133` | Merge into authenticated intents to the reconciler. `seal-unused-writer` is subsumed by the guard | EG3, EG17 | Multi lane |
| Whole-database `RunPack::build` on a record count; `hydrate_cold_sql`; whole-branch Arrow snapshot per cut; fully loaded ranked catalogs | RT `db/src/multi/sql_checkpoint.rs:189-230`; `multi.rs:226,2032`; `node/src/multi_serving.rs:872-903`; `db/src/multi/ranked.rs:17-18` | Replace with incremental flush, files plus tail, and paged files | EG5, EG8, EG14 | Multi lane; r-w5-compaction |
| Admission by declared size; budget as a fraction of memory | RT `agent.rs:57` | Replace with measured-state limits | EG5, EG19 | Multi lane |
| Fork object copying | NOTE:198 (item 53) | Delete | EG7 | Multi lane; r-w3-reclaim |
| Warm replicas as the way to scale reads | NOTE:325 | Demote to a cache | EG8 | Multi lane |
| LK `Reconfigure` link, `Join{Learn}`, learner floor half of X27, `Discard` (X22), `Life::Departed`, G4's joiner clause, G7's learner clause, `named_ensembles` (X21), the `Holder` move sub-state and barrier, `StartMove`, `writer/reconfigure.rs` | LK `history/src/kernel/types.rs:72`; `src/stream/keeper/kernel.rs:24-27,112`; `authority.rs`; LKR:78-84, 314, 331 | Replace with `Extend`, `named_segments` and `StartExtend` (OD-EG1) | EG10, EG12 | w2-types-keeper, w1-kernel, w6-machines-*, w7-repair, w4-history, w1-tlc |
| Modelled-only obligations C1 (no fork across `Reconfigure`) and C4, and the missing `Writer::reconfigure` proof | NOTE item 57 | Delete as obligations, not prove | EG10 | w1-tlc, w7-takeover-lean |
| Keepers keeping leaves and ended-segment chains forever | LKR:129, 213, 66 | Forget below a verified archive (OD-EG3) | EG13 | w3-engine, w4-history |
| Salvage as a distinct operator flow | LK `verification/target-journal.md` §salvage | Merge into the ordinary successor path | EG13 | w4-shells |
| `user_data_replace_on_change` for allowlist edits | LK `deploy/terraform/logkeeper-cluster/main.tf:124` | **Owner step OS2** (no lane edits it) | EG12 | Owner |

**NOTE proposals not adopted:**
- D2.3 keeper-local record trim, against RT G6 `trim_bound` (EG13.3);
- D4.4 a separate lock or CAS store for failover: the guarded seal is the lock;
- D4.7 a separate minimum-interval store (RT L4);
- D6.2 content-addressed names (EG6);
- D7.1 the epoch in the token (EG8);
- D10.2 per-epoch credentials as a fence: they are narrowed to per-database scope (EG17.4).

**Kept:** `crates/tenure` (item 54) is not deleted. It becomes the settled `rtdb-tenure` (RTF:122).

---

## 7. Tests and simulation only

| Area | Why it is not a proof | Evidence |
| --- | --- | --- |
| Reconciler: backoff, jitter, rate limits, suspicion sources | Liveness. Safety is the guard (S0) | D12; failover time reported as a measured distribution (D4.5) |
| Rendezvous, rebalancing, keeper pool autoscaling, warm pool sizing, the cell-controller loop | Delay only (BJR:103 B39.2) | D12 demand traces; the Go controller is read only |
| Compaction policy (levelled, size-ratio images), read amplification, Bloom filters, footer indexes, cache sizing and hit rates | Soundness is CL-10 and CL-11 (settled). Efficiency is measured | Per-database measurement |
| Object-store retry, I/O lane sizing | Liveness | D12 `SlowDown` class |
| Keeper fair queues, per-tenant limits, certificate overhead (item 34) | Scheduling and performance | Target hardware |
| Gateway route cache and change-feed resync; session resume after gateway loss | Composition of settled B36, G10 and G13 | D12 gateway class |
| Archive upload scheduling; orphan-segment cleanup | Policy. The safety part is AR1 and AR2 | D12 majority-loss class |
| Seal-and-extend write pause | Liveness | Measured per move; no target |
| Park and wake service throughput; credential issuance on wake | Operational | D12 storm class |
| mTLS rotation, capability encodings, token sealing | Bijection already lists these as tests only (BJR "Tests only") | Unit and simulation |
| Restore drills from archive and backups (D2.4) | Operational | A continuous local drill |
| Object-loglet latency, cost and cross-tenant batching (only if OD-EG7) | Vendor figures only (NOTE:600-607) | Measured before any tenant moves |
| Parallel execution in the holder (D11 step 1) | When built, it needs a Lean law `parallel = serial`. The scheduler is tested | — |

---

## 8. Owner decisions

| Id | Decision | Recommendation | Migration, and what changes for in-flight work |
| --- | --- | --- | --- |
| **OD-EG1** | **Seal-and-extend replaces live reconfiguration (D1).** Reopens:<br>- LK B1 live reconfiguration (`StartMove`, barrier);<br>- the `Reconfigure` link (LKR:210);<br>- X21–X23 and X27's learner part;<br>- KK12's learner half;<br>- G4's joiner clause, G7's learner clause, and G8's "Seal and `Reconfigure` after `End`";<br>- G9 and G14 wording;<br>- G10's roster binding on `Reconfigure` (it moves to the genesis, which already has `roster_at`, LK `types.rs:48-55`);<br>- U4's link check (it moves to the genesis).<br>**U17 stands**: the roster stays journal records, with a snapshot record added | **Adopt.** Every segment has a fixed configuration, so obligation C1, C4 and `Writer::reconfigure` (item 57) are deleted, not discharged. It is the only way to change `n` on a live stream (`n` is a genesis parameter, LKR X14; a `Reconfigure` changes one slot). It is also the only way to change backend (EG21) or cross journals (EG15). It is the same mechanism that park, wake, moves, upgrades and rebalancing use. One correction to R3: BookKeeper's hazard needs ack quorum < write quorum (NOTE:563). LK commits `Reconfigure` on majorities of both ensembles, and a joiner counts only once it holds everything (LKR:127 G4). So the case is minimality and capability, not a known bug | **Decide before S (RD5).**<br>- **w2-types-keeper**: add `Extend`, `Genesis.prev` and `epoch_floor` beside the landed kinds now; delete `Reconfigure`, `Learn` and `Discard` at R.<br>- **w1-kernel**: `Kernel/Segment.lean` with VS1–VS7. KL laws over `Reconfigure` freeze and are deleted at R.<br>- **w6-machines-lean/rust**: `named_segments` and `StartExtend`. Unstarted move-barrier liveness work stops.<br>- **w7-repair / w7-takeover-lean**: the custodian retargets from `StartMove` to `StartExtend`. `spare` and `decide` stay. `simulation/reconfigure.rs` is restated over segments.<br>- **w4-history**: roster binding on the genesis; chain verification across `prev`. The six landed authority laws keep their `End` halves; the `Reconfigure` halves are restated for `Extend`.<br>- **w1-tlc**: `SealExtend.tla`; `stale-reader-after-move` over segments.<br>- **w10-streams**: projection per segment.<br>- **w9-rtdb-adapter**: virtual positions; no RTDB API change.<br>- **RTDB r-w2-fold**: the `Announce` segment hint.<br>- **No lane starts** C1 or C4 proofs, a `Writer::reconfigure` proof, or new `Join{Learn}` uses |
| **OD-EG2** | **Five voters, 2/2/1, for every stream (D2.1).** Reopens LK U3's `n = 3` for application streams (LKD:16) | **Adopt.** Two copies is never the steady state (item 15). Record the zone-outage limit (EG11) in deployment docs | No kernel change (generic in `n`).<br>- w9-rtdb-adapter: genesis default `Params.n = 5`.<br>- r-w10-system: UL6 drops the split (UL:34).<br>- Existing streams move at their next extend.<br>- Fleet capacity: OS2 |
| **OD-EG3** | **Archive tier, and keepers forget below a verified archive (D2.2, D2.3 amended).** Reopens LK G6's "links and leaves are kept" (LKR:129), G10's "proofs stay valid across trim and `End`" (now against keepers or archive), and X15's `Departed` as locate source | **Adopt.** It is the only way keeper state stops growing with history length (§0.4a). It makes salvage an ordinary path and gives a regional backup (item 14). Record trim stays Writer-only | w3-engine (upload output; forget); w4-history (AR1, AR2, `verify_archive` over chains); RT r-w7-erase (`archive_edges`); OS6. Lands with or after OD-EG1's switch |
| **OD-EG4** | **Per-stream writer principal in the genesis (D10.3).** Reopens LK G9, X24 (`Ctx`, LK `kernel.rs:31,335`), A-writers' scope, and the `Genesis` type | **Adopt before S (RD5).** It is the only way LK G1–G9 stay meaningful on a shared fleet | w2-types-keeper (`Genesis.writer`, `readers`; the `authorized` conjunct; KK-A); w2-kwire (none: the genesis is opaque on the wire); w1-kernel (K8 `WriterDiscipline` per stream); w9-rtdb-adapter (keyed genesis takes D115's database principal); RT W8 (one principal per database, certificate at bind); OS3 |
| **OD-EG5** | **Route store: a managed key-value hint table per region (D8.4).** It holds `preferred`, cell and version; never the name binding. The JSON directory becomes a development option | **Adopt** (C1). [M]'s alternative was rendezvous plus a `Claim` hint, with no store. It is rejected for placement churn on node-set changes, for the lack of per-database overrides, and because it puts keepers on the routing path | Multi lane: gateway, admin, `directory/**` callers. r-w9-retire-docs: `directory/**`. OS1 |
| **OD-EG6** | **Cross-cell moves keep the incarnation.** (a) Segments may cross journals: a successor genesis binds the target journal's roster, and all of a region's journals are verified under its configured anchor set. (b) Activation control streams are scoped per region shard, not per cell | **Adopt with OD-EG1.** Otherwise every rebalance across cells expires tenants' tokens and cursors (BJR:49 XC7) | w4-history (multi-journal anchor set); w6-machines (extend across journals); RT r-w6-tenure (activation scope); Multi lane |
| **OD-EG7** | **Object-storage loglet (D3).** | **Adopt the contract (EG21) now. Build it in D3's slot of R1 order.** Move tenants only after measured latency and cost (NOTE:528). The regional journal ensemble stays as the floor (EG20) | A new LK loglet lane (§4.4). OS7. No in-flight lane changes |
| **OD-EG8** | **Transfer the inactive Codex Multi lane's paths**: `server/src/multi/**`, `node`, `db/src/multi/**`, `rust/crates/multi/**`, lineage and settlement (`AGENTS-COORDINATION.md:180`), plus W8 call sites (RTD:26 U15) | **Transfer** to EG-W1, EG-W3 (Multi part), EG-W5 and EG-W9 lanes. Keep UL9's theorem names `noninterference_mod_forks` and `lineage_exact` (`AGENTS-COORDINATION.md:288`). Without it, RD1–RD3 and D5 wait on a usage limit | Record the transfer in `AGENTS-COORDINATION.md`. The U23 moratorium (RTD:34) binds the new owner. The Codex branch is merged or retired per the "merge, then delete branches" rule |
| **OD-EG9** | **Per-table locality key (D11, R9)** in Bijection's data model | **Fix its meaning now and use it later.** It is an optional declared table property: "when set, the storage-order prefix within which IIDs hash". It has no RTDB change in this pass, and no table sets it until D11 step 2 | A Bijection schema lane (b-w19 value order, or a new lane). None now in RTDB |
| **OD-EG10** | **Amend the NOTE's Authority rule** (NOTE:412) to read: "the log epoch per stream (data and activation control streams) and the storage root; the serving lease is a beyond-model timing law". Also amend the Time rule (NOTE:413) to "commit time is RTDB `assign`", and the Erasure rule (NOTE:414) to "RTDB key generations; Bijection unit keys for protected records" | **Adopt the wording.** No mechanism changes | NOTE text (owner) |

---

## 9. Scaling one database (R9): interfaces kept separable

| Interface (NOTE:494-502) | Already present |
| --- | --- |
| A log position that can become global | EG10 virtual positions. A striped log would be a loglet behind EG21, sealed as a whole (RES/notes/ordering_and_shared_logs.md §5) |
| Execution that reads the log | RT `Fold` over `H` (RTR B.2) |
| State split by key prefix | IID tries (RTR B.4) |
| Batches with declared read and write sets | Bijection `ASSERT` guards; RT J7 and J40 `guard_exact` |
| Per-table locality key | OD-EG9 |

Serial equivalence stays RT G2 (RTR:122). Partitioned orders stay off the roadmap (NOTE:502).

---

## 10. Rulings R1–R10

- **R1. Agree, with one flaw in the timing of decisions.** The work order stands. But OD-EG1 and OD-EG4 change Logkeeper Phase 2 types that have already landed, so they must be decided before LK switch S (RD5), even though their work comes third and fourth. Items 1–4 belong in readiness (RD3), because D12's "directory down" class fails on them immediately.
- **R2. Agree.**
  - Failover time and wake time do not depend on data size (EG3, EG14).
  - Fork cost does not depend on data size (EG7).
  - The simulation covers every fault class, and no seed fails (§5).
  - `n`, `f`, `q_W`, `quiet_ms`, Λ, `D`, `k` and cell and memory limits appear only as configuration inside laws.
- **R3. Agree,** as OD-EG1 and OD-EG2, with the correction in OD-EG1: the case is minimality and capability, not a known Logkeeper bug. Two additions:
  - D1 also deletes `Learn`, `Discard`, `Departed` and the barrier.
  - U17 survives.
- **R4. Agree. Reconciliation:**
  - **ERASE's meaning is RT's** (G11, X3, X6, X27).
  - **Crypto-shredding is RT's generation rotation** (RTE:30-31). The NOTE's "one key per erasure unit" was not RT's choice: DEC-E1 (RTE:112) took one key per `(incarnation, generation)` with per-unit data keys, because ERASE scopes are arbitrary and not known at write time.
  - **LK U18** destroys history *signing* keys (LKD:31). It protects past heads from forgery (item 11) and removes no data. Keepers hold only RT-sealed frames, and leaves digest ciphertext (RTR:343 LA-20). Proofs therefore survive erasure, and keeper copies are covered by RT key destruction plus trim or forget.
  - **Bijection CL7** is the sealing layer above RT. The adapter seals protected records under custody unit keys before they reach RT (BJ-SEC:610-615). Retirement covers the engine's copies (BJ-SEC:590-592). The erased placeholder keeps `identity` and `host` (BJ-ERASE:92-260, which closes BJD:92's gap).
  - **The result is two layers, one meaning, and no new mechanism.** Unit keys cover what Bijection knows at write time. RT generations cover arbitrary ERASE scopes.
- **R5. Holds.**
  - B38.1 rests on `handoff_fences`, which is RT S2 over LK G2 (BJR:65), not on placement.
  - K10 records cuts, never epochs, and `RouteEpoch` is a hint (BJR:43, 542 E95).
  - D108's fields are RT theorems over tenure.
  - **Gaps:**
    - (1) the theorem names are still owed (RD7);
    - (2) `handoff_fresh` across segments needs EG10.4's `epoch_floor`;
    - (3) `handoff_exact`'s "committed head" becomes the virtual head;
    - (4) RT's `handoff` verb must be a log-epoch claim (seal plus `handoff_exact`), never a directory placement;
    - (5) the route store must never hold the name binding (EG4.4).
- **R6.** The region's journal ensemble provides `stamp` for every database, keeper-backed or loglet-backed (EG20). While keepers scale, verifiers use the journal ensemble current at a verified `roster_at`, with a fresh challenge. RTDB's accuracy check uses the same service (LA-11). A region with timed originals is never keeper-free.
- **R7. Agree.** D7 adds no token. RT's token and Bijection B36 already carry `(incarnation, position)`, and XC1 forbids epochs. D7 contributes only "any node may serve", under PA-1 and PA-2 (EG8).
- **R8. Verified against RTT:304-305.** The rule matches TS2 only for observed requests. "head" must mean the previous batch's time `t_c` (RTR X43), not the head position. The tick is 1 µs (RTT:145). Explicit times, hints, Λ, `tMax` and S5 complete it. The new obligation is EG9.4.
- **R9. Agree.** §9 and OD-EG9.
- **R10. Agree.** Routing is in §6, §8 and §11. Two notes:
  - D5 and D6 also touch Multi paths (`db/src/multi/**`), so OD-EG8 gates EG-W3 and EG-W4 too.
  - Bijection `external/control` is read only, so the warm pool and autoscaling are owner step OS9.

---

## 11. Workstreams (EG-W1 onward), in R1 order

| EG-W | Scope | Guarantees | Owners |
| --- | --- | --- | --- |
| EG-W1 | Readiness RD1–RD4, RD10 | — | Multi lane or transferee (OD-EG8); r-w lanes; r-w9-retire-docs |
| EG-W2 | D12 whole-cell simulation, throughout | all | r-w10-trace, r-w10-system, r-w2-replication (`simulation`); LK w3-sim-ops, w5-contract-rust; Multi paths for fakes |
| EG-W3 | D5 bounded holder | EG5, EG9.4, EG14.3 | r-w5-compaction, r-w3-storage, r-w2-fold; `db/src/multi/**` |
| EG-W4 | D6 workers, forks, create-only | EG6, EG7 | r-w5-compaction, r-w3-reclaim, r-w3-storage; Multi paths |
| EG-W5 | D4 and D8: liveness from the log, route hints, reconciler | EG1–EG4 | Multi paths (OD-EG8); r-w6-tenure (`policy`); r-w9-retire-docs |
| EG-W6 | D1 segment chain | EG10, EG12, EG15 | w2-types-keeper, w1-kernel, w6-machines-*, w7-*, w4-history, w1-tlc, w10-streams, w9-rtdb-adapter; RT r-w2-fold, r-w6-tenure |
| EG-W7 | D2 five voters and archive | EG11, EG13 | w9-rtdb-adapter, w3-engine, w4-history; RT r-w10-system, r-w7-erase |
| EG-W8 | D10 security | EG16, EG17 | w2-types-keeper, w1-kernel; Multi paths; Bijection b-w21 (binding) |
| EG-W9 | D9 park, wake, admission | EG14, EG19 | r-w6-tenure, r-w2-fold; Multi paths; LK keeper scheduling |
| EG-W10 | D3 loglet | EG21 | New LK lane |
| EG-W11 | D7 stateless readers | EG8 | r-w2-fold, r-w4-query; Bijection b-w20 |

EG9 needs no workstream beyond EG-W3's `σ` row, because r-w4-temporal owns `assign`. EG18's inventory rows go to r-w7-erase inside EG-W7. EG20 and EG22 hold already and are kept by EG-W2's controls.

---

## 12. Owner steps (infrastructure; exact content; no lane edits infra, Terraform, deploy or `.github`)

| Id | Step | Content |
| --- | --- | --- |
| OS1 | Route-hint table (OD-EG5) | One DynamoDB table per region, `rtdb-routes-<region>`.<br>- Partition key `database_id` (S). Attributes `cell` (S), `preferred` (S), `version` (N, conditional writes), `updated_at` (N).<br>- On-demand capacity; point-in-time recovery on; DynamoDB Streams `NEW_AND_OLD_IMAGES` for the gateway change feed.<br>- IAM: gateways `GetItem` plus stream read; the reconciler `PutItem` and `UpdateItem` with a condition on `version`.<br>- The name binding is not stored here. |
| OS2 | Keeper pool | One ASG per zone, over at least three zones, from an instance-store launch template.<br>- `disable_api_stop = true`, `disable_api_termination = true`, scale-in protection.<br>- A launch lifecycle hook that runs `journal enroll`, and a termination hook that runs `retire` before terminate.<br>- Remove `user_data_replace_on_change = true` (LK `deploy/terraform/logkeeper-cluster/main.tf:124`). Read the allowlist and limits at runtime from an SSM parameter.<br>- Five voters as 2/2/1, or 2/1/1/1 where the region has four zones. |
| OS3 | Private CA | One ACM Private CA per region, with a certificate template per role: keeper, writer (database principal), reader, repairer, enroller, gateway, node, directory, controller.<br>- Short-lived leaves with automatic renewal and hot reload.<br>- A database-principal leaf is issued at bind (D10.2, EG16). |
| OS4 | Key vault | A KMS key per region wrapping RTDB's `KeyService` vault. The key policy admits only the key-service role. Generation keys are destroyed in the vault by the collector's `Condemned<Key>` path, never by deleting the KMS key. |
| OS5 | Per-database storage credentials and create-only | IAM role `rtdb-holder`, assumed at bind with a session policy that limits `s3:GetObject`, `s3:PutObject` and `s3:DeleteObject` to `arn:aws:s3:::<bucket>/<hash(db)>/<incarnation>/*`, with session tag `db`.<br>The bucket policy:<br>- denies `s3:PutObject` on data prefixes unless the request carries `If-None-Match: *` (condition key `s3:if-none-match`), so writes are create-only (EG6.5);<br>- denies writes whose `aws:PrincipalTag/db` does not match the prefix. |
| OS6 | Archive bucket (OD-EG3) | One S3 general-purpose bucket per region.<br>- Versioning on, SSE-KMS.<br>- Prefix `archive/<journal>/<hash(stream)>/`. Write is limited to the keeper role; read to keeper, repairer and node roles.<br>- A lifecycle rule that expires noncurrent versions. |
| OS7 | Object loglet (OD-EG7 only) | S3 Express One Zone directory buckets in at least two zones; a DynamoDB sequencing table with partition key `segment_id` and attributes `promised`, `head`, `cut`, `ended`, using conditional writes; an IAM role for the loglet. |
| OS8 | Keeper metrics | A `metrics_listen` address in the launcher, and a security-group rule from the monitoring subnet to that port (item 39). |
| OS9 | Warm pool and autoscaling | In the cell controller (Bijection `external/control`, read only): a pool of pre-started nodes, scaled on smoothed demand with controlled steps, draining the least-busy nodes first. |
| OS10 | Power-cut qualification | RD9 on the target instance type, with its recorded result (A-qualified). |
