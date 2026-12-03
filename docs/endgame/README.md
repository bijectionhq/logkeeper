> **Historical record (rev 2/rev 3). Superseded; see [SPEC.md](SPEC.md), [CONTRACT.md](CONTRACT.md), and [IMPLEMENTATION.md](IMPLEMENTATION.md) for the current design.**

# Endgame design, unified

**`SPEC.md` governs** (revision 3, the unified primitive design, adopted 2026-12-03, and built as a hard cutover). Where this README or an annex disagrees with it, `SPEC.md` wins. Its section 9 and Appendix A list the decisions and the clauses they override.

**How to read this file now.** Sections 0 to F and I are the design record of revision 2. Where they describe these mechanisms, the cutover deleted them: per-read leases, the member and directory leases, the activation authority and its takeover policy, `Guard` and guarded claims, the live-reconfiguration family (`Reconfigure`, `StartMove`), the binder and the root stream, the placer and its queues, per-database leaves and credentials, the per-scope issuer, STS storage sessions, the EFS and file-backed key vaults, `forks/` markers, the drill's seal-and-extend acts, and the archive as a restore path. Their replacements are in `SPEC.md`: claim and release recorded by keepers (P1), the steward and custody, the unified Logkeeper reconciler, cell-scoped roles, the issuance function and the per-cell CA (P6), the P4 table, key media on key buckets (P5), the history window with as-of reads (§5.9), obligations as due items, and bounded fork depth (limit 18). **§G (infrastructure) and §H (implementation status) are current.**

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.** The preamble below and sections 0 to F and I are the revision-2 record; sections G and H are the revision-3 record.

2026-12-02. This file unifies the converged guarantee list and the five converged boundary designs into one design:

| Short name | File |
| --- | --- |
| **EGL** | `00-guarantees.md` (EG1–EG22, OD-EG1–OD-EG10, OS1–OS10) |
| **B1** | `1-readiness-and-simulation.md` |
| **B2** | `2-log-segments-and-keeper-pool.md` |
| **B3** | `3-storage-engine.md` |
| **B4** | `4-liveness-routing-and-reads.md` |
| **B5** | `5-security-tenancy-and-elastic-cells.md` |

**Precedence.** The boundary files stay as detailed annexes. Where one of them conflicts with this README, this README wins. §0.2 lists every clause it overrides.

**Revision 2 (critique pass).** This revision answers the three critiques in `drafts/critique-{soundness,operability,executability}.md`, cited as **CS-Fn**, **CO-n** and **CX-n**. Section **I** gives every finding's resolution, or the reason it is rejected. Where the text below changed because of a finding, the row cites it.

**Pins (re-pinned for revision 2).** Every repository was fetched before this pass: Logkeeper `9e791f6ca9`, RTDB `a4dd57b732`, Bijection `4372355693`. The critiques read LK `732d1e5c10`, RT `9a5609a0a6` and BJ `8b9d541132`. Since those:
- LK added `bc3d6119` (an authenticated roster `Operator` with `reconfigure`, `src/stream/journal.rs`) and the keeper publication link (`stream_durable`).
- RT changed only temporal and System Lean and evidence.
- BJ changed only verification inventory and a guard fix.

No cited text moved except as noted here. The NOTE (`docs/design-issues-2026-12-02.md`) has had no commit on any ref since `3491db3b`, "add lease and failover refinements and the research behind the study". That is the version every boundary and critique read, together with `docs/research/serverless-database-design-inspirations.md` and `docs/research/notes/*`. This pass re-checked these facts with git only:
- Logkeeper's proposer still maps `Unauthorized` and `Busy` to `JournalError::Unavailable` (LK `src/stream/proposer/mod.rs:245-248`).
- RTDB's DynamoDB directory still creates a table stream (RT `rust/crates/directory/src/dynamo.rs:166`).
- LK `main` carries the live-reconfiguration family, landed and linked:
  - `HolderEvent::StartMove` (`src/stream/proposer/holder.rs:262`);
  - the session's automatic producer `move_for` → `Command::Move` (`src/stream/writer/session.rs:623-646`), mapped to `StartMove` (`session/holder.rs:73`);
  - `Operator::reconfigure` (`src/stream/journal.rs`, `bc3d6119`).
- LK `src/stream/placement.rs:37,63,145` hard-codes three members. `deploy/terraform/logkeeper-cluster/kernel.tf:43` sets `application = { members = 3, max_members_per_zone = 1 }`, while `rtdb_activation` is already `{ members = 5, max_members_per_zone = 2 }` (`:42`).
- RT lease renewal reads the activation binding in Multi (RT `verification/kernel/README.md:51` X8, `:294`).

Nothing was built, run or modified. Citations are `DOC §section` for the annexes. Repository citations are `repo path:line`, or the annex's own `DOC:line`.

---

## 0. Result

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

### 0.1 Cross-boundary resolutions

Each row resolves a point where two boundaries designed the same thing differently, or where a boundary left a point open. The rows are numbered J1–J24. J19–J24 are new in revision 2.

| # | Point | Annex positions | Resolution | Reason |
| --- | --- | --- | --- | --- |
| **J1** | **Authority vocabulary** | EGL EG1 has two concepts plus Λ as a law. B4 uses "activation window" and `holder_hint`. B5 adds leaves, an issuer and a `preferred` that gates issuance | **Exactly two authorities and one isolation root.** See §0.3 | Every annex already agrees that placement is a hint (RTF:209; RT S0). What was missing was one vocabulary for the new words B4 and B5 introduce |
| **J2** | **Failover under route-gated issuance.** B4 is claim-first: any deterministic candidate claims, and the keepers arbitrate (B4 OD-LR1). B5 gives write leaves only to `preferred` (B5 IS1), and keepers admit only `principal = genesis.writer` (B5 KK-A1). **Together, a B4 candidate cannot claim.** | — | **A standby write leaf (OD-U1).** The placer names `preferred` and one `standby` in the route item. The issuer gives write leaves to both, and both renew them. On a request that cannot be served, the router sends `Activate` to the standby. The standby already holds a leaf. It first checks its own preamble to `preferred` (two-path evidence, CO-18), then makes a guarded claim, and the keepers arbitrate. Only after it is `Writable` does the standby report `Held` to the placer, which then records it. If there is no standby, or it is unreachable, or it answers `Overloaded`, the router queues `failover(d)` at the placer (CO-4). **Standby rule (`decide`, CO-4):** the standby is in a different zone from `preferred`. It is spread by rendezvous over that zone's nodes, and counted against the target's `AwakeState` admission as a standby share. A displaced holder is not re-picked as standby within the exclusion window. Re-picks after a node loss go through a rate-limited `standby` queue | This keeps both of B4's properties: failover survives an outage of the route store and the placer, and a false suspicion of an **active** holder is invisible (CS-F12). It also keeps both of B5's: issuance is two-party (BR2), and a compromised node reaches only databases routed to it. The cost is stated: two nodes per database hold write rights, not one. BR1 is restated over `{preferred, standby} ∪ servers`. **Before EG-W8** there are no leaves. The standby is then a pre-designated candidate under today's identity check, so BR2's rationale starts at W8-6 (CO-21) |
| **J3** | **How routes reach routers and the issuer.** B4 uses a lazy cache invalidated by replies, with no change feed (OD-LR2). B5's router and issuer keep a map fed by DynamoDB Streams (B5 S4). EGL OS1 has Streams | — | **No change feed anywhere.** The router keeps B4's bounded lazy cache. The issuer does one consistent `GetItem` per issue or renewal. On a store error it renews from its last view of that database **only if `now − read_at ≤ V_view`, and caps `notAfter ≤ read_at + V_view + T_leaf` (CS-F5)**. The view cache is bounded by configuration, and an evicted view means renewal is refused during an outage (CO-6). **The item is written only by the placer** (all attributes except `intent`) and by operators (`intent` only). Nodes write no route attribute | B4's reasons hold: router memory is bounded by configuration, and nothing fans out region-wide. A displaced node keeps its rights for at most `V_view + T_leaf` (TL-LEAF restated). That is exposure only, because the epoch fences it and grants need the current holder's own key (J23). **The route store is a data-plane dependency beyond `V_view + T_leaf`**, as are the issuer and KMS (EG2). With the placer as the only writer, B5's A-route-writers holds |
| **J4** | **Router replies under end-to-end TLS.** B4's route step is driven by node replies (`NotHolder`, `Fenced`, `HolderActive`, `Stalled`). B5's layer-4 router never sees a reply | — | **A route preamble.** Before splicing, the router sends the node one PROXY-protocol v2 header with a TLV `{d, mode, kind: Connect \| Activate}`. The node answers with one verdict frame: `Accept`, `NotHolder{successor?}`, `HolderActive`, `Overloaded{dimension}` or `NotServing`. Then raw bytes are spliced. The preamble is plaintext and unauthenticated, so it is a hint (EA2): a forged one only misroutes, and the node still terminates TLS with `d`'s leaf or refuses | B4's `route_step` runs unchanged over preamble verdicts, and B5's router still holds no key and sees no plaintext. A `Stalled` fresh read cannot reach the router. **The reader node marks `d` stalled and answers `NotServing{stalled}` on the next preamble for `d`, and the router then activates the standby (CS-F11).** Nodes never need the standby's address, and they keep no route permission |
| **J5** | **Where a chain seal starts.** EGL EG10.5 and §4.5 add a segment field to `Announce`. B1 O-Chain, NC-WALK and the TLA scenario `walk-from-announced` use it, and so does B4 FO1's hypothesis. B2 D9 withdraws it, because a waker reaches its newest `Announce` only after sealing (RTR:203, 341) | — | **B2's witnessed hint, made create-only (CS-F3).** There is no `Announce.segment` field and no `claim(…, from)` parameter. The hint sources, in order, are the session cache, the per-log hint objects, then `V`. A member of the successor segment (its archive uploader), once it holds a committed entry, creates one **per-segment hint object** `archive/<home>/<h(V)>/hints/<base:020>-<h(genesis)[..16]>` with `If-None-Match: *`. `<home>` is the journal of `V`'s first genesis, fixed for the log's life, so a cross-journal successor writes under `<home>`. The walker LISTs the prefix (strongly consistent) and tries hints in descending `base`, stopping at the first that passes `Witness`. No archive object is ever overwritten | B2 D9 is right that the field is circular. Moving the writer to the keepers removes the only RTDB-node write to the archive bucket. A blind-overwrite hint can regress under a delayed PUT, can be poisoned by any keeper, and is ambiguous across journals. Create-only names under `<home>` remove all three: the genesis digest has a nonce (LK `history/src/kernel/types.rs:48-55`), so a future name cannot be pre-squatted, and a forged high `base` fails `Witness` at the cost of one round |
| **J6** | **The segment chain against root publication and trimming** | B2 §2.6–2.7; B3 §2.4, §2.8; RT G6 | **One order, one invariant chain** (§B.4). Flush cut, then `Publish`, then `Announce`, then RT `trim` at `trim_bound` (K = 2). Trim is mapped per segment, then archive upload, then keeper forgetting. The chain: a segment is forgotten only if it is fully trimmed, archived and ended. Fully trimmed means it lies below the older of the two recovery `Announce`s. So no RTDB replay, backward navigation or hint walk ever needs a forgotten segment. P-ST1 applies per segment | B2 and B3 each stated half of this chain. B3's OD-ST5 (the change feed served from files) is what keeps the log tail-only, so no feed `Hold` pins an ended segment |
| **J7** | **Park and wake against the log tail and the root** | B2 D10 (custody for idle heads), B3 §2.14, B4 deadlines, B5 §2.10 wake order | **One park sequence and one wake sequence** (§B.5). A wake is always the placer's `wake` queue. Deadline items feed that queue. The custodian keeps a parked head segment sealable. A park may extend onto the object tier. A wake reads the top page and an empty tail | Each annex had one part. Joined, a parked database has no holder, no leaf, no timer and no keeper state that grows with history. Its obligations still fire |
| **J8** | **Admission and backpressure across keepers, holders and the warm pool** | B2 keeper `Busy`, mapped to `Unavailable`; B3 `admit_bytes`; B4 I/O lanes; B5 `admit`, `Busy` with `rtdb/overloaded` | **One refusal vocabulary, one nesting law, one signal formula** (§B.6). The tenant sees only RTDB's typed `Overloaded{dimension}`. Keeper `Busy` and `Full` are backstops that a configuration law (`limits_nested`) keeps from firing first. Every tier publishes `utilization = max over its dimensions of use ÷ limit`, and each is scaled by target tracking on that value | Without the nesting law, a keeper backstop surfaces as `Unavailable`, and RT G13 reads that as "maybe committed" |
| **J9** | **Journals per cell or per region.** B2 D11: a database's journal is chosen by rendezvous over the region's journals, so a move needs no log action. B5 §2.10: keeper journals are cell-scoped | — | **Cell-scoped data journals, region-scoped control journals (OD-U2, amended by CS-F1).** A database's data streams live on its own cell's journal. A cross-cell move extends onto the target cell's journal. **The journal is chosen only when a new segment is created** (genesis or extend). Adding a journal or keepers never moves an existing segment (CO-9, CO-10). The **activation shard streams** live on the region's **control journal** (one or more journals in region scope, in the anchor set, with their own pool). The anchor set and the `stamp` verifiers stay region-wide (TM4) | A cell is a failure boundary for the processes we run (NOTE:417). Under region-wide data journals, one journal losing quorum hits a share of every cell. The binding of a region-unique name must have one region-scoped authority, or a cross-cell move needs two-stream atomicity. That authority is sharded, so a control-journal fault affects only the names of its shards. The extend is one seal round, off the serving path, and is the same operation B2 already uses for every other move |
| **J10** | **Genesis principals** | B2 has `writer` and `readers: Vec`. B4 OD-LR5 names the node role as reader. B5 has `writer` and `reader`, both holder principals, with reads route-gated (OD-SC10) | **`writer` and `reader`, one field each, both naming holder principals of `(d, inc)`.** `Ctx` keeps `identity` (the process), adds `principal`, and gains B2's `create_floor`. B5's "VS8 `principal_inherited`" is B2's **VS11**. **OD-LR5 is superseded** | B5 S1, S9 and §0.2(a, d). A list of readers invites node identities, which are placement |
| **J11** | **TLA+ for seal-and-extend.** EGL §4.1 and B1 §2.10 add a new `SealExtend.tla` with a link to Lean. B2 D16 adds no new spec | — | **No new specification.** `StreamJournal.tla` is restated with two segments and `Extend` (B2 §5), and **B1's link discipline is applied to it**: edges are steps, invariants are equal, nothing is omitted (L1–L3), with SIM-T1–T3 retargeted to `Logkeeper/Virtual` | Lean's `VSystem` already quantifies over interleavings, including loss and wipe (B2 D16), and the progress laws are Lean (LV7, LV10, VS12). An unlinked model would be a second design (item 44), so the restated model carries the link |
| **J12** | **Fresh-read head** | EGL EG8.3 says `head(Acknowledged)` | **`head_lin`**, as RT G5 settled (B4 F1). EG8.3 is corrected | — |
| **J13** | **Reconciler and placer** | B4 has a reconciler. B5 has a placer that is "the same function" | **One placer**: a pure `rtdb-placement::decide` with a shell, and separately rate-limited queues `wake`, `failover`, `park`, `moves`, `drain`, `marks` and `due`. It runs per cell, plus one instance in region scope | — |
| **J14** | **Paged catalog** | B1 OD-RS3 and B3 OD-ST7 are the same decision | **Merged as OD-ST7.** O-Size's catalog clause gates from EG-W3 | — |
| **J15** | **Worker autoscaling** | B3 OS-ST3 scales workers from the cell controller. B5 S14 scales nodes by ECS target tracking | **Both scale by ECS target tracking** on EMF metrics: `RTDB/Cell NodeUtilization` and `RTDB/Workers WorkerUtilization`. Bijection's `external/control` is not used | The elastic pool scales Bijection deployment work (B5 S14) |
| **J16** | **Keeper refusal classes at the contract** | B4 OD-LR4 (`Active`). B5 SC5 (`Unauthorized` definite) | **Both adopted, decided before switch S, in one change set**: `Active{quiet_ms}` for a refused guarded Writer seal. `Unauthorized` is definite only when no keeper of the round may have accepted, otherwise `Unavailable`. `Busy` keeps its X25 class, because J8 makes it a backstop | One reopening of the refusal encoding, not two. **This is the only pre-S item that is forced (CX-6).** S freezes the `journal_contract::next` error set that RTDB's takeover switch consumes, and that switch (W1-6) is part of readiness |
| **J17** | **Identifier collisions** | B1 SA1–SA5 (harness) against B5 SA1–SA5. B2 OS-L* against B4 OS-L*. B2 VS8 against B5 VS8 | Harness assumptions become **HA1–HA5**. B5's become **EA9–EA13**, and B4's EA-L1 and EA-L2 become **EA14** and **EA15**. B4's EA-L3 merges into EA13. Owner steps are renumbered **OS-1 to OS-25** (§G). VS numbering follows B2 | — |
| **J18** | **When the principal types land (rewritten, CS-F8, CX-3, CX-6).** B2 D17: `Genesis` fields land in E1, after R. B5 SC1 lands them right after the decision | — | **Three sets, each in the slot of the guarantee that forces it (OD-EG11).**<br>1. The **pre-S set** is J16 only: `Active` and the `Unauthorized` classification.<br>2. The **chain set** is `Extend`, `Prev`, `Backend`, `Params.wire`, `create_floor` and the forget actions. It lands after R, in the D1 slot (EG-W6).<br>3. The **principal set** is `Ctx.principal`, `Genesis.{writer, reader}`, `authorized(ctx, b, g)`, `may_read`, KK-A1–A6, VS11, URI-shape classing and `Attach` (B5 SC4), and the genesis builder naming the holder principal. It lands in the D10 slot (EG-W8) **as one pinned step after the issuer and the agent's leaves exist** (W8-6 → W8-14). No genesis without `writer` exists after that step, and test streams created earlier are discarded (NOTE:10: no production stream) | Revision 1 landed the conjunct before S, but nothing could present a principal until EG-W8. That would have made every RTDB Writer request `Unauthorized`, so readiness (W1-11) could not close. Its premise, "KK1–KK20's `ensures` are written once", was also false: the chain set rewrites KK1 to KK1′ (`FloorAdmits`) anyway. Landing the conjunct with its leaf source keeps readiness free of D10 (R1), keeps one authorization shape (no `Option`, no flag), and reopens the kernel once per guarantee |
| **J19** | **The activation binding has a holder and a read path (CS-F1, CO-7)** | B5: the issuer writes the activation streams and "reads lineage" from them (B5:189, 198). RT X8: renewal reads the binding (RT `verification/kernel/README.md:51, 294`) | **The binder.** Each activation shard stream is held exactly like a database: a route item `~activation/<shard>`, a `preferred` and a `standby` **binder** replica, the same `plan` and `session::step`, and the same tenure laws. Its genesis `writer` is the shard holder principal `urn:rtdb:activation:<shard>:write`. The binder serves `Bind{d} → {binding, read_at}` to a caller holding a leaf for `d`. It computes the answer by `read_cut(Fresh)` (`head_lin` invoked after the request arrives, CU1). `renew_plan` takes `requested_at` before calling `Bind`, as X8 takes it before its reads. Create, fork, restore and cross-cell moves append through the shard holder | This reuses the holder kernel, `read_cut` and the router, and adds no mechanism. G16.5 and `stale_service_bounded` keep their proofs, because the read is still linearizable and still follows `requested_at`. `Bind` reveals only `d`'s own binding, so no node principal reads another tenant's lineage. The issuer becomes stateless again. **Stated limit:** create, fork, restore and binding renewal for the names of a shard wait while that shard has no holder |
| **J20** | **Issuer scope and cost (CO-5, CO-6, CO-13)** | B5: one regional issuer, KMS `Sign` per leaf | **One issuer service per cell, plus one in region scope** for binder and region-placer leaves. Each scope has its own KMS-held subordinate CA under the regional root. An issuer task holds a **short-lived in-memory intermediate** signed by its scope's KMS key, and signs leaves locally. KMS is called per intermediate rotation, not per leaf. A cross-cell move obtains its target leaf from the target cell's issuer. The issuer is a scaled tier (`RTDB/Issuer IssuerUtilization`) | One cell's issuer or KMS fault no longer stops writes in other cells, and KMS quotas bound rotations, not awake databases. The intermediate adds no new class of exposure: a compromised issuer task can already call `Sign` for any leaf while it holds its role. After eviction, the exposure lasts until the intermediate expires, a configured bound like TL-LEAF. BR1 and BR2 are unchanged |
| **J21** | **One decider per count; deploys and rebalancing without a human (CO-8, CO-9, CO-20)** | B5: the placer drains below a scale-in threshold, and ECS target tracking also scales in. B2: `Rebalance` toward `place(current roster)` | **ECS target tracking is the only decider of node and worker counts.** The placer drains a node only when the service's desired count is below its running count, picking the least-loaded node, whose protection then clears. **Deploys:** nodes write their task-definition revision in their member row. The placer's `drain` queue drains nodes whose revision is not the primary deployment's, at the `moves` rate. **Keepers:** the pool manager moves segments only off a keeper that breaches a per-keeper limit, never toward a newly added keeper, and scales with hysteresis given as configuration. Workers stop only between jobs (on `SIGTERM`), with a scale-in cooldown | Two thresholds on one count oscillate (drain, refill, drain). Rendezvous toward an autoscaled roster churns segments, as EGL C1 already argued for routing |
| **J22** | **A holder that commits but cannot serve (CO-3)** | RT L2 keeps an active holder (RT `verification/kernel/5-fencing.md:460`). EA13 removes probe-based replacement | **A local serving watchdog and one activity source.** (1) Every keeper-visible activity of a holder is submitted through the serving pipeline: flush cuts, `Announce`, accepting worker roots, and `trim`. A wedged pipeline therefore stops all activity, and the guard opens after `q_W` (RT L1). (2) If admitted work for `d` has made no progress for `w_serve` (configuration), `plan` gives `Release{to: None}` (LR1′). (3) A node whose watchdog fired for every holding, and that still cannot serve, exits non-zero, which is a crash under A-node | A gray failure (serving dead, maintenance alive) would otherwise keep the guard closed with no human-free recovery. The watchdog reads only the node's own pipeline, never a control signal, so LR1's reason (no release on a control signal) still holds |
| **J23** | **Deletion grants are bound to the current tenure (CS-F2)** | B3: a grant signed by any write leaf of `(d, inc)` over an installed epoch, with no `notAfter` check (B5:330) | **`delete_only_own_plan`.** `LedgerInstall{epoch}` records the installing leaf's SPKI digest. The collector runs inside the current holder (RT X14) and builds `VerifiedGrant` only when: `grant.epoch` is its own installed epoch; the signer SPKI is its own leaf's; and its own `plan` marks every named object unreachable. Grants of older epochs are re-planned and re-signed, never executed as found | Under J2 every past standby holds a key that passed the old check, forever. Under this law, any ledger content an attacker writes is inert |
| **J24** | **Live reconfiguration until its replacement lands (OD-EG1 migration, CS-F7, CO-1, CO-11, CX-4)** | Revision 1: stop the move work and run S on fixed ensembles | **The landed `Reconfigure` family stays wired through S and R.** It is retired in EG-W6 (W6-9), only after the custodian over `StartExtend` (W6-6) restores redundancy, with an inventory of symbols, link areas and controls (§E) | The family is landed, linked and gated on LK `main` (`verification/wave/evidence/W6-machines-rust.md`), and it is LK's only membership change until W6-6. Unwiring it before S would leave keepers unreplaceable from S to W6-6 (CO-11), and it would cost work on top of the deletion |

