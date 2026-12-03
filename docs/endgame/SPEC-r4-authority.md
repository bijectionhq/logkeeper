> **Historical record (rev 4, pre-IDEAL §0). Superseded; see [SPEC.md](SPEC.md) and [CONTRACT.md](CONTRACT.md) for the current design.**

# RTDB Multi on Logkeeper: SPEC revision 4, authority and parking

2026-12-03. **Candidate. Reviewed 2026-12-03 by the design partner: cleared with the corrections below** (Q1(b) tightened, the `awake` timer before the wake CAS, erasure scope through declared loss, the resolved questions in §9, and the deletion gate in §10). This file does not replace `SPEC.md`. Revision 3 stays the adopted text until the owner adopts this one.

**What it is.** Phase 0 of moving Logkeeper and the RTDB control plane to IDEAL draft 4 (`/Users/sachaichbiah/endgame-ideal/IDEAL.md`). It writes the parts of draft 4 that decide **who writes, where a database lives, and when it may sleep**: the log contract, the head register, `seal`, every lifecycle event, fresh reads, names and timers, and GC by reachability. It is documentation only.

**What it is not.** Storage, the fold and the read law are unchanged from revision 3 except where this file names a change. Erasure keys (lineage keys, keyrings, GGM puncture, successors) are referenced only; their spec is a separate revision.

**Inputs.** IDEAL draft 4 §1, §2, §7 to §12; `CONVERGENCE.md` and `CONVERGENCE-3.md` (rationale); `REQUIREMENTS.md`; revision 3 `SPEC.md` and `CONTRACT.md` revision 2; RTDB `dev/doc/control-plane-cutover.md` (what is built). Points settled with the design partner on 2026-12-03 are marked **(settled)**.

**Phases** (from `CONVERGENCE-3.md` §6, owner decision 5):

| Phase | Content |
| --- | --- |
| 0 | This file |
| 1 | The head register and `seal`; segments with fixed membership; `query` |
| 2 | Delete leases, claim/release, custody, the steward, reconcilers, the P4 table, the ledger and grants |
| 3 | The scale law: bounded `rank`, keeper selection by hash, hashed timer prefixes, admission pacing |
| 4 | At-rest epoch keys in the key home |

---

## 0. Words

As IDEAL §12, which is enforced in code. In this file:

| Word | Meaning |
| --- | --- |
| `db` | One database: one history. A `DbId` is never reused |
| segment `S` | A run of the log on three keepers, with one writer key and fixed members |
| accepted | A keeper has stored a record at a position |
| committed | A record is accepted by a quorum of its segment (2 of 3). Every committed record survives every later fence |
| acknowledged | The writer told a client a write committed. Acknowledged ⊆ committed |
| recovered end `E(S)` | The last position of `S` in the history, fixed by the seal that replaced `S` and recorded in the next head value |
| quorum | Any 2 of a segment's 3 members |
| `q` | Writer silence. Liveness only |
| head | The register `head/<pool>/<db>` |
| seal | The one handover act: fence and recover → prepare `next` → CAS |
| in scope | A process whose certificate names the segment's `{cell, pool}` with a pool role |

---

## 1. The design in one page

> **One register decides who writes. A segment has one writer and fixed members. A fence at a quorum, recorded before the register moves, is the whole handover. No clock takes part in any safety argument.**

**Two laws carry everything in this file:**

| Law | Statement (IDEAL §1) |
| --- | --- |
| **L1 Log** | A log is a chain of segments. Each segment has one writer and fixed membership. A fenced segment accepts no more appends |
| **L2 Register** | `head` is a linearizable compare-and-set register. Its CAS is the only authority decision, and no clock takes part in it |

**Every operation is one act:**

| Operation | Act | Cost |
| --- | --- | --- |
| Write | `append` | 1 keeper round trip |
| Fresh read | `query` the segment | 1 keeper round trip, shared by concurrent reads. A read may join only a query round **sent after that read was invoked**; reusing earlier responses breaks T2(i) (TLA+, 16 steps) |
| Wake | genesis, then CAS | 1 keeper round trip + 1 conditional put. Floor about 10–30 ms (**a measurement**, not a gate) |
| Park, planned move, failover, keeper loss, drop | `seal(next)` | 1 keeper round trip (fence) + 1 conditional put, plus a flush for park and pool move |
| Restore | `append(Restored)` (hot) or CAS to a catalog-only root (cold) | 1 keeper round trip, or 1 conditional put |
| Fork | edge, then `head = Cold{ForkRoot}`, then name | 2–3 conditional puts; the parent is not woken unless the cut is above its newest root |

**What this revision deletes** (detail in §8): leases, Λ, `q_W` as a safety parameter, claim and release, `Writer` and `Custody` tenures, the steward, custody, the keeper roster as authority, signed time, the DynamoDB table, intent name states, both reconcilers, the reclamation ledger, grants, root leases, the collection grace, the archive, `extend`, the `Config` record and `Durability::Archived`.

**What it keeps** is everything below authority: the fold, the read law and its filters, the read floor and `FlushCut`, the masking bit, `ForkBasis.cap`, in-place restore, erasure obligations up to the keyring step, cell-scoped roles and the CA, the zone peer cache, the history window and fork depth (§8.2).

---

## 2. The log contract

### 2.1 Segment genesis

A genesis is created at the keepers before any head names the segment. `SegmentId = H("logkeeper/segment/v14" ‖ segment_key ‖ H(canonical(genesis)))`, so a segment id commits to every field below, and a link can bind the old `segment_key` to the old id from the key and the genesis digest.

| Field | Type | Meaning |
| --- | --- | --- |
| `format` | `u16` | L8. A keeper refuses a format it does not know |
| `db` | `DbId` | The database the segment belongs to |
| `writer` | `KeyDigest` | The only key whose `append` keepers admit. The writer's `NodeId` is carried beside it as a hint and decides nothing |
| `scope` | `{cell, pool}` | Who may create, read and fence (after silence). Also the IAM pool of the head |
| `base` | `Lsn` | The position of the segment's first record. Positions are virtual and run on across segments |
| `predecessor` | `Empty \| Root{digest, through, chain, basis} \| Segment{id, base, end, members, chain, seal, fence, checkpoint}` | What the segment continues. `base = through + 1` or `end + 1`. `checkpoint` is the old segment's newest flush root the sealer named (`Next::Hot.checkpoint`), with the old `segment_key` and genesis digest; keepers verify it at genesis (the key recomputes the old id, the writer's seal at exactly `through` with `commit ≥ through`, `through ≤ end`), and continuity walks (fork flush roots, successor floors) stop at the nearest one |
| `members` | `[KeeperId; 3]` | One keeper per zone, chosen by hash (§5.4). **Fixed for the life of the segment** |
| `masking_base` | `Lsn` | `last_masking` of the history at `base − 1`, carried from the predecessor or the root |
| `nonce` | `u128` | Makes the id unique when two sealers prepare the same continuation |

