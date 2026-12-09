> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**
>
> **Later (2026-12-09), the writer's append path.** One writer now pipelines its Appends
> ([API-v1 §5.4](API-v1.md#54-pipelined-appends-normative-bijection-s6-rtdb-group-commit), SPEC §9.3 A4).
> Sends claim positions in call order. Each member's lane carries the batches in position order. Keepers still
> accept only at `accepted + 1` (K1), so no keeper and no quorum holds a gap. One head read per dispatch round
> replaces the per-append read. Outcomes complete in position order, and a failure fails every later append.
> The depth is `LogConfig::pipeline_depth`.

# Boundary 2: the log — a virtual log over sealed segments, a self-managing keeper pool, a backend per database (converged)

2026-12-02. This file converges three independent drafts of this boundary:
- **[M]** `drafts/2-log-segments-and-keeper-pool-minimal.md`;
- **[O]** `drafts/2-log-segments-and-keeper-pool-operator.md`;
- **[P]** `drafts/2-log-segments-and-keeper-pool-proof.md`.

Input: the converged guarantee list `00-guarantees.md` (cited **EGF:line**) and the owner's NOTE. Every disputed claim was re-checked through git at `origin/main` after `fetch`. Nothing was built, run or modified, and this is the only file written.

| Repo | Pin read | Abbreviations |
| --- | --- | --- |
| Logkeeper | `a87b945f4f` (NOTE unchanged since `3491db3b`) | **NOTE** `docs/design-issues-2026-12-02.md`; **RES** `docs/research/serverless-database-design-inspirations.md`; **RES-ORD**, **RES-OBJ** `docs/research/notes/{ordering_and_shared_logs,object_storage_logs_lsm}.md`; **LKR** `verification/kernel/README.md`; **LKD** `verification/kernel/DECISIONS.md`; **TJ** `verification/target-journal.md`; **DEP** `deploy/README.md` |
| RTDB | `442786861a` | **RTR** `verification/kernel/README.md`; **RTF** `…/5-fencing.md`; **RTK** `…/2-reclamation.md`; **UL** `…/UNIFIED-LEAN.md` |
| Bijection | `e842aeb8b0` | **BJR** `verification/kernel/design-3/README.md` |
| Local | — | **LKB** `~/code/lk-kernel-wave/briefs/<lane>.md` (ownership), **LKW** `~/code/lk-kernel-wave/reports/<lane>.md` (status); **RTB** `~/code/rtdb-kernel-wave/briefs/` |

Citation form: `DOC:line`. Code paths are Logkeeper paths unless prefixed `rtdb/`.

---

## 0. Result in brief, and the convergence record

### 0.1 Result

1. **A database's log is a virtual log: a chain of segments.** Each segment is an ordinary Logkeeper stream whose genesis fixes its ensemble, `Params`, backend and writer principal. A segment ends with at most one terminal link: `End` (unchanged, G8/U5) or the new `Extend{next: Genesis}`. Moving, restoring redundancy, rebalancing, upgrading, changing `n`, changing backend and crossing journals are one operation, **seal-and-extend**. No segment ever changes membership while live.
2. **The kernel change is mostly a deletion.** `Reconfigure`, `Join{Learn}`, `Discard`, `Life::Departed`, `named_ensembles`, the move sub-state and its barrier go (OD-EG1). What comes in, each forced by a named guarantee:
   - one link kind `Extend{next}`, carrying the successor's full genesis;
   - one genesis field `prev = {log, stream, base, epoch_floor, ensemble}`;
   - two keeper conjuncts: `epoch_floor` on `Promise`, and a keeper-wide `create_floor` on `Join`;
   - four pure functions: `extend_ok`, `named_segments`, `on_chain`, `orphaned`;
   - one machine over the existing `Seal`/`Observe`: `ChainSeal`/`ChainObserve`, and the `Holder`'s extend sub-state.
3. **Positions are virtual at the keepers.** A segment's records are numbered `base+1 ..= base+size`, so RTDB position `p` is the keeper's record `p` (J35, LKD:99) with no translation anywhere.
4. **Keeper state stops growing with history** (OD-EG3). Any member uploads committed slices to a regional archive. A keeper forgets leaves below its confirmed archive cut (keeping the per-segment Merkle frontier) and forgets whole ended, trimmed, archived segments. A monotone per-keeper `create_floor` makes a forgotten segment impossible to re-create (new finding [P] F1).
5. **The takeover path stays crypto-free.** A chain seal starts at a **witnessed** hint: a segment whose keepers hold any accepted entry is on the chain, because records reach a successor only after its `Extend` is chosen. The only walk that ever needs a signature check is one that starts below the forget horizon (§2.5).
6. **Custody stays; one pool manager per journal enrolls and drains; many journals per region** (NOTE:378). A database's journal is chosen by rendezvous over its region's journals, not by its cell, so a cross-cell move needs no log action.
7. **The object-storage loglet needs no new safety kernel** (OD-EG7). It is the keeper `step` with one voter, the segment's item in a conditional-write table, executed after the batch is durable in `w ≥ 2` zonal buckets. The quiet guard is "item version unchanged for `q` on the claimer's monotonic clock", so RT G14.2 stays a theorem on both backends. Journal-ensemble keepers attest object segments (G10).
8. **No new TLA+ specification.** The Lean `System` is already an interleaving semantics with loss, duplication, `lose` and `wipe` (`verification/lean/Logkeeper/Kernel/System.lean:200-212`). A `VSystem` composed from per-segment `System`s carries VS1–VS12 over interleavings. `StreamJournal.tla` is restated for `Extend` anyway, which gives a cross-check for free.
9. **Timing.** LK switch S happens on fixed ensembles with every move producer unwired. R deletes the `Reconfigure` family once, with the legacy path. D1 lands additively in its R1 slot. The landed kinds never become live, so there is no second switch or retirement (C7's concern met without a two-designs window).

### 0.2 Agreements adopted unchanged (all three drafts)

| Topic | Position | Ground |
| --- | --- | --- |
| Seal-and-extend replaces live reconfiguration; `End` keeps its meaning; `Extend` is a separate terminal kind | Adopted (OD-EG1) | NOTE:552-572; EGF:78 C4; RTF:42 (lossless successor only after `End`) |
| `Discard`, `Join{Learn}`, `Departed`, the barrier, KL15b, KL19, KK18 and obligations C1, C4, `Writer::reconfigure` are deleted, not proved | Adopted | EGF:77 C3; NOTE item 57 |
| `named_segments` replaces `named_ensembles`; BookKeeper's "fence the last two segments" is derived from the same loop | Adopted | LKR:78 X21; NOTE:563-564 |
| Writer-only record trim; D2.3 keeper-local trim not adopted | Adopted | LKR:129 G6; RTR:126 G6 |
| Archive uploads by any member, no trust in archive bytes, salvage becomes the ordinary successor path at `max(archive cut, max S_k)` | Adopted (OD-EG3) | LKR:134 G11; LKR:360 `verify_archive`, `page_matches` |
| Five voters, 2/2/1, a genesis default; zone outage cannot heal inside two zones | Adopted (OD-EG2) | LKD:16 U3, :17 U4; EGF:267 |
| Roster stays journal records (U17) plus a `Snapshot` record; `spare` merges into `place` | Adopted | LKD:30 |
| Fair queues by writer principal, `Busy` backstops; tests only | Adopted | LKR:82 X25, :85 X28 |
| `stamp` served by journal ensembles, for every backend | Adopted (EG20) | LKR:135 G12, :372-378 |
| Certificates hot-reload; allowlists read at runtime; scale-in only after drain | Adopted (OS-L1) | NOTE keeper fleet 7; `deploy/terraform/logkeeper-cluster/main.tf:124` |
| Object segments ack only after durable bytes plus a conditional commit; backend changes only at a boundary | Adopted (EG21) | NOTE D3.4 |
| R5 holds: no placement record carries an epoch | Adopted | BJR:43 XC1, :64-66 |

### 0.3 Disagreements decided

| # | Question | [M] | [O] | [P] | Decision and reason |
| --- | --- | --- | --- | --- | --- |
| D1 | Contents of `Genesis.prev` | `{stream, base}` | `{log, segment, through, link, epoch_floor, frontier}` | `{stream, epoch_floor}` | **`{log, stream, base, epoch_floor, ensemble}`.** `base` is forced: a walk may start at any witnessed hint (§2.5), and a hint is untrusted, so the position offset must come from the segment's own genesis, never from a hint or a translation layer. `ensemble` (the predecessor's members and zones) is forced by backward navigation: RTDB finds its newest `Announce` through the head record's `replay_from` (RTR:203, 236, 341 LA-18), which may lie in an earlier segment. `log` is needed so a keeper can name the log's archive objects and read its hint. A head digest is not forced: the predecessor's certified `Extend{next}` binds the successor in both directions ([M]). `frontier` and `link` are not needed under per-segment trees (D3). |
| D2 | Where positions become virtual | At keepers | At keepers | In the session (`base + local`) | **At keepers** ([M], [O]). [P]'s translation needs a trusted `base` at every walk start, which only the genesis can give. G1's "records are contiguous from 1" becomes "from `base+1`" (OD-EG1). |
| D3 | Signed history across segments | (not decided) | One RFC 6962 tree over the whole log; frontier in `Prev` | Per-segment trees chained by the certified `Extend` | **Per-segment trees over virtual positions, joined by the signed `Extend` link** ([P]). This is NOTE D1.3 verbatim: "segment boundaries as signed links". A single tree needs a frontier in the successor genesis, a hash value no keeper can check (LKR:52 X1), so a wrong frontier would silently corrupt every later root. Proofs across `j` boundaries walk `j` certified links: the cost depends on moves, not records. |
| D4 | `Extend` payload | `StreamId` | Full genesis | `StreamId` | **Full genesis** ([O]). A sealer that adopts an accepted `Extend` must reach the successor's members; only its genesis names them. The keeper checks the binding syntactically (`extend_ok`), so X1 holds. |
| D5 | Extend order and write pause | Freeze, Join+Promise, Extend | Freeze, Join, Promise, Extend, first Accept `Seal(b)` | Join+Promise overlap writes; freeze only for the `Extend` round | **Freeze; `Join` and `Promise` pipelined; `Extend`; first `Accept` carries `Seal(b)`** ([M], [O]). [P]'s overlap needs a base-free genesis, rejected in D1. Promise-before-`Extend` (H2) is kept for liveness: an `Extend` is never committed into an ensemble whose majority has not answered. The pause is measured, never targeted (R2). |
| D6 | Keeper `epoch_floor` conjunct on `Promise` | Not forced: the holder promises on the successor before `Extend` | Kept | Kept | **Kept.** [M]'s majority-intersection argument protects committed entries, but its own VS5 statement ("every grant on `next` has epoch ≥ e") is false without the conjunct: a member outside the holder's promise majority can still grant a lower ballot. EG10.4 states the property per keeper, and Bijection `handoff_fresh` (BJR:64, RT S6) then cites a local keeper invariant instead of a protocol-order premise. One conjunct; the epoch is already in the genesis. |
| D7 | Forgotten segment re-created by a delayed `Join` | Walk reads an archive `end` object before declaring a head | Keeper-wide `forgotten_through` watermark | Keeper-wide `create_floor`; `create` gains `Expired` | **`create_floor`** ([P], equal in substance to [O]). [M]'s confirm reads an unverified archive object on the takeover path, which is either unsound (EA3: no archive object is trusted) or puts A-keys into G2. The floor costs one monotone integer per keeper, not a tombstone per segment. |
| D8 | When a keeper may trust an archive upload | — | Byte-confirmed by the keeper itself (EA3′) | Shell verifies signatures | **Byte confirmation** ([O]). The keeper compares the archived content with its own committed bytes after its create-only `PUT` succeeds or after a read-back. No signature check enters the keeper (X1). |
| D9 | Walk start | Any hint checked by `chain_witness` (predecessor or archive) | `Announce.segment` passed by RTDB to `claim(…, from)`; obligation O-RT1 in `trim_bound` | `Announce.segment` read during install | **A witnessed hint** (§2.5). `Announce.segment` is circular for a waker: RTDB reaches its newest `Announce` only from the head record (RTR:203, 341), so it must already have sealed. The hint comes from the session's cache or a per-log hint object; it is witnessed by keeper-local evidence (an accepted entry). O-RT1 is unnecessary: RT G6 already says "a trim never passes the last covering announce" (RTR:126). No RTDB API changes. |
| D10 | Custody tenure | Delete (OD-L4) | Keep | Keep | **Keep. [M]'s OD-L4 is rejected.** A parked database has no holder, yet its head segment still needs a majority to be sealed at wake. Keepers drain (EG12.3) and die over long idle periods; without a custodian that extends idle streams, the head segment eventually loses its majority and the wake must take RT's declared-loss successor, a new `RtIncarnation` that expires every token and cursor (BJR:49 XC7). That breaks EG14 and EG15. [M]'s PL1 ("a fully trimmed segment can be left") misses that sealing needs the majority even with no records. |
| D11 | Journals per region | One (OD-L5) | Many; a cell binds a journal | Many; databases spread by rendezvous | **Many journals per region** (NOTE:378), **a database's journal chosen by rendezvous over the region's journals** ([P]). A cross-cell move then needs no journal change ([M]'s benefit). Cross-journal `Extend` stays possible, for draining or rebalancing a journal (OD-EG6(a)). |
| D12 | Drain | Retire, then extend away | New `Drain{keeper}` record, `Retire` last | Retire, then extend away | **`Retire` first, then the keeper raises its `create_floor` to the `Retire` position** ([M], [P]). `place` excludes it, `due` fires, and no new segment can include it. No new record kind is forced. |
| D13 | Who enrolls | The keeper's launch hook | A pool manager per journal | A regional pool manager | **One pool manager per journal**, holding that journal's writer principal ([O]). Keeper self-enrolment would need a shared enroller identity on every host, which EG17 forbids. Per journal, because a journal is a roster and an anchor. |
| D14 | Formats per segment | Drain and replace | `Params.wire` and a wire range in `Enroll` | `due = Upgrade` from a format class | **`Params.wire` fixed per segment, and a supported wire range in `Enroll`/`Rotate`** ([O]). [P]'s `due = Upgrade` needs the same data from the signed roster. |
| D15 | Object-loglet kernel | Keeper `step`, `n = 1`, under CAS; version-quiet guard | Own `obj_step`, no guard; journal witnesses | Own `step_obj`, no guard; journal attesters | **Keeper `step` with one voter (the item)** ([M]) **plus journal-ensemble attesters** ([O], [P]). The **version-quiet guard** ([M]) needs only the claimer's monotonic clock, so [O]/[P]'s "no guard, G14.2 only eventually" is unnecessary. Bytes go to `k` zonal buckets and commit after `w ≥ 2` acknowledgements ([O]). |
| D16 | TLA+ for seal-and-extend | No new spec | New `SealExtend.tla` | No new spec | **No new spec** ([M], [P]). Method step 5 admits TLA+ only where Lean and Verus do not cover the property. `System.Next` interleaves `deliver`, `drop`, `dup`, `lose`, `wipe` and `issue` (`Kernel/System.lean:200-212`), so `VSystem` covers interleavings of two segment rounds. |
| D17 | When the `Reconfigure` family goes | S on fixed ensembles; R deletes | Additive before S; D1 before S | Delete from the new kernel before S | **S on fixed ensembles, with every move producer unwired; R deletes** ([M]). The kernel's `LinkKind` (`history/src/kernel/types.rs:67`) is a different type from the legacy one (`history/src/chain.rs:33`), so the strangler rule (LKR:994) would allow [P]'s early deletion, but that reopens five DONE lanes before S and delays RD6. [O] puts D1 before S, against R1's order. With no production stream (NOTE:10), no move between S and D1 costs nothing. |
| D18 | Trim of ended segments | (implicit) | Writer trims through `base+size` after the terminal | Writer seals each old segment, then trims it | **[P].** G6 per segment is unchanged: the floor moves only under that segment's sealed Writer ballot. Trimming old segments is background work off the commit path. |
| D19 | EA1 (A-loss per segment) | Until trimmed **or** archived | Until trimmed **and** archived | Until trimmed **and** archived | **Until a confirmed archive covers the position.** Neither trimming condition is a durability premise: a trimmed segment still holds links and leaves that G10 and the walk need, and an archived position needs no keeper. Full trim stays a **forgetting** precondition for a different reason: it keeps every RTDB walk away from forgotten segments (§2.5). |
| D20 | Stamp verifier | Any verified ensemble | Any verified journal ensemble (TM4) | The journal's tail ensemble only | **Any verified ensemble of any journal in the region's anchor set.** G12 already says "a verified ensemble" (LKR:135), and A-keys(f) holds forever (LKR:107). Tail-only would let pool scaling invalidate correct stamps. |
| D21 | Safe scale-in predicate | Segments forgotten, archived-terminal or below floor | No live unarchived or untrimmed segment | Every segment `Absent`, `Gone`, or ended and trimmed | **No hosted segment is non-terminal** ([P]; see D10 for why "below floor" is not enough). |
| D22 | Object-loglet batching across databases | Per node | Per node (owner decision) | Per node | **Owner decision OD-LOG2**, because it changes EG17.4's per-database prefix rule for log bytes. |

Corrections to the converged list, recorded here and owned by this boundary:
- **EG10.4** binds `prev = {log, stream, base, epoch_floor, ensemble}`; no size or head digest (D1).
- **EG10.5** reads "a chain seal starts at a witnessed segment named by a hint; its cost depends only on extends after that segment" (D9). The `Announce` segment field of EGF §4.5 is withdrawn.
- **EG10.6** reads "per-segment Merkle trees over virtual positions, joined by signed `Extend` links" (D3).
- **EG12.2 overclaims** ([M]). An extend restores redundancy for positions after the boundary. Positions below it regain independence from keepers only through archive coverage. So OD-EG1 makes OD-EG3 necessary.
- **EG21 interface**: RT G14.2's Multi bound is a theorem on both backends (D15), not "eventually" on object segments.
- **EGF §4.1 `SealExtend.tla`** is dropped (D16). **RD5** is refined (D17): decide before S; land after R.
- **EA1** is restated (D19).

---

## 1. Guarantees delivered, assumptions, interfaces

### 1.1 Guarantees

| EG | This boundary delivers | Evidence (§3) |
| --- | --- | --- |
| **EG10** One fenced history across segments | All of it | VS0–VS12, VR1 |
| **EG11** Ack = quorum across domains, every backend; five voters | All of it; the object backend acks after `w` zones plus the conditional commit | OD-EG2; LO1–LO2 |
| **EG12** Keepers manage themselves; roster churn never changes a live segment | All of it | PL1, VS10; simulation |
| **EG13** Bounded majority loss; keeper state bounded | The Logkeeper half. RTDB keeps `ofArchive` and the erasure inventory row | AR1–AR5, KK22, KK23, VS9 |
| **EG14** (log half) | A parked log's keeper state is its head segment's `σ`, frontier and links; ended segments are forgotten | AR2, VS9 |
| **EG15** (log half) | The virtual log id `V` (= `StreamId(s₀)`) never changes across extends, backends or journals | VS1, VS7 |
| **EG16** (type and preservation only) | `Genesis.writer`, `Genesis.readers`; every `Extend` preserves them. The `authorized` conjunct is EG-W8's | VS11; KK-A |
| **EG19** (keeper part) | Per-principal keeper limits and fair order | tests only |
| **EG20** Signed time | Journal ensembles serve `stamp` for every database | TM4 |
| **EG21** One contract per backend | Keeper and object segments run one `step`; both refine `Contract.Spec` | LO1, VR1 |
| **EG3.3** (`T_seal`) | One chain seal from a witnessed start; cost depends only on extends since that start | LV10 |
| **EG22** | No new clock law. Both guards use local elapsed time only | LO4, TQ* |

Restated per R2: failover's `T_seal` and wake's walk do not depend on data size or history length; a move's write pause does not depend on data size; keeper state per stream does not depend on history length; the simulation covers every class of §5 and no seed fails.

### 1.2 Assumptions

The settled LK assumptions apply unchanged (LKR:99-111). From EGF §2: EA3 A-archive, EA4 A-writers per stream, EA6 A-create-only. Restated or new:

| Id | Statement | Why |
| --- | --- | --- |
| **EA1′ A-seg** | A segment's ensemble, `Params` (with `wire`), backend, writer principal and readers are fixed at its genesis. A-loss(f) applies to each segment for every position, link and leaf **not covered by a confirmed archive** of that segment (D19). | Replaces EGF:99 |
| **EA3′ A-archive-durable** | An archive object whose create-only `PUT` succeeded, or which reads back byte-identical, stays readable (A-obj durability). Readers still trust it for nothing (EA3). | The premise of keeper forgetting; keeps signatures out of the keeper (X1) |
| **EA5′ A-loglet-obj** | Only if OD-EG7. The sequencing table is linearizable per key and atomic per `TransactWriteItems`; a batch object is durable once `w ≥ 2` distinct zonal buckets acknowledged it. Only the loglet role writes either. | Replaces EGF:103 with the exact primitive §2.11 uses |
| **EA8 A-attest** | Only if OD-EG7. At most `f` of an object segment's attesters (journal-ensemble keepers) are compromised, forever (A-keys(f) applied to attesters). | G10 on object segments |

**Premise split (LKR:113 rule extended).** VS1–VS5 and VS7–VS12 use only A-crash, A-store, A-identity, A-loss per segment (EA1′), A-domain and A-writers (EA4), plus A-mono for the guard's safety part. No key, hash or clock. The one exception is a walk whose every hint names a forgotten segment: it reads a terminal from the archive as a `VerifiedTerminal` (AR5), which adds A-keys(f), A-crypto, A-anchor and EA3′. §2.5 shows an RTDB takeover or wake never needs it when the hint object is current. The import fence enforces the split: `Logkeeper/Virtual/**` imports nothing under `Attest/`; AR5 lives in `Attest/Archive.lean`.

### 1.3 Interfaces to the settled kernels

| Settled item | What this boundary needs from it, or does to it |
| --- | --- |
| LK G1–G9, KL1–KL25 (LKR:124-132) | Hold per segment. Changes: positions from `base+1` (G1); `Reconfigure`, `Learn`, `Discard`, `Departed` leave (G4's joiner clause, G7's learner and `Departed` clauses, G8's "`Reconfigure` after `End`" become `Seal` only); `Extend` joins `End` as terminal. G8 and U5 keep their meaning (EGF:78). |
| LK G6 (LKR:129) | Per segment, unchanged: Writer-only floor. "Links and leaves are kept" becomes "kept until a confirmed archive covers them" (OD-EG3). |
| LK G7 (LKR:130) | "Never reused" gains "and never re-created after it is forgotten"; `create` gains the definite refusal `Expired` (OD-EG3). |
| LK G10, G11 (LKR:133-134) | G10 per segment plus `chain_link_ok` at each boundary (VS6). "Every `Reconfigure` is bound to `roster(roster_at)`" becomes "every genesis is". "Proofs stay valid across trim and `End`" becomes "valid against keepers or the archive". G11 takes `max(archive cut, max S_k)` (AR4). |
| LK G12 (LKR:135) | Unchanged law; served by journal ensembles; TM4 fixes the verifier's quantifier. |
| LK G13, G14, U14, joint U3 guard (LKD:27, 65-76) | Unchanged. G14 restores `n` "by `Extend`". Custody commits only `Seal` and `Extend` (KK8 restated). |
| LK U17, U18 (LKD:30-31) | U17 stands, with a `Snapshot` record and a wire range in `Enroll`/`Rotate`. U18's "unreferenced" means named by no unforgotten segment on this keeper. |
| LK K7 `Streams.project_run` (LKD:89) | The base of `VSystem`. |
| LK `Contract.Spec`, CAP1 (LKR:363-370; UL:30) | Unchanged. RTDB sees one stream per virtual log; `create` gains `Expired`; `View.ended` means "the tail segment holds `End`". |
| RT `FencedLog`/`TerminalLog` (RTF:256-269), PO1–PO5 | Unchanged API. `claim(e)` is a chain seal; `claim_guarded` applies the guard on every segment the chain seal promises; `end` ends the tail. PO1 follows from VS2, PO5 from VS3. |
| RT `Announce` (RTR:207), `replay_from` (RTR:203), G6 `trim_bound` (RTR:126) | Unchanged. No segment field, no new `trim_bound` conjunct (D9). |
| RT A-LA1, Bijection J35 (BJR:43) | Unchanged: positions are virtual at keepers (D2). |
| RT G9 `ofArchive`/`ofSurvivor` (RTR:129) | Fed by `recover(log)` (AR4). |
| RT U3/UL6 3/5 split (UL:34) | Dropped by OD-EG2 (request to r-w10-system). |
| Bijection B38, `handoff_fresh/fences/exact` (BJR:64-66, 102), K10 | `handoff_fences` is VS2; `handoff_fresh` is VS5; `handoff_exact`'s committed head is the virtual head, the same number (VS1). K10 records cuts only (BJR:34). **They hold with every placement record a hint** (R5). |

---

## 2. The design

### 2.1 Values (`history/src/kernel/types.rs`; Lean `Kernel/Entry.lean`)

Changes against the landed types (`types.rs:17-79`). **+** added, **−** deleted at R.

```text
Params   = { n, quiet_ms, quota_bytes, max_record_bytes, max_batch_bytes,
             + wire: u16 }                       // protocol and format version, fixed per segment (D14)
+ Backend = Keepers | Object { k: u8, w: u8 }    // fixed per segment; Object only under OD-EG7; 2 ≤ w ≤ k
+ Prev    = { log: StreamId,                     // V = StreamId of s₀
              stream: StreamId,                  // the predecessor segment
              base: Lsn,                         // virtual end of the predecessor = this segment's base
              epoch_floor: u64,                  // epoch of the predecessor's Extend link
              ensemble: Ensemble }               // predecessor's members with zones (backward navigation)
Genesis  = { journal, creator, nonce, roster_at, params, members,     // as today (types.rs:48-55)
             + writer: IdentityId, + readers: Vec<IdentityId>,       // OD-EG4 (EG-W8 owns the check)
             + backend: Backend,
             + prev: Option<Prev> }                                  // None for s₀
Link     = { epoch, at, kind }                   // at is virtual; link indices are per segment
LinkKind = Seal { proposal, tenure } | + Extend { next: Box<Genesis> } | End
         | − Reconfigure { slot, member, zone, roster_at }
```

Derived, one pure definition each: `base(g) = g.prev.map_or(0, |p| p.base)`; `log_id(g, self) = g.prev.map_or(self, |p| p.log)`; `epoch_floor(g) = g.prev.map_or(0, |p| p.epoch_floor)`; `voters(g) = match g.backend { Keepers => g.members, Object{..} => [ITEM] }` (X4's name kept; `gov` collapses to it). `StreamId = H(genesis)[..16]` is unchanged (G7). For an object segment, `members` names its attesters (§2.11).

### 2.2 Shared pure functions (`history/src/kernel/authority.rs`; Verus `kernel_authority`; Lean `Kernel/Entry.lean`)

- **`valid_next(prefix, link, self_id)`** holds iff:
  1. a `Seal` raises the epoch (a segment starts with no epoch);
  2. `Extend` and `End` keep the epoch;
  3. `Extend` and `End` have `at = base(g) + |records(prefix)|`, and the prefix holds no terminal;
  4. after a terminal, only a `Seal` at the same `at`;
  5. `Extend{next}` also requires `extend_ok(g, self_id, link, next)`.

  The one-slot, distinct-member and link-level `domain_ok` clauses go with `Reconfigure` (LKR:55 X4).
- **`extend_ok(g, self, link, next)`**: `next.prev = Some{log: log_id(g, self), stream: self, base: link.at, epoch_floor: link.epoch, ensemble: g.members}` ∧ `next.writer = g.writer` ∧ `next.readers = g.readers` ∧ `genesis_ok(next)`. `next.journal` may differ (OD-EG6(a)); the roster binding of `next.members` to `roster(next.journal, next.roster_at)` stays a verifier rule (X3).
- **`genesis_ok(g)`**: `params_ok` (`n` odd ≥ 3 for attesters or voters) ∧ `domain_ok(zones(g.members), f)` (U4 moves from the link to the genesis) ∧ backend agrees with `voters`.
- **`named_segments(known, replies) -> Vec<(Genesis, committed: bool)>`**: the `next` of every `Extend` in any reply's links after `known`, accepted ones included; `committed` iff it lies in some reply's `log[..cut]`. One function for `ChainSeal` and `ChainObserve` (X21's rule, lifted).
- **`on_chain(g, replies) -> bool`**: `g.prev = None`, or some reply shows an accepted entry. Sound under EA4 because no `Accept` reaches a successor before its `Extend` is chosen (H1, VS4) and `ChainSeal` commits an adopted `Extend` before any `Accept` on its successor.
- **`orphaned(pred_links, s) -> bool`**, over the predecessor's committed links as reported by its keepers: the committed terminal names another genesis, or a `Seal` with `epoch > s.prev.epoch_floor` is committed with no `Extend{s}` before it (an `Extend{s}` can only carry epoch `s.prev.epoch_floor`, `extend_ok`).
- **`chain_link_ok(pred: VerifiedChain, next: &Genesis)`** (verifier only, `history_rules`): `pred` ends with a certified `Extend{next}` and `extend_ok` holds; `next.members` bind to `roster(next.journal, next.roster_at)` under the region anchor set.

### 2.3 Keeper step (`src/stream/keeper/kernel.rs`; Verus `kernel_keeper`; Lean `Kernel/Keeper.lean`)

```text
Life     = Absent | Live σ | Gone                                     − Departed (kernel.rs:61-70)
Ctx      = { identity, class, keeper, key, idle_ms, below_reserve, + create_floor: Lsn }   (kernel.rs:31-38)
KRequest = Join{genesis} − role | Promise{b, guard} | Accept{b, start, entries, cut, floor}
         | Fetch{b, from, max} | Trim{b, through} | Observe{b?, after_link}    − Discard{b} (kernel.rs:112)
KReply   = … + Expired   − Departed
```

- **`Join{genesis}`** (class `Writer` with `ctx.identity = genesis.writer`, or `Repairer`). Cases in order:
  1. `Gone` → `Gone`;
  2. `Live` with `End` in `log[..cut]` → `Ended{size}`;
  3. `Live` → `Joined`;
  4. `Absent` with `genesis.roster_at < ctx.create_floor` → `Expired`, `σ` unchanged;
  5. `Absent` with `(ctx.keeper, ctx.key) ∈ voters(genesis)` and `genesis_ok` → `Live{genesis, promised: none, log: [], cut: 0, floor: base+1}`;
  6. otherwise `NotMember`.
- **`Promise b`** gains `FloorAdmits g b := b.epoch ≥ epoch_floor(g)`, else `Fenced{promised}` (or `Unauthorized` if nothing is promised). The refusal order Gone > Unauthorized > Fenced > Active and the joint U3 guard (LKD:65-76, `kernel.rs:367-378`) are unchanged.
- **`Accept`**: every link satisfies `valid_next(·, ·, ctx.stream)`; no record after a terminal; `tenure_admits` (`kernel.rs:382`) takes `extend` instead of `reconfigure`: under Custody, every entry after the ballot's own `Seal` is an `Extend` (KK8 restated).
- **`Trim`**: unchanged (Writer-only, G6), including after a terminal.
- **`Fetch`, `Observe`**: unchanged; `Observe` replies already carry accepted links (X21), so they carry `Extend`.
- **`Discard`**, `discard_admits` (`kernel.rs:389`), `JoinRole` (`kernel.rs:24`) and `DepartedChain` are deleted.

Three keeper actions outside `step`. Each is a durable WAL entry; none is `lose` (modelling them as `lose` would make A-loss count every forgotten member):
- **`forget_leaves(s, c)`** requires `c ≤ floor(s)` and `c ≤ archived(s)` (confirmed, EA3′). Effect: leaves below `c` are replaced by the segment tree's frontier at `c`. Kernel steps never read leaves (X20), so G1–G9 are untouched.
- **`forget_segment(s)`** requires `s.genesis.roster_at < create_floor` and either
  - (a) ended: a terminal is in `log[..cut]`; `floor(s) > base + size` (a Writer trimmed every record, D18); a confirmed archive holds `s`'s links, leaves and terminal; and, for `Extend{n}`, `n` is on the chain (`on_chain`, observed); or
  - (b) orphan: `orphaned` holds on the predecessor's committed links.

  Effect: `Life s := Absent`.
- **`raise_create_floor(x)`**: `create_floor := max(create_floor, x)`. Always safe: it only refuses later creates.

Policy (shell, liveness only): a keeper raises `create_floor` to the journal head it has seen minus a configured lag, and to the position of its own `Retire` record (D12). A holder that gets `Expired` re-reads the roster and mints a fresh genesis. A member that missed the create of a live segment with an older `roster_at` refuses it after a raise; that segment runs on `n − 1` there until it extends ([O]'s noted cost).

### 2.4 Holder `StartExtend` (`src/stream/proposer/holder.rs`; Verus `kernel_holder`; Lean `Kernel/Holder.lean`)

Replaces `StartMove`, the move sub-state and the barrier (LKR:313; `Kernel/Holder.lean`). A Writer tenure accepts `Submit`, `ProposeLink(End)` and `StartExtend(next)`; a Custody tenure accepts only `StartExtend`.

```text
Extending = Idle | Joining { next, joined, promised } | Proposed { next, at } | Switching { next }
```

1. **Freeze.** Stop issuing to `cur`; queue `Submit`s. `z = base + |issued records|`. `next.prev` must equal `{log, cur, z, b.epoch, cur.members}`; `next.writer/readers` are copied.
2. **Create and promise.** Send `Join{next}` and `Promise{b, guard: None}` pipelined to `voters(next)`. On a majority of `Promised` go to 3. On a majority of `Expired`/`NotMember`, or no majority, abort: unfreeze in `cur`; the shell re-places.
3. **Propose.** Send `Extend{next}` at `at = z` in `cur`. `Fenced` → report `Fenced`; `next` is an orphan.
4. **Switch.** Once `Extend` is chosen, the first `Accept` on `next` carries `Seal(b)` at `base(next)` and then the queued records. `cur` is terminal.
5. **Hint.** Once that first `Accept` is chosen (`next` is witnessed), the shell overwrites the log's hint object (§2.7). Policy; failure only delays forgetting.

Laws (Verus `ensures`, Lean clauses of `CanIssue`): **H1** no record to `next` before `Extend{next}` is chosen under the same ballot; **H2** `Extend` only after a majority of `voters(next)` promised `b`; **H3** after issuing `Extend`, only `Seal` to `cur`; **H4** `next.prev` binds `(cur, z, b.epoch, cur.members)`. Records issued before `Extend` complete in `cur` (chosen sets are prefix-closed). The pause is steps 2–3: measured, never targeted.

### 2.5 Chain seal, chain observe, hints (`src/stream/proposer/chain.rs`, new; Verus `kernel_chain`; Lean `Virtual/Seal.lean`)

`ChainSeal(b, guard, start)` composes the existing single-segment `Seal` machine (`proposer/seal.rs`), unchanged inside:
1. **Witness.** `Observe` a majority of `start`. Require `on_chain`. Otherwise try the next hint source; a majority answering `Expired`/`NotFound` means the hint is below the forget horizon.
2. **Hop.** If `named_segments` shows a **committed** `Extend{n}` in the current segment, move to `n` without sealing (VS3: only `Seal` commits there).
3. **Seal.** Otherwise run `Seal(b, guard)` on it. If the adopted log ends with an accepted `Extend{n}`, commit it with the adoption, append `Seal(b)` after it, and go to 2 with `n`. Otherwise this is the tail: return `Sealed{tail, base, head = base + |records|, floor, ended}`.
4. **Report.** `Fenced`, `Active`, `Unauthorized` or `Unavailable` from any segment, before any `Accept` to a later segment.

- This seals every segment from the first one whose terminal is not known committed, which is [P]'s F3 rule and BookKeeper's "last two segments" derived.
- The guard is applied on every segment the chain seal promises. An ended segment is idle, so the guard decides only where records can still commit. An accepted, uncommitted `Extend` is activity, so an extending writer is never fenced by a guarded claim (RTF:461 L2 kept).
- Termination: LV1's measure `μS` gains the component "segments named after the current one" (VS12).
- **`ChainObserve(mode, start)`** runs the same walk read-only. `Acknowledged` follows committed `Extend`s; `Linearizable` also probes every segment an accepted `Extend` names (X21 lifted).
- **Backward navigation.** RTDB's replay starts at the newest `Announce`, found through the head record's `replay_from` (RTR:203). The session maps a position below `base(tail)` to a segment by following `genesis.prev.ensemble` backwards. Every segment it meets holds positions above the trim floor (RT G6, RTR:126), so none is forgotten (forgetting needs a full trim, §2.3).

**Hints** (EA2-style: absent, stale or wrong costs only time). Sources in order: the session's cache (the RTDB adapter passes what it last saw into `open`); the log's hint object `archive/<journal>/<h(V)>/hint`, holding the genesis of the newest witnessed segment (§2.7); then `V` itself.

**Why the takeover and wake paths stay crypto-free.** A keeper forgets an ended segment `s_k` only when (§2.3, §2.7 policy) its successor is witnessed and the hint object already names `s_{k+1}` or later. The hint object is written only after witness. So every hint source names either a non-forgotten witnessed segment, from which the walk proceeds forward with keeper replies only, or a segment older than the forget horizon, which the walker skips in favour of the next source. Only when every source is older (the hint object lost a write, an A-obj violation) does the walk read the archive's verified terminal chain (AR5), the crypto premise of §1.2.

**Cost.** One witness round, one hop per committed `Extend` after the start, at most two seals ([M]). It depends on extends since the start, never on data size or history length (EG3.3, EG14.3). A park writes an `Announce` at the head (EG14.1), so a wake walks at most the extends since the park.

### 2.6 Trim across segments

RT's `trim(through)` (bounded by `trim_bound`, RTR:126) maps per segment: for each unforgotten segment wholly at or below `through`, `Trim(base + size)`; for the segment holding `through`, a local `Trim`. An older segment where the tenure holds no promise is first sealed (`Seal` is allowed after a terminal; guard `None`). One promise round per old segment per tenure, in the background. G6 is unchanged per segment.

### 2.7 Archive, forgetting, recovery (EG13; D2.2–D2.4)

**Objects** (bucket of OS-L4, prefix `archive/<journal>/<h(V)>/`):
- `<seg>/leaves/<from>-<to>`: the segment's leaves and links over `(from, to]` plus a `Committed` certificate (`f + 1` shares). Kept: it is the signed history (G10).
- `<seg>/records/<from>-<to>`: the records above the floor at upload time, RT-sealed frames only (RTR:343 LA-20). Deleted by the archive collector once wholly below the log's floor.
- `hint`: the newest witnessed segment's genesis and base. The only mutable object; a hint.

Both data objects are create-only (`If-None-Match: *`, EA6) with deterministic names; duplicate uploads are harmless. On `412`, the uploader reads back and compares the content section (leaves, links, records). The certificate section is any valid certificate.

**Upload policy** (`src/stream/archive/plan.rs`, pure; Verus `stream_archive`): any member holding a committed, certified slice above its confirmed archived cut may upload (`may_upload`). The member ranked first by rendezvous over the slice uploads; the others upload if the object has not appeared after a configured delay (RES:52, the Cloudflare follower rule). A committed terminal makes the predecessor's unarchived tail urgent: that upload is what restores the old tail's independence after a move (EG12.2 corrected).

**Keeper state is then bounded by configuration** (EG13.4): per live segment, `σ`, the frontier, links, leaves between the archived cut and the head (bounded by upload lag) and records above the floor (bounded by `quota_bytes` and RTDB flush, EG5). Ended segments leave nothing. An archive outage lets leaves accumulate, which the disk reserve backstops (LKR:85 X28): it costs disk, never write availability. The archive is never on the commit path.

**Recovery** (EG13.5). After majority loss of a segment, `recover(log) = max(newest verified archive cut, max S_k)` (AR4) is the single evidence source for RT `ofArchive`/`ofSurvivor` (RTR:129). The `survivors`/`salvage_*` flow and the `keeper forget` CLI (TJ:1150-1198) are merged into it.

**Erasure** (R4, EG18). Keepers, archive slices and object-loglet batches hold only RT-sealed frames, so RT key generations crypto-shred every copy (RTR:132 G12). Rows added to RT's G12 inventory (r-w7-erase): archive `records` objects (through an `archive_edges` supplier satisfying ER-1, EGF:394), archive `leaves` (digests of ciphertext), unforgotten ended segments, keeper WALs and object-loglet batch objects. LK U18 destroys history signing keys once no unforgotten segment on the keeper names them; proofs survive because verification needs only public keys and the archive keeps certificates.

### 2.8 Five voters and placement (EG11)

- **Default `Params.n = 5`, laid out 2/2/1**, in the RTDB genesis builder (w9-rtdb-adapter). Existing streams reach it at their next extend. No kernel change.
- **Zone outage.** Under U4 no domain-valid five-member ensemble exists in two zones. The segment runs on four of five, writes continue, and extends wait until the zone returns. A four-zone region may use 2/1/1/1, which heals (OS-L1).
- **`place(roster, key, params, exclude) -> Option<Ensemble>`** (`src/stream/placement.rs`, replaces `spare`): rendezvous per zone on `H(key ‖ zone)` and `H(key ‖ keeper)` over enrolled, non-retired keepers whose wire range covers `params.wire`; checked with `domain_ok`. Deterministic.
- **`due(status) -> Option<Due>`** keeps `Silent`, `NotFound`, `Retired`, `Rekeyed` (LKR:324-332) and gains `Upgrade{wire}`, `Rebalance`, `Grow{n}` and `Backend`. Every cause leads to `StartExtend(place(…))`: the writer for its own streams, the custodian for idle ones behind the guard (G14).
- **`drained(hosted) -> bool`**: every hosted segment is `Absent` or `Gone`, or `forget_segment` is admissible for it (D21).

### 2.9 The self-managing pool (EG12; items 15–17, 32, 35, 38–40; keeper fleet 1–8)

- **Journals.** A region has a configured set of journals, each a roster plus an anchor, with its own pool (ASGs) and pool manager. A database's journal is chosen by rendezvous on `H(V ‖ journal)` over the region's set. The region's anchor set is configuration (A-anchor; OS-L1).
- **Roster records** (U17; `history/src/attest/roster.rs:41-46`): `Enroll` and `Rotate` gain the supported wire range; new `Snapshot{entries, history_keys}` lets the journal (itself a virtual log, `n = 5`) be trimmed and forgotten while verifiers fold from the newest certified snapshot (HV2′). `history_keys` (`roster.rs:194`) grows with keepers ever enrolled: fleet churn, not data, kept because it makes a retired key unusable.
- **Pool manager** (new shell `src/pool/**`; one per journal; holds the journal's writer principal, OD-LOG1). Stateless; duplicates only fence each other through the journal epoch and the guard. Its decisions are one pure, tested function `pool::plan(roster, inventory, events) -> Vec<Action>`.
  1. **Join.** A launch lifecycle event reaches the manager. The new keeper has generated its identity and keys on its NVMe (DEP:138). The manager runs the possession check, appends `Enroll`, registers the keeper's address under its UUID in service discovery, and completes the lifecycle action. No staged route rollout and no slot cap (DEP:147-161).
  2. **Leave.** The manager picks keepers by policy, appends `Retire`; the keeper raises its `create_floor` past that position; writers and custodians see `Retired` in `due` and extend away; once `drained` holds, the manager clears scale-in protection and completes termination. Every keeper carries scale-in protection, so the ASG can terminate only drained keepers. EG12.1 holds: no live segment's ensemble changes.
  3. **Loss.** A dead keeper's streams get `due = Silent/NotFound` and extend; its old tails are covered by survivors plus the archive; the manager appends `Retire`; the replacement is a new identity (A-identity). No step rebuilds a disk (D2.4).
  4. **Rebalance.** Policy issuing custodian extends for idle segments far from `place(current roster)`; hot segments move at their writer's next extend. No keeper rebalance primitive (U15).
  5. **Upgrade.** New keepers enrol with a wider wire range; old ones retire and drain; segments extend with `Params.wire` raised. Same-format binaries restart in place (A-crash, `touched` reset by A-mono). No new cluster (DEP:173-177).
  6. **Certificates and keys.** The transport shell hot-reloads TLS leaves, keeping the UUID. History and attestation keys rotate by `Rotate`; new segments bind the new key through `roster_at`; old segments verify under the old key (A-keys(f) forever). No keeper restarts (items 35, 40).

### 2.10 Fair share and backpressure on shared keepers (EG19 keeper part)

Tenant = `genesis.writer`. Per-principal live-stream and byte limits are checked by the shell before `step` and answer `Busy` with `σ` unchanged (KK15), classified `Unavailable` (X25); RTDB's admission gives the typed `Overloaded` (EG19). `plan_round` takes requests in the order of a pure deficit-round-robin scheduler over principals; record-free requests never queue behind records (X28). Order decides nothing (KK14), so this is tests only. Per-stream quota stays `Full`, decided by the holder (X25).

### 2.11 The object-storage loglet (EG21; D3; OD-EG7)

A segment with `backend = Object{k, w}`.
- **Kernel: the keeper `step`, unchanged, with one voter** (`voters = [ITEM]`), generic in its payload (X20), here `Ref = {object, offset, len, first, last}`. With one voter, an accepted entry is chosen. `Promise`, `Accept`, `Trim`, `Fetch`, `Observe` and `valid_next` (so `Extend` across backends) are the same code. LO1 is CAP1 instantiated.
- **Representation** (shell, under refinement law LO-R): one row item per segment (`promised`, `cut`, `floor`, the link tail, `version`) and one index item per committed batch, written atomically by one `TransactWriteItems` conditioned on the row's `version`.
- **Append.** Write the batch object create-only to `k` zonal S3 Express buckets in parallel. After `w` distinct-zone successes, run `obj_step(Accept)` as the conditioned transaction. Reply only after the transaction succeeds (LO2). Objects no index item names are garbage, removed only below the floor or by age (LO3).
- **Quiet guard without a cross-host clock** ([M]). A guarded claimer reads the row at `version = v`, waits `q` on its own monotonic clock, then conditions its `Promise` on `version = v`. Success means no step changed the segment for at least `q` of the claimer's time. Activity is any successful conditional write. This is TQ1's meaning with one acceptor (LO4), so RT L4 damping and G14.2's bound hold on this backend under A-mono and A-sync.
- **Signed history** ([O] OD-LOG6, [P] F5). `members` names `2f+1` journal-ensemble keepers as attesters. An attester reads the row and index consistently, reads the objects, recomputes leaves and signs `Committed` through the ordinary `attest`, lazily. Acks never wait for certification. G10 holds under EA8.
- **Backend change** is an `Extend` whose `next.backend` differs. A park may extend onto the object tier; a wake may extend back.
- **Batching across databases** is OD-LOG2.

### 2.12 The signed clock (R6, EG20)

`stamp(challenge)` is a keeper request touching no stream (LKR:372-378). Verification pins it to journals: the verifier (`history/src/stamp.rs`) accepts `f + 1` distinct members of **any verified ensemble of any journal in the region's anchor set** (TM4). A fresh challenge per use and A-keys(f) forever (LKR:107) make retired members and old journal ensembles harmless, so pool scaling, journal extends and key rotation never invalidate a correct stamp. Object-backed and parked databases use the same service. An act that finds no verified journal ensemble refuses (EG20.3). A region serving timed originals therefore always keeps at least one journal ensemble: the irreducible keeper floor, whatever OD-EG7 decides.

### 2.13 Kernel, shell, test, owner step

| Class | Items |
| --- | --- |
| **Kernel** (Lean, Verus, link) | `valid_next`, `extend_ok`, `genesis_ok`, `named_segments`, `on_chain`, `orphaned`, keeper `step` conjuncts, `forget_*_admits`, `raise_create_floor`; `Holder` extend sub-state; `ChainSeal`/`ChainObserve`; `recover`'s `max`; LO2/LO3 predicates |
| **Verus-only scalar** | `place` ensures `genesis_ok`, deterministic; `drained`; `may_upload` within committed and certified; archive name injectivity; `obj_idle` requires same version |
| **Shells** (grep-gated) | virtual session and hint cache; archive uploader, reader, collector, hint writer; forget and floor executor; pool manager; transport TLS reload; object-loglet I/O |
| **Tests and simulation only** | `due` policies, rendezvous balance, upload scheduling, orphan collection, fair-queue fairness, autoscaling, write pause per extend, certificate cost (item 34), object-loglet latency and cost |
| **Owner steps** | OS-L1 to OS-L7 (§6) |

### 2.14 Deleted, merged, moved

| Mechanism | Where (`origin/main`) | Verdict | Forced by | Owner (R10) |
| --- | --- | --- | --- | --- |
| `LinkKind::Reconfigure` (kernel type) | `history/src/kernel/types.rs:72-77`; `authority.rs` (`replace_slot`, `apply_move`, `gov`/`voters` branches, `named_ensembles`) | Unwired at S, deleted at R; `Extend` added in D1 | EG10 | w2-types-keeper |
| `JoinRole`, `Discard`, `discard_admits`, `Departed`, `DepartedChain` | `src/stream/keeper/kernel.rs:24, 61-70, 112, 389` | Deleted at R | OD-EG1 | w2-types-keeper |
| kwire `Join.role`, `Discard`, `Reconfigure` codecs | `src/stream/kwire/{codec,values}.rs` | Replaced in D1 | OD-EG1 | w2-kwire |
| Holder move sub-state, barrier, `StartMove` | `Kernel/Holder.lean`; `proposer/holder.rs` (in progress) | Replaced by `StartExtend` | EG10, EG12 | w6-machines-lean, w6-machines-rust |
| Lean `link.reconfigure`, `applyLink`, `changedEnsembles`; KL15b, KL18's loop, KL19, KK18, KK12's learner half | `Kernel/{Entry,Laws}.lean` | Deleted; KL19 restated as KL19′ | OD-EG1 | w1-kernel |
| `Takeover/Decide.lean` move, `Liveness/{Restore,Consumer}.lean` reconfigure; `Attest/{Chain,Cut,Exec,Witness}.lean` reconfigure | DONE lanes | Restated over `Extend` | OD-EG1 | w7-takeover-lean, w4-attest-lean |
| `StreamJournal.tla` reconfigure actions | `verification/119-stream-journal/*` | Restated as two segments plus `Extend` | D16 | w1-tlc |
| `simulation/reconfigure.rs` | `src/stream/keeper/simulation/reconfigure.rs` | Becomes `simulation/extend.rs` | EG12 | w7-repair |
| Legacy `proposer/reconfigure.rs`, `writer/reconfigure.rs`, `history/src/chain.rs` `Reconfigure` | legacy path | Deleted at R, as settled | — | owning lanes at R |
| `spare` | `src/stream/placement.rs` | Merged into `place` | one placement function | w7-repair |
| `offline::forget` as `lose` | `src/stream/keeper/offline.rs` | Kept for operator wipes only; archive forgetting is `forget_*` | AR2 | w3-engine |
| Salvage operator flow, `keeper forget` CLI | TJ:1150-1198 | Merged into `recover(log)` | EG13.5 | w4-shells |
| "Leaves never trimmed" | LKR:129; `history/src/attest/merkle*` | Frontier plus leaves above the archived cut | EG13.4 | w4-history |
| Staged-URL enrollment, nine-keeper cap, cluster per release | DEP:147-161, 173-177 | Pool manager; owner step OS-L1 | EG12 | owner |
| `SampleClock` over the stream ensemble | TJ:902-917 | Already U2b `stamp`; pinned to journals | EG20 | w7-repair, w4-history |
| `verified_failure_domains -> [String; 3]` | `rtdb/rust/crates/journal-logkeeper/src/lib.rs:173` | `VerifiedChain.zones` | EG11 | w9-rtdb-adapter |
| `[KeeperId; 3]`, `QUORUM = 2` | `src/stream/keeper/membership.rs:18-19` | Already E27 | U3 | settled |

**Not adopted:** keeper-local record trim (D2.3); keeper `rebalance` primitive (U15 stands); `Announce.segment`, `claim(…, from)`, O-RT1 (D9); `Drain` record (D12); deletion of custody (D10); one journal per region (D11); a single virtual Merkle tree (D3); `SealExtend.tla` (D16).

---

## 3. Laws (Lean 4.35, no Mathlib)

Notation: `L` is a virtual log `s₀ … s_m`; `C(s)` a segment's committed entries; `V(L)` the concatenated committed records; `Ok_s(b, last)` an acknowledgement in `s`; `InChain s` iff `s = s₀` or `s` is the `next` of a committed `Extend` in an `InChain` segment.

### 3.1 Kernel restatements (`Kernel/{Entry,Keeper,System,Laws}.lean`, w1-kernel)

| Id | Statement |
| --- | --- |
| **KK1** `promise_admits` (restated) | grant ⇔ `Live ∧ RoleAllows ∧ FenceAdmits ∧ FloorAdmits g b ∧ GuardAdmits`, `FloorAdmits g b := epochFloor g ≤ b.epoch`; refusals keep `σ` |
| **KK8** `custody_confined` (restated) | Under Custody, every entry after its own `Seal` is `.link (.extend _)`; the floor never moves |
| **KK16** `join_rules` (restated) | Absent → Live ⇔ member of `voters g` ∧ `genesisOk g` ∧ `ctx.createFloor ≤ g.rosterAt`; otherwise life unchanged |
| **KK21** `no_record_after_terminal` | after `Extend` or `End`, every valid entry is a `Seal` |
| **KK22** `create_floor_refuses` | `g.rosterAt < ctx.createFloor → (step .absent (.join g) ctx).1 = .absent` |
| **KK23** `forget_rules` | `forgetLeaves` preserves the committed log above `c` and every `cutOf`; `forgetSegment s` requires `s.rosterAt < createFloor` |
| **KL13**, **KL17** (restated) | ok is exact on the single ensemble; after `End` only `Seal` |
| **KL19′** `own_extend_never_fences` | a Writer's own `StartExtend` never yields `Fenced` for it, under A-loss on both segments |
| **KL23′** `lose_preserves_laws` | KL1–KL22 hold with `lose`, `wipe`, `forgetLeaves`, `forgetSegment`, `raiseCreateFloor` |
| **KK-A** `foreign_principal_refused` (EG-W8's, stated here for VS11) | `¬authorized → step σ req ctx = (σ, Unauthorized, false)` |

### 3.2 The virtual system (`Logkeeper/Virtual.lean`, `Virtual/**`, new lane eg-seg; imports `Kernel/*` and `Streams/*`, never `Attest/*`)

`VSystem` = a K7 family of per-segment `System`s keyed by `H g`, per-keeper `createFloor`, root `s₀`, with `CanIssue` gaining H1–H4.

| Id | Name | Statement |
| --- | --- | --- |
| VS0 | `extend_ok_syntactic` | `validNext p (.extend g') self → g'.prev = some ⟨logId, self, base + |records p|, epoch, g.members⟩ ∧ g'.writer = g.writer ∧ g'.readers = g.readers ∧ genesisOk g'` (one definition for keeper and verifier) |
| VS1 | `virtual_one_history` | committed virtual sequences are prefix-comparable and only grow; segment `k` holds `base_k+1 ..= base_k+size_k`, `base_{k+1} = base_k + size_k` |
| VS2 | `chain_seal_covers` | if `ChainSeal b` from an `InChain` start returns `Sealed{tail, head}`, every `Ok_s(b', last)` with `b'.epoch < b.epoch` in any segment has `last ≤ head`, and afterwards nothing of a lower ballot commits in any segment of `L` (G2.1–2.2 lifted) |
| VS3 | `extend_terminal` | `Extend ∈ C(s_k)` at `z` → every later entry of `C(s_k)` is a `Seal` at `z` |
| VS4 | `no_orphan_ack` | an accepted entry in `s'` with `s'.prev = some ⟨_, s, …⟩` implies `Extend{s'}` chosen in `s` under the same ballot; corollary: every segment holding an acknowledged record is `InChain` |
| VS5 | `epoch_floor_monotone` | every promise granted in `s_{k+1}` has `epoch ≥ epoch(Extend in s_k)`; epochs along `V(L)` are non-decreasing. Gives Bijection `handoff_fresh` across segments |
| VS7 | `walk_start_sound` | `on_chain g replies → InChain g`; `ChainSeal` from any `InChain` start returns the same `(tail, head)` as from `s₀` |
| VS8 | `orphan_inert` | `orphaned pred s → records (committed s) = []` in every reachable state |
| VS9 | `created_once` | for every keeper `k` and genesis `g`, `k`'s life for `H g` goes from absent to live at most once |
| VS10 | `custody_confined_extend` | KK8 lifted: a Custody tenure changes no record of `V(L)` |
| VS11 | `extend_preserves_principal` | `writer` and `readers` are equal along `L`; with KK-A, a principal of `d` cannot seal, append, trim, extend, end or read another log |
| VS12 | `chain_seal_terminates` | `μS` with "segments named after current" decreases on every hop |
| VR1 | `virtual_session_linearizable` | the virtual session over `VSystem` gives a `KernelLaws` instance over virtual positions; composed with CR1 (LKR:580) it is linearizable against the unchanged `Contract.Spec`; CAP1 restated over it |

### 3.3 History and archive (`Attest/{Chain,Merkle,Archive,Salvage}.lean`, w4-attest-lean)

| Id | Name | Statement |
| --- | --- | --- |
| VS6 | `chain_no_fork` | virtual cuts verified under one anchor set are prefix-consistent: HV7 per segment composed with `chain_link_ok` |
| AR1 | `archive_bound` | `verifyArchive` and `pageMatches` succeed → each page equals `C(s)` at its position (from HV4 and HInj; the uploader is not a premise) |
| AR2 | `forget_safe` | every `verify_*` result over keepers ∪ archive is unchanged by `forgetLeaves`/`forgetSegment` under their preconditions |
| AR3 | `frontier_root` | `rootFrom (frontier (take c ls)) (drop c (take n ls)) = mth (take n ls)` for `c ≤ n` (also Verus `history_merkle`) |
| AR4 | `recover_max_cut` | after majority loss of a segment, every position `≤ max(archive cut, max S_k)` is committed; the declared loss is the suffix above it (G11 extended) |
| AR5 | `locate_from_archive` | a verified archive of `s` holding a certified `Extend{n}` gives `chain_link_ok s n` (the crypto walk path) |
| HV2′ | `roster_snapshot_sound` | a certified `Snapshot` at `j` equals the roster fold through `j` |

### 3.4 Liveness, placement, time (`Liveness/*`, `Takeover/*`, `Time/*`, w7-takeover-lean)

- **LV5/LV6** restated "by `StartExtend`" (writer, custodian). **LV7** `extend_rounds`: once Join and Promise complete on a responsive majority of `next`, `Extend` is chosen within one `Accept` round of a responsive majority of `cur`. **LV10** `chain_seal_bounded`: a walk visits at most `1 + #committed Extend after its start` segments. TQ1–TQ3 unchanged.
- **PL1** `drained_leave_safe`: `drained k → lose k` removes no voter of any non-terminal segment.
- **TM4** `stamp_any_verified_journal_ensemble`: TM1's conclusion with the ensemble universally quantified over verified ensembles of the anchor set's journals.

### 3.5 Object loglet (`Loglet/Object.lean`, new lane eg-loglet; only if OD-EG7)

- **LO1** `object_segment_refines_contract`: `step` with `voters = [ITEM]` under EA5′ refines `Contract.Spec` per segment (CAP1 at one voter).
- **LO-R** `item_refines_sigma`: the row plus index items, changed only by conditioned transactions, refine one `σ`.
- **LO2** `ack_after_w_zones` (Verus too): `Ok(last)` only after a successful conditioned commit naming objects acknowledged by `w` distinct zones.
- **LO3** `gc_unreferenced_only` (Verus): collection removes no object referenced at or above the floor.
- **LO4** `version_quiet_guard`: a promise conditioned on `version = v` after `q` local time succeeds only if no step occurred in that interval; two guarded grants are `q` apart in each claimer's time (TQ1 analogue, A-mono at the claimer).

---

## 4. Rust shape

### 4.1 Verified pure functions (no `async`, locks, clocks, `Arc`; LKR:628)

| File | Functions | Verus area | Lean link | Owner |
| --- | --- | --- | --- | --- |
| `history/src/kernel/{types,authority}.rs` | `Prev`, `Backend`, `Extend`; `valid_next`, `extend_ok`, `genesis_ok`, `named_segments`, `on_chain`, `orphaned`, `voters` | `kernel_authority` | `Kernel.Entry.validNext`, `Virtual.extendOk`, `…namedSegments`, `…onChain`, `…orphaned` | w2-types-keeper |
| `src/stream/keeper/kernel.rs` | `step` (Join, Promise, Accept restated), `floor_admits`, `create_admits`, `forget_leaves_admits`, `forget_segment_admits` | `kernel_keeper` | `Kernel.Keeper.step` | w2-types-keeper |
| `src/stream/proposer/holder.rs` | extend sub-state | `kernel_holder` | `Kernel.Holder` | w6-machines-rust |
| `src/stream/proposer/{seal,observe,outcome}.rs` | single-ensemble `Seal`, `Observe`; `Expired` in `outcome` | `kernel_seal`, `stream_proposer`, `kernel_outcome` | `Kernel.{Seal,Observe,Outcome}` | w6-machines-rust |
| `src/stream/proposer/chain.rs` (new) | `ChainSeal::advance`, `ChainObserve::advance` | `kernel_chain` (new) | `Virtual.Seal` | eg-seg |
| `src/stream/keeper/{engine,plan,sigma}.rs` (pure parts) | forget and floor deltas, frontier refinement | `stream_durable` | `Kernel.Durable.Refinement` | w3-engine |
| `src/stream/placement.rs`, `src/stream/repair/decide.rs` | `place`, `due`, `drained`, `decide` | `stream_repair` | `Takeover.Decide` | w7-repair |
| `src/stream/archive/plan.rs` (new) | `may_upload`, `slice_name`, `recover_point` | `stream_archive` (new) | `Attest.Salvage` (AR4) | eg-archive |
| `history/src/attest/verify/**`, `history/src/merkle.rs`, `history/src/stamp.rs` | `chain_link_ok`, `step_rule` with `Extend`, `frontier_root`, `verify_snapshot`, `accept_bound` over journal ensembles | `history_rules`, `history_merkle`, `time_stamp` | `Attest.{Chain,Merkle,Archive}`, `Time` | w4-history (`time_stamp` area: w7-repair) |
| `loglet/object/src/kernel.rs` (new crate) | executor predicates `may_commit(w_ok, w)`, `may_reply`, `may_delete`, `idle_by_version` | `loglet_object` (new) | `Loglet.Object` | eg-loglet |

### 4.2 Verus laws, each with a production-mutation control

| Area | Laws |
| --- | --- |
| `kernel_authority` | `extend_keeps_epoch`, `extend_at_is_record_count`, `after_terminal_only_seal`, `extend_binds_successor` (VS0), `named_segments_complete`, `on_chain_needs_entry`, `orphaned_sound` |
| `kernel_keeper` | KK1 with `FloorAdmits`, KK8, KK16, KK21–KK23, `expired_is_definite` |
| `kernel_holder` | H1 `no_record_to_next_before_extend_chosen`, H2 `extend_after_majority_promise`, H3 `only_seal_after_extend`, H4 `next_prev_binds`, `custody_only_start_extend` |
| `kernel_chain` | `seals_every_segment_not_known_ended`, `hops_only_on_committed_extend`, `starts_only_on_chain`, `reports_definite_before_later_accept`, `guard_on_every_sealed_segment`, `decreases` |
| `stream_durable` | `forget_requires_archived_trimmed_floor`, `floor_monotone` |
| `stream_repair` | `place_domain_ok`, `place_deterministic`, `place_excludes_retired`, `drained_implies_no_live_vote` |
| `stream_archive` | `uploads_only_committed_certified`, `slice_name_injective` |
| `history_merkle`, `history_rules`, `time_stamp` | AR3; `step_rule_extend`, AR1, HV2′; TM4 membership |
| `loglet_object` | LO2, LO3, `idle_requires_same_version` |

Links: one per law under `verification/link/areas/<area>/` (LKR D.4), each with a Verus-side and a Lean-side failing control (LKD:107): `link_valid_next` (restated), `link_extend_ok`, `link_named_segments`, `link_on_chain`, `link_orphaned`, `link_floor_admits`, `link_create_admits`, `link_forget_admits`, `link_holder_extend`, `link_chain_seal_next`, `link_place_domain`, `link_obj_may_reply`, `link_accept_bound_journal`. Chain of evidence: Rust ⊨ Verus `spec_*` → `spec_*` = Lean definition → Lean laws → machines refine `VSystem` (`virtual_impl_refines`, extending `impl_refines`, LKR:502) → concrete keeper refines the atomic keeper (DUR with the forget actions) → `VSystem` refines the contract (VR1).

### 4.3 Shells and their grep gates

| Shell | Rule | Gate (no match outside the kernel files) |
| --- | --- | --- |
| `src/stream/writer/session.rs` (w6-session) | Contract verbs over `V` drive `ChainSeal`, `ChainObserve`, `Holder`; the segment cache is a hint | `LinkKind::Extend` construction, `named_segments(`, `base +` under `src/stream/writer/` |
| `src/stream/archive/{uploader,reader,collector,hint}.rs` (eg-archive) | Create-only puts, read-back compare, hint overwrite, `VerifiedTerminal` fetch | `Trim` construction; `verify(` outside `history::verify` |
| `src/stream/keeper/engine.rs` forget arm (w3-engine) | Applies forget and floor deltas only after `*_admits` | `Life::Absent` assignment outside the delta applier |
| `src/pool/**` (eg-pool) | Lifecycle events to roster records via the journal tool | roster validation outside `history::attest::roster` |
| `loglet/object/src/shell.rs` (eg-loglet) | `put × k → may_commit → TransactWriteItems → may_reply → reply` | a reply outside `may_reply`'s true branch; a condition expression built outside `kernel.rs` |

---

## 5. Other evidence

**D12 log classes.** Each runs in LK's seeded simulator (`src/stream/keeper/simulation/**`) and in RT's whole-cell simulation phase 2 (EG-W2). Gate (R2): **every class runs, and no seed fails**; each negative control must fail where named. Batch appends in the simulator (NOTE:219, item 58) are a precondition.

| Class | Scenario | Negative control (must fail at) |
| --- | --- | --- |
| S1 Extend races | Writer `StartExtend` against a guarded takeover and a custodian; crash at each of freeze, Join/Promise, Extend, first Accept | records to `next` before `Extend` chosen (H1, VS4); hop on an uncommitted `Extend` (`kernel_chain`, VS2) |
| S2 Minority `Extend` | `Extend` accepted on a minority, takeover with and without adopting it; orphan collected | chain seal starting at the newest named segment (`seals_every_segment_not_known_ended`, VS2) |
| S3 Hints | stale, wrong, orphan and forgotten hints; hint object writes failing | start without `on_chain` (VS7) |
| S4 Forgetting | forget an ended segment, then replay a stale `Join` | drop `create_floor` (KK22, VS9) |
| S5 Floor | stale writer promises on a successor | drop `FloorAdmits` (KK1, VS5) |
| S6 Pool churn | enrol storm, scale-in under load, rolling wire upgrade, `Rotate` while streams are live | terminate an undrained keeper (PL1) |
| S7 Keeper faults | loss up to `f`, disk loss (new identity), disk full, failed sync (U19 exit), slow disk | count `Expired` as a vote |
| S8 Zone loss | 2/2/1: writes continue, extends wait, the zone returns | `place` admitting `f+1` in a zone (`place_domain_ok`; keeper `genesis_ok`) |
| S9 Majority loss | of an ended segment before and after upload; of the head (declared loss through `recover`) | forget before a confirmed archive (`stream_durable`, AR2) |
| S10 Archive faults | `SlowDown`, 5xx, `412` races between uploaders, a long outage | wrong archive bytes accepted (`page_matches`, AR1) |
| S11 Per-stream authority | a compromised principal tries another log | drop the writer conjunct (KK-A, VS11) |
| S12 Fair share | one tenant floods; others' latency reported (no target) | — |
| S13 Object loglet | conditional-write conflicts, one zone's bucket down, stale writer objects, backend switch keeper → object → keeper under writes and a takeover | reply before the transaction (LO2); commit without `promised = b` (KK1 at one voter); guard ignoring `version` (LO4) |
| S14 Stamp | journal extend and key rotation while stamping; stale verifier chain | accept `f` stamps (TM1) |

**Fault-injection tests:** `tests/segment_extend.rs` (create → append → extend → append → seal from `s₀` and from a hint → inclusion across the boundary); `tests/archive_forget.rs` (upload, forget, majority loss, `recover`); `tests/pool_lifecycle.rs` (pool manager against a fake ASG); conformance case C8 `extend_is_transparent_to_contract` (w5-contract-rust).

**Model cross-check:** `StreamJournal.tla` restated with scenarios `extend-racing-takeover`, `extend-before-promise`, `orphan-extend`, `forget-recreate` (each control produces its declared counterexample).

**Measured, never gated (R2):** write pause per extend, upload lag, certificate cost per active stream (item 34), fairness under skew, object-loglet commit latency and cost (NOTE:528).

---

## 6. Owner steps (infrastructure; exact content; no lane edits infra, Terraform, `deploy/` or `.github`)

These refine EGF §12 OS2, OS3, OS6, OS7, OS8 and OS10. `deploy/**` belongs to w3-sim-ops by brief (LKB `w3-sim-ops.md:8`); its U3 "n=3 for application streams" config changes only through these steps.

| Id | Step | Content |
| --- | --- | --- |
| **OS-L1** (OS2) | Keeper pool, per journal | One ASG per zone over at least three zones (four where available, for 2/1/1/1), from an instance-store launch template with `disable_api_stop = true`, `disable_api_termination = true`, IMDSv2 required, `instance_initiated_shutdown_behavior = "terminate"`. ASG: `new_instances_protected_from_scale_in = true` (scale-in ignores `DisableApiTermination`, so protection is the guard); health check type `EC2`; `AZRebalance` suspended.<br>Lifecycle hooks: `logkeeper-launch` on `autoscaling:EC2_INSTANCE_LAUNCHING`, `default_result = ABANDON`; `logkeeper-terminate` on `autoscaling:EC2_INSTANCE_TERMINATING`, `default_result = CONTINUE`, heartbeat renewed by the pool manager until `drained`. Both notify SQS queue `logkeeper-pool-<journal>`.<br>Remove `user_data_replace_on_change = true` (`deploy/terraform/logkeeper-cluster/main.tf:124`). Allowlists, `limits` (DEP:100-105), `metrics_listen` and the target wire go to SSM SecureString `/logkeeper/<region>/<journal>/runtime`, read at start and on `SIGHUP`; keeper role `ssm:GetParameter` on it. Region anchor set: SSM `/logkeeper/<region>/anchors` (one entry per journal).<br>Discovery: Cloud Map private DNS namespace `keepers.<region>.internal`, service per journal, instances registered by UUID (replaces per-slot records, DEP:141, 147). |
| **OS-L2** | Journal bootstrap, per journal | Once per journal: `journal genesis --journal <j> --n 5` on five enrolled keepers over three zones; its writer principal is the pool manager's certificate; publish its anchor into `/logkeeper/<region>/anchors`. |
| **OS-L3** (OS3) | CA roles | In the region's ACM Private CA: templates `keeper` (URI SAN `urn:logkeeper:keeper:<UUID>`, DEP:109), `writer` (database principal, issued at bind), `reader`, `repairer`, `pool` (journal writer), short-lived leaves with automatic renewal and hot reload. |
| **OS-L4** (OS6) | Archive bucket | S3 general-purpose bucket `logkeeper-archive-<region>`, versioning on, SSE-KMS with the region key. Bucket policy: deny `s3:PutObject` on `archive/*` unless `s3:if-none-match = "*"`, except keys matching `archive/*/hint`; keeper role: `PutObject` and `GetObject` on `archive/*`, `DeleteObject` only on `archive/*/records/*`; RTDB node role: `PutObject` only on `archive/*/hint`, `GetObject` on `archive/*`; reader and repairer roles: `GetObject`. Deny `DeleteObject` on `archive/*/leaves/*` to every role. Lifecycle: expire noncurrent versions after the owner's retention; no rule on current objects. |
| **OS-L5** (OS7; OD-EG7 only) | Object loglet | S3 Express One Zone directory buckets `logkeeper-loglet--<az-id>--x-s3` in `k` zones (at least three where available), bucket policy denying `PutObject` without `If-None-Match: *`. DynamoDB table `logkeeper-loglet-<region>`: partition key `seg` (B), sort key `item` (N; `0` = row, otherwise the batch's first position); on-demand; PITR on; writes only with `ConditionExpression`. IAM role `logkeeper-loglet-writer`: `s3express:CreateSession`, `PutObject`, `GetObject`, `DeleteObject` on the buckets; `GetItem`, `Query`, `UpdateItem`, `PutItem`, `TransactWriteItems` on the table. Role `logkeeper-attester` (journal keepers): read only. Scoping per OD-LOG2. |
| **OS-L6** (OS8, OS10) | Metrics; power-cut qualification | `metrics_listen` in the launcher, a security-group rule from the monitoring subnet (item 39; `deploy/terraform/logkeeper-cluster/keeper.sh:106-110`); alerts on unarchived leaf bytes, degraded segments and pending drains (thresholds are the owner's). Power-cut qualification (A-qualified, item 20) once per instance type the ASGs may launch, with its recorded result. |
| **OS-L7** (new) | Pool manager runtime | One ECS service per journal, `logkeeper-pool-<journal>`, desired count 1 (more is safe, the journal epoch fences them), consuming `logkeeper-pool-<journal>`, with the `pool` certificate. Task role: `sqs:ReceiveMessage`, `DeleteMessage` on the queue; `autoscaling:CompleteLifecycleAction`, `RecordLifecycleActionHeartbeat`, `SetInstanceProtection`, `SetDesiredCapacity` on that journal's ASGs; `servicediscovery:RegisterInstance`, `DeregisterInstance` on its service. |

---

## 7. Implementation steps (ordered; disjoint ownership; objective gates)

**Rules.** Paths owned by existing lanes are requests to them (LKB). New paths go to new EG lanes (`eg-seg`, `eg-archive`, `eg-pool`, `eg-loglet`), each adding its own registration line on request (LKD:47-50). Evidence: a pushed commit on `origin/main` plus the local gate log in w80-gate's format; no CI. The Multi lane's paths are untouched; RTDB call sites go through w9 requests (LKD joint U15 item 4).

**Lane status today (LKW first lines):** w2-types-keeper DONE `89ea7b62`; w3-durable-lean DONE `afe8d1c0`; w4-attest-lean DONE `a9785d63`; w6-machines-lean DONE `16c079a0`; w7-takeover-lean DONE `5ce716fa`; w1-tlc DONE `8877ba45`; w2-kwire, w3-engine, w3-sim-ops, w4-history, w4-shells, w6-machines-rust IN PROGRESS; w1-kernel, w6-session, w7-repair, w10-streams, w5-contract-* BLOCKED.

| Step | Scope | Owner | Landing gate |
| --- | --- | --- | --- |
| **G0** (before S) | Owner records OD-EG1, OD-EG3, OD-EG4 and OD-LOG1 in LKD. Stop-work, immediately: w6-machines-rust stops the move sub-state and barrier; w7-repair does not write `custodian.rs` over `StartMove`; w1-kernel does not prove KL15b, KL18's loop, KL19 or KK18; w2-kwire adds no `Learn`/`Discard` uses; no lane starts C1, C4 or `Writer::reconfigure` proofs | Owner | LKD entry on `origin/main` |
| **G1** = **S** | S on fixed ensembles: `StartMove`, `Join{Learn}`, `Discard` and the custodian unwired | W8 S step, w6-session, w7-repair | G.4a (LKR) with seeds restated as "every class, no seed fails", plus `git grep -n "StartMove\|JoinRole::Learn\|KRequest::Discard" -- src/stream/writer src/stream/repair` empty outside `#[cfg(test)]` |
| **G2** = **R** | Delete the §2.14 rows marked "at R" with the legacy path | owning lanes; w80-gate (names) | G.4a plus `verification/wave/absent_names.py` over `Reconfigure`, `JoinRole`, `Discard`, `Departed`, `named_ensembles`, `StartMove`, `barrierReady` |
| — | R1 order: readiness (RD1–RD10), then D5/D6, then D4/D8, then the steps below in the D1/D2 slot | — | — |
| **E1** | Types and kernel: `Params.wire`, `Backend`, `Prev`, `Genesis.{writer, readers, backend, prev}`, `Extend`; `valid_next`, `extend_ok`, `genesis_ok`, `named_segments`, `on_chain`, `orphaned`; `step` conjuncts, `Expired`, forget admissibility | w2-types-keeper (reopened) | `cargo test --locked -p journal-history kernel::`; `cargo test --locked --features testing --lib -- stream::keeper::kernel`; `python3 verification/verus/run.py kernel_authority kernel_keeper` green with §4.2 laws and each control failing; `python3 verification/link/run.py` green for the restated links |
| **E2** | Wire: `Join`, `Extend`, genesis fields, `Expired` | w2-kwire | codec round-trip tests; `verus/run.py stream_accept_wire` |
| **E3** | Lean kernel restated (KK1, 8, 16, 21–23, KL13, 17, 19′, 23′; deletions) | w1-kernel | `(cd verification/lean && lake build Logkeeper.Kernel)`; `python3 verification/lean/audit_axioms.py` exits 0 |
| **E4** | Durable refinement and engine: forget actions, `create_floor` WAL entries, frontier | w3-durable-lean (reopened), w3-engine | `lake build Logkeeper.Kernel.Durable`; `verus/run.py stream_durable`; crash enumeration over the new WAL entries |
| **E5** | Machines: `Holder` extend; single-segment `Seal`/`Observe`; `Expired` in `outcome` | w6-machines-lean (reopened), w6-machines-rust | `lake build Logkeeper.Kernel`; `verus/run.py kernel_holder kernel_seal kernel_outcome` with H1–H4 controls failing |
| **E6** | K7 projection | w10-streams | `lake build Logkeeper.Streams` |
| **E7** | Virtual layer: `VSystem`, VS0–VS5, VS7–VS12, VR1 (Lean); `ChainSeal`/`ChainObserve` (Rust) | **eg-seg** (new): `verification/lean/Logkeeper/Virtual.lean`, `Virtual/**`, `src/stream/proposer/chain.rs`, `verification/verus/kernel_chain/**`, its link area | `lake build Logkeeper.Virtual`; `#print axioms` standard, no `Attest` import; `verus/run.py kernel_chain` with S1–S3 controls failing |
| **E8** | History: `chain_link_ok`, `step_rule` with `Extend`, per-segment trees, `frontier_root`, `Snapshot`, wire range, `accept_bound` (TM4); Attest VS6, AR1–AR5, HV2′ | w4-history; w4-attest-lean (reopened) | `cargo test --locked -p journal-history` (with `history/tests/differential.rs` over two-segment chains); `verus/run.py history_rules history_merkle`; `lake build Logkeeper.Attest` |
| **E9** | Session and contract: virtual session, hint cache, backward navigation, `Expired` on `create` | w6-session; w5-contract-rust, w5-contract-lean | conformance C1–C8 over a two-segment log; `tests/segment_extend.rs`; `lake build Logkeeper.Contract` |
| **E10** | Custodian over `StartExtend`, `place`, `due`, `drained`; `simulation/extend.rs`; liveness and TM4 in Lean | w7-repair; w7-takeover-lean (reopened) | `verus/run.py stream_repair time_stamp`; `python3 verification/lean/run_decide_replay.py`; `lake build Logkeeper.Takeover Logkeeper.Liveness Logkeeper.Time`; `pass.rs` structural gate (LKD metric-free item 1) |
| **E11** | TLA restatement | w1-tlc (reopened) | `python3 verification/119-stream-journal/run.py`, each control scenario failing as declared, no `Reconfigure` action left |
| **E12** | Archive uploader, reader, collector, hint writer; `simulation/archive.rs` | **eg-archive** (new): `src/stream/archive/**`, `verification/verus/stream_archive/**`, `tests/archive_forget.rs`; OS-L4 first | `verus/run.py stream_archive`; `tests/archive_forget.rs`; classes S9, S10 |
| **E13** | Pool manager and journal tool; fair scheduler | **eg-pool** (new): `src/pool/**`, `src/stream/keeper/schedule.rs`, `tests/pool_lifecycle.rs`; w4-shells (`src/commands/**`, `src/stream/journal.rs`); w3-engine (call site in `plan.rs`); OS-L1–L3, L7 first | `tests/pool_lifecycle.rs`; classes S6, S12 |
| **E14** | Simulator classes S1–S11, S14 | w3-sim-ops, w5-contract-rust; RT r-w10-system, r-w10-trace (D12 phase 2) | coverage report lists every class and control; no seed fails |
| **E15** | RTDB adapter: `n = 5` default, keyed genesis with the database principal (U8(d)), hint into `open`, `Expired` handling, `VerifiedChain.zones` | w9-rtdb-adapter | `cargo test --locked -p journal-logkeeper` (RTDB) at a pushed LK `main` SHA after R (RTD:25 U14) |
| **E16** | RTDB requests: UL6 drops the 3/5 split (UL:34); G12 inventory rows and `archive_edges` | r-w10-system; r-w7-erase | each lane's own gate |
| **E17** (D3 slot) | Object loglet: crate `loglet/object/**`, Lean `Loglet/**`, Verus `loglet_object`, class S13 | **eg-loglet** (new); OS-L5 first | `lake build Logkeeper.Loglet`; `verus/run.py loglet_object` with LO2/LO3/LO4 controls failing; class S13; a measured latency and cost report before any tenant moves (NOTE:528) |

**What changes for in-flight work (R3).** w6-machines-rust drops the move sub-state now. w7-repair keeps `decide`, `spare` (until merged into `place`) and the custodian shell, retargeted later. w2-types-keeper, w6-machines-lean, w3-durable-lean, w4-attest-lean, w7-takeover-lean and w1-tlc reopen only in the D1 slot, after R. The legacy path is untouched until R. Nothing in RTDB's Multi paths changes in this boundary.

---

## 8. Owner decisions

| Id | Decision | Options | Recommendation | Migration and in-flight effect |
| --- | --- | --- | --- | --- |
| **OD-EG1** | **Seal-and-extend replaces live reconfiguration (D1, R3).** Reopens LK B1 (`StartMove`, barrier), `Reconfigure` (LKR:210), X15, X21–X23, X27's learner part, KK12's learner half, G1 ("contiguous from 1" → "from `base+1`"), G4's joiner clause, G7's learner and `Departed` clauses, G8's "`Reconfigure` after `End`", G9/G10/G14 wording, U4's link check (moved to the genesis). **U17 stands** (plus `Snapshot` and a wire range). | (a) Keep `Reconfigure` with ack quorum = write quorum and a TLA+ model (NOTE:571); (b) seal-and-extend as EGF §4.1; (c) **this file's form: virtual positions at keepers, per-segment trees, full-genesis `Extend`, witnessed walk start, custody kept, no new TLA spec, S on fixed ensembles** | **(c).** Every segment has a fixed configuration, so C1, C4 and `Writer::reconfigure` are deleted, not proved. One mechanism changes `n`, backend, journal and format. LK's `Reconfigure` is not known unsafe (it commits on both majorities, LKR:127 G4), so the case is minimality and capability | G0–G2 and E1–E11 (§7). The landed kinds are never live: S on fixed ensembles, R deletes once |
| **OD-EG2** | **Five voters, 2/2/1, every stream (D2.1).** Reopens U3's `n = 3` for application streams (LKD:16) | (a) keep 3; (b) 5 everywhere | **(b).** Two copies is never the steady state (item 15). Record the zone-outage limit (§2.8) in the operator guide | No kernel change. E15 default; E16 UL6; existing streams move at their next extend; capacity via OS-L1; w3-sim-ops' deploy config changes only through OS-L1 |
| **OD-EG3** | **Archive, forgetting and the creation floor (D2.2–D2.3 amended).** Reopens G6's "links and leaves are kept", G7 (adds "never re-created after forgotten" and `create`'s `Expired`), G10's "valid across trim and `End`" (keepers or archive), X15's `Departed` as locate source. Record trim stays Writer-only | (a) keep G6 (keeper state grows with history, LKR:129, 213); (b) forget without a creation floor (unsound: [P] F1); (c) **forget with `create_floor` and byte-confirmed archives** | **(c).** It is the only option that bounds keeper state and keeps G7 and G10. Under OD-EG1 it is also what restores independence for positions below a boundary | E1, E3, E4, E8, E9, E12; OS-L4 |
| **OD-EG4** | **Per-stream writer principal in the genesis** (EG-W8's check). This boundary adds VS11: every `Extend` preserves `writer` and `readers`; a principal change is a new incarnation | — | **Adopt; decide before S with OD-EG1** (both change `Genesis`; the type lands in E1, after R; no production stream exists, NOTE:10) | E1, E15 |
| **OD-EG6(a)** | **Many journals per region; `Extend` may cross journals; verifiers hold the region's anchor set.** A database's journal is chosen by rendezvous over the region's journals, not by cell | (a) one journal per region ([M] OD-L5); (b) **many, rendezvous-placed** | **(b).** NOTE:378 asks for many; per-journal pools isolate roster and anchor failures. Rendezvous placement means a cross-cell move needs no log action, which keeps `RtIncarnation` (BJR:49 XC7) | E8 (`chain_link_ok` across journals); OS-L1 anchors, OS-L2 per journal |
| **OD-EG7** | **Object-storage loglet (D3)** as §2.11: keeper `step` with one voter, `w`-of-`k` zonal buckets, version-quiet guard, journal-ensemble attesters | (a) defer; (b) **build in D3's R1 slot**; (c) build without attestation (breaks G10 on that backend) | **(b).** No new safety kernel; G14.2 stays a theorem. Tenants move only after measurement (NOTE:528). The journal ensembles remain the `stamp` floor (EG20) | E17; OS-L5. No in-flight lane changes |
| **OD-LOG1** (new) | **Who writes a journal: one pool manager per journal, holding its writer principal.** Keepers never write the journal; drain is `Retire` first, then the keeper's `create_floor` raise | (a) keepers self-enrol; (b) **pool manager per journal**; (c) one regional manager for all journals | **(b).** (a) needs a shared enroller identity on every host (EG17); (c) couples journals that are meant to fail independently | E13; OS-L3, OS-L7 |
| **OD-LOG2** (new) | **Object-loglet batching across databases** | (a) one batch object per node interval under the node's prefix, each database's frames RT-sealed under its own keys; readers of a database read other nodes' prefixes (ciphertext only); (b) per-database objects only, under EG17.4's per-database prefix | **(a)**, decided at E17: per-database objects would not batch, and the NOTE's economics need batching (NOTE D3). A leaked node credential exposes ciphertext of object-backed databases and plaintext only of databases whose keys that node holds. Choose (b) if EG17.4 must bind log bytes too | E17; OS-L5 scoping |

**R-rulings touched by this boundary.**
- **R3**: OD-EG1 and OD-EG2 with migrations above; in-flight effects in §7.
- **R5**: holds (§1.3). No step writes an epoch into a placement record; `place`, `Retire`, rebalancing, the pool manager and every hint only add hops or `Degraded` periods (VS7). B38.1 holds through VS2, `handoff_fresh` through VS5, K10 is untouched.
- **R6**: journal ensembles provide `stamp` for keeper-, object- and parked databases; TM4 keeps stamps verifiable while pools scale (§2.12).
- **R2**: no count, budget or latency is a gate anywhere in this file; `n`, `f`, `q`, `k`, `w`, lags and limits appear only as configuration inside laws.