### 0.2 Clauses of the annexes overridden here

- **EGL**
  - EG3.4 → OD-LR1 as amended by J2.
  - EG4.2 → J3.
  - EG8.3 → J12.
  - EG10.4–10.6 → B2's corrections.
  - EG10.5's `Announce` segment → J5.
  - EG12.2 → B2's correction.
  - EG16's "D115 principal" → J10.
  - EG17.2's "capabilities" → B5's leaves.
  - EG19.2's "tenant" → OD-SC7.
  - EG21's "G14.2 eventually" → B2 D15.
  - §4.1 `SealExtend.tla` → J11.
  - OS1–OS10 → §G.
- **B1**
  - O-Chain's announced start and NC-WALK → J5.
  - FC-ROUTE's "feed gap" → J3.
  - EGW2-13's new spec → J11.
  - OD-RS3 → J14.
  - The FMT v2 `readers` list → J10.
- **B2**
  - D11's region-wide journal choice → J9.
  - The hint object written by the RTDB node (§2.4 step 5; OS-L4's node `PutObject`) → J5.
  - `Genesis.readers` → J10.
  - OS-L3's per-role ACM templates → B5 OS-SC1 and OS-SC2.
  - Fair-share key `genesis.writer` → share key, then principal (J8).
- **B3**
  - OS-ST2's trust policies → B5 OS-SC3.
  - OS-ST3's scaling → J15.
- **B4**
  - OD-LR1's "any deterministic candidate" → the standby (J2).
  - OD-LR3's node writer → J3.
  - OD-LR5 → J10.
  - The gateway → B5's router with a preamble (J4).
  - The members query by routers is deleted: routers use the item.
  - OS-L1 and OS-L4 → OS-4 and OS-7.
- **B5**
  - The route feed for router and issuer → J3.
  - IS1 and IS4 widened to `standby` (J2).
  - VS8 → VS11 (J10).
  - "Keeper journal is cell-scoped" is kept for data streams, and B2 D11 is overruled (J9). Activation shards go on the region control journal (J9, J19).
  - "The issuer … stateless … reads lineage from the activation control streams" (B5:177, 198) and "the issuer … is the Writer of each region shard's activation control stream" (B5:189) → the binder (J19).
  - One regional issuer with KMS `Sign` per leaf (B5 OD-SC2, :544) → J20.
  - `VerifiedGrant` "does not check `notAfter`" (B5:330) → J23.
  - OS-SC3's issuer `dynamodb:DescribeStream`, `GetRecords`, `GetShardIterator` (B5:628) → OS-9 (CO-15).
  - The placer's own scale-in threshold (B5:388) and operator `Drain` per deploy (B5:390) → J21.
- **Revision 2 overrides across annexes**
  - B2 `archive/*/hint` blind overwrite and its `If-None-Match` exemption (B2:240, 258, 273, 510) → J5.
  - B2 deterministic slice names (B2:275) → `<seg>/leaves/<from>-<to>-<h(content)[..16]>` (CS-F4).
  - B2 `Rebalance` toward `place` (B2:290, 301) → J21.
  - B2 "the segment runs on four of five" (B2:288) → EG11's text (CS-F14).
  - B2 OS-L1 "2/1/1/1" (B2:506) → 2/2/1 (CX-7).
  - B2 `logkeeper-launch` `default_result = ABANDON` (B2:507) → `CONTINUE` (CO-14).
  - B2 §7 G1's "move producers unwired" and G2's Lean-only absent names (B2:525-527) → J24 and W6-9.
  - B3 S17 and OS-ST1 "disabled versioning" (B3:734) → OD-ST9.
  - B4 §2.5 / §B.3 "the tenant sees nothing" → EG3 (CS-F12).
  - B4:455 FO1's `T_seal` "from the announced segment" → "from the witnessed hint" (CX-15).

### 0.3 The authority vocabulary (J1)

| Term | Kind | What it decides | Where it is enforced | Settled source |
| --- | --- | --- | --- | --- |
| **Log epoch and tenure** | Authority | Who may append to, trim, extend or end a stream, for data streams and for activation control streams alike, across every segment of the virtual log | Keepers: LK G2, VS2 and VS5, and the `epoch_floor` conjunct. On an object loglet, the conditional commit | RT U1 (RTD:12); LK G2; RTF:209 |
| **Storage root** | Authority | What a database's files are: `Announce` plus `Publish` in `H` (the paged catalog with `σ_cat` as its top digest), and the reclamation ledger fenced by the installed epoch | `fold::admit` (`image_complete`), `catalog::publish`, RK `create`, signed grants | RTR:207; RTR:57 X14; RK DEC-R3 |
| **Isolation root** (not an authority) | Who may *try* | Which processes may hold a leaf or storage session for `(d, inc)`: only `preferred`, `standby` and `servers` of the route item, through the issuer of that cell (J20) | Keepers (`principal`), key service (`authorize`), object store (session policy), binder (`Bind` scope) | B5 SA1 (EA9): "root of isolation, not of safety" |
| **Leases, liveness and exposure only** | Timing | Λ: touching reads after `δ_e`, and beyond-model closure (EG22). Leaf lifetime: exposure (TL-LEAF). Activation window and exclusion window: node and router policy | Λ by `lease::valid`; leaves by verifiers' clocks, which only narrow (AC5) | RTD:13 U2; EG22 |
| **Local watchdogs** (liveness only) | Timing | `w_serve`: a holder's own pipeline made no progress, so it releases (J22, LR1′). `V_view`: how old an issuer's view may be for a renewal (J3) | The node's own pipeline; the issuer's own view | J22; J3 |
| **Hints** | Neither | Route item (`preferred`, `standby`, `servers`, `cell`, `state`, `incarnation_hint`), member rows (including the task-definition revision, J21), deadline items, per-segment hint objects, `NotHolder` successors, preamble verdicts, share key, Bijection `RouteEpoch` | Nothing: a wrong hint delays, refuses retryably, or ends `unknown` (RT S0; EA2) | RTF:40 S0 |

**Retired words.** These name no mechanism after this design, and the absent-name gates of §D.3 forbid them: directory epoch; writer lease; member lease; lease in the log; placement pin as fence; holder as authority; compactor epoch; per-epoch credential; cell secret; route receipt; `Touch`.

---

## A. Guarantees

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

All five boundaries delivered under EG1–EG22, with clause-level amendments. Revision 2 adds **EG23** for the operability findings (CO-3, CO-8, CO-9, CO-13, CO-17, CO-20), because no existing EG states "no step needs a human". The guarantees are restated here in their final form. Forms: **S** safety, **L** liveness (under A-sync after GST), **St** structural, **T** timing law.

### A.1 Assumptions (one list)

- **Settled and unchanged.**
  - LK: A-crash, A-store, A-identity, A-qualified, A-loss(f), A-domain, A-writers (narrowed by EA4), A-mono, A-keys(f), A-crypto, A-anchor, A-clock(ε), A-sync(Δ, ρ) (LKR:99-111).
  - RT: A-node, A-log, A-obj, A-keys, A-crypto, A-auth (becomes lemma BR1), A-det, A-rate(ρ) (RTR; UL:32).
  - Bijection: A-principal (BJR:81).
- **New.**

| Id | Name | Statement (short) | Source |
| --- | --- | --- | --- |
| EA1′ | A-seg | A segment's ensemble, `Params` (with `wire`), backend and principals are fixed at its genesis. A-loss(f) holds per segment for every position not covered by a confirmed archive | B2 §1.2 |
| EA2 | A-hint | Every hint in §0.3 may be absent, stale, duplicated or wrong, within authenticated principals | EGL |
| EA3, EA3′ | A-archive, A-archive-durable | No archive object is trusted. An object whose create-only put succeeded, or that reads back byte-identical, stays readable | EGL; B2 |
| EA4 | A-writers per stream | Writers are honest for their own streams only | EGL |
| EA5′ | A-loglet-obj | Only if OD-EG7. The sequencing table is linearizable per key and atomic per transaction. A batch is durable after `w ≥ 2` zonal acknowledgements | B2 |
| EA6 | A-create-only | The object store refuses a create-only put on an existing name | EGL |
| EA7 | A-worker | A worker is crash-stop compute that runs `merge_step` honestly. It may be lost, duplicated, slow or stale | B3 |
| EA8 | A-attest | Only if OD-EG7. At most `f` attesters are compromised | B2 |
| EA9 | A-issuer | The issuer signs only as `issue` decides. It is the isolation root, not a safety root | B5 SA1 |
| EA10 | A-kms | Each scope's CA key (cell or region, J20) is usable only through KMS `Sign` by that scope's issuer role. An intermediate held in memory is used only by the issuer task that requested it, and only until it expires. KMS and STS are as available as the object store | B5 SA2, amended (J20) |
| EA11 | A-route-writers | Only the placer writes route attributes, and operators write only `intent`. Content is still arbitrary (EA2) | B5 SA3, under J3 |
| EA12 | A-cloud-scope | The object store enforces session-policy prefixes and the bucket's conditional statements | B5 SA4 |
| EA13 | A-sched | The scheduler never stops a protected task, except on host loss (a crash), and never replaces a node or router on a failed probe | B5 SA5 + B4 EA-L3 |
| EA14 | A-reach | A failure to reach a node is evidence about that path only | B4 EA-L1 |
| EA15 | A-deadline | The deadline table is linearizable per key and loses no acknowledged write. If this fails, ER reports `Overdue`, and no safety law weakens | B4 EA-L2 |
| EA16 | A-regional-managed | The object store, the route, members and deadline tables, KMS and STS are regional managed services. A cell bounds the failures of the processes we run, but not of these services. Their outage is a stated region-wide limit, never a safety premise | CO-5 |
| EA17 | A-vault-media | The vault's storage medium has no snapshot, backup or replica outside `destroy`'s reach. RT's `qualification()` checks this at startup by reading the provider's backup policy and backup selections | CS-F6; RT `verification/kernel/6-erasure.md:74` |

Harness assumptions HA1–HA5 are B1's SA1–SA5, renamed (J17).

### A.2 The guarantees

The owning layer is the repository whose kernel decides the clause. "Interfaces" names settled laws the clause consumes or restates.

| EG | Final statement (amendments in bold) | Form | Owner | NOTE items answered | Interfaces to settled guarantees |
| --- | --- | --- | --- | --- | --- |
| **EG1** One write authority | Batches of `d` commit only under the newest sealed Writer tenure of `d`'s virtual log. The binding changes only by a conditional, epoch-fenced activation append, **written only by the activation shard's holder principal, held by a binder replica under the tenure laws (OD-SC4, J19)**. Every other record that names a node is a hint (§0.3) | S | RTDB `tenure` over LK G2 | 1–6, 21, 25, 27, 44–46; D4.1; Authority rule | RT U1, S0, G17; LK G2; BJ B38.1, B39.1 |
| **EG2** Serving does not depend on the control plane | (S) No node stops, releases or refuses a holding because a control service is down, slow or reports it dead. **A credential or issuer error keeps the tenure (S-AUTH).** (S) A writer leaves only on `Fenced`, its own `Release`, `End`, or `Regressed`. (L) A holder with an unfenced tenure and reachable keepers and object store keeps serving **while every control service is down. These are data-plane dependencies, like the object store, each stated with its bound (OD-SC2):**<br>- **its cell's issuer and that scope's KMS key: a leaf outlives an outage up to its remaining lifetime;**<br>- **the route store: up to `V_view + T_leaf` (J3);**<br>- **the binder of `d`'s shard: touching reads up to Λ (J19).**<br>**(St) The wake and planned-move paths additionally depend on the cell placer, the route store, the issuer, KMS and STS, and they stop while any of these is down (CO-5)** | S, L | RTDB Multi; `tenure` (LR1–LR3, S-AUTH) | 1–4, 16, 29, 30; path 16; D4.2, D8.3 | RT L2, G13 `after_unavailable`, W12; LK G13 |
| **EG3** Failover from the log, damped by keepers, **independent of data size** | (S) Only keepers decide that a holder is quiet, atomically with a guarded promise. (S) Guarded takeovers of one stream are at least `q_W` apart at each keeper. (L) **A failover starts from a request that cannot be served. The router activates `d`'s standby, which already holds a write leaf. The standby claims under the guard and is recorded by the placer only after `Writable`. Without a standby, or when it is overloaded, the placer's `failover` queue picks a candidate (OD-U1, OD-LR1). (L) A holder whose own serving pipeline makes no progress for `w_serve` releases, or its process exits (J22). Its keeper activity stops with the pipeline, so the guard opens after `q_W`. (S) A false suspicion of a holder active within `q_W` is refused `Active`. A holder idle for `q_W` may be displaced, which is safe and costs its next client one retry-safe `Fenced` (RT DEC-WF-2).** The bound is `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup`, with `T_seal` a walk from the witnessed hint. No term depends on data size or history length (FO1) | S, L | Keepers (guard); RTDB `plan`, placer | 4, 15, 23–27, 41; D4.1–D4.7 | RT L1–L5, D1–D6, G14.2; LK G13, G14, joint U3 |
| **EG4** Routing is a hint, off the request path | (St) No read or commit consults the route store. Freshness comes only from the log or a token. **(St) A router reads the store only on a miss or a non-`Accept` preamble verdict, for that one database. No change feed exists, and no component scans the route table (OD-LR2, J3).** (L) Cached routes keep serving through a store outage. (S) The store never holds the binding | St, L, S | RTDB routing (router, placer, `placement`, `directory`) | 5, 6, 9–11, 33, 36, 41; path 9–12, 21; D8.1–D8.4 | RT W7, W12; BJ B40, PA-2 |
| **EG5** Holder resources bounded by configuration | (St) Memory per database is bounded by `U`, Level-0 depth, the cache share **including catalog pages**, the top page and the pipeline. **(St) A flush writes only what was absorbed since the previous one, and an `Announce` writes only the changed catalog pages; no full image exists.** (S) Falling behind gives a typed `Overloaded` with no effect. (S) Every mix of live index, filters, pages and files equals `Fold(H[..c])`. Write-time lookups go through the live index, then filters, then targeted pages. **(St, new 5.6) The catalog root and the ledger are bounded by live names, live roots and retired-but-ungranted names (OD-ST8)** | St, S | RTDB storage engine | 22, 37, 60–64; D5.1–D5.5 | RT G4, G8, G13, G20; B4 CL-16 |
| **EG6** Storage state is a fold of the log | Unchanged: the root is `Announce` plus `Publish`. Workers propose and the holder accepts. Stale workers waste work only. Fenced holders' objects never become reachable. **Every object write is create-only. A deletion happens only for names that the current tenure's own `plan` grants, signed by the leaf that installed the current epoch (J23, `delete_only_own_plan`)** | S | RTDB `catalog`, `reclaim`, `storage` | 21, 43, 61, 62; D6.1, D6.2 (amended) | RT G4, G6, G7, G8.2; RL-1, RL-2; CL-12–CL-18 |
| **EG7** Forks copy nothing | Unchanged, with the **pull release** (FP-1–FP-4). A fork costs the same for every parent, at creation | S | RTDB `reclaim`; Multi wiring | 43, 49, 53; D6.3 | RT G6, G7, G15, X37, L20 |
| **EG8** Exact reads at a basis from any node | (S) Any **routed reader** answers `Ref(q, π_L(Fold(H[..c])), ctx)` or refuses. (S) A token is a floor. **(S) A fresh read's cut comes from `head_lin` invoked after admission, on any node (J12).** (T) A touching read needs a valid Λ. (L) Read capacity grows with `servers` | S, T, L | RTDB `fold::read_cut`; reader shells | 6, 17, 52, 63; D7.1–D7.3 | RT G4, G5, G11.2, X31, X38; BJ B32–B37, K9, PA-1–PA-6 (unchanged) |
| **EG9** System time strictly increases per database | Unchanged. `t_i = assign(lead, t_c, req)` with `t_c` the previous batch's time (RT X9, X43 name the lead bound `lead`, never Λ; CS-F13), a tick of 1 µs, and **`t_through` certified in `σ` (TM-2)** | S | RTDB `temporal`, `fold` | Time rule; 25, 55; R8 | RT G1, U4, TS1–TS10, X43 |
| **EG10** One fenced history across segments | Prefix-closed virtual sequence over segments that **number their records from `base+1` at the keepers**. A chain seal covers every segment. `Extend` is terminal. No orphan ack. `epoch_floor` is monotone. **The walk starts at a witnessed hint, and its cost depends only on extends after that hint (J5).** **Per-segment Merkle trees are joined by signed `Extend` links.** `Genesis.prev = {log, stream, base, epoch_floor, ensemble}` | S | Logkeeper (`Virtual`, keeper, holder, chain) | 12, 13, 35, 38, 57; D1.1–D1.3; D3.3 | LK G1, G2, G4, G7, G8, G10 per segment; RT A-LA1, J35; BJ `handoff_fresh` via VS5 |
| **EG11** Ack means quorum-durable across domains | Unchanged. `n = 5` as 2/2/1 by default (OD-EG2). **Losing the one-member zone leaves four of five, so one further keeper may fail. Losing a two-member zone leaves three of five: the majority holds, but no further keeper may fail until the zone returns, because extends wait (CS-F14).** The object backend acks after `w` zones and the conditional commit | S, L | Logkeeper | 12, 15, 18–20; D2.1, D2.4, D3.4 | LK G4, U3 (reopened), U4, U19 |
| **EG12** Keepers manage themselves | (S) Roster churn never changes a live segment. (L) Redundancy is restored by extend. **Positions below a boundary regain independence from keepers only through archive coverage (B2's correction).** A pool manager per journal; drain is `Retire`, then a `create_floor` raise. **(St) Segments move only off a keeper that breaches a per-keeper limit. A roster change alone moves nothing (J21)** | S, L | Logkeeper (`pool`, custodian) | 15–17, 26, 32, 35, 38–40; keeper fleet 1–7 | LK G14 (by `Extend`), U14, U15, U17 |
| **EG13** Bounded majority loss; bounded keeper state | Unchanged, plus **a monotone per-keeper `create_floor` so a forgotten segment cannot be re-created, and byte-confirmed archive cuts. Archive objects are create-only and content-named (`…-<h(content)[..16]>`), so no keeper can block another journal's confirmation (CS-F4). (St) Archive retention: an incarnation's `leaves` and `hints` are collectable once all its streams are `End`ed and its name has passed RT's deletion or erasure horizon. For a live incarnation they grow by one digest per record, which is a stated cost per write, not per byte of live data (CO-12)** | S, St | Logkeeper (`archive`, engine, history) | 13, 14, 58; D2.2, D2.3 (amended) | LK G6, G7, G10, G11 restated |
| **EG14** Idle costs only bytes; wake time does not depend on data size | **The park and wake sequences of §B.5.** A parked database has no holder, no leaf, no storage session, no timer, and keeper state that does not grow with history. **Its log tail is two `Announce` records, because `trim_bound` stays at the older of K = 2 recovery roots (CS-F9).** Wakes are admitted and rate-limited by the placer's `wake` queue. Obligations without demand wake through deadline items | S, St, L | RTDB (tenure, fold, placer); Logkeeper (forget, custody) | 17, 61; D9.1, D9.2; Idle rule | RT G3, G8, G20.3, `trim_bound`; LK G6 restated |
| **EG15** Identity is placement-free | No placement, holder, ensemble, backend, journal or cell change alters `RtIncarnation`, positions, digests, tokens or cursors (**A-MOVE**). A cross-cell move is `Release`, then a claim in the target cell, **then an extend onto the target cell's journal (J9)** | S | RTDB (activation scope); Logkeeper (cross-journal extend) | Beyond-one-cell 19–21; 53 | RT G16, G17; BJ B38–B40, XC7, K10 |
| **EG16** Per-stream authority at keepers | A keeper admits Writer-ballot requests only when **`ctx.principal = genesis.writer` (the holder write principal of `(d, inc)`, never D115's client principal)**, and reads only for `writer`, `reader` or Repairer. `ctx.identity` stays the process (X24). `Extend` preserves both principals (VS11) | S | Logkeeper keeper kernel | 10; path 24; D10.3 | LK G9 narrowed, X24, KK8; BJ D115 |
| **EG17** No shared secret | mTLS everywhere under one regional root. **Holder leaves certify the node's own key and name `(d, inc, mode)`, and are issued only to routed nodes (`preferred`, `standby`, `servers`), by the issuer of the node's cell (J20).** Storage sessions are issued per incarnation by the issuer. **`Bind` answers only for the database the caller's leaf names (J19).** A compromised node reaches only what was routed to it (BR1, BR2). The gateway is an SNI router that holds no key | S | RTDB `access`, `identity`, `issuer`; router | 7–11, 21, 23; path 23–24; D10.1, D10.2 (narrowed), D10.4 | RT G19, A-auth; BJ B40, D115 |
| **EG18** ERASE keeps its meaning, and its bytes leave every copy | Unchanged meaning (RT G11, X3, X6, X27). Crypto-shredding by key generation (DEC-E1). **The inventory is the union of EGL, B2 §2.7, B3 §2.13 and B5 §2.8, plus the vault's storage medium, its provider snapshots and backups, and the OD-SC11 replica vault (CS-F6). Noncurrent object versions are covered by key destruction (OD-ST9). A replica vault applies `destroy` before the receipt is issued** | S, T | RTDB `erase` | 51; Erasure rule; R4 | RT G11, G12, ER-1–ER-22; LK U18; BJ CL7 |
| **EG19** Admission on every shared dimension | (S) A request over a limit is refused `rtdb/overloaded{dimension}`, category `Busy`, before any effect, with no charge. **(S) The `limits_nested` configuration law makes RTDB's refusal precede every keeper backstop (J8).** (L) Within its share, a tenant is delayed only by its own load. **The order is deficit round-robin by share key, then database** | S, L | RTDB Multi `admission`; engine `admit_bytes`; I/O lane; keeper scheduler | 22, 34, 36, 37; D9.3, D10.5 | RT G13, G20; LK X25; BJ B37, B39.2, XC6 |
| **EG20** Signed time does not depend on a database's loglet or pool scaling | Unchanged. **The verifier accepts `f + 1` members of any verified ensemble of any journal in the region's anchor set (TM4).** Cell-scoped journals are all in the region anchor set | S | Logkeeper | Keeper fleet 8; R6 | LK G12, U2b |
| **EG21** Every backend meets one contract | **The object loglet is the keeper `step` with one voter. A version-quiet guard keeps G14.2 a theorem on both backends** (B2 D15) | S | Logkeeper | Limits row 2; D3.1–D3.4 | LK B.6 `Contract.Spec`, CAP1 |
| **EG22** Clocks decide no safety outside declared timing laws | The laws: Λ, `δ`, `stamp`, the keeper guard (local), **leaf lifetime TL-LEAF (exposure only, now `V_view + T_leaf`), the intermediate's lifetime (exposure only, J20)**, and the **object-loglet version guard (claimer-local)**. Deadline `due`, member `expire_at`, activation and exclusion windows, **`w_serve` and `V_view` (liveness only)** decide nothing | S, meta | All three repos | 9, 25, 55; Time row | LK A.1; RT clock confinement |
| **EG23** No step of normal operation needs a human (new) | (St) Each count of a fleet we run (nodes, workers, keepers, routers, issuers, binders) has exactly one decider, its own utilization signal under target tracking, and every other actor only executes it (J21). (L) Rolling deploys, scale-in, keeper replacement, rebalancing, and recovery from a wedged serving pipeline complete without a person (J21, J22). (St) Every alarm states its automatic action, or is informational because the signal only changes candidate lists. (St) What still needs a person is listed as an owner step or a stated limit: a new cell (OD-OPS1), a declared loss, and restore drills against the deployed archive | St, L | RTDB placer, agent; Logkeeper pool manager | NOTE:24 ("Does it recover without operators?"); NOTE:272 | RT L1, L2; LK G14 |

**Rulings.**
- **R2.** The structural restatements are these: failover, wake and fork costs do not depend on data size (FO1, PW2, FG-1, O-Size), keeper state per stream does not depend on history length (AR2, O-Size), and the simulation covers every fault class with no seed failing (SIM-C1). No count, budget or latency is a gate anywhere in this design.
- **R5 holds.**
  - B38.1 is RT S2 over LK G2 (`handoff_fences`, proved in RT `Writer/Handoff.lean`, B4 F7).
  - `handoff_fresh` across segments is VS5, and `handoff_exact`'s head is the virtual head (VS1, VR1).
  - The verb is a log-epoch claim on the holder, or a guarded claim on the standby (B4 §2.6).
  - K10 records cuts. A-MOVE makes "a move never needs `rebase`" a theorem.
  - D108's fields are tenure theorems.
  - The route item never holds the binding (NC-BINDING).
  - B40's check at the node reads the binding through `Bind` (J19), so it can run under route-gated principals (CS-F1). Before revision 2 no principal could read the binding.
  - **What remains** is Bijection's own status line (BJR:73), a request to the coordinator, and D114's residency conjunct before cross-cell domain relocation ships (BJR:621).
- **R6.** The `stamp` provider is the region's journal ensembles, for keeper-, object- and parked databases alike. Pool scaling changes members, not the rule (TM4). The region control journal (J9) is one of these ensembles. So a region that serves timed originals keeps at least one journal ensemble even when it has no cell journal.
- **R7.** D7 adds no token. RT's `(d, c)` and Bijection's sealed `(RtIncarnation, Pos)` carry the basis. `read_cut` serves Bijection's PA-2 read as `Fresh` and its page walks as `Exact` (B4 §2.7).
- **R8.** The rule was verified against RTT:304-305. `head` means `t_c`, the previous batch's time (RTR X43), not the head position. Control NC-TIME.

---

## B. Kernels, mechanisms, and interfaces with the settled kernels

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

### B.1 Kernels (each forced by a named guarantee; duplicates collapsed)

| Area (repo) | Pure primitives | Forced by | Annex |
| --- | --- | --- | --- |
| **Segment** (LK, new) | `valid_next` (restated), `extend_ok`, `genesis_ok`, `named_segments`, `on_chain`, `orphaned`, `voters`; `Holder` extend sub-state (H1–H4); `ChainSeal`/`ChainObserve` advance | EG10, EG12, EG15, EG21 | B2 §2.2, §2.4, §2.5 |
| **Keeper conjuncts** (LK, extended) | `FloorAdmits` on `Promise`; `create_admits` (`create_floor`); `forget_leaves_admits`, `forget_segment_admits`, `raise_create_floor`; `authorized(ctx, b, g)`, `may_read(ctx, g)` | EG10.4, EG13, EG16 | B2 §2.3; B5 §2.3 |
| **Archive** (LK, extended) | `may_upload`, `slice_name` (content-named, CS-F4), `hint_name` and `hint_may_write` (create-only per segment, under `<home>`, J5), `hint_order` (descending `base`), `recover_point` (`max(archive cut, max S_k)`), `chain_link_ok`, `frontier_root`, `verify_snapshot`, `retention_admits` (EG13's archive retention) | EG13 | B2 §2.7 |
| **Loglet** (LK, only if OD-EG7) | `may_commit`, `may_reply`, `may_delete`, `idle_by_version` | EG21 | B2 §2.11 |
| **Placement predicates** (LK, Verus-only scalars) | `place`, `spare`, `replacement`, generalized from three members to `n` with a per-zone cap (CX-7); `drained`, `due`, `breach` (J21) (policy; tested) | EG11, EG12 | B2 §2.8 |
| **Catalog** (RT, extended) | Bounded `step` and `publish`: `Removed`, `lastErase`, `lastWrite`, `AlreadyApplied` from `life`; pages `encode`/`decode`/`digest` | EG5.6, EG6, EG7 | B3 §2.7–2.8 |
| **Flush and fold** (RT, extended) | `live::absorb`, `copy_since`; `fold::admit` clause `image_complete`; `σ_cat` with `t_through`; `install(image, suffix)` (WK1) | EG5.2, EG9.4, EG14.3 | B3 §2.4 |
| **Lookup** (RT, new laws) | `summarize` with `iid_filter`; `select_point`, `select_point_pages`; Bloom insert and probe through one position function | EG5.5 | B3 §2.5 |
| **Time map** (RT, new) | `time_map::lookup` over `rtdb$batches` | EG8, EG9 | B3 §2.6 |
| **Reclaim** (RT, extended) | `fork_edges` (pull); the foreign `retain` refusal; port obligation `put_create_only`; `VerifiedGrant`, restated by J23: own installed epoch, own installer SPKI, own `plan` (law `delete_only_own_plan`) | EG6.5, EG7 | B3 §2.11–2.12 |
| **Read cut** (RT, new) | `read_cut(basis, obs)`, `may_share` | EG8.2–8.3 | B4 §2.7 |
| **Tenure** (RT, extended) | `plan` (laws **LR1′** "release only when displaced, or when the node's own pipeline stalled for `w_serve`" (J22), LR2, PW1, PW3); `session::step` (LR3; S-AUTH arms `Unauthorized`) | EG2, EG3, EG14 | B4 §3.1; B5 §3.3 |
| **Access** (RT, new) | `authorize`, `issue` (**IS1 and IS4 widened to `standby`; renewal from a view only within `V_view`**, J3); `bind_scope` (a `Bind` answers only for the leaf's `d`, J19) | EG17, RT G19 | B5 §2.4 |
| **Activation** (RT, settled) | A-MOVE theorem only. The writer principal of a shard stream is the binder's shard holder principal (J19). The binder reuses Tenure and Read cut and adds no kernel | EG1, EG15 | B5 §3.3 |

**The widened issuance rule (J2), replacing B5 IS1 and IS4:**
- `Write` requires `q.node ∈ {v.preferred, v.standby}`.
- `Read` requires `q.node ∈ v.servers ∪ {v.preferred, v.standby}`.
- `Work` requires a job grant signed under a write leaf of `v.preferred` or `v.standby`.
- A renewal refuses `NotRouted` iff the node is outside that set at `v.version ≥ q.at_least`.

**Not kernels.** These are pure where the simulation needs them, tested, and never cited by a safety proof (RT S0; EGL §4.6):
- `admit`, `admit_bytes`, `limits_nested`;
- `rtdb-placement` (`route_step`, `candidate`, `reader_targets`, `decide` with the standby rule and the `standby` queue, `backoff`, the ECS desired-count and deploy-revision drain of J21);
- `pool::plan`, `due`, `breach`, hysteresis;
- upload scheduling, compaction policy, the I/O lane, deficit round-robin;
- the router and preamble codec, certificate and scope encodings;
- the issuer's view cache (bounded, aged by `V_view`) and intermediate rotation;
- the serving watchdog's progress measure (J22). It feeds `plan` one boolean, and LR1′ is proved over that boolean.

**Simulation- or test-only areas.** These are decided by the whole-cell simulation's oracles, not by proof:
- standby spread and re-pick storms;
- drain and refill churn (O-Churn);
- keeper rebalancing under autoscaling (S6′);
- gray failure (FC-GRAY);
- issuer, binder and KMS outages against serving bounds;
- deploy drains;
- restore drills.

### B.2 The route item (one table; J2, J3)

```text
Route := { name: DbName,                       -- partition key: region-unique org-qualified name = D115's database id = SNI <d>
           incarnation_hint: Option<RtIncarnation>,
           cell: CellId, state: Placed | Parked,
           preferred: Option<NodeId>, standby: Option<NodeId>, servers: Set<NodeId>,
           share: ShareKey, intent: Map,         -- intent: operator-written only
           version: u64, updated_at: WallMs }    -- every placer write is conditional on version
```

**Writers.** The placer writes every attribute except `intent`. Operators write `intent` only. Nodes, routers, the issuer and keepers write nothing.

**Readers.**
- The router (lazy cache; one `GetItem` on a miss or a non-`Accept` verdict).
- The issuer (a consistent `GetItem` per issue or renewal; on a store error, the last view of that database if it is younger than `V_view`, J3).
- The placer.

No DynamoDB Stream exists.

**Shard items (J19).** Each activation shard has a route item named `~activation/<shard>`, with `preferred` and `standby` naming binder replicas and `cell` naming the region scope. The region placer writes them. Nodes reach a shard holder through the router, like any database.

**Members and deadlines.** These are separate tables, as in B4 §2.2 and §2.5.3. Nodes write their own member row, conditional on `boot`. The row includes the node's task-definition revision (J21). Nodes also arm and clear deadline items. The placer reads both.

### B.3 Failover, planned moves, handoff (J2, J4, J13)

| Event | Sequence | Who decides | What a wrong hint costs |
| --- | --- | --- | --- |
| **Unplanned failover** | 1. The router's preamble to `preferred` fails, or answers `NotHolder{None}`, or a reader answers `NotServing{stalled}` (J4).<br>2. `Activate{d}` goes to `standby`.<br>3. The standby checks its own preamble to `preferred` (two-path evidence). It then runs `admit`, checks the binding through `Bind` (B40, J19), sets local `preferred = Some(true)` for the activation window, and runs `plan`, which gives `Claim{Quiet{q_W}}`.<br>4. The keepers grant, or refuse `Active`.<br>5. On a grant: install from the newest `Announce`, catch up through the cover, reach `Writable`, answer `Held`.<br>6. The standby reports `Held` to the placer (retried in the background). The placer CASes `preferred := standby` and queues a new standby pick on the `standby` queue, never re-picking the displaced holder within the exclusion window | Keepers (guard) | A false suspicion of a holder active within `q_W`: `Active` refusal, `HolderActive` verdict, router backoff, and the tenant sees nothing. **An idle holder may be displaced: safe, and its next client sees one retry-safe `Fenced` (CS-F12)** |
| **Gray failure** (serving dead, maintenance alive; J22) | The holder's activity stops with its pipeline. Its watchdog releases after `w_serve`, or the guard opens after `q_W`. The next request follows the unplanned path | Keepers (guard); the node's own watchdog | None: the watchdog only releases, and release is always safe |
| **Failover without a standby, or with an `Overloaded` standby** | The router queues `failover(d)` at the placer. The placer CASes `preferred := c`, and `c` obtains a leaf with `at_least = v`. Steps 3–6 follow, with the placer as the recorder | Keepers | Needs the route store and the placer: stated as a limit (OD-U1) |
| **Planned move or drain** | The placer CASes `preferred := c` (and the standby), then sends `Unprefer{d, successor: c}` to the holder. `plan` gives `Release{to: None}` (rule 2). Then `Activate` goes to `c`, and `c` claims `Claim{None, expect: p}` (rule 4, S10) | Keepers (epoch) | If the holder is unreachable, the move stops and never becomes an unplanned takeover (B4 §2.5.1) |
| **Bijection `handoff`** | B4 §2.6: on the holder, release then claim, with cover `p`. On the standby, a guarded claim | Keepers | A retryable refusal. Bijection retries (`handoff_progress`) |

### B.4 The segment chain against root publication and trimming (J5, J6)

**The order for one database** (holder or worker, then the holder, then keepers):
1. **Flush cut at `hi`.** L0 files are equal to `flushPieces H (flushed, hi]` (FL-2). There is one `Publish{inputs ∅, tail}` per touched table.
2. **`Announce{through = hi, root = top-page digest, σ_cat, keys, t_through}`.** It is admitted only if `image_complete` holds (FL-3). There is no segment field.
3. **RT `trim(through')`**, with `through' ≤ trim_bound`, the older of the K = 2 recovery `Announce`s (RT G6).
4. **Per-segment trim.** The adapter maps the trim to `Trim(base + size)` on every unforgotten segment wholly at or below `through'`, and a local `Trim` on the segment that holds it. An older segment where the tenure holds no promise is first sealed (B2 §2.6).
5. **Archive.** A member uploads committed, certified slices create-only, under content-named keys (CS-F4). The confirm step accepts any object for the range whose certificate verifies. **A member of a successor segment creates that segment's hint object under `<home>`** once it holds a committed entry (J5).
6. **Forgetting.**
   - `forget_leaves(s, c)` requires `c ≤ min(floor, confirmed archive cut)`.
   - `forget_segment(s)` requires all of the following. Otherwise it requires `orphaned`.
     - An ended segment (`Extend` or `End` committed).
     - `floor > base + size`.
     - A confirmed archive of its links, leaves and terminal.
     - An `on_chain` successor.
     - `roster_at < create_floor`.
     - **Some witnessed hint object under `<home>` with `base > base(s) + size(s)`.**
   - Hint objects of forgotten segments are collected with their `records` objects.

**The invariant chain.** Each link is proved or gated:
- A forgotten segment is fully trimmed (KK23).
- So all its positions are at or below `trim_bound` (RT G6).
- So it is below the older recovery `Announce`. No RTDB install, replay (`replay_from` lands at or above the newest `Announce`, RTR:203) or backward navigation (B2 §2.5) reaches it.
- So the walk is keeper-only and crypto-free whenever some witnessed hint names an unforgotten segment (B2 §2.5). Create-only hint names make that hold under A-obj: no delayed PUT can regress a hint, and no keeper can overwrite one. Only a lost hint *create* (an A-obj violation) sends the walk to AR5's verified archive terminal (CS-F3).

**Retention.**
- Log retention per stream is `K·U` plus non-batch entries (TB-1). P-ST1 (`K·U + overhead ≤ quota_bytes`) holds per segment and is carried into every `Extend`'s genesis by `extend_ok`.
- Under OD-ST5, change-feed cursors below the trim floor read files, so no `Hold` pins log positions.
- Archive `records` objects are collected once wholly below the log floor. `leaves` and `hints` are kept while the incarnation lives (G10). They become collectable under EG13's retention law (CO-12).

### B.5 Park and wake against the log tail and the root (J7)

**Park.** The trigger is node idle policy, a drain or a move.
1. Flush cut at the head, then `Announce` A₁, then a second `Announce` A₂ that covers A₁'s record (CS-F9).
2. Trim to `trim_bound`, which is now A₁ (K = 2). The parked tail is the two `Announce` records, and its size does not depend on history.
3. Optionally, the **parking holder** runs `StartExtend` onto the object tier (OD-EG7) before it releases. B2 §2.11 calls this a park-time extend. The placer holds no stream principal, so it cannot do this (CS-F10).
4. `Release{to: None, retire: false}`.
5. The placer CASes `state := parked`. `preferred` stays as an affinity hint, and the standby is cleared.
6. Leaves, storage sessions, caches and key handles are dropped. Task protection is cleared if the node holds nothing.

**While parked.**
- No component acts periodically for `d` (PW3; RTF:455 D5).
- The head segment is the only keeper state: its `σ`, frontier and links. Ended segments are forgotten (AR2).
- The custodian extends the head away from a draining or lost keeper. That is an event-driven pass on `Retire` or loss, never a per-stream timer, so the head always keeps a sealable majority (B2 D10).
- Armed obligations have deadline items (B4 §2.5.3).

**Wake.** A router miss or a `parked` item queues `wake(d)`. So does a due deadline item.
1. The placer picks a node by measured headroom and sends `Prefer{d, version}`. The node runs `admit(Wake)`.
2. The placer CASes `{preferred := n, standby := s, state := placed}`.
3. `n` obtains a write leaf and a storage session with `at_least = v`.
4. `n` attaches, then runs `plan`, which gives `Claim{None, expect: p}` with no `q_W` wait (PW1). The chain seal starts from the hint object and walks at most the extends since the park, including a park-time extend.
5. `LedgerInstall` (recording the installing leaf's SPKI digest, J23), then install from the top page only (FL-4, WK1), then a catch-up over the two-`Announce` tail. `t_through` comes from `σ` (TM-2).
6. Serve at `Writable`.

**Wake time does not depend on data size** (PW2, O-Size twins). **Wake depends on the cell placer, the route store, the cell's issuer and KMS, STS, and the binder of `d`'s shard. It stops while any of these is down, and parked databases stay parked (EG2, CO-5).**

### B.6 Admission and backpressure (J8)

| Signal or refusal | Producer | Class seen by the tenant | Effect before refusal |
| --- | --- | --- | --- |
| `rtdb/overloaded{AwakeState \| WakesInFlight \| Forks \| ForkScope \| Connections \| IssueRate \| ShareStreams \| ShareBytes}` | `admit` at node, router, activator and issuer (B5 §2.9) | `Busy` → Bijection `Overloaded` (XC6, B39.2) | None: `&Admitted` type gate (G-SC4) |
| `rtdb/overloaded{UnannouncedBytes \| CompactionBacklog}` | `admit_bytes` (B3 §2.3) | Same | None (TB-2) |
| `rtdb/overloaded{IoLane}` | `IoLaneFull` (B4 §2.8) | Same | None |
| `HolderActive` | Keeper `Active` (J16) through the standby or candidate | Retryable | None (KK13: the guard only refuses) |
| `CausalReadPending` | `read_cut` wait | Retryable | None |
| Keeper `Full` (holder-decided, X25) and keeper `Busy` (per-principal or share limits) | Keeper shell | `Unavailable`. **A backstop only** | None at the keeper (KK15) |

**Nesting law `limits_nested(cfg)`.** This is a pure check at configuration load, plus control NC-NEST. It requires:
1. `K·U + announce_overhead ≤ Params.quota_bytes` (P-ST1).
2. The activator's per-share stream and byte limits `≤` the keepers' per-share limits.
3. The node's awake-state limit counts `U`, the cache share and the top page.
4. The `Replay` lane reservation is positive and unavailable to `Foreground`.

Under `limits_nested`, every refusal a tenant sees is RTDB-typed and comes before any effect. A keeper backstop fires only on misconfiguration.

**One fair-share key.** Deficit round-robin runs over `share`, then the database or principal, at three places: the node I/O lane, query admission, and keeper rounds. Keepers read `share` from the attached leaf's `rtdb-scope` extension.

**One utilization formula per tier.** `utilization = max over the tier's dimensions of smoothed use ÷ limit`, emitted as EMF:

| Tier | Metric | Scales | Scale-in guard |
| --- | --- | --- | --- |
| Nodes (warm pool = headroom) | `RTDB/Cell NodeUtilization` (including standby shares, J2) | ECS target tracking (OS-20), the only decider of the count. The placer drains only when desired < running (J21) | Task protection while holding (SA5, OD-SC8) |
| Workers | `RTDB/Workers WorkerUtilization` (L0 depth over limit, queued jobs) | ECS target tracking (OS-16) | A worker stops only between jobs (`SIGTERM` handling), and scale-in has a cooldown (configuration) (CO-20) |
| Keepers | `Logkeeper/Journal KeeperUtilization` (bytes over reserve, streams over limit, round queue) | Pool manager per journal (OS-12, OS-14), with hysteresis (configuration). Segments move only off a breaching keeper (J21) | ASG protection until `drained` (PL1) |
| Routers | `RTDB/Router RouterUtilization` (connections and splice bytes over limit) | ECS target tracking (OS-17) (CO-13) | None: routers hold no state, and a cut connection is retried by the client |
| Issuers (per scope) | `RTDB/Issuer IssuerUtilization` (issues and renewals over limit) | ECS target tracking (OS-17) (CO-6, CO-13) | None: renewals retry within a leaf's remaining lifetime |
| Binders | Shard holdings are databases: `NodeUtilization` of the binder service | ECS target tracking (OS-17) | Task protection while holding |
| Placers | None | A fixed count per scope. The placer's work is bounded by the rate limits of its queues, so its load does not grow with the database count (CO-13) | — |

The target for nodes is chosen so that the nodes left after a zone loss can absorb that zone's holdings, given that standbys are in another zone. That is a structural property, not a number. It needs node services in three zones (OS-17).

### B.7 Interfaces with the settled kernels (consolidated)

| Settled item | Change | Annex |
| --- | --- | --- |
| LK G1 | "Contiguous from `base+1`" | B2 |
| LK G2 and G4 | Per segment, lifted by VS2 and VS1 | B2 |
| LK G6 | Writer-only floor unchanged; "links and leaves kept until a confirmed archive covers them" | B2 |
| LK G7 | "Never re-created after forgotten"; `create` gains `Expired` | B2 |
| LK G8 and U5 | Unchanged; `Extend` joins `End` as terminal | B2 |
| LK G9 and X24 | `Ctx.principal` conjunct; `identity` stays the process | B5 |
| LK G10 | Per segment plus `chain_link_ok`; the genesis is bound to its roster | B2 |
| LK G11 | `max(archive cut, max S_k)` | B2 |
| LK G12 | TM4 quantifier | B2 |
| LK G13 and G14 | G14 "by `Extend`"; custody commits only `Seal` and `Extend` | B2 |
| LK joint U3 guard | Refusal encoded `Active` (OD-LR4) | B4 |
| LK U3 | `n = 5` (OD-EG2); `placement.rs` generalized to `n` with a per-zone cap (CX-7) | EGL |
| LK B1 (live reconfiguration), `Reconfigure`, U17 roster records | Kept and live through S and R; retired at W6-9 after W6-6 (J24) | B2 |
| LK U17 | Stands, plus `Snapshot` and a wire range | B2 |
| LK U18 | "Unreferenced" means named by no unforgotten segment | B2 |
| LK `Contract.Spec`, CAP1 | Unchanged; `View.ended` refers to the tail segment | B2 |
| RT U1, S0, D1–D6, L1–L5 | Unchanged; LR1–LR3, FO1, PW1–PW3 added as named corollaries | B4, B5 |
| RT session `step` (RTF:304-313) | S-AUTH arms | B5 |
| RT X8 `lease::renew_plan` | The activation-binding read is `Bind` at the shard holder, invoked after `requested_at` (J19) | CS-F1 |
| RT U14 and the W8 order "the takeover switch waits for the LK R pin" | The Lean pin stays after R. The Rust takeover switch pins a post-S LK SHA (OD-EG12) | CX-6 |
| RT G4, G8, X12, X34 | `image_complete`; `σ_cat` is the top digest and carries `t_through` | B3 |
| RT `Entry` sum (X2) | `Removed{names}`, catalog-owned | B3 |
| RT G5 and G5.8 | `read_cut`; feed floor `historyFloor` under OD-ST5 | B3, B4 |
| RT G6, RK DEC-R3, RL-1–RL-17 | Signed grants; fork pull; create-only obligation | B3 |
| RT G12 inventory | Union of rows (EG18) | B2, B3, B5 |
| RT G16, G17, A1–A3 | Writer principal of each activation shard stream is the binder's shard holder principal (J19); A-MOVE | B5, J19 |
| RT G19, A-auth | Access area; BR1 and BR2 | B5 |
| RT UL6 | Drops the 3/5 split; gains P-ST1 and `limits_nested` | B2, B3, J8 |
| BJ B32–B40, K9, K10, D108, D115 | **Unchanged.** Status and request lines only (R5, R7) | B4, B5 |
| BJ CL7 | The sealing layer above RT (unchanged) | EGL R4 |

---

## C. Lean

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

All modules are Lean 4.35 with no Mathlib. Each module ends with `#print axioms`, limited to `propext`, `Classical.choice` and `Quot.sound`. Each law has a control: a mutated definition that `decide` refutes.

### C.1 Logkeeper (`verification/lean/Logkeeper/`)

| Module | Theorems (one line each) |
| --- | --- |
| `Kernel/{Entry,Keeper,Laws,System}.lean` (w1-kernel) | **KK1′**: grant ⇔ `Live ∧ RoleAllows ∧ FenceAdmits ∧ FloorAdmits g b ∧ GuardAdmits`.<br>**KK8′**: under Custody, every entry after its own `Seal` is an `Extend`.<br>**KK16′**: Absent → Live ⇔ voter ∧ `genesisOk` ∧ `createFloor ≤ rosterAt`.<br>**KK21**: after a terminal, only `Seal`.<br>**KK22**: `rosterAt < createFloor` → `Join` leaves `absent`.<br>**KK23**: forget actions preserve the committed log above `c` and every cut.<br>**KL13′**, **KL17′**, **KL19′** (`own_extend_never_fences`), **KL23′** (laws hold with `lose`, `wipe`, forget, raise).<br>**KK-A1** `foreign_principal_refused`; **KK-A2** `reader_never_mutates`; **KK-A3** `read_admission`; **KK-A4** `unauthorized_inert` (`σ` unchanged, `activity = false`); **KK-A5** `custody_principal_free`; **KK-A6** `activity_per_process`.<br>**`principal_isolation`** (System corollary) |
| `Virtual.lean`, `Virtual/**` (eg-seg; imports no `Attest/*`) | **VS0** `extend_ok_syntactic`; **VS1** `virtual_one_history`; **VS2** `chain_seal_covers`; **VS3** `extend_terminal`; **VS4** `no_orphan_ack`; **VS5** `epoch_floor_monotone`; **VS7** `walk_start_sound` (`on_chain g → InChain g`, same `(tail, head)` as from `s₀`); **VS8** `orphan_inert`; **VS9** `created_once`; **VS10** `custody_confined_extend`; **VS11** `extend_preserves_principal`; **VS12** `chain_seal_terminates`; **VR1** `virtual_session_linearizable` (a `KernelLaws` instance over virtual positions, linearizable against `Contract.Spec`) |
| `Attest/{Chain,Merkle,Archive,Salvage}.lean` (w4-attest-lean) | **VS6** `chain_no_fork`; **AR1** `archive_bound`; **AR2** `forget_safe`; **AR3** `frontier_root`; **AR4** `recover_max_cut`; **AR5** `locate_from_archive`; **HV2′** `roster_snapshot_sound` |
| `Liveness/*`, `Takeover/*`, `Time/*` (w7-takeover-lean) | **LV5/LV6** by `StartExtend`; **LV7** `extend_rounds`; **LV10** `chain_seal_bounded` (visits ≤ 1 + committed `Extend`s after the start); **PL1** `drained_leave_safe`; **TM4** `stamp_any_verified_journal_ensemble` |
| `Loglet/Object.lean` (eg-loglet; only if OD-EG7) | **LO1** `object_segment_refines_contract`; **LO-R** `item_refines_sigma`; **LO2** `ack_after_w_zones`; **LO3** `gc_unreferenced_only`; **LO4** `version_quiet_guard` |
| `Virtual/{TlaLink,TlaControls}.lean` (eg-seg; J11; revision 2 moves it from `Kernel/Segment`, which no step creates, CX-13) | **SIM-T1** `checkEdge_iff` (a TLC edge is a `Virtual` step); **SIM-T2** `tla_invariants_iff`; **SIM-T3** `control_refutes` (one counterexample per removed premise) |

**How it joins Logkeeper's System theorem.**
1. Machines refine `VSystem` (`virtual_impl_refines`, which extends `impl_refines`, LKR:502).
2. The concrete keeper refines the atomic keeper, with durable refinement including the forget actions.
3. `VSystem` refines `Contract.Spec` (VR1).
4. CAP1 is restated over VR1 and discharges RT `A-log` (UL CAP1).

KK-A and `principal_isolation` join LK G9 in `Kernel/System`. AR1–AR5 join `history_rules`.

### C.2 RTDB (`verification/rtdb/RTDB/`)

| Module (owner) | Theorems |
| --- | --- |
| `Repr/Catalog.lean`, `Repr/Catalog/{Bounded,Pages}.lean`, `Reclaim/Compaction.lean` (r-w5-compaction) | **CB-1** `removed_frame` / `removed_live_refused`; **CB-2** `bounded_verdicts`; **CB-3** `last_erase_equiv`; **CB-4** `catalog_size_bound`; **CB-5** `refinement_bounded`; **CB-6** `removed_reach_eq`; **PR-1** `pages_roundtrip`; **PR-2** `root_digest_binds` |
| `Repr/Flush.lean` (r-w5) | **FL-1** `live_is_suffix`; **FL-2** `flush_exact` (discharges B4 C-A6); **FL-3** `announce_image_exact`; **FL-5** `erase_leaves_live_on_absorb`; **TB-1** `tail_bounded` |
| `Repr/Lookup.lean` (r-w5) | **PL-1** `filter_no_false_negative`; **PL-2** `select_point_complete`; **PL-3** `lookup_exact` |
| `Repr/Temporal/TimeMap.lean` (r-w4-temporal) | **TM-1** `time_lookup_exact` |
| `Recovery/{Image,Install}.lean` (r-w2-fold) | **TM-2** `sigma_binds_t_through`; **FL-4** `install_from_root` (WK1) |
| `Reclaim/{ForkPull,Safety}.lean` (r-w3-reclaim) | **FP-1** `foreign_antitone`; **FP-2** `retain_foreign_fast_path`; **FP-3** `pull_safe`; **FP-4** `fork_end_releases`; **CO-1** `no_overwrite_reachable` |
| `Read/ChangesFiles.lean` (r-w2-fold; only if OD-ST5) | **CF-1** `changes_from_files_exact` |
| `Read/Cut.lean` (r-w2-fold) | **CU1** `fresh_serves_at_head`; **CU2** `floor_respected`; **CU3** `exact_or_retired`; **CU4** `never_above_applied`; **CU5** `regressed_only_linearizable`; **CU6** `catch_up_within_head`; **CU7** `share_after_admission`; compositions **`reader_fresh_covers`** and **`reader_floor_met`** |
| `Writer/{Policy,Safety,Session}.lean`, `Serve/Park.lean`, `Multi/Activation.lean`, `Liveness/**` (r-w6-tenure) | **LR1′** `release_only_when_displaced_or_stalled` (J22: the only added release cause is the node's own `stalled` input; a control signal is still never a cause); **LR2** `silence_keeps_holding`; **LR3** `unavailable_never_releases`; **S-AUTH** `credential_refusal_keeps_tenure`; **PW1** `wake_after_park_unguarded`; **PW2** `wake_exact`; **PW3** `parked_inert`; **A-MOVE** `move_keeps_binding`; **FO1** `failover_bound_size_free` (`∀ s₁ s₂, bound params s₁ = bound params s₂`; **hypothesis amended**: the candidate is the standby holding a valid leaf, or the placer's candidate. `T_seal` is one walk from the witnessed hint (CX-15). It depends on `Liveness/Takeover.lean` (L1) landing first. **Proof sketch** (CO-4f): the standby premise reduces to L1's "some candidate continuously preferred and active from `t₁`". That candidate is the standby once `Activate` reaches it, or the placer's pick, with `t₁` the time of `failover(d)`'s dequeue. The rest is L1's proof) |
| `Access/{Authorize,Issue,Isolation}.lean` (eg-w8-access) | **Restated by OD-SP1 (SPEC §10).** **AC1** `role_gate`; **AC2** `channel_bound`; **AC4** `read_never_writes`; **AC5** `time_only_narrows`; **AC7** `client_bound`; **IS1″** `issue_names_no_database` (a certificate names `{node, cell, pool, role}` only); **IS5** `scope_bounded`; **SC-P1** `pool_bounded` (every object, key or keeper scope a certificate admits lies in its pool); **BR1″** `blast_radius` (a node reaches only databases whose `writer_scope` or `reader_scope` is its pool); **BR2** `two_party`. Retired: AC3 and AC6 (subsumed by SC-P1), IS1′, IS2, IS3, IS4′, IS6, BD1 |
| `Reclaim/Grant.lean` (r-w3-reclaim) | **GR1** `delete_only_own_plan`: a delete executes only if the grant's epoch is the executor's installed epoch, its signer is that epoch's installer, and the executor's own `plan` marks every name unreachable (J23); **GR2** `foreign_ledger_inert`: arbitrary ledger content written by any non-holder causes no delete |
| `System/Compose.lean`, `System/Params.lean` (r-w10-system) | **TB-2** `overloaded_no_effect`; UL6 relations P-ST1 and `limits_nested` as hypotheses of `Params` |
| `System/Trace.lean`, `Trace/**` (r-w10-trace); `System/Timing.lean` (r-w10-system) | **TR1** `Trace.check_sound`; **TR2** `Trace.check_complete`; **TR3** `Trace.hints_inert`; **SIM-S1** `Trace.observed_safe`; **SIM-S2** `Trace.timing_confined` |
| `System/Sim.lean`, `Sim/**` (eg-w2-sim) | **SIM-O1** `decides` (a structure field); **SIM-O2** `model_complete` per oracle; **SIM-O3** `verdict_iff`; **SIM-O4** `controls_rejected`; **SIM-R1** `every_assumption_accounted` (over §A.1's list, including EA9–EA15 and HA1–HA5); **SIM-R2**, **SIM-R3**, **SIM-R4**; **SIM-C1** `closed_iff` (no seed count; `failures = 0`) |

**How it joins RTDB's System theorem.** `RTDB.System.Multi.guarantees` (UL:10) gains no new conclusion, because EG1–EG22 restate RT G-laws. It gains discharged premises:
- **A-auth** becomes BR1′ and BR2.
- **A-log** is CAP1 over LK VR1.
- **G4 and G8 over the new representation** come from CB-2, CB-5, FL-1–FL-4, PL-3 and PR-1–PR-2.
- **G1 and EG9.4** come from TM-1 and TM-2.
- **G5 and EG8** come from CU1–CU7 with `fresh_read_covers`.
- **G13 and EG2** come from LR1–LR3 and S-AUTH.
- **G6, G7 and EG7** come from FP-1–FP-4 and CO-1.
- **G16, EG14 and EG15** come from PW1–PW3 and A-MOVE.

SIM-S1 ties the theorem to traces: an accepted trace satisfies `Observe.safe`. SIM-S2 ties EG22: drop the timing assumptions, and only the Λ-, δ- and `stamp`-tagged clauses fail.

### C.3 Bijection

No Bijection module changes.
- B38 cites RT `Writer/Handoff.lean` (B4 F7) and LK VS5 for `handoff_fresh` across segments.
- XC7 and K10 cite A-MOVE.
- B37 and B39.2 cite TB-2 and the `Admitted` gate.

These are citation updates, requested from the coordinator (§H.3).

### C.4 TLA+ (only where Lean and Verus do not cover the property)

| Spec | Status | Why |
| --- | --- | --- |
| LK `verification/119-stream-journal/StreamJournal.tla` | **Restated** for two segments and `Extend`. `Reconfigure` and learner actions are removed. Scenarios: `extend-racing-takeover`, `extend-before-promise`, `orphan-extend`, `forget-recreate`, plus B1's `extend-race`, `extend-crash-points`, `walk-from-witnessed`, `extend-progress`. **B1's link L1–L3 runs on every edge and every state** against `Logkeeper/Virtual` (SIM-T1–T3). TLA controls are C-T1–C-T6, with **C-T3 restated as "the seal starts at an unwitnessed hint"** | A cross-check of interleavings while VS1–VS12 are unproved. Never a premise (UL12) |
| RT `verification/tla/RTDBReclaim.tla` | Gains two configurations: `Removed` with `NoRemovedLive`, and the fork pull as a replayed trace | B3 §3.9 |
| **No new spec** | Not for `SealExtend`, routing, the placer or access (J11; B4 §3.3; B5 §3.5) | S0 quantifies over arbitrary claimers. `authorize` and `issue` are single steps |

---

## D. Rust and Verus

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

### D.1 Verified functions (Verus, linked to Lean; one link area per row, each with a failing control on both sides)

| Repo | File | Functions | Verus area | Lean link | Owner |
| --- | --- | --- | --- | --- | --- |
| LK | `history/src/kernel/{types,authority}.rs` | `Prev`, `Backend`, `Extend`; `valid_next`, `extend_ok`, `genesis_ok`, `named_segments`, `on_chain`, `orphaned`, `voters`; `Genesis.{writer, reader}` | `kernel_authority` | `Kernel.Entry`, `Virtual.*` | w2-types-keeper |
| LK | `src/stream/keeper/kernel.rs` | `step` (Join, Promise, Accept restated); `floor_admits`, `create_admits`, `forget_*_admits`; `authorized(ctx, b, g)`, `may_read` | `kernel_keeper` | `Kernel.Keeper` | w2-types-keeper |
| LK | `src/stream/proposer/{holder,seal,observe,outcome}.rs` | Extend sub-state; `Expired`, `Active` in `outcome` | `kernel_holder`, `kernel_seal`, `kernel_outcome` | `Kernel.{Holder,Seal,Outcome}` | w6-machines-rust |
| LK | `src/stream/proposer/chain.rs` (new) | `ChainSeal::advance`, `ChainObserve::advance` | `kernel_chain` (new) | `Virtual.Seal` | **eg-seg** |
| LK | `src/stream/keeper/{engine,plan,sigma}.rs` (pure parts) | Forget and floor deltas; frontier | `stream_durable` | `Kernel.Durable` | w3-engine |
| LK | `src/stream/placement.rs`, `src/stream/repair/decide.rs` | `place`, `spare`, `replacement` over `n` members with a per-zone cap (today `[KeeperId; 3]`, `:37,63,145`, CX-7); `due`, `drained`, `breach`, `decide` | `stream_repair` | `Takeover.Decide` | w7-repair |
| LK | `src/stream/archive/plan.rs` (new) | `may_upload`, `slice_name` (content-named), `hint_name`, `hint_may_write`, `hint_order`, `recover_point`, `retention_admits` (J5, CS-F3, CS-F4, CO-12) | `stream_archive` (new) | `Attest.Salvage` | **eg-archive** |
| LK | `history/src/attest/verify/**`, `history/src/merkle.rs`, `history/src/stamp.rs` | `chain_link_ok`, `step_rule` with `Extend`, `frontier_root`, `verify_snapshot`, `accept_bound` (TM4) | `history_rules`, `history_merkle`, `time_stamp` | `Attest.*`, `Time` | w4-history (`time_stamp`: w7-repair) |
| LK | `loglet/object/src/kernel.rs` (new) | `may_commit`, `may_reply`, `may_delete`, `idle_by_version` | `loglet_object` (new) | `Loglet.Object` | **eg-loglet** |
| RT | `index/src/catalog/{publish,pages}.rs` | Bounded `step` and `publish`; pages `encode`, `decode`, `digest` | `catalog_publish`, `codec` | `Repr.Catalog*` | r-w5-compaction (`codec` area: r-w2-fold) |
| RT | `trie/src/metadata.rs`; `format/src/bloom.rs` | `summarize` with `iid_filter`, `select_point*`; Bloom positions | `page_summary`; `bloom_filter` (new) | `Repr.Summary`, `Repr.Lookup` | r-w5; r-w2-replication |
| RT | `index/src/live.rs` | `absorb`, `copy_since` | `live_iid_contents` | `Repr.Flush` | file r-w4-query; area r-w5 |
| RT | `fold/src/{install,digest}.rs`; `fold/src/read_cut.rs` (new) | `admit` (`image_complete`), `sigma_cat` with `t_through`; `read_cut`, `may_share` | `fold`; `read_cut` (new) | `Recovery.*`; `Read.Cut` | r-w2-fold |
| RT | `temporal/src/time_map.rs` | `lookup` | `system_time` | `TimeMap` | r-w4-temporal |
| RT | `reclaim/src/{edges,step}.rs`; `reclaim/src/grant.rs` | `fork_edges`, foreign `retain`; `verified_grant` (GR1) | `reclaim_kernel` | `Reclaim.ForkPull`; `Reclaim.Grant` | r-w3-reclaim |
| RT | `tenure/src/{policy,session}.rs` | `plan` (LR1′, LR2, PW1, PW3); `step` (LR3, S-AUTH) | `takeover_policy`, `writer_session` | `Writer.*` | r-w6-tenure |
| RT | `access/src/{authorize,issue}.rs` (new crate) | `authorize` (pool scope), `issue` (IS1″, SC-P1) | `access` (new) | `Access.*` | **eg-w8-access** |

Pure, tested, not under Verus (EGL C11):
- `index/src/catalog/pressure.rs` `admit_bytes` (r-w5);
- `multi/src/admission.rs` `admit` and `limits_nested` (eg-multi-agent);
- `rust/crates/placement/**` (eg-multi-route).

### D.2 Shells (thin; each behind a gate in `verification/rtdb/shell_gate.py` or LK `verification/wave/`)

| Shell | Path (owner) | Calls only |
| --- | --- | --- |
| LK virtual session and hint cache | `src/stream/writer/session.rs` (w6-session) | `ChainSeal`, `ChainObserve`, `Holder` |
| LK archive uploader, reader, collector, **hint creator on successor members** | `src/stream/archive/{uploader,reader,collector,hint}.rs` (eg-archive) | `may_upload`, `hint_name`, `hint_may_write`, `retention_admits`, create-only puts, LIST of `<home>/<h(V)>/hints/` |
| LK forget executor | `src/stream/keeper/engine.rs` forget arm (w3-engine) | `forget_*_admits` |
| LK pool manager | `src/pool/**` (eg-pool) | `pool::plan` (`breach`, hysteresis) → roster records; ASG desired capacity |
| LK transport classing and `Attach` | `src/stream/transport.rs`, `src/stream/kwire/**` (w2-kwire) | Chain, SPKI, URI shape → `Ctx` |
| LK object loglet I/O | `loglet/object/src/shell.rs` (eg-loglet) | `may_commit`, `may_reply` |
| RT holder pipeline and flush | `db/src/multi/**`, `db/src/multi/flush.rs` (eg-multi-holder); `replication/src/driver.rs` (r-w2-replication) | `admit_bytes`, `assign`, `Resolve`, `catalog::step`, `fold::admit` |
| RT worker | `maintenance/src/{worker,job}.rs` (r-w5) | `RootTable::admit`, `merge_step`, `put_create_only`, `submit` |
| RT collector | `maintenance/src/gc.rs`, `store/src/gc.rs` (r-w3-storage), run inside the current holder | `grant` (signed by the tenure's writer key, OD-SP1), `Removed`, `verified_grant`, `delete(&VerifiedGrant)` |
| RT object I/O and lanes | `storage/**`, `s3/**` (r-w3-storage) | `put_create_only`, `cas` (never client-retried), lanes with DRR |
| RT reader | `node/src/multi_serving/reader.rs` (eg-multi-serve) | `read_cut`, `may_share`, `readiness`, `lease::valid` |
| RT node agent, registration, activation, admission, **serving watchdog** | `multi/src/{agent*,registration,control,admission,ecs_protection,load,watchdog}.rs` (eg-multi-agent) | `plan`, `step`, `admit`, `Deadlines::{arm, clear}`; member row with the task-definition revision |
| RT router, placer, directory port | `multi/src/{router,placer,admin}.rs`, `admin/**`, `placement/**`, `directory/**` (eg-multi-route) | `route_step`, `decide`, `RouteHints`, `Deadlines::due`; ECS `DescribeServices` (read only) |
| RT identity and issuer | `identity/**`, `issuer/**` (eg-w8-access) | `issue` for node and worker certificates, KMS `Sign` per certificate, renewal at `T_cert/3`, `sts:AssumeRole` with a pool-prefix session policy; `VerifiedNode`. No route-store client (G-SP2) |
| RT name registry (OD-SP3) | `names/**` (new crate; eg-multi-route) | Conditional writes `create`, `drop`, `restore`, `fork_name` over a DynamoDB table, with a file backend for development; the sequences of SPEC §10.4. Replaces the binder (J19), which is not built |
| RT key service | `crypt/**`, `keystore-file/**` (r-w7-erase) | `authorize` before unwrap |
| RT genesis builder | `journal-logkeeper/**` (w9-rtdb-adapter) | `writer_scope` and `reader_scope` (OD-SP1); `n = 3` for data, `n = 5` for the anchor journal (OD-SP4); hint into `open` |

### D.3 Gates (git-only structural checks, plus the boundary gates)

- **Absent-name gates.**
  - B1 §4.3 `absent_names.txt`, extended by §0.3's retired words and G-L1.
  - B3 §3.9's no-whole-load list.
  - B2 G2's LK names, **applied at W6-9, not at S or R (J24)**. Lean: `Reconfigure`, `JoinRole`, `Discard`, `Departed`, `named_ensembles`, `StartMove`, `barrierReady`. **Rust (CX-4):** `LinkKind::Reconfigure`, `JoinRole::Learn`, `KRequest::Discard`, `HolderEvent::StartMove`, `barrier_ready`, `move_slot`, `move_for`, `Command::Move`, `Action::Move`, `Operator::reconfigure`, `RosterOperation` moves. Run: `git grep -nE '<names>' origin/main -- src history 'verification/lean/Logkeeper/Kernel'` is empty outside `#[cfg(test)]` modules being deleted in the same commit.
  - G-SC1 (cell secret).
  - **New:** `holder_hint`, `watch_deployment`, `StreamSpecification` in `rust/crates/directory/src/**` (J3); `Announce.segment` and `claim_from` (J5).
  - **New (OD-SP1 to OD-SP3), from SPEC §4's retired words:** `holder leaf`, `write leaf`, `standby leaf`, `Bind`, `binder`, `activation shard`, `V_view`, `view_age`, `issue_only_routed`, `moved_refuses`.
- **Structural gates.**
  - B4's G-L2–G-L10, with G-L5 restated: **no `RouteHints::publish` caller outside the placer**.
  - B5's G-SC2–G-SC9.
  - B1's determinism fence (`clippy` `disallowed-methods`) and the D-NOFX fault-hook gate.
  - **New G-J1**: no route-attribute write in `rust/crates/{node,db}/**` or `multi/src/{agent*,router}.rs`.
  - **New G-J2**: LK `src/stream/archive/hint.rs` is the only creator of `*/hints/*`, and no LK or RT code issues a `PutObject` on `archive/` without `If-None-Match` (`git grep -n 'archive/' origin/main -- src/stream/archive` reviewed against `put_create_only` callers).
  - **New G-J3**: no `delete(` call in `maintenance/src/gc.rs` or `store/src/gc.rs` takes anything but `&VerifiedGrant` built by `verified_grant` (J23).
  - ~~G-J4~~ (binder) is retired by OD-SP3.
  - **New G-SP1** (OD-SP1): no certificate type names a database. `git grep -nE 'HolderLeaf|WriteLeaf|ReadLeaf|LeafScope' origin/main -- rust` is empty.
  - **New G-SP2** (OD-SP1): the issuer reads no route state. `git grep -nE 'RouteHints|route_store|Route\b' origin/main -- rust/crates/{issuer,identity,access}` is empty.
  - **New G-SP3** (OD-SP3): no binder. `git grep -nE '\bBind\b|binder|bind_scope|activation_shard' origin/main -- rust verification/rtdb` is empty, except in the commit that deletes the last use.
  - **New G-SP4** (OD-SP3): renewal, failover, wake and serving never read the name registry. `git grep -n 'rtdb_names' origin/main -- rust/crates/{node,db,tenure} rust/crates/multi/src/agent*` is empty.

### D.4 Negative controls

The union of B1 §5.2, B2 §5, B3 §5.1, B4 §5.3 and B5 §5.1 applies, with these re-pointings. **NC-WALK** becomes "the seal starts at an unwitnessed hint" (VS7). **NC-PRINCIPAL** and **NC-CHANNEL** point to KK-A1 and AC2. B5's **NC-EXTEND-FOREIGN** fails VS11. New controls:

| Id | Mutation | Fails first |
| --- | --- | --- |
| NC-J2-RECORDFIRST | The placer records `preferred := standby` before the standby's `Held` | O-Progress (SC-L5 shape) |
| NC-J3-NODEWRITE | A node writes the route item | G-J1; O-Routing |
| NC-J3-FEED | A router consumes a table stream | O-Routing (store effects without a miss) |
| NC-J4-PREAMBLE | The router splices without the verdict | O-Progress (clients stranded on `NotHolder`) |
| NC-J5-HINTEARLY | The hint is written before the successor is witnessed | VS7; O-Chain |
| NC-J6-FORGETHINT | Forget while the hint names the forgotten segment | AR2; O-Loss |
| NC-J8-NEST | `limits_nested` is violated, so a keeper `Full` precedes `admit_bytes` | O-Admit (an `Unavailable` for a no-effect request) |
| NC-J9-JOURNAL | A move skips the extend onto the target cell's journal | O-Identity, cell clause (cross-cell keeper dependence remains) |
| NC-GRANT-FOREIGN-SIGNER | A grant signed by a key other than the installed tenure's writer key is executed (OD-SP1) | GR1; O-Storage (SS14 extended) |
| NC-HINT-REGRESS | Blind-overwrite hints with a delayed PUT | O-Chain's crypto-free clause |
| NC-HINT-HOME | A cross-journal successor writes its hint under its own journal | O-Size (keeper state grows) |
| NC-ARCHIVE-SQUAT | A foreign keeper pre-creates a deterministic range name | O-Size (forget blocked); green with content names |
| NC-GRAY | The serving watchdog is removed, and background appends bypass the pipeline | O-Progress under FC-GRAY |
| NC-STANDBY-SAMEZONE | The standby is picked in `preferred`'s zone | O-Serving under FC-ZONE |
| NC-STANDBY-CONCENTRATE | All standbys of one node's holdings go to one node | O-Admit or O-Progress under single-node loss |
| NC-TWO-DECIDERS | The placer drains on its own threshold while ECS also scales in | O-Churn (drain, refill, drain of one node) |
| NC-SP1-OUTSCOPE | A keeper grants a claim to a certificate outside `writer_scope` | KK-A1; O-Security (BR1″) |
| NC-SP1-KEYSWAP | After a claim, a keeper accepts a writer request from another in-scope key | KK-A2; O-Security |
| NC-SP1-DBCERT | The issuer puts a database name in a certificate | G-SP1; IS1″ |
| NC-SP1-ROUTEREAD | Issuance consults the route item | G-SP2; O-Serving under FC-ROUTE (issuance stops with the route store) |
| NC-SP1-EXPIRY | A node lets its certificate expire while holding, instead of releasing first | O-Progress (clients stranded until a guarded takeover) |
| NC-SP2-NOFALLBACK | The router has no rendezvous fallback when the standby hint is down | O-Progress under FC-NODE × standby loss |
| NC-SP2-STANDBYRIGHT | A keeper grants claims only to the standby hint | O-Progress under FC-NODE × standby loss |
| NC-SP3-TWOLIVE | A second incarnation of a name is created before `End` of the first | O-Identity (two writable incarnations of one name) |
| NC-SP3-RENEWREAD | Renewal reads the name registry | G-SP4; O-Serving under FC-REGISTRY |
| NC-SP4-LAZYEXTEND | After a keeper loss, segments are extended only on drain, not at once | O-Loss under FC-ZONE+1 (zone loss, then one keeper) |
| NC-SP4-EARLYACK | An `ack_after_archive` database is acknowledged before the archive confirms its slice | O-Loss under FC-ZONE+1 for that database |
| NC-REBALANCE-PLACE | The pool manager rebalances toward `place` after each roster change | O-Churn (extends with no breach) |
| NC-PARK-ONE-ANNOUNCE | Park trims through its only `Announce` | RT `may_trim` refusal; O-Idle |

### D.5 The whole-cell simulation (deliverable of EG-W2)

**The deliverable** is B1 §2–§5, with J-row changes. It runs in `rtdb-simulation` as module `cell` (OD-RS1), on LK's one scheduler (`src/stream/testing/dst.rs`). It drives production code for keepers, nodes, router, placer, workers, issuer and key service, and models for the route, members, deadline and name tables, the object store and archive, KMS, STS, ECS (desired count, deployments, task protection) and the loglet. Clocks are per process. Lean decides every verdict.

**Registry (Lean value, `Sim/Faults.lean`).**
- **Classes.** B1's twenty, plus FC-ISSUER and FC-SCALE (B5), and three new classes:
  - **FC-GRAY**: request path dead, background alive (CO-3);
  - **FC-REGISTRY** (replaces FC-BINDER, OD-SP3): the name registry unavailable or slow;
  - **FC-ZONE+1** (OD-SP4): a zone lost, then one more keeper of a segment before its extend completes;
  - **FC-ZONE**: loss of a whole zone, including a two-member keeper zone (CS-F14).
- **Changes to existing classes.**
  - FC-ROUTE drops "feed gap" and adds "standby dead or stale", "standby concentrated" and "asymmetric partition" (CO-18).
  - FC-PRINCIPAL is widened to an adversarial authenticated process, including a compromised keeper of another journal (CS-F3, CS-F4) and a compromised past standby (CS-F2).
  - FC-KEEPER adds the cross-cell move, and keeper `leave` before W6-6 (CO-11).
  - FC-SCALE adds `deploy` and autoscaling with rebalancing (CO-8, CO-9).
- **Phases.** B1's, plus `move`, `drain`, `scaleIn`, `deploy` and `issue`.
- **New oracle clause.** **O-Churn**: a database is moved at most once per placement decision that names it, and a segment is extended only on a breach, loss, drain or move. This is a property of the decisions, not a count.

**Cross-boundary coverage.** Each join has a cell, an oracle and a control:

| Join | Classes × phases | Oracle clause | Control |
| --- | --- | --- | --- |
| OD-SP2 failover by any in-scope candidate | FC-CRASH × takeover; FC-ROUTE (store down) × takeover; FC-ISSUER × takeover; FC-RECONCILER (all placers down); FC-NODE × standby loss | O-Progress (FO1 bound from configuration); O-Security (BR1″); O-Failover | NC-J2-RECORDFIRST, NC-L4, NC-SP2-NOFALLBACK, NC-SP2-STANDBYRIGHT |
| J3 no feed | FC-ROUTE (stale, lost writes) × steady, wake | O-Routing; O-Serving (renewal from the last view) | NC-J3-NODEWRITE, NC-J3-FEED, NC-SCAN |
| J4 preamble | FC-GATEWAY, FC-NET × takeover, move | O-Progress; O-Outcomes | NC-J4-PREAMBLE, NC-L5 |
| J5–J6 chain, root, trim | FC-SEAL-EXTEND × extend, flush; FC-MAJORITY-LOSS × archive; FC-CRASH × flush | O-Chain; O-Loss; O-Storage; O-Size (history twins) | NC-WALK, NC-J5-HINTEARLY, NC-J6-FORGETHINT, NC-PARKTRIM, NC-FORGET |
| J7 park and wake | FC-LOAD (storms) × park, wake; FC-KEEPER (drain during park) × park; eraseWindow × park | O-Idle; O-Time (`t_through`); O-Erase (due wake) | NC-HYDRATE, NC-TTHROUGH, NC-WAKE-GUARDED, NC-L14 |
| J8 admission | FC-LOAD × all; FC-OBJ × flush, publish; FC-SCALE | O-Admit; O-Bounded; O-Progress | NC-J8-NEST, NC-BUSY, NC-QUEUE, NC-FIFO, NC-PROTECT |
| J9 journals per cell | FC-KEEPER (cell move) × move, extend | O-Identity; O-Durable | NC-J9-JOURNAL, NC-INCARNATION |
| J10 principals | FC-PRINCIPAL × all | O-Authority; O-Security | NC-PRINCIPAL, NC-READER-WRITES, NC-SHARED-IDENTITY |
| J16 refusal classes | FC-CUSTODIAN, FC-NET × takeover | O-Serving; O-Outcomes | NC-UNAUTH, NC-AUTH-RELEASE |
| OD-SP3 names | FC-REGISTRY × steady, failover, wake, create, drop, restore; FC-PRINCIPAL × all | O-Serving (no serving path waits on the registry); O-Identity | NC-SP3-TWOLIVE, NC-SP3-RENEWREAD |
| OD-SP4 voters | FC-ZONE+1 × steady, with and without `ack_after_archive` | O-Loss (loss only inside the stated window; none with `ack_after_archive`) | NC-SP4-LAZYEXTEND, NC-SP4-EARLYACK |
| J20 issuer scope | FC-ISSUER (one cell's issuer or KMS down) × steady | O-Serving in the other cells | NC-J20-REGIONAL (a single issuer for all cells) |
| J21 one decider | FC-SCALE × scaleIn, deploy; FC-KEEPER × autoscaling | O-Churn; O-Progress | NC-TWO-DECIDERS, NC-REBALANCE-PLACE |
| J22 gray failure | FC-GRAY × steady | O-Progress | NC-GRAY |
| J23 grants (OD-SP1 signer) | FC-PRINCIPAL (a past holder's key) × collect | O-Storage | NC-GRANT-FOREIGN-SIGNER |
| J5 hints (revision 2) | FC-PRINCIPAL (foreign keeper) × archive; FC-NET (delayed PUT) × extend | O-Chain; O-Size | NC-HINT-REGRESS, NC-HINT-HOME, NC-ARCHIVE-SQUAT |

**Gate G-SIM** (B1 §2.7).
- Every seed replays identically in two processes.
- `Sim.closed = true`: every gating cell and pair fired, every oracle was exercised, and every control was killed at its named oracle.
- The corpus is green, and no seed failed.
- `Trace.check` is a conjunct once it lands.

**No count and no time budget decides a pass.** The landing rule: a commit that adds a mechanism named by an EG adds its class, oracle, control and registry rows in the same commit, and closure is re-reached on that SHA.

**LK unit simulator.** B2's S1–S14 run in LK's seeded simulator with the Lean verdict (B1 C25). Batch appends and the lone-survivor scenario come first (item 58).

---

## E. Deletions and merges

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

The full tables are B1 §2.1, B2 §2.14, B3 §2.16, B4 §2.9, B5 §2.14 and EGL §6. This README adds the cross-boundary rows and records the final fate where the annexes differed.

| Mechanism | Where (at the pins) | Verdict | Forced by | Owner |
| --- | --- | --- | --- | --- |
| DynamoDB table stream; `watch_deployment`; Streams follower; change feed | RT `directory/src/dynamo.rs:166`; `directory/src/{feed,watch}.rs`; `dynamo/streams.rs` | **Delete** (B4 D-16; B5's feed is not adopted) | EG4.2, J3 | eg-multi-route |
| Node writes to the route store (`holder_hint` publish) | Designed in B4 §2.3, not landed | **Not adopted** | J3 | — |
| Gateway session (pgwire auth, per-connection capability, plain dial); separate Flight gateway | RT `multi/src/{gateway,flight_gateway,session}.rs` | **Replace** by the SNI router with a preamble | EG4, EG17, J4 | eg-multi-route |
| Reconciler and placer as two components; prober; reaper; `retry_activation`; move verbs | RT `multi/src/{admin,member_probe,control}.rs` | **Merge** into one placer | J13 | eg-multi-route (placer), eg-multi-agent (verbs) |
| `Announce` segment field; `claim(…, from)`; obligation O-RT1 | Designed in EGL §4.5, not landed | **Not adopted** | J5 | — |
| `SealExtend.tla` as a new file | Designed in EGL §4.1 and B1 EGW2-13 | **Not created**; `StreamJournal.tla` is restated with the link | J11 | w1-tlc |
| RTDB node `PutObject` on the archive hint | B2 OS-L4 | **Removed**; keepers write the hint | J5 | — |
| Per-role ACM PCA templates for keepers, writers and the pool | B2 OS-L3; EGL OS3 | **Replace** by the issuer (OS-2) | EG17 | Owner |
| Worker scaling by the cell controller | B3 OS-ST3 | **Replace** by ECS target tracking | J15 | Owner |
| Cell controller warm pool and autoscaling (OS9) | Bijection `external/control` (read only) | **Replace** by OS-20 | B5 S14 | Owner |
| Region-wide journal choice by rendezvous | B2 D11 | **Replace** by a per-cell choice | J9 | eg-pool, w9-rtdb-adapter |
| B4 member query by gateways (`members(cell)` safety net) | B4 §2.3 | **Restored as a router member cache per pool (OD-SP2)**: a bounded, lazily refreshed list used only for the rendezvous fallback when the standby hint fails | OD-SP2 | eg-multi-route |
| LK `Refusal::{Unauthorized, Busy} => Unavailable` | LK `src/stream/proposer/mod.rs:245-248` | **Split**: `Unauthorized` is definite when no keeper may have accepted; `Busy` stays a backstop | J16 | w6-session |
| **LK live-reconfiguration family (J24 inventory, at LK `9e791f6ca9`)** | Rust: `proposer/holder.rs` (`barrier_ready` :50, `StartMove` :262, :1373, `Move`, `MovePhase`, `moves`, `moving` :262-394, `LinkKind::Reconfigure` :527, :794); `proposer/seal.rs:1070`; `proposer/append.rs` barrier and `Reconfigure` (:51-615); `writer/session.rs` (`move_slot` :419, `watch_holder` :464, `move_for` :623); `writer/session/holder.rs:73, 168`; `repair/decide.rs` `Action::Move`; `kwire/codec.rs` `KRequest::Discard`, `JoinRole::Learn`; `journal.rs` `Operator::reconfigure` (`bc3d6119`); `keeper/{kernel,chain,checkpoint,plan,offline}.rs` and `history/src/{chain.rs,kernel/authority.rs}` reconfiguration arms; `keeper/simulation/reconfigure.rs`. Lean: `Kernel/{Holder,Entry,System}.lean`, `Takeover/Decide.lean`, `Attest/Chain.lean` move arms. Verus and link: the move laws in `verification/verus/kernel_holder/laws.rs`, the move-phase rows of `verification/link/areas/kernel_holder/{inventory.md,controls.json}` (NB1 and its siblings) | **Kept live through S and R. Deleted at W6-9**, after W6-6, with its tests, controls and link rows in the same commits (U23). The link gate is re-run after deletion | OD-EG1, J24 | The lane that owns each file at W6-9: w6-machines-rust, w6-session, w7-repair, w2-kwire (relaunched), w2-types-keeper, w3-engine, w4-history, w1-kernel, w7-takeover-lean (relaunched), w80-link |
| Disposal's exact-version purge and `require_versioned` | RT `multi/src/application/disposal.rs:517`; `s3/src/versions.rs:484` | **Kept** (OD-ST9 (b)): versioning stays enabled. Under EG18, disposal is key-generation destruction plus grant deletion. The version inventory remains the legal-hold gate (COORD, RTDB `813babce88` entry) | OD-ST9 | eg-multi-agent; r-w3-storage (`s3/**`) |
| Node reads and writes of activation streams; issuer lineage reads | RT `server/src/multi/activation/**` call sites; B5:189, 198 | **Replace** by the name registry and fencing by `End` (OD-SP3, SPEC §10.4). The binder is not built | EG1, OD-SP3 | eg-multi-agent (call sites), eg-multi-route (`names/**`) |
| KMS `Sign` per leaf; per-database leaves; route-gated issuance; the issuer's view cache and `V_view`; in-memory intermediates | B5:544; J3; J20 | **Replace** by node and worker certificates, with KMS `Sign` per certificate (OD-SP1) | OD-SP1 | eg-w8-access |
| Standby write leaf; the standby as the only failover candidate | J2; OD-U1 | **Replace** by a standby hint with no rights, and a rendezvous fallback over the pool (OD-SP2) | OD-SP2 | eg-multi-route, eg-multi-agent |
| Five-voter data segments | OD-EG2; `kernel.tf:43` `application` journal | **Replace** by three voters (1/1/1) for data, five (2/2/1) for the region anchor journal (OD-SP4) | OD-SP4 | w9-rtdb-adapter; owner (Terraform) |
| The placer's own scale-in threshold; operator `Drain` per deploy | B5:388, 390 | **Replace** by J21 | EG23 | eg-multi-route |
| `Rebalance` toward `place(current roster)` | B2:290, 301 | **Replace** by breach-only moves (J21) | EG12 | eg-pool |

**Kept** (with every annex): `rtdb-tenure`; `rust/crates/auth/**`; `rust/crates/tls/**`; `rtdb_affinity::rank`; I/O lane classes; `MultiFollower` (generalized into the reader); custody; U17; S3 versioning and its disposal gates (OD-ST9).

**Not adopted** (union): D2.3 keeper-local trim; D4.4 separate lock store; D4.7 interval store; D5.4 full images; D6.2 content-addressed names; D7.1 an epoch in the token; D10.2 per-epoch credentials; a single virtual Merkle tree; one journal per region; deletion of custody; a compaction coordinator; `W_pub`; the ledger split; `ForkRoot`; `evict_ok`; a separate waker service; EventBridge stop events; body buffering at the router; a TLS-terminating gateway.

---

## F. Owner decisions

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

**Superseded in part on 2026-12-03 by OD-SP1 to OD-SP4.** `SPEC.md` §16.2 lists the rows that no longer apply (among them OD-EG2, OD-U1, OD-U3, OD-EG6/U2, OD-SC2, OD-SC4 and the J2, J3, J19, J20 resolutions). They are kept here as the record of what was decided before.

Ordered by when each is needed. **Blocks** names the first step that waits on it. The ids are kept from the annexes so the detailed arguments can be found there.

### F.1 Before Logkeeper switch S

| Id | Decision | Options | Recommendation | Blocks |
| --- | --- | --- | --- | --- |
| **OD-EG1 (R3), migration rewritten (J24)** | Seal-and-extend replaces live reconfiguration. Reopens LK B1, `Reconfigure`, X15, X21–X23, X27's learner part, KK12's learner half, G1, G4, G7, G8 and G9/G10/G14 wording, and U4's link check. **U17 stands** | (a) keep `Reconfigure` with a TLA model; (b) EGL's form; (c) B2's form, as amended by J5, J11 and J18 | **(c).** C1, C4 and `Writer::reconfigure` are deleted rather than proved. One mechanism changes `n`, backend, journal and format. LK's `Reconfigure` is not known unsafe, so the case is minimality and capability. **The cost, stated honestly:** the family is landed, linked and gated on LK `main` (`W6-machines-rust.md` records 108 equivalences and the NB1 barrier control). It also has a new caller, `Operator::reconfigure` (`bc3d6119`). Choosing (c) deletes that verified work at W6-9 | **In-flight (rewritten; CS-F7, CO-1, CO-11, CX-4).** Nothing stops now. The landed family stays wired through S and R, so keepers can be replaced and retired until the custodian over `StartExtend` lands (W6-6). Lanes add no *new* caller of the family (U23). W7-repair builds the custodian over `StartExtend` at W6-6, not over `StartMove`. W6-9 deletes the §E inventory with its Verus laws, link rows and controls, then re-runs the link gate. The chain set lands in the D1 slot (B2 §7 G0, E1–E11) | W6-1 (decision); W6-9 (deletion) |
| **OD-EG11 (new; J18)** | When the principal conjunct lands | (a) before S, with `Attach` and a development issuer in EG-W1 (CS-F8 (a), CX-3 (a)); (b) in EG-W8, as one pinned step after the issuer and agent leaves exist; (c) a dormant `Option` conjunct (CX-3 (b)) | **(b).** It keeps readiness free of D10 (R1), and it keeps one authorization shape. Option (a)'s benefit, writing `ensures` once, does not hold, because the chain set reopens KK1 anyway (J18). Option (c) is a second mode (item 44) | W1-8's scope; W8-14 |
| **OD-EG4 + OD-SC1** | Per-stream holder principal in the genesis. `Ctx.principal` beside the process `identity`. **Lands in the principal set, at W8-14 (J18, OD-EG11)** | B5 OD-SC1 (a)–(d) | **(a)**, with the holder principal, never D115's | W8-14 |
| **OD-LR4 + J16** | `Active{quiet_ms}` for refused guarded Writer seals. `Unauthorized` definite only when no keeper may have accepted | (a) adopt both; (b) keep `Busy`/`Unauthorized` → `Unavailable` | **(a).** One reopening of the refusal encoding, which U11's "refusals form a set" admits. This is the only forced pre-S item (J16) | W1-8 |
| **OD-EG3** | Archive, forgetting, `create_floor` | B2 OD-EG3 (a)–(c) | **(c)**, with revision 2's create-only hints, content-named slices and archive retention. Recorded with OD-EG1 (B2 G0) | E1, E4, E8, E12 |
| **OD-LOG1** | One pool manager per journal holds its writer (enroller) principal | B2 | **Per journal**, including the region control journal | E13 |
| **OD-EG12 (new; CX-6)** | Readiness boundary against RT U14 ("the takeover switch waits for the LK R pin", RT `verification/kernel/README.md:1124`) | (a) keep it: W1-6 waits for LK R, and so does readiness; (b) the Rust takeover switch (W1-6) pins a pushed post-S LK `main` SHA, while RTDB's Lean pin stays after R (U14's text is unchanged) | **(b).** The guard the switch uses is `journal_contract::next`'s `Guard::Quiet`, which exists at S (COORD, "Logkeeper W9 adapter handoff"). Gate: the statements of LK G13 and the joint U3 guard are unchanged between the S SHA and the R SHA (`git diff <S> <R> -- verification/kernel/README.md` shows no G13 or U3 change), checked when RTDB re-pins at R | W1-6, W1-11 |

### F.2 Before readiness can proceed on the Multi paths

| Id | Decision | Options | Recommendation | Blocks |
| --- | --- | --- | --- | --- |
| **OD-EG8b (new; CX-2)** | Disposal of the Codex lane's unmerged branches. At RTDB `a4dd57b732`, `origin/codex/multi-*` has 22 branches ahead of `main`, all last committed on 2026-12-02. `multi-endgame-main-v3` is the newest (15:13, 108 files). Their diffs add U23 names (`grant`, `MemberLease`, `Touch`, `CellSecret`), and they touch paths owned by running lanes (`crypt`, `journal-logkeeper`, `directory`, `simulation`, `rust/Cargo.toml`) | Per branch: (a) merge after stripping U23 additions; (b) cherry-pick readiness-relevant commits; (c) retire | **Census first (W1-0a), then mostly (b).** Cherry-pick build and test fixes that touch only transferred paths. Retire branches whose commits re-implement EG2 on managed grants (`1d28dc7408`, `08a2b144fa`, `95028b97e5`) or shard the route table against J3 (`d9b238a7cd`). The owner sees the census before any branch is deleted | OD-EG8; W1-1 |
| **OD-EG8 (R10), widened (CO-2, CX-1)** | Transfer the inactive Codex Multi lane's **whole OWNERS rows** and its **work list** | (a) transfer whole rows, partitioned exhaustively across four lanes (§H.2); (b) wait for the lane | **(a).** The rows are those `verification/rtdb/OWNERS.tsv` assigns to `codex/funded-recovery-hosted-integration`: `allium/**` (except `live-index.allium`); `rust/crates/{db,multi,node,lineage}/**`; `rust/crates/flight-sql/**` (except `src/v1/store/**`); `rust/crates/server/**` and `server/**` (except `src/config/**`, `tests/{config,edn}.rs`); `verification/multi/**`; `verification/rtdb/RTDB/Multi/**` (except `Activation.lean`); the six lane Verus areas with their link areas and `RTDB/Link/*.lean`; `verification/rtdb/shells/{activation,change-feed,multi-replay,multi-writer,node-lifecycle,view-cache}.json`; `verification/cases/lean-*` rows of the lane; `dev/tla/RTDBRecoveryIdentity*`. **The work list is RT `verification/kernel/README.md` §G.2 W8 (`:1110-1124`), starting with W8.0's census.** Keep UL9's `noninterference_mod_forks` and `lineage_exact`. U23 binds the new owners | W1-1 onward |
| **OD-LR6 (R10)** | `rust/crates/directory/**` moves from r-w9-retire-docs to eg-multi-route | (a) transfer after E19: eg-multi-agent first retires the receiver-clock call sites in `multi/src/{process,receiver_clock}.rs` and `multi/tests/cell.rs` (COORD, "W9 consumer and move-out census"), then r-w9 deletes `receiver_clock_step.rs`, then the row moves; (b) requests to r-w9 | **(a)**, with the three steps as W5-0a, W5-0b and W5-0c | W5-1 |
| **OD-EG13 (new; CX-5)** | Lanes that report `DONE` but receive EG work. LK: w1-tlc, w2-kwire, w3-durable-lean, w4-attest-lean, w6-machines-lean, w7-takeover-lean, w80-gate, w3-sim-ops. RT: r-w0-infra, r-w2-fold | (a) the coordinator relaunches each under its old brief, with the EG step as a continuation; (b) its paths move to an EG lane | **(a)** for every listed lane: each owns kernel, proof or shared infrastructure paths that should keep one owner. A relaunched lane writes `IN PROGRESS` again on its report's first line. The only exception is w80-gate, whose absent-name lists pass to the LK coordinator under (b) | W1-0 |
| **OD-RS1** | The cell lives in `rtdb-simulation`. lk-w9 keeps only the emitter | B1 | **(a)** | W2-6 |
| **OD-RS2** | `tokio_unstable` for every RTDB build | B1 | **(a)** | W1-4 |
| **OD-RS4** | One corpus scenario per client-visible settled decision (item 45) | B1 | **(a)** | W2 corpus |

### F.3 Storage engine (decide before B4 S6's Rust and proto land)

| Id | Decision | Recommendation | Blocks |
| --- | --- | --- | --- |
| **OD-ST1** | Multi adopts the default engine now; there is no interim second engine | Adopt. B4 S9 is withdrawn | W3-8 |
| **OD-ST2** | In-database branches become sharing forks; changes `rtdb.v1`'s `branch` | Adopt | W4-5 |
| **OD-ST3** | Bounded catalog fold: `Entry::Removed`; delete `applied`; `lastErase`, `lastWrite` | Adopt. **Decide first**: r-w1-core and r-w5 change once | W3-1 |
| **OD-ST4** | Fork release by pull | Adopt | W4-2 |
| **OD-ST5** | Change feed below the trim floor served from files | Adopt (keeps the log tail-only; J6) | W3-10 |
| **OD-ST6** | Workers are a node-binary role on a per-cell pool, with node-slot fallback; trust EA7 | Adopt, with scaling per J15 | W4-4 |
| **OD-ST7 (= OD-RS3)** | The root is a paged Merkle catalog; `σ_cat` is the top digest | Adopt | W3-4 |
| **OD-ST8** | EG5 text (EG5.2 amended, EG5.6 new) | Adopt (already in §A.2) | — |
| **OD-ST9 (new; CX-10)** | Data-bucket versioning. (a) Disabled (B3 S17, OS-ST1), with disposal moved to key destruction and `require_versioned` retired. (b) Enabled, with a noncurrent-version expiry rule as configuration | **(b).** Versioning turns a wrongful delete (the CS-F2 class) into a recoverable one within the noncurrent window. It keeps the landed legal-hold disposal gates that the coordinator recorded as "preserve these gates" (COORD, RTDB `813babce88`). Erasure is unaffected, because noncurrent versions are sealed under destroyed generations. B3 S17's single-retention argument gains the noncurrent rule | W4-3; OS-8 |

### F.4 Routing, failover and serving

| Id | Decision | Options | Recommendation | Blocks |
| --- | --- | --- | --- | --- |
| **OD-U1 (new, J2)** | **Standby write leaf** | (a) the placer names `preferred` and one `standby`, both get write leaves, and failover is router → standby, claim-first; (b) failover only through the placer's `failover` queue (control-plane dependent); (c) write leaves to any candidate by rank (B4 as written; breaks BR2) | **(a)**, with the standby rule of J2 (another zone, rendezvous spread, counted in admission, a rate-limited `standby` queue, and an exclusion window). It is the only option that keeps both "failover survives a control-plane outage" and "issuance is two-party". The price: two nodes per database hold write rights; a double loss (holder and standby) falls back to (b) | W5-4, W8-6 |
| **OD-U3 (new; J19)** | Who holds the activation binding, and how a node reads it | (a) the binder: shard streams on a region control journal, held like databases, read through `Bind` (CS-F1 fix); (b) the leaf is the binding attestation, which changes G16.5's timing law and reopens RT U2; (c) a shared node principal reads the shard streams (leaks other tenants' lineage) | **(a)** | W9-3; OS-12b |
| **OD-EG5 + OD-LR2 + OD-LR3** | Route store: one item per region-unique name (§B.2). Written by the placer and by operators (`intent`); read lazily by routers and per issue by the issuer; **no change feed** | (a) as stated; (b) a full map from Streams (EGL OS1, B5) | **(a)** | W5-1 |
| **OD-LR1** | Demand-driven, claim-first failover, as amended by OD-U1. New EG3 text in §A.2 | — | Adopt | W5-4 |
| **OD-SC5** | The gateway becomes an SNI layer-4 router **with the route preamble (J4)**. Changes client addressing | B5 (a)–(c) | **(a)** | W8-7 |
| **OD-SC6** | Park and wake is a queue of the one placer | — | Adopt | W9-1 |
| **OD-SC10** | Read leaves go only to nodes in `servers` (supersedes OD-LR5) | — | Adopt | W11-2 |

### F.5 Log tier

| Id | Decision | Options | Recommendation | Blocks |
| --- | --- | --- | --- | --- |
| **OD-EG2 (R3)** | Five voters, 2/2/1, every stream. Reopens U3's `n = 3` | (a) keep 3; (b) 5 | **(b).** Existing streams move at their next extend. **No change to the keeper kernel** (`Params.n: u8`, `Ensemble = Vec<…>`, LK `history/src/kernel/types.rs:27-45`). **The verified placement does change (CX-7):** `place`, `spare` and `replacement` in `src/stream/placement.rs` (Verus `stream_repair`, Lean `Takeover.Decide`) generalize from `[KeeperId; 3]` to `n` with a per-zone cap. **In-flight:** w7-repair (IN PROGRESS) takes this as W7-1b. The FMT v2 `stream` row takes `n` from the genesis. The deploy configuration changes only through OS-13 (`kernel.tf:43`, `cluster.tftest.hcl:518`) | W7-1 |
| **OD-EG6 + OD-U2 (new, J9)** | Cross-cell moves keep the incarnation. (a) Segments may cross journals, under a region anchor set. (b) Activation control streams are scoped per region shard, on the region control journal, held by the binder (J19). **(c) Journals are cell-scoped; a move extends onto the target cell's journal** | For (c): cell-scoped, or region-wide by rendezvous (B2 D11) | **Adopt (a), (b) and cell-scoped (c).** A cell is a failure boundary (NOTE:417) | W12-1 |
| **OD-EG7** | Object-storage loglet, as B2 §2.11 | Defer, or build in D3's slot | **Build in D3's slot.** Move tenants only after measured latency and cost (NOTE:528) | W10-1 |
| **OD-LOG2** | Object-loglet batching across databases | (a) per-node batch objects of RT-sealed frames; (b) per-database objects | **(a)**, decided at W10 | W10-2 |

### F.6 Security, tenancy and cells

| Id | Recommendation (options in B5 §8) | Blocks |
| --- | --- | --- |
| **OD-SC2 (amended; J3, J20)** | **An issuer per cell plus one in region scope, each scope with its own KMS-held subordinate CA under the regional root. Each task holds a short-lived intermediate.** Bootstrap by `sts:GetCallerIdentity`. Renewal against a per-issue read, with a last-view fallback bounded by `V_view`. EG2 names the cell's issuer, its KMS key, the route store (beyond `V_view + T_leaf`) and the binder as data-plane dependencies, each with its bound. Alternative: one regional issuer, with a region-wide limit stated in EG2 and EG14 (CO-5 (b)) | W8-5 |
| **OD-SC3** | The issuer assumes the storage roles with session policies over `<p>`, `<F>`, `<C>` | W8-9 |
| **OD-SC4 (amended, J19)** | Activation shard streams are written only by the shard's holder principal, held by a binder replica (no longer the issuer) | W9-3 |
| **OD-SC7** | An opaque share key set by Bijection, then the database | W9-1 |
| **OD-SC8** | Task protection while holding, plus placer-chosen drain | W9-1 |
| **OD-SC9 (amended)** | Region-scoped: the data bucket, the routers, the route table, the activation shards (on the control journal, held by the binder), the region placer and the region-scope issuer. **Cell-scoped: the data journals, the issuers for nodes, and the placers.** Routers stay regional because they hold no state and must reach every cell for region-unique names, and a wrong route only delays (EA2). That is stated as a limit | W12-1 |
| **OD-SC11** | Region-local, stated as a limit; or **(b)** a cross-region replica of data, archive **and vault** if the owner wants a region-loss promise | OS-25 |
| **OD-SC12** | The directory TCP protocol is loopback and development only | W8-11 |
| **OD-SC13** | RTDB Access becomes a kernel area | W8-4 |

### F.7 Data model, and NOTE wording

| Id | Decision | Recommendation | Blocks |
| --- | --- | --- | --- |
| **OD-EG9 (R9)** | Per-table locality key in Bijection's data model | **Fix its meaning now, use it later**: an optional declared table property, "the storage-order prefix within which IIDs hash". RTDB sees it only as an IID layout parameter under CL-8 (B3 §2.5). No table sets it until D11 step 2. Kept separable by gates D11-G1–G4 (B5 §2.12) | Bijection b-w19 (value order) request only |
| **OD-EG10 + OD-SC14** | NOTE wording: the Authority rule (§0.3), the Time rule ("commit time is RTDB `assign`"), the Erasure rule, the Security rule, the warm pool as headroom, the Cells rule ("a move is a handoff onto a node in another cell, then an extend onto that cell's journal; data buckets are regional") | Adopt; no mechanism changes | — |

### F.8 Operations (new; CO-10)

| Id | Decision | Options | Recommendation | Blocks |
| --- | --- | --- | --- | --- |
| **OD-OPS1** | How a cell (with its journal) comes into being | (a) an owner step per cell, stated as a limit; (b) a region-placer action over a pre-provisioned, templated cell stack (launch templates, ASGs per zone, services), with the rights granted once by an owner step | **(b)**, the ideal design (NOTE:272: no fixed fleet sized by an operator). One data journal per cell, scaled by its pool manager, so no "add a journal" action exists. Until W12-2 lands, (a) applies and is stated as a limit in EG23 | W12-2 |

**Superseded:** OD-LR5 by OD-SC10 (J10); OD-RS3 by OD-ST7 (J14).

---

## G. Infrastructure as built, and the owner steps left

> **Historical record (rev 3). Superseded; see SPEC.md for the current design.**

**Rewritten on 2026-12-03 for the hard cutover.** The owner steps OS-1 to OS-27 of revision 2 assumed Bijection-deployed cells, per-scope issuers, a route table, a members table and a deadline table, STS storage sessions, the EFS key vault, a region control journal for activation streams, the placer roles and the cell secret. All of those are gone. Their text stays in git history. The infrastructure is now two Terraform modules, one per repository, and a short list of owner steps.

**Logkeeper: `deploy/terraform/logkeeper-cluster`, one instance per journal** (`deploy/README.md`).
- One instance per cell data journal (three voters, 1/1/1) and one for the region anchor journal (five voters, 2/2/1; OD-SP4).
- Keepers on EC2 NVMe instance store, one Auto Scaling group per zone over at least three zones, protected from scale-in, with SQS lifecycle hooks. Keeper identities come from the region's AWS Private CA (`pki`).
- The keeper binary is pinned by an SSM parameter and restarted in place by the host's pin timer; `user_data_replace_on_change` is removed, so a release never replaces an instance.
- The journal's reconciler (`logkeeper reconcile`, two or more ECS replicas, classes `roster`, `custody`, `deploy`, `drill`) under a steward certificate.
- The region's archive bucket, once per region. Keepers write a log's archive root on `Create`; RTDB nodes need only optional read access.

**RTDB: `aws/terraform/rtdb-cluster` in multi mode, one instance per cell** (RTDB `aws/terraform/rtdb-cluster/README.adoc`).
- Per pool: a node service and a worker service, each with its own task role (`rtdb.<cell>.<pool>.node`, `rtdb.<cell>.<pool>.worker`). Per cell: one ingress service behind a public NLB and one reconcile service, under cell-scoped roles (`rtdb.<cell>.ingress`, `rtdb.<cell>.reconcile`).
- The cell's P6 identity: an AWS Private CA in short-lived mode (ROOT for preview cells, or SUBORDINATE under the regional root) and the issuance function, an AWS Lambda behind an IAM-authenticated function URL, allowed only to issue on that CA.
- The cell's P4 table: one DynamoDB table (`pk`, `sk`), the sparse `due` index, TTL on member and worker items, on-demand capacity, point-in-time recovery and deletion protection. IAM leading keys confine each pool's writes to its own route, member and due keys; name keys are cell-wide (SPEC limit 17).
- The cell's one storage domain (O3): the data bucket, the primary and replica key buckets (unversioned; their policies deny versioning, replication and Object Lock) and a multi-Region KMS domain key with its replica.
- The zone peer cache's security-group rules between nodes and workers.

**Owner steps left.**

| # | Step | Needed before |
| --- | --- | --- |
| OS-1 | Power-cut qualification of every instance type the keeper groups may launch (`deploy/README.md`, "Qualify fsync") | Any production keeper |
| OS-2 | The regional root CA, and each production cell's CA as a SUBORDINATE under it. Confirm O2 on the deployed CA: the URI SANs `{node, cell, pool, role}` with a fixed key, and task roles confined to a domain prefix and a domain KMS key | Production cells |
| OS-3 | The anchor set: publish the anchor journal's anchor to `/logkeeper/<region>/anchors` (`A-anchor`). A change is an owner step | First cell of a region |
| OS-4 | A new cell: one RTDB module instance and one Logkeeper data journal instance. A new pool or a dedicated storage domain: a module input. Both are infrastructure as code (SPEC §4.4) | Each cell, pool or domain |
| OS-5 | Rebuild the preview cells at the EG switch, carrying no data over (OD-SP20) | The first preview run of the cutover |
| OS-6 | Declared-loss salvage when a segment loses its majority before archive or extend (SPEC §5.9) | Only on such a loss |
| OS-7 | Keeper-loss and custody-move drills on preview cells, at least daily; a production cell takes traffic only after a clean run of both in the last week (SPEC §5.11) | Production traffic |

---

## H. Implementation status

> **Historical record (rev 3). Superseded; see SPEC.md for the current design.**

**Rewritten on 2026-12-03 for the hard cutover.** The lane plan of revision 2 (lanes, file sets, per-step gates, the switch S and retirement R, the takeover switch, the placer queues, the issuer per scope, the binder and the dependency graph) is superseded: the cutover built the end state of `SPEC.md` directly and skipped every interim rule (SPEC "Read section 12 for the end state"). The plan stays in git history. The lane-level record is `IMPLEMENTATION.md` §7 and §8 for Logkeeper and RTDB `dev/doc/control-plane-cutover.md` and `dev/doc/bounded-holder-cutover.md` for RTDB.

**What "landed" means here.** The design is adopted and the code is written and pushed to `main` in both repositories, but not yet compiled and checked. The compile pass has only begun: Logkeeper's first workspace `cargo check` under the default and all features passed at `a90d002`. RTDB has not been compiled, and no test, Verus, Lean or TLA+ run or simulation has run against the cutover code in either repository. Every row below is therefore "landed, not yet compiled" unless it says otherwise.

### H.1 Workstreams

| Workstream | Landed (design and code, not yet compiled) | Remains |
| --- | --- | --- |
| **EG-W1** Readiness | The lease, the takeover policy, `Guard` and the activation authority are deleted outright rather than switched (no switch S or R). `Unauthorized` is definite (J16) | The compile pass (H.2) is all of readiness |
| **EG-W2** Whole-cell simulation | `rtdb-simulation` uses the new `Session` and `Router` API and no directory. Logkeeper keeps the `dst` I/O schedule and `FaultJournal` | The cell simulation, its fault classes and its controls run only after the compile pass. The in-process Logkeeper cluster harness is to be rebuilt over `Keepers`, the reconciler and the archive |
| **EG-W3** Bounded holder (D5) | RTDB's storage cutover (`bounded-holder-cutover.md`): the bounded holder, flush cut, `Publish` and `Announce` with K = 2, bitemporal compaction keeping the history window, the reclamation ledger as a register object, the zone peer cache in front of the provider | Compile pass |
| **EG-W4** Workers, forks, create-only (D6) | Workers create and read, never delete; holders dispatch jobs over the `worker#` roster. Forks pin the parent's root in its own root registry (no `forks/` markers); the fork basis is in the child's genesis and its `StreamId`. Fork depth is bounded by `D_fork` = 8. Collection runs on nodes; disposal is by reachability through ended descendants and completes through collection. As-of reads within the history window (O7) | **Arbitrary-cut restore and fork:** today restore and fork land only on a retained root (`retained_root`, held 15 minutes). The as-of fork over the current root with a system-time cap (SPEC §5.9) is held until this step |
| **EG-W5** Liveness from the log, routes as hints (D4, D8) | `activate` (A1 to A9) for wake, failover, moves and drains; `rank` with the member filters and the computed standby; the holder-written `route#` hint; ingress with five verdicts; `release(to)`, drain on `SIGTERM`, park, the gray-failure watchdog; the RT reconciler (`deadlines`, `drill`). The placer, its queues, `Touch`, the gateway roster, the prober and the reaper are deleted | Compile pass. Preview measurements: FC-LOAD sets `k` and the failover share (O5); FC-SCALE × deploy decides when task protection goes (OD-SP12) |
| **EG-W6** The segment chain (D1) | Virtual logs over sealed segments; the writer's session extends by itself on loss, drain or overload; `extend` in the contract only for placement changes. The live-reconfiguration family (`Reconfigure`, `StartMove`, `Operator::reconfigure`) is deleted | Compile pass; the Lean and TLA+ models restated for the chain |
| **EG-W7** Three data voters, archive and pool (D2) | 1/1/1 data journals and the 2/2/1 anchor journal; the archive uploader, reader and collector with `H_arch`; keepers write the archive root on `Create`; `Durability::Archived`; the unified Logkeeper reconciler (`roster`, `custody`, `deploy`, `drill`) replacing the pool manager and the custodian; custody by the steward (claim `Custody`, scope-preserving extend, release); roster snapshots; keeper deploys by an SSM pin. The drill is read-only; the seal-and-extend drill acts are deleted | Compile pass. Preview measurements: the custody window after a zone loss (O4, the loglet trigger) and FC-ZONE+1 |
| **EG-W8** Security, authority in the log (D10) | Node certificates naming `{node, cell, pool, role}`, never a database, and no per-database credential; the tenure key; the keeper-checked release with `q_W ≥ Q_cell`, `holder_node` and `released_to`; the steward role; one claim kind. Per-cell CA and the issuance Lambda; cell-scoped roles for ingress, reconcile and steward; renewal in place over the same key. Pool task roles over one storage domain per cell. P5 key media: unversioned primary and replica key buckets under a multi-Region KMS key (`BucketKeyService`). The cell secret, `ControlKey`, the file-backed vaults and the EFS vault are deleted | Compile pass; OS-2's O2 confirmation on a deployed CA |
| **EG-W9** Park, wake, admission, names (D9) | Park (two `Announce`s, trim, route `Parked`, release); wake through `activate`; admission after classification with a failover share; the name registry on the P4 table with six states and a lifecycle due item per operation; obligations as owed due items armed at commit, by `tend` and on every route to idle, so parked databases meet their erasure deadlines; the history window carried in each database's log; format floors | Compile pass. A one-off `SetHistoryWindow` sweep for names bound before O7 (preview cells are rebuilt at the switch, OS-5, so none should exist) |
| **EG-W10** Object loglet (D3) | — | Deferred (OD-SP17). Its trigger is the custody window measured in EG-W7 |
| **EG-W11** Stateless readers (D7, D11) | Readers admitted by `reader_scope`; `candidates::readers` computes the reader set (the holder first, then `rank`, `read_fanout` members in all) | **Read routing:** ingress does not route reads to readers yet, and learns no stream config from the preamble. **The `read_fanout` owner:** the proposed owner is the holder, raising and lowering it by a `Config` record from its own read rate; the adapter has no `Config` append or fold yet, and genesis writes the default config |
| **EG-W12** Many cells | `cell` is in every scope, so no data migrates later | Deferred (OD-SP17): one cell per region; cross-cell moves |

### H.2 What remains, in order

1. **The compile pass** (begun in Logkeeper at `a90d002`). Build both workspaces at one pair of pushed `main` SHAs: pin Logkeeper `main` in RTDB, regenerate RTDB's `Cargo.lock`, and fix what the compiler finds (IMPLEMENTATION §8.3, RTDB `control-plane-cutover.md` "Known compile risks"). The storage crates' leftover uses of deleted names go with it. Then run the tests, restate and run the Verus areas, Lean and TLA+ models and the differential oracle that still name deleted mechanisms (`Reconfigure`, the repairer class, `takeover_policy`, `activation`), and run the cell simulation with its controls.
2. **Read routing and the `read_fanout` owner** (EG-W11): route reads from ingress to the reader set, carry stream config in the preamble answer, and implement the holder's `Config` record for `read_fanout`.
3. **Arbitrary-cut restore and fork** (EG-W4): the as-of fork over the current root with a system-time cap, which lifts the hold on SPEC §5.9 and limit 12.
4. **Preview measurements**, all measured and never gated (SPEC limit 16; the run sheet is `MEASUREMENTS.md`): FC-LOAD (`k`, the failover share, no global wake limit), FC-SCALE × deploy (drains within `stopTimeout = 90`, then task protection deleted), the custody window after a zone loss (O4), FC-ZONE+1 (OD-SP18), Λ against `head_lin` per read (O6), and the power-cut qualification (OS-1).

---

## I. Critique resolutions

> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

**Superseded in part on 2026-12-03 by OD-SP1 to OD-SP4.** `SPEC.md` §16.2 lists the rows that no longer apply (among them OD-EG2, OD-U1, OD-U3, OD-EG6/U2, OD-SC2, OD-SC4 and the J2, J3, J19, J20 resolutions). They are kept here as the record of what was decided before.

Each finding is **fixed** (where, and how) or **rejected** (with the reason). Findings that two or three critiques share are listed once and cross-referenced.

### I.1 Soundness (`critique-soundness.md`)

| Finding | Severity | Resolution |
| --- | --- | --- |
| **CS-F1** No principal may read the activation binding, and no journal hosts the activation streams | Blocking | **Fixed** by J19 (the binder and `Bind`) and J9 (the region control journal, OS-12b), with OD-U3, BD1, G-J4, NC-BIND-SHARED, NC-BIND-CELL and W9-3. The alternative "the leaf is the binding" is **rejected**, because it changes G16.5's timing law and reopens RT U2 |
| **CS-F2** Grants signed by any past write key, with no `notAfter`, against a ledger that can be tampered with | Important | **Fixed** by J23 (`delete_only_own_plan`, GR1, GR2, the installer digest in `LedgerInstall`), G-J3, NC-GRANT-FOREIGN-SIGNER and W4-3. OD-ST9's versioning adds recovery from any wrongful delete |
| **CS-F3** The hint regresses, can be poisoned and is ambiguous across journals | Important | **Fixed** by J5 (create-only per-segment hints under `<home>`, a LIST walk, the forget rule restated), OS-11 (no `If-None-Match` exemption), G-J2, NC-HINT-REGRESS, NC-HINT-HOME and W7-3. §B.4's claim is restated |
| **CS-F4** Deterministic slice names can be squatted | Important | **Fixed**: content-named slices (EG13, §B.4, `slice_name`), with confirmation accepting any verified object for a range. NC-ARCHIVE-SQUAT |
| **CS-F5** The last-view fallback is unbounded both ways | Important | **Fixed** by J3 (`V_view`, `notAfter ≤ read_at + V_view + T_leaf`), IS6, NC-VIEW-AGE, and EG2's statement that the route store is a data-plane dependency beyond `V_view + T_leaf` |
| **CS-F6** The vault and its backups are missing from the erasure inventory | Important | **Fixed**: the EG18 inventory row, EA17, OS-10's exact EFS backup content and SCP, the `qualification()` check (W7-2), and the replica vault's destroy-before-receipt |
| **CS-F7** OD-EG1's in-flight migration is stale | Important | **Fixed** by J24 and the rewritten OD-EG1 (shared with CO-1, CO-11, CX-4). The critique's fix ("unwire before S") is **rejected** in favour of CO-11 (a): keeping the landed family wired avoids a redundancy gap from S to W6-6 and avoids unwiring work, and W6-9 deletes it once |
| **CS-F8** The principal check lands before anything can issue a principal | Important | **Fixed** by J18 and OD-EG11 (b): the principal set lands at W8-14, after the issuer and leaves exist (shared with CX-3). The critique's recommended (a), a development issuer in EG-W1, is offered as an option but **not recommended**: it pulls D10 into readiness against R1, and its benefit (one rewrite of `ensures`) does not exist |
| **CS-F9** Park trims past `trim_bound` | Minor | **Fixed**: two `Announce`s at park (§B.5, EG14), NC-PARK-ONE-ANNOUNCE |
| **CS-F10** The placer cannot perform the park-time extend | Minor | **Fixed**: the parking holder extends before `Release` (§B.5, W9-2) |
| **CS-F11** A reader cannot find the standby | Minor | **Fixed** by J4's `NotServing{stalled}` route through the router |
| **CS-F12** "A false suspicion is invisible" is false for an idle holder | Minor | **Fixed** in EG3, J2 and §B.3 |
| **CS-F13** EG9 uses `Λ` for the lead bound | Minor | **Fixed**: `assign(lead, t_c, req)` |
| **CS-F14** The 2/2/1 zone-outage text is wrong | Minor | **Fixed** in EG11, with FC-ZONE |
| **CS-F15** Citation drift | Minor | **Fixed**: re-pinned to LK `9e791f6ca9`, RT `a4dd57b732`, BJ `4372355693`, with `mod.rs:245-248` |

### I.2 Operability (`critique-operability.md`)

| Finding | Severity | Resolution |
| --- | --- | --- |
| **CO-1** OD-EG1's migration is stale | Blocking | **Fixed** by J24 (see CS-F7). The cost line now says "landed, linked and gated; deleted at W6-9" |
| **CO-2** OD-EG8 leaves paths unowned | Blocking | **Fixed** by OD-EG8 (whole rows) and §H.2's residual-owner partition (shared with CX-1) |
| **CO-3** A gray-failed holder is never displaced | Blocking | **Fixed** by J22 (the watchdog, one activity source, exit), LR1′, EG3, FC-GRAY, NC-GRAY and W5-9 |
| **CO-4** The standby has no placement rule, accounting or storm analysis | Important | **Fixed** by J2's standby rule and `standby` queue, `Overloaded` → `failover(d)`, OS-17's third subnet, the FO1 proof sketch, NC-STANDBY-SAMEZONE and NC-STANDBY-CONCENTRATE |
| **CO-5** Regional services contradict "a cell bounds failures" | Important | **Fixed in part, and stated in part.** Option (a): issuers are per cell (J20, OD-SC2). Wake's dependencies are stated in EG2 and §B.5. **Kept regional, with the reason:** routers (stateless, and a wrong route only delays), the binder (a region-unique name needs one authority; it is sharded, J9, J19), and AWS managed services (EA16) |
| **CO-6** Issuer work and KMS grow with awake databases | Important | **Fixed** by J20's intermediate (KMS is called per rotation), J3's bounded view cache, and the issuer tier in §B.6. The scope-set leaf alternative is **rejected**: its certificate grows with holdings, and it is reissued on every routing change, so it does not reduce work |
| **CO-7** The issuer is a stateful log writer | Important | **Fixed** by J19: the binder holds shards with the tenure laws, and the issuer is stateless again. The stated limit is in J19 |
| **CO-8** Two controllers on scale-in; deploys need a human | Important | **Fixed** by J21, OS-7 (`DescribeServices`), OS-5 (`task_revision`), NC-TWO-DECIDERS, FC-SCALE × deploy, W5-5 and W9-1 |
| **CO-9** Rebalancing churns segments | Important | **Fixed** by J21 (breach-only, hysteresis), EG12, NC-REBALANCE-PLACE and W7-4 |
| **CO-10** Cells and journals are created by hand; the deployed surface is in Bijection | Important | **Fixed**: OS-12, OS-13, OS-17 and OS-20 now carry their `external/control` content. Adding keepers moves no segment (J9). There is one journal per cell, scaled by its pool, so "add a journal" does not exist. Cell creation is OD-OPS1 (b) and W12-2, stated as a limit until then (EG23) |
| **CO-11** Keepers cannot be replaced between R and W6-6 | Important | **Fixed** by option (a): J24 |
| **CO-12** Archive leaves are kept forever | Important | **Fixed**: EG13's retention law for `End`ed incarnations (`retention_admits`). For live incarnations the growth is stated as one digest per record. Bounding the history proofs of a live incarnation by signed `Snapshot`s is claimed only if LK G10 admits a snapshot as a proof base. This design does not assume that it does |
| **CO-13** Router, issuer and placer fleets are sized by an operator | Important | **Fixed**: the router, issuer and binder tiers in §B.6 and OS-17. The placer's fixed count is justified by its rate-limited queues |
| **CO-14** The keeper launch hook can loop | Minor | **Fixed**: `CONTINUE` (OS-12) |
| **CO-15** OS-9 inherits Streams permissions | Minor | **Fixed**: OS-9 states `GetItem` only |
| **CO-16** Restore drills have no step | Minor | **Fixed**: W7-6 and OS-26 |
| **CO-17** Alarms have no stated action | Minor | **Fixed**: OS-15, OS-19 and EG23 |
| **CO-18** An asymmetric partition can ping-pong holders | Minor | **Fixed**: two-path evidence and the exclusion window (J2), FC-ROUTE "asymmetric partition" |
| **CO-19** Pins are stale | Minor | **Fixed**: re-pinned (header) |
| **CO-20** Worker scale-in "none (stateless)" | Minor | **Fixed**: §B.6, OS-16 and W4-4 |
| **CO-21** W5 lands the standby before an issuer exists | Minor | **Fixed**: J2's note, W5-4, and NC-J2-NOSTANDBY gating from W8-6 |

### I.3 Executability (`critique-executability.md`)

| Finding | Severity | Resolution |
| --- | --- | --- |
| **CX-1** The transfer is narrower than the lane's rows, and the W8 work list is dropped | Blocking | **Fixed**: OD-EG8 transfers whole rows; §H.2 partitions them with a residual owner and names the shared-file owners; the W8 work list is inherited; W1-2b registers the adapter Flight services early |
| **CX-2** The lane's unmerged branches were not censused | Blocking | **Fixed**: W1-0a, OD-EG8b, W1-0b. The census found 22 `multi-*` branches ahead of `main`, all last committed on 2026-12-02 |
| **CX-3** The principal conjunct lands before S, with no principal source until EG-W8 | Blocking | **Fixed** by J18 and OD-EG11 (b) (see CS-F8). W5-4 states its pre-leaf meaning |
| **CX-4** The Reconfigure family has landed | Important | **Fixed** by J24, §E's inventory, and the Rust absent names in §D.3 (applied at W6-9) |
| **CX-5** Requests go to finished lanes | Important | **Fixed**: OD-EG13 (relaunch), the † marks in §H.2, and `evidence/EG-W*` OWNERS rows |
| **CX-6** Readiness depends on LK R and on D10/D4 content | Important | **Fixed**: W1-11 depends on S only; R is W6-0; W1-8 holds only J16 (forced, J16's reason); W1-6 follows S under OD-EG12 (b) |
| **CX-7** "Five voters needs no kernel change" is false | Important | **Fixed**: OD-EG2's text, W7-1b, OS-13's `kernel.tf:43` and `cluster.tftest.hcl:518`, and 2/2/1 throughout |
| **CX-8** `directory/**` ownership contradicts itself; the E19 handoff runs through an unowned file | Important | **Fixed**: W1-2 names r-w9-retire-docs; W5-0a–W5-0c; `receiver_clock.rs` goes to eg-multi-agent |
| **CX-9** Code landings depend on owner steps | Important | **Fixed**: §G's "Live run of" column; no "Depends on" cell names an OS |
| **CX-10** Owner-step content contradicts landed code (versioning; issuer Streams rights) | Important | **Fixed**: OD-ST9 (b) keeps versioning and the landed disposal gates; OS-8 and OS-9 are restated |
| **CX-11** Several gates are not objective; LG-4 reads a Markdown copy | Important | **Fixed**: every changed step names a command and an expected result; LG-4 checks the registry generated from the Lean value |
| **CX-12** Stale pins and citations | Minor | **Fixed** (header) |
| **CX-13** The TLA link module is placed under `Kernel/Segment` | Minor | **Fixed**: `Virtual/{TlaLink,TlaControls}.lean`, owned by eg-seg |
| **CX-14** W1-6 omits `admin.rs` | Minor | **Fixed** in W1-6 |
| **CX-15** FO1's prerequisite and wording | Minor | **Fixed** in W5-8 and FO1's row |
| **CX-16** New verification areas are not registered | Minor | **Fixed**: §H.5 requests to w80-link and r-w1-log-link |

### I.4 What the critiques confirmed

- R8: `max(o, t_c + 1µs)` is RT TS2 (`verification/kernel/3-temporal.md:302-304`).
- The ballot-less fresh head (LK `Observe{b?}`, G5, X24).
- Chain seal against orphans (H1, `Witness`, VS7).
- Wiped keepers against `create_floor` (KK16′'s `voter` conjunct).
- Fencing of stale holders at the ledger (X26).
- R5, once J19 supplies an authorized binding read.
- Erasure of the log and archive, apart from the vault (now in EG18).
- No numeric target exists anywhere in the design (CO's summary).