**Who may create a genesis:** any in-scope process. Keepers check the caller's scope, the shape (`base ≥ 1`, three members in three zones, known format) and the predecessor's evidence (§3.2, *the keeper's predecessor check*). Keepers never read the head or a root's objects: whether a genesis is *the* continuation is decided by the CAS that names it (§3.2), not by keepers.

### 2.2 Keeper state per segment

| Field | Meaning |
| --- | --- |
| `genesis` | As above |
| `records` | `(base .. accepted]`, each `Record{bytes, masking}` (CONTRACT §5a), digest-chained to its predecessor |
| `accepted` | Highest position stored here |
| `commit_seen` | Highest commit index the writer has piggybacked here. **K7:** within a keeper incarnation it never decreases; after a restart it restarts at ≥ the max commit over replayed seals. Beacon commits are not persisted, so a restart may lower it: readers then wait for a quorum that shows `commit ≥ target` (§4.1), which is liveness only |
| `fenced` | Permanent once set |
| `last_masking` | Highest position ≤ `accepted` here whose record has `masking`, or `masking_base`. A scalar, so trimming never lowers it |
| `last_heard` | Keeper-local monotonic time of the last message from the writer key. Liveness only |

### 2.3 `append`

```text
append(S, at, records, commit) → Accepted{accepted} | Fenced | NotWriter | Gap{accepted} | Full
```

- **Admitted iff** the caller's key is `genesis.writer`, `fenced = false`, `at = accepted + 1`, and the records chain onto the keeper's last record.
- A position is written once. A keeper refuses different bytes at a position it holds.
- `commit` is the writer's commit index, piggybacked. The keeper stores `commit_seen = max(commit_seen, commit)`.
- **Commit.** The writer counts a batch committed when 2 of 3 members return `Accepted`. Only then may it acknowledge the client.
- **Commit beacon.** If no append follows a commit within β (about 1 ms), the writer sends `beacon(S, commit)` so readers learn the commit index promptly (§4). An idle writer sends a beacon at an interval of at most `(q − d_max)/2` (default `q/3`), where `d_max` is the network delay bound. The bound leaves room for one lost beacon plus delay, so a live writer never looks silent at a keeper; a tighter margin stays safe but costs a needless partial fence and self-seal (§9 Q9, agreed).
- **The writer rule (settled).** A writer appends nothing to a segment until it has observed its own head CAS succeed (§3.2), or has read a head that names the segment. Genesis may precede the CAS; appends may not.

### 2.4 `fence`

```text
fence(S) → Fenced{accepted, last_masking, tail} | NotSilent{remaining} | NotInScope
```

1. **Stop.** The fencer sends `fence` to all three members. Each admitting keeper sets `fenced` and returns its `accepted`, `last_masking` and its records above the highest commit index it has seen.
2. **Quorum.** The fence completes when a quorum `F` has answered `Fenced`. Until then it has decided nothing.
3. **Recover the end.** `E = max(accepted)` over `F`. Every committed record is in `F` (it is on 2 of 3 members, and `F` is 2 of 3), so every acknowledged write is at or below `E`. Records in `(committed, E]` were never acknowledged; recovery adopts them, and a client that saw a timeout learns the outcome by reading.
4. **Re-replicate.** Before any successor is installed, the fencer makes `(base .. E]` present on a quorum: `repair(S, records)` to each member below `E`. A fenced keeper accepts `repair` only as a digest-chained continuation of its own prefix, and never above `E`'s chain.
5. **Record.** `E` becomes part of the next head value: `base − 1` of the successor's genesis, the root's `through`, or `End.end`. **The history is defined by the recorded `E`, never by recomputing a fence.** A second fencer of the same segment may find a larger `E′` (the third keeper can accept a record after the first fence, though it can never commit one); only the value that won the CAS counts.

**Fence on a minority refuses (settled).** A fencer that cannot reach a quorum returns `Unavailable` and decides nothing. It never truncates to what a minority holds. **Required test:** fence a segment with two of its three keepers stopped; the fence must refuse, the head must not move, and restarting the two keepers must yield the same `E` as before.

### 2.5 `query`

```text
query(S) → {fenced, target, commit, last_masking}
```

The reader asks all three members and uses the first quorum `Q` to answer. Each keeper returns `{fenced, accepted, commit_seen, last_masking_at(·)}`.

| Field | Combination (settled) | Why it is needed for T2 |
| --- | --- | --- |
| `fenced` | **True if any responder in `Q` is fenced** | A successor commits only after a fence at a quorum `F`. `Q ∩ F ≠ ∅`, so a completed fence is always seen. Requiring all responders, or a majority of them, could read a deposed segment after the successor had acknowledged writes: a stale read |
| `target` | **Max of `accepted` over `Q`** | An acknowledged write is on 2 of 3 members, so on at least one responder. `target` ≥ every write acknowledged before the read began. The min would miss them |
| `commit` | **The highest position known committed, capped at `target`:** `commit = min(max(min accepted, max commit_seen), target)` over `Q`. The min of `accepted` is a position every member of a quorum holds, so committed; the max `commit_seen` is the writer's own commit index | `target` can include records accepted by one keeper only. Those may be lost by a later fence, so a reader must never expose them. `commit` is what lets it check. The cap is equivalent for T2: a reader tests only `commit ≥ target`, and `min(c, target) ≥ target` iff `c ≥ target`. It keeps `commit` a position in the history the answer is at |
| `last_masking` | **Max over `Q` among records ≤ `target`** | A committed masking record is on a quorum, so some responder reports it. Taking the max never misses one. A responder's masking record above `target` cannot exist (`target` is the max `accepted`); the cap keeps the field a position in the history the answer is at. Over-reporting from an uncommitted record only disables a cache (conservative) |

**A reader answers only from an all-unfenced quorum.** `fenced` stays "any responder", so a quorum that includes a fenced keeper never answers. A reader may instead wait for the third member and answer from a quorum whose members are all unfenced (§4.1, §9 Q1).

**Never call `target` the commit.** `target` is an upper bound of what was acknowledged; `commit` is a lower bound of what is durable. A fresh read answers at `target` only once `commit ≥ target` (§4).

**`last_masking` depends on the masking bit being authenticated.** The bit is being bound into the leaf digest and the history proofs (fix in flight). The exact-cut cache rule (§4.3) relies on that binding: an unauthenticated bit could be cleared by a keeper and make a cache serve a pre-erase answer.

### 2.6 Who may fence

| Caller | When | Checked by |
| --- | --- | --- |
| The writer (`genesis.writer`) | Any time | Each keeper, by key |
| Any in-scope process | Only once the writer key has been silent for `q` **at each keeper that admits the fence**. A keeper where the writer is not silent answers `NotSilent{remaining}` | Each keeper, by its own monotonic clock |

- **Silence is liveness only.** A fence at any moment is safe: it can stop a live writer, never make two writers commit. `q` decides how fast failover happens, not whether it is correct. Default `q` = 1 s (requirement 4).
- **Clocks.** Each keeper measures silence on its own monotonic clock. No clock is compared across processes, and no bound on drift is assumed.
- **What a compromised in-scope process can do:** fence a silent writer (denial of service of an idle database for one wake). It cannot fence a live writer, and it cannot append to a segment whose writer key it does not hold.

### 2.7 Trim and drop

- `trim(S, through)` (writer only) lets keepers forget records at or below a root's `through`. `last_masking` is a scalar and survives.
- `drop(S)` (any in-scope process) deletes a **fenced** segment, keeping a tombstone `{id, fenced, accepted, commit_seen, last_masking}` until its head entry is gone (§5.5). A segment is dropped when no head names it and its records are covered: by the successor's root (`root.through ≥ E(S)`), by a `Cold` root, or by `End`.

### 2.8 Refusals

`Fenced`, `NotWriter`, `NotSilent{remaining}`, `NotInScope`, `Gap{accepted}`, `Full`, `NotFound`, `FormatUnsupported`, `Unavailable` (maybe took effect). `NotInScope` is definite: returned only when no keeper of the round may have accepted.

### 2.9 At-rest epoch keys (phase 4)

- Keepers seal stored records under a **daily epoch key per `{cell, pool}`**, held in the key home and wrapped by the pool's KMS key.
- An epoch key is deleted once that epoch has been trimmed from every keeper. Each keeper reports, per epoch, whether it still holds any record; the key goes when none does.
- **For that bound to hold**, a writer flushes and trims at least once per epoch, so an idle awake database cannot pin an old epoch. A parked database holds nothing on keepers.
- A keeper keeps the previous epoch's key through a KMS outage at the rollover, so appends never wait on KMS.
- **Key retirement (U18) was deleted as dead code** in the clippy pass. That gap is intended until this phase. **Do not restore it:** epoch keys in the key home replace it.
- **Implemented** (Logkeeper phase 4): `stream::log::epoch::EpochKeys` is the key home's interface; keepers seal their WAL records under it and forget a day once every live keeper hint reports it gone (IMPLEMENTATION §2). U18 is covered by these keys.

---

## 3. The head register

### 3.1 Values

`head/<pool>/<db>` is one S3 object. Its key is sharded as `head/<pool>/<hh>/<db>`, where `hh` is a hash prefix of the `DbId` (§9 Q8, agreed); this file writes `head/<pool>/<db>` for short. It is written only with a conditional put: create with `If-None-Match: *`, replace with `If-Match: <etag>`. It is the only mutable state that decides who writes.

| Value | Meaning | Keeper state |
| --- | --- | --- |
| `Hot{segment, writer, genesis}` | Awake. `writer` is the key digest and node id of the one appender | One segment on three keepers, plus fenced predecessors until dropped |
| `Cold{root}` | Parked. `root` is a `RootRef{object, digest, through, last_masking}` or a `ForkRoot{parent, root, cap, depth}` | None |
| `End{end, root?, successor?, lost?}` | Terminal. `successor = {pool, root}` for a pool move or a declared loss; `lost` carries the evidence | None |

Every value also carries `format`, `db`, `lineage`, `domain` and a `seal_nonce`, unique per CAS attempt. **The nonce settles an ambiguous put:** after a timeout, the sealer re-reads the head; its own nonce there means it won.

**Assumption `A-obj-cas`.** S3's conditional put on one key is a linearizable compare-and-set, and a strongly consistent GET returns the latest value. A bucket policy should require a conditional header on every `PutObject` under `head/`, `name/`, `route/` and `due/`, so a bug cannot write one unconditionally. (Check that the condition keys for conditional writes are available in the target regions.)

### 3.2 `seal(next)`

```text
seal(next) = fence and recover → prepare next → CAS(head)
```

| # | Precondition | Why |
| --- | --- | --- |
| S0 | The sealer read `h` (ETag `e`) with a strongly consistent GET, not from a cache | The CAS is conditioned on what was read |
| S1 | If `h = Hot{S, w}`: the sealer is `w`, or every keeper of the fence quorum admitted it after silence `q` | §2.6 |
| S2 | If `h = Hot{S, w}`: `S` is fenced at a quorum; `E` is recovered; `(base .. E]` is on a quorum | Fence before CAS: T1, T2 |
| S3 | If `h = Cold{R}`: there is nothing to fence; `E = R.through` | A parked database has no segment |
| S4 | If `h = End{…}`: no seal. `End` is terminal | — |
| S5 | `next = Hot{S′, w′}`: `S′`'s genesis exists on at least a quorum of its members, with `writer = w′`, `scope` = this pool, `base = E + 1`, `predecessor` = `S` and `E` (or `R`), and `masking_base` = `last_masking` at `E` | The successor continues exactly at the recorded end |
| S6 | `next = Cold{R′}`: `R′` is written, with its pages and keyring. **From `Hot`:** `R′.through = E` exactly. **From `Cold{R}`** (a catalog CAS, such as a cold restore): `R′.through = R.through + n` exactly, where `n` is the number of records folded into `R′` (1 for `Restored`), with `last_masking` updated to match. The next genesis has `base = R′.through + 1` | A parked database must lose nothing and invent nothing; positions stay dense and monotone |
| S7 | `next = End{…}`: `end = E`; for a pool move, `successor.root` is written with `through = E` | The successor pool rebuilds its head from this value alone |
| S8 | `CAS(head, If-Match: e, next)` | **The only decision** |

**The keeper's predecessor check (genesis time).** A keeper creates a segment only over a predecessor whose evidence holds, and otherwise refuses the genesis (`Forged`):
- `Predecessor::Segment{id, base, end, members, chain, fence}`: the link is contiguous (`base − 1 ≤ end`, the new segment's base is `end + 1`, and only an empty old segment, `end = base − 1`, has no writer seal), and `fence` is a fence certificate of `id` from a **quorum** of `members`, none below the old floor `base − 1`, each reply signed by that member's CA-bound identity under a certificate that chained to the cell CA at the reply's signed time, whose max `accepted` is `end` with chain `chain`. A minority certificate never qualifies here, even for an empty segment: a declared loss continues through a root (§3.3), not a segment link.
- `Predecessor::Root{through, chain, basis}`: `basis` (a `RootBasis`: create's empty root, a park's quorum certificate, a declared loss's minority certificate with its evidence, a re-root's previous root and folded leaves, or a fork's parent root) admits `through` and `chain`.
- `Predecessor::Empty` needs nothing.

So a sealer that skipped or forged its fence cannot get a successor onto a quorum, and S5 holds at the keepers, not only at the writer. The link names the old segment's `base`, so the keeper checks the replies against its exact floor. The successor's writer checks the rest (the seal at `E`, and no signed commit above `E` on a quorum).

**After the CAS.**
- **The winner** with `next = Hot{S′, w′}` tells `w′`. `w′` reads the head and only then appends (the writer rule, §2.3).
- **A loser** fences any segment it prepared (as its writer, it may fence at any time) and abandons any root it wrote. Its segment is empty, because its writer never saw a successful CAS; its root is unreferenced and goes by tenure tag (§6). **Collecting a loser's leftovers is hygiene, not safety (settled).**
- **The predecessor `S`** stays on its keepers, fenced, until the successor covers it (§2.7).

**Who runs a seal:**

| Head | Runner |
| --- | --- |
| `Hot`, writer alive | The writer. Every lifecycle request for an awake database is routed to it |
| `Hot`, writer silent for `q` | Any in-scope node, by `rank` (failover) |
| `Cold` | Any in-scope node of the pool, by `rank` |

### 3.3 Lifecycle events as seals

Each table follows revision 3's convention: "Safe by" names what makes a crash or duplicate after that step harmless.

#### Create (born `Cold{empty}`)

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Create timer `due/<pool>/<h>/<t>/unbound/<db>` | Create-only; a timer never seals |
| 2 | `PUT head/<pool>/<db> = Cold{empty}`, `If-None-Match: *`. `DbId` is fresh | L2. An unnamed head is unreachable, because routing goes through names |
| 3 | `PUT name/<pool>/<name> = Bound{db}`, `If-None-Match: *` (or CAS from `Dropped`) | Create-only. A taken name refuses here, after nothing visible happened |
| 4 | Re-read the head. If it is not `Cold{empty}` (the unbound timer ended it), CAS the name `Bound{db} → Dropped{db}` and report failure | Closes the timer's check-then-act race: a creator never reports success on an ended database |
| 5 | Delete the timer | Hygiene |
| Timer fires | If no name binds `db`: CAS `Cold{empty} → End{end: 0}` | A creator that crashed between 2 and 3 leaves one unbound head, which ends |

#### Wake (`Cold{R}` → `Hot{S′, w′}`)

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Read the head: `Cold{R}` | S0 |
| 2 | Choose `members` by hash (§5.4). Create `due/<pool>/<h>/<t>/awake/<db>` (orphaned-awake timer, §5.5), and, when the head is `Hot{S}`, `orphan/<S>` for the segment this seal fences. `seal` creates `S′` inside the call, so no timer names `S′`: a losing waker's empty `S′` is expired by its keepers (§5.5, keeper expiry) | Hygiene timers, create-only. **Timer before decision (§5.5):** the `awake` timer exists before the CAS it covers, so a waker that wins and then crashes always leaves one. If the CAS loses, the timer is harmless: it re-reads the head when it fires |
| 3 | Genesis `S′` on the members: `writer = me`, `base = R.through + 1`, `predecessor = Root{R}`, `masking_base = R.last_masking` | S5. Nothing is appended yet (the writer rule) |
| 4 | CAS `Cold{R} → Hot{S′, me}` | **The decision.** Two wakers: one wins |
| 5a | Won: install `R` and start appending | T1 |
| 5b | Lost: fence `S′`, re-read the head and redirect to its writer | `S′` is empty (the writer rule), so its fate is hygiene |
| Orphan timer fires | Fence `S′`, then re-read the head. If the head names `S′`, leave it; otherwise `drop(S′)` | A waker paused past the timer can still win its CAS onto a fenced `S′`. Its first append is refused `Fenced`, and it seals onto a fresh segment (self-seal, §3.3 keeper loss). Liveness only |

**Wake floor:** one genesis round (about 1–3 ms across zones) plus one conditional put (about 10–30 ms). **A measurement, not a gate.** Installing the root (an S3 GET and a KMS unwrap, cached per lineage key) follows the CAS and is part of the first request's latency, not of the decision.

#### Park (`Hot{S, w}` → `Cold{R′}`)

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | The writer stops admitting writes and waits until every append in flight is resolved (acknowledged or refused) | No new position after this point |
| 2 | Flush: `FlushCut` at the writer's commit `c`, pages, keyring, `Publish`, root `R₁` with `through = c` | L4, L3 |
| 3 | Fence `S` (as writer), recover `E` | S2 |
| 4 | If `E > R₁.through` (a write that timed out was accepted by one keeper and adopted by recovery): fold `(c, E]` and write `R′` with `through = E`. Otherwise `R′ = R₁` | **S6: `R′.through = E` exactly** (§9 Q3) |
| 5 | CAS `Hot{S, w} → Cold{R′}` | The decision. A loser (a failover that fenced first) resumes nothing: the writer has stopped |
| 6 | `drop(S)` and delete the `awake` timer | Hygiene. A crash leaves the timer, which finds `Cold` and drops the segment |

#### Planned move (`Hot{S, w}` → `Hot{S′, w′}`)

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | `w` stops admitting and drains its appends in flight | — |
| 2 | Fence `S`, recover `E`, re-replicate | S2 |
| 3 | Genesis `S′` with `writer = w′` (its key digest from `w′`'s member record or a peer request), `base = E + 1` | S5 |
| 4 | CAS `Hot{S, w} → Hot{S′, w′}` | The decision |
| 5 | `w` answers `Redirect{w′}`. `w′` reads the head and starts | The writer rule |

If `w′` never starts, the head is `Hot` with a silent writer, and the next request fails it over after `q`. Cost: one fence, one genesis, one conditional put.

#### Failover (`Hot{S, w}`, `w` silent → `Hot{S′, p}`)

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | A request (or the `awake` timer) reaches candidate `p`, the first live node by `rank` | Hints only (T9) |
| 2 | `p` fences `S`. Keepers admit it only after `q` of silence | §2.6 |
| 3 | Recover `E`, re-replicate, genesis `S′` with `writer = p` | S2, S5 |
| 4 | CAS `Hot{S, w} → Hot{S′, p}` | The decision. Two candidates: one wins, the other fences its empty `S′` |

**Bound:** `q` + one fence round + one genesis round + one conditional put + install.

#### Keeper loss (self-seal: `Hot{S, w}` → `Hot{S′, w}`)

The writer sees a member down, or an append refused `Fenced` by one keeper (a partial fence by a failed fencer). It seals onto new members with itself as writer: fence `S` (as writer), recover, re-replicate to the two survivors, genesis `S′` with fresh members, CAS. **A parked database needs nothing:** it has no keeper state.

#### Restore in place to `c`

Precondition, checked before any effect: `read_floor ≤ c ≤` the head's time. Otherwise refuse `history-window`.

| Step | Operation | Safe by |
| --- | --- | --- |
| 0 | With `keep_undone{keep_as}`: run **fork** (below) of the database at its current head to a new `K`, **including binding `keep_as`**, in the same request. If the name is taken, refuse before step 1 | Fork's own steps; the restore has not begun |
| 1h | **Hot:** the writer, under its turn, stops admitting, drains, and appends `Restored{cap: c, at}` with the masking bit. `next` = the same head; no CAS | The writer is the only appender, so its turn orders the restore against every write. The masking bit moves `last_masking`, which disables exact-cut caches |
| 1c | **Cold `Cold{R}`:** write `R′`, a catalog-only root equal to `R` plus the folded record `Restored{cap: c, at: R.through + 1}`, with `through = R.through + 1` and `last_masking = R.through + 1`. CAS `Cold{R} → Cold{R′}` | One conditional put; nothing copied; nothing woken |
| 2 | Change feeds see `Restored` as a typed discontinuity | IDEAL §4 |

The name, keys, ledger, pins and descendants are unchanged. Idempotent: a repeat finds the head's last `Restored` with the same `cap` and no record after it. **Hot restore is not a fence-and-CAS seal;** §9 Q4 records why IDEAL's "seal, then append" is underspecified. **Confirmed in review (2026-12-03):** hot restore is an ordinary append.

#### Fork `P → C` at `c`

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Create timer `due/<pool_C>/<h>/<t>/fork/<C>` | Hygiene |
| 2 | CAS P's lineage manifest: add edge `{child: C, cut: c, root: pending}` | **Edge first.** GC lists edges after computing retirements (§6) |
| 3 | Choose a root `R` of `P` with `through ≥ c`. `P` cold: its head's root always qualifies. `P` hot and `c` above its newest root: ask `P`'s writer to flush | A root must cover its cut (IDEAL soundness fix 2) |
| 4 | CAS the edge: `root: pending → R` | GC knows exactly what `C` reaches |
| 5 | `PUT head/<pool_C>/<C> = Cold{ForkRoot{parent: P, root: R, cap: c, depth: P.depth + 1}}`, `If-None-Match: *`, by `adopt(C, ForkRoot, through: c, chain at c, RootBasis::Fork{parent: P, prev: R with no leaves, cap: c})`: `c ≤ R.through`, and at `c = R.through` the chain is `R`'s. The child reads `R` filtered to positions `≤ c`; it carries no leaves. `R` is `ForkFrom::Root` for a checked root, or `ForkFrom::Flush` for an awake parent's fresh flush root `F` (step 3's flush), proved by `P`'s writer seal at `F.through` and the Hot segment's continuity (at most 16 certified links, `ChainTooLong` past it) back to `P`'s last checked root: the parent is never parked. Refuse at `depth > D_fork` before step 2 | L2. C shares P's lineage key and keyrings; nothing is copied |
| 6 | Bind `name/<pool_C>/<name> = Bound{C}`, then re-check the head (as create step 4) | Create-only |
| Timer fires | Edge still pending, or no name binds `C`: CAS `C`'s head to `End{end: 0}` (or never create it) and mark the edge ended | An abandoned fork ends and is disposed of like any ended database |

A cross-pool fork stays inside one storage domain.

#### Drop

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Create timer `due/<pool>/<h>/<t>/dispose/<db>` | Hygiene; it also drives disposal |
| 2 | `seal(End{end: E})`: hot, by the writer (fence, recover, CAS); cold, CAS `Cold{R} → End{end: R.through, root: R}` | **End first** (`CONVERGENCE.md` §3 row 6) |
| 3 | CAS `name/<pool>/<name>: Bound{db} → Dropped{db}` | A request finding `End` before the name moves is answered `Gone` |
| 4 | Disposal by reachability (§6.4) | T4 |

#### Pool move `A → B` (same storage domain)

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | In `A`, as park steps 1–4: stop, flush, fence, recover `E`, root `R` with `through = E`. Cold: `R` is the head's root | S6 |
| 2 | CAS `head/<A>/<db>: h → End{end: E, successor: {pool: B, root: R}}` | **End first.** From here, every `A` node answers `Gone{rescope: B}` |
| 3 | A `B` node reads `head/<A>/<db>` and creates `head/<B>/<db> = Cold{R}` (`If-None-Match: *`) | Idempotent repair forward from the `End` value alone. IAM: `B` writes only its own prefix |
| 4 | The `B` node binds `name/<B>/<name> = Bound{db}` | Create-only |
| 5 | The control plane CASes `route/<cell>/<name>: A → B` | Until then the edge reaches `A`, which redirects |
| 6 | An `A` node CASes `name/<A>/<name> → Moved{B}` | Hygiene |

The `DbId`, lineage key and keyrings do not change: keys live under the domain and lineage. The new head is cold; the next request wakes it in `B`.

#### Declared loss (`Hot{S}` with two of three members lost)

Two of a segment's three keepers lost before a flush is a **declared loss (settled)**. **Confirmed in review (2026-12-03):** a declared loss makes a new database `D′`, a fork of `D`.

- **It needs two simultaneous zone-level failures,** because a segment has one keeper per zone: a whole zone, plus a keeper in a second zone before the writer self-seals off the first loss.
- **The exposure is at most the unflushed tail**: positions above the newest root, bounded by `U` and the flush cadence.
- A fence on the surviving minority refuses (§2.4), so nothing happens until an owner declares.

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | Operator-only step (§9 Q11). Evidence: the two lost keepers' instances are terminated, so their NVMe cannot return | Without that evidence the old quorum could return and serve (§9 Q11) |
| 2 | Choose the newest durable root `R` of `S` (`through = r`, a batch end), with the writer's batch seal there (`last = r`, the chain at `r`, `commit ≥ r`; RTDB keeps it with the root, from `Log::durable_seal` before the trim through `r`). Create `D′`'s edge in the lineage manifest, then `head/<pool>/<D′> = Cold{ForkRoot{parent: D, root: R, cap: none}}` | As fork steps 2–5 |
| 3 | CAS `Hot{S} → End{end: r, root: R, successor: {pool, D′}, lost: evidence}` by `seal(Next::End{root: R, lost: true, evidence, durable: DurableRoot{root_digest(R), r, chain, seal, last_masking}})`. The basis `Lost{genesis of S, minority certificate, evidence, durable}` proves `r` and its chain by the writer's seal under `S`'s `segment_key` alone: no surviving keeper is needed. Without a durable root of `S`, `end = base − 1` with the base chain | The CAS without a quorum fence is the declared exception to S2. A forged durable entry (another chain, another key's seal, `commit < r`, `r` not the seal's batch end, a root other than `R`) is refused (`InvalidBasis`) before anything is fenced. If the fence reaches a quorum after all, nothing is lost: the seal refuses (`NotLost`, "quorum reachable") and writes nothing, and the owner runs a normal failover of `D` instead (no `D′`, no rebind) |
| 4 | CAS `name/<pool>/<name>: Bound{D} → Bound{D′}` | Tokens and cursors of `D` answer `Gone` |
| 5 | Timer `due/…/fence/<S>` retries `fence(S)` until it succeeds or the members are gone | Hygiene, given step 1's evidence |

A new `DbId` keeps positions unambiguous: `D′` starts at `r + 1`, and nothing of `D` above `r` is ever read again.

**The documented RPO.** Under the evidence premise (step 1), acknowledged writes above the newest durable root are lost: everything in `(r .. E]` that only the lost quorum held. Everything at or below `r` survives, through `R`. Worse, the old writer may still be running against the lost members' twins it cannot tell apart, and may even acknowledge a write after the declaration; that write is lost too, because `D` is ended and nothing of it above `r` is read again. That is the RPO of a declared loss, by design; it is bounded by `U` and the flush cadence, and it is why the declaration is operator-only.

**`D′` is a fork of `D`, and erasure follows the loss (review, 2026-12-03):**
- An erasure in `D′` reaches `D`'s objects through the shared keyrings (IDEAL §6.2 step 4).
- **Erasure scope follows `End{successor, lost}` links.** `D`'s descendants count as `D′`'s descendants for erasure, whether the erase is family-wide or not. A fork of `D` taken before the loss is therefore still in scope of an erase issued on `D′`.
- **Carried over through the fork:** pins, holds, the erase ledger and the erase deadlines (`erase_by`) of `D` bind `D′` unchanged. A declared loss never shortens or drops an erasure obligation.
- IDEAL §7 is being fixed to match.

---

## 4. Fresh reads (T2)

### 4.1 The procedure (settled)

```text
fresh_read(db, query):
  t₀ ← the read begins
  loop:
    h ← head (a cached Hot is allowed; a cached Cold never is: re-read)
    if h = Cold{R}: answer at R.through from R. Done.
    if h = End{successor}: redirect; if End: Gone.
    target ← none
    loop:
      Q ← a quorum of query(h.segment) responses that were
            received after t₀, and whose members are all unfenced
          (if the first two responders include a fenced one, wait for the third)
      if no such Q can form: re-read head (no cache); continue outer loop
      if target = none: target, last_masking ← from Q
      if Q shows commit ≥ target: break
         (a quorum reports accepted ≥ target, or a piggybacked commit index ≥ target)
      wait for the writer's next append or beacon; query again
    wait until local state has applied every record ≤ target
    answer at cut = target, applying only records ≤ target
```

**The answer rule (Q1(b), agreed in review 2026-12-03).** A reader answers only on a `query` response that:
- was received **after the read began**;
- comes from a quorum whose members are **all unfenced**;
- shows **`commit ≥ target`**.

The response that confirms the commit must itself satisfy the first two conditions. A `commit` learned any other way (an earlier round, a fenced responder, a cached value) never confirms an answer.

**Why it is sound.** Any successor of `S` is installed only after a fence at a quorum `F` (S2). The confirming quorum `Q` is unfenced and meets `F`, so no fence of `S` had completed when `Q` answered, so no successor existed when the answer was confirmed. That is the only thing T2 case 3 (§7.3) needs. A response from a quorum that includes a fenced keeper is never used, so "`fenced` = any responder" (§2.5) is kept.

**Liveness.** The rule lets a reader answer through a partial fence (one keeper fenced by a fencer that then crashed) by waiting for the third member. **Writer self-seal remains the main liveness path:** a writer refused `Fenced` by any member, or unable to reach one, self-seals (§3.3), and readers then follow the new head.

- **Why a cached `Hot` is safe:** if the cached segment has been sealed, it was fenced at a quorum first, and `query` sees it.
- **Why a cached `Cold` is not:** no keeper holds anything for a parked database, so nothing would tell the reader it has woken. The re-read is one strongly consistent S3 GET. **Fresh reads never wake a database.**
- **A cold fresh read is linearizable at the GET:** while the head is `Cold{R}`, no writer exists, so the state at `R.through` is the state.

### 4.2 Accepted but uncommitted records (settled)

`target` may name a record accepted by one keeper only. If the writer then dies, a fence can recover an `E` below `target`, and that record never existed. **A reader therefore never answers above `commit`.** It answers at `target` only once `commit ≥ target`, which comes in one of two ways:
- a quorum of members reports `accepted ≥ target` (the common case: the writer sends to all three, so two responders usually agree);
- the writer's next append or beacon piggybacks a commit index `≥ target` (§2.3).

If neither ever comes, the writer is dead. The segment is then fenced, the reader sees it, and it restarts on the new head.

**Why not have keepers report only a commit index, and answer at that?** Keepers learn the commit index after the client's acknowledgement. A read at the max commit index could miss an acknowledged write (not linearizable), unless the writer waited for the commit index to reach a quorum before acknowledging, which adds a round trip to every write. Reading at `target` and waiting for `commit` keeps writes at one round trip; the wait is at most one beacon interval (about 1 ms) on a live writer.

### 4.3 Caches beneath a fresh read

An exact-cut cache at position `p` may answer a fresh read at `target` only if `last_masking ≤ p` and nothing above `p` up to `target` changes the answer (the cache applies the suffix as usual). This depends on the masking bit being bound into the leaf digest and history proofs (§2.5).

### 4.4 Non-fresh reads

A non-fresh read (`Mode::Acknowledged`, an as-of read at a past cut, a replica) does not query.

| Reader | May return |
| --- | --- |
| Any node, at its local applied position | The exact fold of a **committed prefix** of the history. Nodes apply only committed records, and committed records survive every fence. **No recency bound**: there is no lease |
| A deposed writer (fenced, but paused and unaware) | The same: a committed prefix, possibly stale by the whole time it has been deposed. Never a write it did not commit; never a write from a successor |
| Any node at an explicit past cut `c ≤` its applied position | Exact, by the read law (T3) |

**Rules that follow:**
- Every non-fresh answer reports its cut, so a client can see the staleness.
- Read-your-writes is a token: a client passes the position of its last acknowledged write, and a node below it either waits or queries.
- With no lease, the only bound on staleness is the one a client asks for by querying. Revision 3's Λ bounded it; draft 4 trades that bound for deleting every clock from safety.

---

## 5. Names, routes, members and timers

### 5.1 The registers and markers

| Key | Value | Written by | Condition | Kind |
| --- | --- | --- | --- | --- |
| `route/<cell>/<name>` | `{pool}` | The control plane only | CAS | **Hint** for nodes: a stale route costs a redirect (`Gone{rescope}`). Authority for the edge's first hop |
| `name/<pool>/<name>` | `Bound{db, share, read_fanout}` \| `Dropped{db}` \| `Moved{pool}` | Nodes of `<pool>` | Create-only to bind; CAS to change | Authority for the binding within the pool |
| `member/<pool>/<ring>/<node>` | `{zone, addr, key_digest, formats, state: Serving \| Draining, expires_at, cache, peer_cache, utilization}` | That node | Own key | Hint (T9) |
| `keeper/<cell>/<zone>/<ring>/<keeper>` | `{addr, formats, state: Serving \| Draining, expires_at, free}` | That keeper | Own key | Hint (T9) |
| `due/<pool>/<hh>/<due_at>/<kind>/<id>` | `{kind, db, segment?, armed_by}` | Nodes of `<pool>` | Create-only; deleted when done | Timeliness only |

- **Names are scoped to their pool** (IDEAL soundness fix 4). A pool can bind only its own names; the route decides which pool's binding the edge uses. This closes revision 3's limit 17 ("names are writable cell-wide").
- **Name states are three, and none is an intent.** End-first ordering plus create-only binding replace `Creating`, `Dropping`, `Salvaging`, `Moving` and the lifecycle due item (§8).
- **`share` and `read_fanout` live on the name record**, which is control state outside the fold (IDEAL §3).
- **`<ring>`** is `hex(H(rank_id))`, so a listing reads the ring in order (§5.3).

### 5.2 IAM prefix confinement

| Prefix | Write | Read |
| --- | --- | --- |
| `head/<pool>/` | Node role of `<pool>`, conditional puts only | Node roles of the domain (pool moves and forks read another pool's head) |
| `name/<pool>/` | Node role of `<pool>` | Edge; node roles of `<pool>` |
| `route/<cell>/` | Control plane only | Edge; node roles of the cell |
| `member/<pool>/` | Node role of `<pool>` | Edge; node roles of `<pool>` |
| `keeper/<cell>/` | Keeper role | Node roles of the cell |
| `due/<pool>/` | Node role of `<pool>` (create, delete) | Node role of `<pool>` |
| `data/<domain>/`, key home | Node roles of the domain's pools | Same |

Within a pool, IAM cannot tell one node from another, so any node of a pool can write any member record of that pool. Member records are hints, so this costs at most misrouting (T9).

### 5.3 Bounded `rank`

- `rank(db, members)` runs over a **bounded candidate list**: the first `k` (about 8) members clockwise from `H(db)` on a consistent-hash ring of the pool's members, then ordered by rendezvous score among those `k`.
- **Reading it is O(k):** `ListObjectsV2(prefix = member/<pool>/, start-after = member/<pool>/<hex(H(db))>, max-keys = k)`, with a second list from the start if it wraps. S3 listings are strongly consistent.
- **Filters:** `Serving`, `expires_at` in the future by the reader's clock, and able to read the database's format.
- **Routing and failover therefore read O(k) member records, never the whole pool,** so a pool grows to any number of nodes.
- The edge and nodes cache the ring. **A stale ring costs only a redirect, never safety** (T9): the head names the writer, and only a seal changes it.

### 5.4 Keeper selection

- A segment's members are the first keeper in each of the three zones by rendezvous `H(segment nonce, keeper)` over `keeper/<cell>/<zone>/` records, skipping `Draining`, expired and full keepers. There is no central roster.
- **Members are fixed in the genesis.** A dead or wrong pick costs a failed genesis and a retry with the next keeper, never safety.
- A keeper refuses a genesis past its quota (`Full`). That refusal is admission, not an error.
- **Keeper drain:** a keeper marks itself `Draining`. Each writer with a segment on it self-seals onto fresh members at a paced rate. The keeper exits when it holds no unfenced segment.

### 5.5 Timers

- **Create-only markers** under `due/<pool>/<hh>/`, where `hh` is a hash prefix of the id, so listing parallelizes across S3 partitions. The runner for `hh` is `rank(hh, members of pool)[0]`.
- **A timer never seals and never acts outside its pool.** It either acts on its own hygiene (fence or drop an orphan segment), or sends a request into its pool, where a node does the act under §3.2.
- **Timer before decision.** Any due marker that covers a decision is created **before** that decision's CAS. A crash right after a winning CAS then always leaves the timer that cleans up after it. A timer whose CAS lost is harmless, because every timer re-reads the head before acting.
- **Kinds:**

| Kind | Armed at | On fire |
| --- | --- | --- |
| `orphan/<S>` | Before any seal over `Hot{S}` (failover, takeover, self-seal) | Fence `S`; re-read the head and fail over if it still names `S`. A sealed `S` is not dropped: it is the tail of the failover above it |
| *(keeper expiry)* | Keeper-local, no timer | A segment with zero records and no append since genesis for an idle period of **hours** (≫ `q`) is dropped, leaving a tombstone `{id, fenced: true, accepted: base − 1, commit_seen, last_masking}`. Replaces `orphan/<S′>`. Bounded by activity (L9). A writer that meets `NotFound` or the tombstone on its first append treats it as `Fenced` and self-seals; no data is at risk since `E = base − 1` |
| `awake/<db>` | Before a wake's CAS (timer before decision) | Re-read the head. `Hot` and the writer silent: request failover then park. Writer alive: re-arm later (a new key), delete this one. Not `Hot` (the wake lost, or the database parked or ended): delete it |
| `unbound/<db>`, `fork/<C>` | Before create or fork | §3.3 |
| `dispose/<db>` | Before a drop | Disposal (§6.4) |
| `fence/<S>` | Declared loss | Retry `fence(S)` |
| `erase/<lineage>/<id>` | At the `Erase` record | Erasure job up to the keyring step (out of scope here) |
| `pin/<db>/<name>` | At a pin | Expire it within `W_max` |

- **A lost or late timer** only makes the work late, never wrong: every act re-reads the head or the manifest it depends on.
- **Background work grows with activity** (L9): every timer is armed by an act (a wake, a create, a drop, an erase), never by a scan over databases.

### 5.6 Recovery cost after a zone loss

**Stated:** recovery time ≈ (databases awake on the lost nodes ÷ surviving nodes) × per-wake cost, paced by admission.

- The per-wake cost is fence + genesis + one conditional put + install. KMS unwraps happen **once per lineage key**, cached per node, never once per database.
- **Example** (illustrative, to be measured): 300 nodes, 100 lost, 2,000 awake databases per node. That is 200,000 failovers over 200 survivors, 1,000 each. At about 50 ms per wake and 32 in flight per node, about 1.6 s after `q`.
- **A second storm runs beside it.** Every hot segment has one member in the lost zone, so every awake database in the cell keeps writing on 2 of 3 and self-seals onto fresh members. That is one conditional put per awake database, paced behind failovers. It is needed for durability (§3.3 declared loss), not for availability. See §9 Q8 for the S3 rate this implies.

---

## 6. GC by reachability

GC replaces the reclamation ledger, grants, root leases and the collection grace. Only what authority and parking need is specified here.

### 6.1 Facts GC relies on

| Fact | Source |
| --- | --- |
| A root lists its files, and each root names the files it retired relative to its predecessor | Storage (unchanged) |
| **A retired file never reappears** in a later root of the same database | Storage invariant; a gate |
| The current root of a database: `Cold{R}` → `R`; `Hot` → the newest root object of the db (`data/<domain>/<db>/roots/<through>`, found by listing); `End{root}` → that root | Head + listing |
| Fork edges live in the lineage manifest, written by CAS, edge before root | §3.3 fork |
| Every uploaded file carries a **tenure tag** `(db, segment)`: the segment of the writer that created or commissioned it | Storage |
| A reader that finds a file missing restarts on the newest root | T3 |
| **Root before Announce.** A root object is written before the `Publish`/`Announce` record that names it is appended. A crash in between leaves only an orphan root, which tenure tags collect (§6.3); an announced root always exists | Storage (writer seam) |

### 6.2 The order

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | **Compute retirements** of database `D`: files in some earlier root of `D` and not in its current root `R_now` | Retired files never reappear |
| 2 | **Then list the fork edges** of `D`. **If any edge is `pending`, stop:** GC of `D` waits until the fork timer resolves it | **Edge before root, retirements before edges:** a fork that creates its edge after step 2 chooses its root after that, so its root is at least `R_now` and holds no retired file. A fork whose edge step 2 sees has named its root, or is pending |
| 3 | Delete a retired file that no current root of `D` or of any descendant reaches. Descendants are found through edges, recursively through ended databases | T4 |
| 4 | Puncture each deleted object's subtree in its keyring (reference: erasure spec) | — |
| 5 | Delete a keyring once all its objects are gone | — |

### 6.3 Never-published files (tenure tags)

A file whose tag is `(D, S)` and that no root names is deleted only when **both** hold:
- the head of `D` no longer names `S`, and `S` is fenced (the tenure has ended); and
- **`D`'s current root has `through ≥ E(S)`.**

The second clause is required. A `Publish` committed on `S` before the fence names the file in the log; the successor folds that record and names the file in its next root. Deleting on "tenure ended, in no root" alone would lose it (§9 Q12).

### 6.4 Disposal of an ended database

- An ended database's files and keyrings go once no live database reaches them, through the same steps. Its `dispose` timer drives the work and re-arms while descendants still reach files.
- A file still reached by another live database stays, and an incident names that database.
- If an erasure condemned a file, it goes by that erasure's `erase_by` (reference).

### 6.5 What T4 needs

Edge before root; retirements before listing edges; pending edges block GC; tenure tags with the `through ≥ E(S)` clause; readers restart on a missing file. **No clock and no grace.**

---

## 7. Theorems T1 and T2

### 7.1 A model sketch

| State | Meaning |
| --- | --- |
| `head : Value × Version` | The register |
| `keeper[k][S] = {genesis, log, accepted, commit_seen, fenced, last_masking}` | Per keeper, per segment |
| `chain` | The sequence of head values `h₀, h₁, …` in CAS order |
| `acked` | The set of `(S, p)` a writer acknowledged |
| `history` | The concatenation over `chain` of each segment's records `(base .. E]`, with each `E` read from the next head value, and the records folded into each `Cold` root |

**Actions:** `Genesis`, `Append`, `Accept` (per keeper), `Ack`, `Beacon`, `Fence` (per keeper, with the §2.6 admission), `Repair`, `CAS`, `Query`, `Answer`, `Crash` (any process, any time), `Pause` (any process, any duration), and `Lose(k)` for keepers.

### 7.2 T1: one writer at a time

**Statement.** For each database:
- (a) every acknowledged record `(S, p)` is in `history`: `S` is in `chain` and `p ≤ E(S)`, or `S` is the current head's segment;
- (b) `history` is a single sequence: no two segments of `chain` share a position;
- (c) no record accepted by a keeper after that keeper's fence counts toward the record's commit, and every record committed on a sealed segment `S` is at or below `E(S)`. (A record *can* still commit on a fenced segment, after the successor's CAS, from unfenced members; it is then `≤ E`, so it is in `history`. Do not test that a writer cannot ack after a quorum fence.)

**Premises:** L1 (keepers admit appends only from `genesis.writer`, and never after `fenced`); L2 (`A-obj-cas`); S2 (fence at a quorum, recover, re-replicate, before CAS); S5 to S7 (`base = E + 1`, `through = E`); the writer rule (no append before the writer's own CAS); quorum intersection (any two 2-of-3 subsets meet).

**Sketch.**
1. **The chain is a sequence:** L2 orders head values, and each CAS names its predecessor's ETag.
2. **Each `E` is fixed once:** it is written into the next head value. Re-replication puts `(base .. E]` on a quorum before the CAS, so the successor can read it.
3. **(a):** an acknowledged `(S, p)` is accepted by a quorum `A`. The seal that replaced `S` fenced a quorum `F`; `A ∩ F ≠ ∅`, and that keeper accepted `p` before it was fenced (a fenced keeper accepts nothing), so `max accepted over F ≥ p`, so `E ≥ p`.
4. **(b):** `base(S′) = E(S) + 1` (S5), and a `Cold` root has `through = E` (S6). Positions are written once per segment.
5. **(c):** a fenced keeper accepts nothing more, so only records it accepted before its fence count. Any record committed on `S` was accepted by a quorum `A`; the seal's fence certificate covers a quorum `F`; `A ∩ F` holds a keeper that accepted it before fencing, so its signed `accepted ≥ p`, and `E = max accepted over F ≥ p`. Counterexample to the stronger claim: `k1` fenced; `k2` accepts 1, then fenced; `k3` accepts 1; position 1 is on `{k2, k3}` and may be acked after the CAS, safely, as `E ≥ 1`.
6. **Fence certificate (TLA+ gap, 14 steps without it).** Batch seals do not protect `E`: a buggy fencer could record `E` below a fenced keeper's `accepted` and CAS `Cold`/`End`, losing an ack. Each keeper signs its `Fenced{segment, accepted, chain at accepted}` reply with its keeper key; every seal's next value (Hot genesis, `Cold`, `End`, `adopt`) carries a quorum of signed replies, and `E` (or `through`) must equal their max `accepted`, with the chain matching. The successor writer, history-proof verifiers and the pool-move receiver check it. Declared loss carries a minority certificate plus evidence.

**Declared loss** is the one CAS without S2. T1 holds through it only under its precondition: the lost members are destroyed, so `S` can never again reach a quorum.

### 7.3 T2: fresh reads are linearizable

**Statement.** A fresh read `r` invoked at `t₀` and answered at `t₁` returns `fold(history ≤ x)` for some `x` such that:
- (i) `x ≥` every position acknowledged before `t₀`;
- (ii) every record `≤ x` is committed, and so is in `history` forever;
- (iii) reads are monotone: a read invoked after `r` returned answers at some `x′ ≥ x`.

**Premises:** T1; fence before CAS; quorum intersection; `fenced` is any responder; `target` is the max accepted; the reader answers only when `commit ≥ target`, confirmed by a response received after the read began from an all-unfenced quorum (§4.1); a cached `Cold` is never used; `A-obj-cas` (a strongly consistent GET); the root rule (a root is exact at its `through`, L4).

**Sketch.** Let `w` be acknowledged at `(S_w, p)` before `t₀`, and let `S_r` be the segment the reader answers from.
1. **`S_r = S_w`:** the reader's quorum `Q` answered after `t₀`; `w` is on a quorum, so some responder has `accepted ≥ p`, so `target ≥ p`. It answers at `target`.
2. **`S_r` later in `chain` than `S_w`:** `E(S_w) ≥ p` (T1a), and the reader's state starts at `base(S_r) − 1 ≥ E(S_w)`.
3. **`S_r` earlier than `S_w`** (a stale cached `Hot`): `S_w` was installed by a CAS after a fence of `S_r` at a quorum `F`, and that completed before `w` committed, so before `t₀`. Every quorum that answers after `t₀` meets `F`, so it includes a fenced keeper, so no all-unfenced quorum can confirm. The reader re-reads the head and does not answer from `S_r`.
4. **`Cold{R}`:** read by a strongly consistent GET at `t ≥ t₀`. Every segment before `R` in `chain` was sealed into `R` with `through = E`, so `R.through ≥ p`.
5. **(ii):** the reader answers only at `commit ≥ target`, and committed records survive every fence (T1a).
6. **(iii):** `r`'s `x` was committed before `t₁`; a later read is invoked after `t₁`, so by (i) applied to "committed" (a committed record is on a quorum), `x′ ≥ x`.

**A partial fence** (one keeper fenced by a fencer that then crashed) makes `fenced = true` without a successor. T2 is not affected. Liveness is kept by writer self-seal and by the answer rule, which lets a reader wait for an all-unfenced quorum (§4.1, §9 Q1, resolved).

---

## 8. Diff against revision 3

### 8.1 Concepts

Fates: **Deleted**, **Replaced by …**, **Kept**.

| Revision 3 concept | Fate | Replaced by / note |
| --- | --- | --- |
| Λ, the serving lease | **Deleted** | Fresh reads query (§4.1). Non-fresh reads have no recency bound (§4.4) |
| `q_W` as a safety parameter, `Q_cell ≥ Λ/(1−ρ)` | **Replaced by** `q` | Writer silence, liveness only, checked per keeper for a non-writer fence (§2.6) |
| `claim(kind)`, `release(to)`, `Guard`, `expect` | **Replaced by** `fence` + `seal` | Planned move = seal to `Hot{S′, w′}`; park = seal to `Cold` |
| Committed vs accepted release (CONTRACT §10 says committed; SPEC rev 3 says accepted; the code follows SPEC) | **Moot** | Claim and release are deleted. No code change |
| `Writer` and `Custody` tenures, epochs, ballots | **Replaced by** the segment writer key | One writer per segment, no epochs inside a segment |
| The steward (role and certificate) | **Deleted** | Nothing to keep custody of |
| Custody (claim, extend, release of parked heads); the custody window | **Deleted** | A parked database has no keeper state |
| The keeper roster as authority (`Enroll`, `Retire`, `create_floor`, `place`) | **Replaced by** self-advertised `keeper/` hints and hash selection | Members fixed in genesis (§5.4) |
| `create.rs` counting `NotMember` toward `supersedes` (I7 says `Expired` only) | **Note only** | Revision 3 create logic; it goes with seal-based create |
| Signed time, `stamp`, L1-T, the anchor journal, `A-anchor` | **Deleted** | Time is folded (L4). No clock in safety |
| `extend` (pool moves, cell moves, keeper loss) | **Replaced by** `seal` | Keeper loss = self-seal; pool move = `End{successor}` + new head |
| `head_lin` and its `holder_node`, `released`, `released_to` | **Replaced by** `query` + the head register | The head names the writer |
| The DynamoDB P4 table | **Deleted** | S3 registers and markers (§5.1) |
| — `route#<pool>#<inc>` (holder-written route hint, `quarantine`) | **Replaced by** `route/<cell>/<name>` (control plane) + `rank` + the head's writer | Quarantine deleted: poison leaves no stored state |
| — `member#<pool>#<node>` | **Replaced by** `member/<pool>/<ring>/<node>` | Ring-keyed for O(k) reads |
| — `worker#<domain>#<node>` | **Deleted** | Compaction runs on pool nodes |
| — `due#<domain>#…` and the `due` index | **Replaced by** `due/<pool>/<hh>/…` create-only markers | Never seal |
| — `name#<name>` (cell-wide) | **Replaced by** `name/<pool>/<name>` | Pool-scoped (closes limit 17) |
| Name states `Creating`, `Dropping`, `Salvaging`, `Moving` (and the deleted `Restoring`); rule R7; lifecycle due items; T7, T13 | **Deleted** | End-first plus create-only binding; three name states (`Bound`, `Dropped`, `Moved`) |
| The LK reconciler (`roster`, `custody`, `deploy`, `drill`) | **Deleted** | `roster` → hints; `custody` → nothing; `deploy` → keeper drain by self-seal (§5.4); `drill` → an operations job outside the design |
| The RT reconciler (`deadlines`, `drill`) | **Deleted** | Timers run by pool nodes by `rank` (§5.5) |
| `activate` (A1–A9), ingress verdicts | **Replaced by** edge `rank` + redirect + wake/failover seals | The edge is a stateless layer-4 service |
| The reclamation ledger (P4 register object) | **Deleted** | GC by reachability (§6) |
| Grants, `GrantIssued`, `End(dispose)` as the final grant | **Deleted** | Reachability needs no grant |
| Root leases, read sessions | **Deleted** | Restart on a missing file |
| The collection grace | **Deleted** | No clock in GC |
| Recovery roots (K = 2) | **Deleted** | The history law: the current root answers every cut ≥ floor |
| The archive: durability role, `H_arch`, read-through, archive `hint`, archive collector | **Deleted** | Change feeds read the write-batch history plus the segment. Two of three keepers lost = declared loss (§3.3) |
| `ack_after_archive`, `Durability::Archived`, `View.archived` | **Deleted** | — |
| `Hold`s beyond `W_max`; paid holds | **Deleted** | Pins expire within `W_max`; long-term snapshots are parked forks |
| Erasure obligations as due items (`Owed`, `ObligationSet`, `tend`, `COVER`, commit-time arm, `WakeLaggards`) | **Replaced by** `erase/` timers on pool nodes driving the keyring step | No database wakes for erasure |
| `DescendantWaker`, `PoolWaker`, erasure notices, `erase_pull`, `detach` | **Deleted** | Shared keyrings reach every fork (reference) |
| The `Config` record (`share`, `read_fanout`) | **Replaced by** fields on `name/` | Control state stays out of the fold |
| `FormatFloor` record | **Replaced by** the L8 pool format gate | Members advertise formats |
| Declared-loss salvage (`Lineage` record, `Salvaging`) | **Replaced by** `End{successor, lost}` + a fork successor | §3.3 |
| `end(size, dispose)` | **Replaced by** `seal(End{…})` | — |
| P5 destroy of whole generations; key buckets as P5 | **Replaced by** the key home and GGM puncture | Reference only |
| Key retirement (U18) | **Deleted, intended** | Replaced by epoch keys in phase 4. **Do not restore the dead code** |
| `T_lifecycle`, `T_detach`, `D_destroy`, `quarantine_TTL_max` | **Deleted** | — |
| `Record{bytes, masking}`, `View.last_masking`, `masking_base` | **Kept** | Becomes `query.last_masking` |

### 8.2 What survives (the reversal is confined to authority and control)

| Survivor | Where it lives in revision 4 |
| --- | --- |
| **The fold, the read law and its filters** (floor, definitions, fork cap, restore cap, erase ledger, custody, missing key) | Unchanged (IDEAL §3–§4) |
| **The read floor and `FlushCut`** | Unchanged. Park's flush and the pool move's flush are ordinary `FlushCut`s |
| **The masking bit** (CONTRACT §5a) | `Record.masking`; `query.last_masking`; `masking_base` in genesis and roots. Being bound into the leaf digest and history proofs (fix in flight); §4.3 depends on it |
| **`ForkBasis.cap`** | Moves from the segment genesis to the head: `Cold{ForkRoot{parent, root, cap, depth}}` |
| **In-place restore** (`Restored{cap, at}`, `keep_undone`) | §3.3, plus `keep_as` bound in the same request (closes the cutover's `keep_undone` gap) |
| **Erasure obligations up to the keyring step** (`Erase` record, the filter, footprint, successors) | Unchanged up to the keyring; driven by `erase/` timers instead of wakes |
| **Cell-scoped roles and the CA** (`rtdb.<cell>.<role>`, `urn:logkeeper:pool:*`, the issuance function, renewal in place over a fixed key) | Kept. The `steward` and `reconcile` roles go; `ingress` becomes the edge |
| **The zone peer cache** (`RosterPeers`, `cache` lifetime id, `rank_id`) | Kept, reading `member/` records instead of `member#` items |
| **The history window** (`HistoryWindow` record, `W_max` = 35 d, readable floor) | Unchanged |
| **Fork depth** (`D_fork` = 8) | Kept; carried in `ForkRoot.depth` instead of `NameItem.depth` |
| `Scope{cell, pool}`, `NodeIdentity`, `Keepers::renew` | Kept |
| `rank` and `candidates` | Kept, bounded to the ring (§5.3) |

---

## 9. Soundness questions

Each names a gap in IDEAL draft 4 and the resolution this file proposes. Q-numbers are stable for review. The design partner's review of 2026-12-03 resolved the questions in §9.1; those in §9.2 stay open.

### 9.1 Resolved (agreed in review, 2026-12-03)

| # | Question | Finding | Agreed resolution |
| --- | --- | --- | --- |
| Q1 | **Partial fence livelock** | A fencer that fences one keeper, then crashes, leaves `S` live on the other two: the writer still commits. With `fenced` = any responder, every reader whose quorum includes the fenced keeper restarts forever while the head still names `S`. Worse if the writer is partitioned from that keeper: it never sees `Fenced` | (a) A writer refused `Fenced` by any member, or that cannot reach one, self-seals (§3.3). **This remains the main liveness path.** (b) **Tightened:** a reader may answer only on a `query` response that was received after the read began, comes from a quorum whose members are all unfenced, and shows `commit ≥ target`. The check that confirms the commit must itself come from an unfenced quorum. **Proof:** any successor needs a fenced quorum, which intersects this one, so no successor existed when the answer was confirmed (§4.1, §7.3 case 3). "`fenced` = any responder" is kept |
| Q3 | **Park-flush ordering** | IDEAL says "flush first so the recovered end equals `root.through`". A write that timed out may be accepted by one keeper and then adopted by recovery, so `E > root.through`. A park that CASes anyway loses a record the fence adopted | Drain appends in flight, flush, fence, and **if `E > R.through`, fold `(R.through, E]` into a second root** before the CAS (§3.3 park step 4). S6 requires `through = E` exactly |
| Q4 | **Hot restore is underspecified** | IDEAL: "seal the current segment, append `Restored`, set head". After a fence, nothing can be appended to `S`; the text does not say where `Restored` goes | **Confirmed:** hot restore is an ordinary `append(Restored)` by the writer, under its turn, with no seal. Cold: a CAS to a catalog-only root holding `Restored` (§3.3) |
| Q6(d) | **Two members in one zone** | Rendezvous over stale hints can pick two keepers in one zone | Keepers refuse a genesis without three distinct zones (the zone is in the keeper's own certificate). (a)–(c) stay open (§9.2) |
| Q7 (ordering) | **The reseal storm after a zone loss** | After one zone loss, every awake segment runs on 2 of 3 until it self-seals, and the reseal storm (§5.6) stretches that window to minutes for the last databases in the queue | Order the reseal storm by unflushed bytes, largest first. The measurement stays open (§9.2) |
| Q8 | **S3 conditional-put latency and rate** | Accepted: one conditional put per wake and park (10–30 ms, a measurement). The rate is the real limit: a zone loss costs one put per awake database in the cell (failovers plus reseals). An S3 prefix starts at about 3,500 writes/s and splits only after sustained load | Shard the key: `head/<pool>/<hh>/<db>`, keeping the pool first for IAM (§3.1). Pace reseals behind failovers by admission. Treat `SlowDown` as a queue, not a failure |
| Q9 | **What "commit" means in `query`** | Settled: `target` and `commit` are separate (§2.5). Remaining: an idle writer must send beacons, or readers wait up to `q` for `commit` to cover `target` | Beacon within β of each commit; an idle writer beacons at an interval of at most `(q − d_max)/2`, default `q/3` (§2.3) |
| Q11 | **Declared loss without a fence** | The `End{lost}` CAS breaks S2. If the lost keepers come back (a partition, not a death), the old writer could commit on `S` again, and a reader with a cached `Hot{S}` would see an unfenced quorum: a stale read | Precondition: termination evidence (the lost keepers' instances are terminated, so their NVMe is gone). **Declaring a loss is operator-only.** A `fence/` timer retries the fence. Partition without termination is not a loss: wait |
| Q12 | **Tenure-tag GC loses published files** | "A never-published file whose tenure has ended is deleted" (IDEAL §5). A file named by a `Publish` committed just before the fence is in no root yet; the successor's next root will name it | Delete only once the current root has `through ≥ E(S)` (§6.3) |
| Q13 | **Pending fork edges** | "Edge first, then choose the root": between the two, GC knows the edge but not the root it protects | The edge records its root by a second CAS; **pending edges block GC** of the parent; the fork timer resolves abandoned edges (§6.2) |
| Q16 | **Finding the root of an awake database** | `Hot` does not name a root, but GC and fork need the current one | Roots are objects `data/<domain>/<db>/roots/<through>`; the newest is found by one listing |
| Q17 | **`masking_base` across parking** | A segment created on wake needs `last_masking` at `R.through`, and a cold fresh read needs it for caches | Roots carry `last_masking` (`RootRef.last_masking`) |
| Q18 | **Unconditional writes by a bug** | IAM grants `PutObject`, which also allows an unconditional overwrite of `head/` or a create-only key | A bucket policy requiring conditional headers on those prefixes (§3.1), plus a code gate: only the register module issues puts there |
| Q20 | **Epoch keys and idle awake databases** | An awake database that never flushes keeps an old epoch on its keepers, so its epoch key cannot be deleted | A writer flushes and trims at least once per epoch (§2.9) |

### 9.2 Open

| # | Question | Finding | Proposed resolution |
| --- | --- | --- | --- |
| Q2 | **Wake races** | Settled: the writer rule makes a losing waker's segment empty, so orphans are hygiene. Remaining: an orphan timer can fence `S′` before a paused waker wins its CAS, giving `Hot{S′ fenced}` | Liveness only: the waker's first append is refused `Fenced`, and it self-seals. Keepers keep a tombstone `{fenced, accepted}` for a dropped segment, so a late CAS never names a segment whose end is unknown |
| Q5 | **Fence without leases; a deposed writer's reads** | With Λ gone, a paused, deposed writer serves non-fresh reads from a committed but arbitrarily stale prefix. Revision 3 bounded that by Λ | Stated, not fixed: non-fresh reads report their cut; read-your-writes is a token; anything that needs recency queries (§4.4). Even the writer pays one keeper round for a fresh read, unless an append it issued after the read began came back from an unfenced quorum |
| Q6(a)–(c) | **Keeper selection by hash with fixed membership** | (a) New keepers get only new segments, so the load evens out only as segments churn. (b) Hints can name dead keepers; a genesis then fails and retries. (c) An in-scope process chooses members and could concentrate segments | (a) Writers may self-seal for balance at a paced rate. (b) Retry with the next keeper. (c) Keeper quota (`Full`). (d) is resolved (§9.1) |
| Q7 (measurement) | **Losing the archive's durability role** | Settled: two of three keepers lost before a flush is a declared loss. It needs two simultaneous zone-level failures; the exposure is the unflushed tail, bounded by `U` and the flush cadence. The storm ordering is resolved (§9.1) | Measure the 2-of-3 window at fleet size. A per-database `ack after flush` mode can replace `ack_after_archive` if a product needs it. Required test: a fence on a surviving minority refuses rather than truncates (§2.4) |
| Q8 (measurement) | **The storm's S3 rate** | The key layout and pacing are resolved (§9.1) | Measure the storm in the simulator at fleet size |
| Q10 | **Pool move across IAM prefixes** | IDEAL: "`seal(End{successor in B})`, create B's head". An `A` node cannot write `head/<B>/`, and B's head needs the root | `End` carries `successor.root`. A `B` node creates `head/<B>/<db>` from it, reading A's head with domain-wide read (§3.3). Repair forward from `End` alone |
| Q14 | **Orphaned awake databases** | A writer dies, no request arrives, and the database stays `Hot` with keeper state forever, against scale to zero | The `awake/<db>` timer, created before the wake CAS (§3.3, §5.5). Armed by activity, so it fits L9 |
| Q15 | **Fork of an awake parent above its newest root** | IDEAL says the parent is not woken. If `c` is above the newest root, the parent's writer must flush; if that writer is dead, the parent must fail over first | Stated: a fork reads a root and wakes nothing when `c ≤` the newest root's `through` or the parent is cold. Otherwise it costs a flush, or a failover and a flush |
| Q19 | **Silence at "every keeper of the quorum"** | A writer cut off from one keeper looks silent there, so a fencer can fence that one keeper, and partial fences repeat | Q1(a): the writer self-seals off a keeper it cannot reach, so a one-keeper partition costs one self-seal, not repeated partial fences |

---

## 10. Deletion gate

Agreed in review, 2026-12-03. Deleting revision 3 machinery waits on tests, not on this document's adoption alone.

| Scope | Proceeds when |
| --- | --- |
| **Logkeeper's revision 3 deletions** (§8.1) | These tests are written **and pass**: **T1** (one writer at a time, §7.2); **the empty loser** (a losing sealer's segment holds no record, §3.2); **T2** (fresh reads are linearizable, §7.3); **the minority fence refuses** (§2.4); **partial-fence liveness** (one keeper fenced by a crashed fencer: the writer self-seals and readers answer, §4.1, §9 Q1) |
| **RTDB phase-3 and storage deletions** | The matching tests are written, under the owner's rule of no builds until the final pass |
| **Terraform** | `.tf` edits only. `apply` needs operator sign-off |
