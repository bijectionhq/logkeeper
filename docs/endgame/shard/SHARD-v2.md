# SHARD-v2: one version line, one database per shard

> RTDB design record. See the [Logkeeper owner feed specification](../SPEC.md#11-pool-change-feed)
> and [consumer contract](../CONTRACT.md#7-owner-feed) for the Logkeeper boundary.


Status: **adopted by the owner on 2026-12-09**, who ordered its implementation end to end on RTDB main. SHARD-v2 replaces the parts of SHARD-v1 it names. Everything else in SHARD-v1 stands, including the §0–§5 model and the §13 as-built record. N = 1 is unchanged.

Origin: three independent designers reviewed SHARD-v1 as implemented. Over five rounds they wrote independent reviews, settled their disagreements, and signed off. All three signed rev 3. Two splits that remained were decided by a ruling, marked **[ruling]**. Tags (A), (B) and (C) name the designer behind an edit. Section numbers in parentheses, such as "(§7)" inside §1, refer to SHARD-v1 where they name a SHARD-v1 concept.

## 1. What stays from SHARD-v1

- Home's sequencer grants `(version, time)` per batch, on arrival. There is one version line, with early binding. Shards write version-monotone streams. `Version` and `Lsn` stay distinct types.
- Also kept:
  - global-record placement (§7), with the narrowing below;
  - epochs (V9);
  - place-prefixed iids;
  - per-shard catalog roots with a split frontier/through;
  - receipts at the anchor;
  - undeclared tables at HOME;
  - E-WINDOW's principle that no decision reads a clock.
- **A13 is kept** (A). A shard stamps home's global records at their own version `vg`, and claims compare against home's versions. That is about the version line, not stage 1.
- **A21 is kept** (A), with its shipping step now going to per-shard databases:
  - a possibly-landed home global keeps gating until recovery reads it back;
  - retention-only globals are shipped and don't gate;
  - a resumed home covers its adopted frames.
- **Unchanged:** flush, park, wake, fork, restore, split and merge (A).
- **A20, restated for `Xact`** (C, blocking; wording A). The gate starts when the global's version `vg` is assigned. The global's append waits until every `Xact` below `vg` is decided. A `Place` that involves a participant waits for that participant's open `Xact` (A). Without this, a `Restored{cap=400}` at 502 could commit while `Xact(500)` is still open on a non-home coordinator. `Xact(500)` would then commit everywhere above the cap.
- **No per-shard block leases**: they break strict serializability. There is one grant order. The sequencer runs as its own task, so a hot HOME table can't delay grants. Home has a warm standby that tails home's log.

## 2. Storage: one Logkeeper database per shard; stage 1 is deleted

- Every shard owns its own Logkeeper database, home included. Stage 1, where streams were multiplexed into home's log, has no production role. The testkit runs stage 2 over in-memory logs.
- **Deleted:**
  - A1;
  - A10 (home folding every stream's witnesses);
  - A19;
  - the shared-log trim of §8 (TrimLedger, TrimGate, the 2U bound);
  - home's role as a multi-stream appender.
- The first split creates the new shard's database. That is the only cost stage 1 used to avoid.

## 3. Completeness: the home `Mark`; idle markers are deleted

- **Record:** `Mark{w, lease_v, lease_t, last_grant: Delta | Full}` in home's stream. `through_t` is dropped because it overlapped `lease_t` (A).
  - A delta lists only the shards whose `last_grant` changed since the last Mark.
  - A full Mark lists every shard. Every K-th Mark is full, and so is the Mark folded into each home root checkpoint, so a reader starting at a root never scans back to genesis (A, B, C).
- **Participants owe versions** (A, B; the gap all of them found). `last_grant_s` counts every version at which s owes a record, including a version where s is an `Xact` participant. At `(v, v+1)` the sequencer lists each predicted participant in the Mark delta at v. A participant that is idle otherwise therefore can't look complete before its copy of `Xact(v)` lands.
- **Written when:** home folds the Mark into its own batch, coalesced to one append per keeper round. It writes one:
  1. on demand, when a reader or a feed asks;
  2. at lease extension;
  3. as a backstop, every `mark_backstop` (default 100 ms, tunable), only while a follower or feed is attached and some grant is unaccounted for.

  **[ruling]** The backstop stays. A pool node that can't reach home has no other way to advance. The "attached" state is a lease-like registration that home tracks, and it expires (B's note, accepted).
- **Never written** while home is idle, or at N = 1.
- **Reader check, V5′** (C, B: one text). Take the earliest durable Mark with `w ≥ v`, plus the latest full vector at or before it. Read the vector from the root of roots if home's log is trimmed. Shard s is complete through v iff:
  - s has a frame at or above `min(last_grant_s, v)`, or is fenced past it. A participant's copy at u counts as its frame at u.

  Every participant, or its successor under X6, writes a copy at every version u it owes. The copy is the `Xact` copy, the `Refuse` copy, or a `Void` copy when u was voided (C, rev 3). So one clause is enough. There is no "coordinator fenced, therefore complete" shortcut. Without that rule, a participant's unframed plain grant below a voided u could land after a reader had already passed it (C's and A's round-5 finding). The check is conservative when `last_grant_s > v`. A frame at g proves s complete through g, by monotonicity.
- **Feed latency:**
  - with an ask: one keeper round after the ask, plus the slowest active shard's lag;
  - without one: at most `mark_backstop` plus one round.
- **Deleted:**
  - shard-written idle markers;
  - the IdleMarker section;
  - the marker table and MARKERS_KEPT;
  - the marker timer each shard runs;
  - A7;
  - A12 (invisible marker versions);
  - `prev_s`.

## 4. Cross-shard: one `Xact` record; Slot / Settle / Apply / Void are deleted

Notation: coordinator C, participant p, and v, the transaction's version.

- **X1 Hold.** The sequencer grants `(v, v+1)` to C and names the predicted participants. It sends `Hold v` to each participant, and grants that participant nothing above v until the participant **acknowledges** the hold (C). A lost message would otherwise let p resolve above v without knowing.
- **X2 Durable prefix.** p answers C's read at `v−1` only from its durable stream, and only once every grant to p below v is framed and durable or voided (C). C appends `Xact(v)` only after every participant has answered on that basis. The check runs in parallel with the reads, so it adds no serial round.
- **X3 Commit point and outcome.**
  - C always appends `Xact{v, T, outcome, writes_by_participant}`, covering both versions of its framed grant, with `outcome ∈ {Commit, Refuse}` (A). The record becoming durable is the commit point.
  - `Refuse` covers the timed window and the transaction's own refusals. Every participant still writes a copy of a `Refuse`, which carries no writes, so completeness never stalls on an idle coordinator (A).
  - A **void** exists only when C fails before its `Xact` becomes durable (X7).
- **X4 Copy before later frames.** p may resolve later work in memory over the result straight away. It appends no frame above v before its own copy of `Xact(v)`, in the same batch or an earlier one. The copy is idempotent and keyed by v.
- **X5 No ack, no root above v before the copy is durable.** A client acknowledgement of work at or above v waits for the batch that holds the copy, and so does p's root `frontier ≥ v`. A read on p at or above v waits for the decision and may take it from C's stream.
- **X6 Successor.**
  - A new writer of p reads C's stream through C's installed end before resuming or answering above v, and applies any `Xact` naming p. If home's delivery list is lost, it reads the other shards' tails.
  - A new writer of C replays its own stream and re-sends its decisions.
- **X7 Atomic outcome.** v commits iff `Xact(v)` is durable in C's stream: for a failed C, iff it is at or below C's installed end (B). So it commits everywhere or nowhere. Otherwise every participant writes a `Void` copy at v, under the X4 ordering. This `Void` copy, rather than the next plain frame, is what closes the hole. The outcome is decided only by the installed end, never by a timeout or a fence certificate.
- **X8 Hold timeout.** After `slot_window_max`, p stops waiting and applies X6, failing C over if needed. If a participant never answers C's `v−1` read within `slot_window_max`, C appends `Refuse` (B). This rule exists for liveness only.
- **X9 Trim.** C trims `Xact(v)` only once every participant's copy is durable, or every participant's root covers v.
- **X10 Readers and feeds** merge by version. If p's copy isn't in yet, they take p's writes from `Xact(v)` in C's stream. The transaction is emitted once.
- **Cost:**
  - Normal case: the X2 wait for a durable prefix, plus one peer round trip, plus one keeper round on C. The participant's whole stream is held for that window.
  - Worst case: a held participant's coordinator dies. The participant waits `slot_window_max`, plus one detection interval, plus the X6 read (B).
- **Range holds are deferred.** No format change is needed to add them later. Build them only if testkit measurement at 1–10% cross-shard traffic shows a shard saturating.

## 5. Global records and the gate (V6 narrowed)

- `Place` and `Stream` gate only the giving and receiving shards. A shard failover gates nobody.
- **[ruling]** Every visible-class global gates grants to shards other than home. That covers definitions, custody revocation and `Restored`. Erase by unit is not on this list: it is a scoped `Xact` (§5.1).
  - Globals queued in one gate window are batched at consecutive versions.
  - Gate windows are spaced at least `gate_window_gap` apart (default 10 keeper rounds, tunable) (B).
  - Home's own pipeline still speculates past a global, as V6 already allows (B).
  - B's ack-gating is rejected: it would need to void frames already written, which breaks §7.
  - The erase-campaign rate through this gate is the throughput risk to measure (A).
- Global records mixed with placed writes stay refused in a cross-shard transaction, except the scoped erase (§5.1).

### 5.1 Scoped erase (R56, owner-approved 2026-12-11)

An erase by unit, and a fork member's resolution of it, leave the gating list. An erase by unit becomes an `Xact` scoped to the owners of the unit's family: the places the unit has been written into, registered at an anchor and frozen at the erase. Review trail: `reviews/r56/` (13 rounds; the core was reviewed SOUND at rev 13).

**Guarantee**
- The erase and the transaction's writes are atomic at one version v of the erasing database. A transaction can erase and write in the same commit.
- From the acknowledgement on, the unit is masked at every cut on every node, through the existing erase ledger and masking mark. The read path is unchanged.
- No row of the unit can be appended after its erase has been folded.
- A fork member resolves the erase with its own scoped `Xact`. Its rows may land up to one append round after the acknowledgement, and the existing read mask hides them.
- Every version of the unit is physically removed from the database's data and derived files within `LEGAL_ERASURE_BOUND`. Erases are never refused.

**Containment by registration**
- **Anchor table.** `a(U)` is a system table row placed by `UnitDigest`. It holds digests and iid place prefixes (`iid[0..4]`) only: U's children, parent, registered places, `Erasing` and closure. It is exempt from registration, `EraseMask`, K13 and witness surfaces. Anchors live in catalog-named anchor-table files. After U's purge receipt, K11 rewrites them to the tombstone `{digest, closed, plan history}`, in the live row and every retained version.
- **Attach.** The first write or stage of a row carrying U into place X at an owner is an `Xact` writing `(U, X)` at `a(U)` and a marker at the writing owner. A marker never exists without its registration. A `Place` copies markers to receivers; a merge takes the union.
- **Freeze.** An attach at or above `Erasing` is refused, so the registered set `Fam` is exact at v−1.
- **Scoped means placed (hard cutover).** There is no unscoped mode and no operator verb. A database scopes from its first `Place`. A database that never splits (N = 1) registers nothing, so §9's N = 1 bytes rule holds for every database that is never placed.
- **First-split registration scan.** The first split (1 → 2) runs a one-time, durable, restartable registration scan of home's files and staged parts, between `Prepare` and `Place`. The scan registers every unit found, writes the anchors and markers, and writes the fingerprint sidecars. The `Place` never appends before the scan completes.
- **Registration is one-way.** A database merged back to N = 1 keeps registering; it never returns to the unscoped state.

**Core rules**
- **K1 (V6′).** Erase-by-unit globals and members' resolutions leave the gating list. Definitions, custody revocation, `Restored` and `Place` keep gating.
- **K2 (anchors).** An attach or a re-parent writes the anchors on its path and reads them at u−1. A cycle, `Erasing` or a closed unit refuses it.
- **K3 (registration).** `Candidate` refuses a write or stage of a row carrying U into X unless `(U, X)` is registered at u−1, by a marker at this owner or by an attach in the same `Xact`.
- **K4 (freeze).** The coordinator writes `Erasing{UnitDigest, plan}` at each anchor in cell order. Each anchor holds at most one plan. Only its current owner clears it, after X8.
- **K5 (grant, written ahead).** Once no `Place` on `Fam ∪ cells(T) ∪ anchors` is pending, home computes `P` (coordinator, anchor owners, `owners_at(Fam, v−1)`, owners of every cell T reads, guards, claims, writes or stages). It appends `ScopedGrant{v, P, scope}` as a control record and waits until it is durable. Only then it sends the holds and the grant reply, and lists `P` in the Mark delta.
- **K6 (copy).** Each participant's copy at v installs its part, folds U's closure (so `admit_owner` hides U at every cut at or above v, atomically with T's writes), discards staged parts carrying U, and arms a durable report keyed `(v, participant)`, redelivered until home acknowledges the entry.
- **K7 (entry).** Home keeps a map of owed entries keyed by v. It learns an outcome only from a report or the coordinator's stream through its installed end, never from a timeout.
- **K8 (publication).** The mark rises to v only once every `ScopedGrant` below v is decided and every committed one has its entry written. **The acknowledgement waits until the mark is at or above v.** A successor home rebuilds the map from its installed end before it raises any mark. Publication may wait up to X8 plus one failover; this delays acknowledgements, never execution.
- **K9 (fold-set check at append).** Each request records the fold set it was decided under. At append the shard adds the copies folded through the append position, the grant's mark and, for a forked chain, a lineage mark read once per append round. A request whose unit closed in between is refused with the retryable `unit-erased`.
- **K10 (cascade, staged).** A refusal cascades through the speculative suffix decided over it, bumps the speculative generation and withdraws those `Decided` frames. A staged part persists its decision fold set, and Publish runs K9 against it.
- **K11 (physical removal).** See below. It also rewrites the anchor-table files to tombstones after purge.
- **K12 (members).** A sharded member resolves each family erase with a write-free scoped `Xact` (K2–K8 inside the member) and compacts its inherited reference to `a(U)` after its purge. `awaits_resolution` and R5c are deleted. An unsharded member keeps `apply_resolution`, and the flush gate stays.
- **K13 (own writes, carry).** T writes no row of a unit in `Fam`. Write decisions read only at their own u−1. `EraseByUnit` counts as a write to every masked row. A `Place` carries folded closures, markers and `Erasing` records under `(giver, Place version)` before `Adopted`. A Publish re-validates its parts. A coordinator's merge carries its dues and plans.

**K11: physical removal**
- Each data and derived file carries a Bloom filter and an exact delta-encoded set of 64-bit fingerprints of the `UnitDigest`s it holds. Aggregate state carries none: it holds contributions, which kept totals retain by declaration and R51 subtracts by version.
- Once per window W, the erase job reads each file's Bloom filter for every erase whose deadline falls in the next window, reads the exact set only on a hit, and rewrites true hits through the `EraseMask` predicate. Reported versions (K6) are purged first.
- **[ruling] Enforcement is two-stage.** (1) Rewrite hits earliest deadline first, ahead of normal compaction, and alert with `erasure-behind`. (2) Only after the alert and the EDF reprioritisation have failed, while projected completion is past the deadline, throttle new writes with Busy `erasure-behind`.
- **[ruling] The throttle applies only to the one database behind its deadline**, never to its pool or the cell. It works like the flush-debt gate (`UnpublishedGate`). Erases are never refused.
- **[ruling] `LEGAL_ERASURE_BOUND` is a stated setting, configurable per regime.**
- A file shared with a fork member lives until that member's own removal job rewrites its reference. A file held by a pin lives at most `READ_LEASE_MAX`.
- **R53 receipt.** The purge receipt is independent of wake dues and peer replies. It covers staged payloads, matched by unit.
- Fingerprints are an exact superset that does not depend on K3, K9 and the backfill being bug-free. A sampled audit remains as a detector.

**Laws**
- **V6′ (amended):** K1.
- **X11:** `P` is exact at grant; `ScopedGrant` is durable before its grant takes effect; the copy folds U's closure at v.
- **X12:** registered places contain U's rows and staged parts; a marker implies its registration; the anchor table holds digests and prefixes only, and is compacted after the purge.
- **X18:** the entry is written and the mark raised in version order before the acknowledgement; an outcome comes only from a report or the coordinator's stream.
- **X19:** no request is appended whose decision fold set misses a fold present at append that closes a unit it writes.
- **X20:** by `t_e + LEGAL_ERASURE_BOUND`, every version of a closed unit is removed from D's data and derived files (aggregate state excluded), enforced by throttling D's writes.

**Cost and scale bounds**
- Unrelated shards are never held or gated.
- `|P|` ≤ 1 + anchors + owners of the registered places at v−1 + owners of T's cells.
- Each erase grant adds one home append round, then the ledger entry and mark.
- A forked chain does one batched lineage read per append round.
- Each (unit, place, owner) costs one attach, once.
- Each deadline window reads about F Bloom filters.

**Seams**
- **wr-stage:** staging registers; a staged part persists its fold set; Publish runs K9; `PublishDecision{…, scoped}` goes to the coordinator.
- **er-mask:** the copy fold and durable reports; the owed map, in-order mark and successor rule; fingerprint sets, sidecars, the per-window pass and the `erasure-behind` throttle; the post-purge anchor compaction; the derived erase for members.
- **Shard runtime:** the anchor table, registration and markers; `Erasing` and `ScopedGrant`; the append fold-set check, cascade and generation bump; `gate.rs` and `awaits_resolution` removed; the carries.
- **Registration scan:** the first split runs the one-time durable scan of home's files and staged parts between `Prepare` and `Place`; after it, registration is permanent (see Containment).

## 6. Time

- **Law V11:**
  - `t` is non-decreasing in v, and ties are ordered by v.
  - Time-to-version returns the last version with `t ≤ x`.
  - The sequencer still emits strict µs, so N = 1 bytes are unchanged.
  - A testkit mode that emits ties is how the law gets verified.
- **Timed cross-shard writes are admitted.**
  - The window is judged once at the coordinator, on home's witnessed bounds: `not_before ≤ witnessed_lo` and `before > witnessed_hi`.
  - The upper bound is also enforced by `admit_before` on the keeper witness of C's `Xact` append (A). If it fails, the transaction is not committed, and C appends `Refuse` at its next attempt or its successor voids it.
- **Scoped cross-shard writes stay refused**, as a stated limit, until a placed counter exists.

## 7. Home failover (V9′)

The new home:
1. reads its installed end;
2. resumes above `lease_v` and `lease_t` of the last durable Mark;
3. beacons every shard;
4. grants nothing until **every shard has either registered the new home epoch or been failed over**. Shards refuse new grants from older home epochs.

A shard that hasn't registered within one detection interval is failed over (A, B). "Failed over" means the Logkeeper head CAS installing the shard's successor has completed, and that successor registers before it accepts grants (B, C). That bounds the stall to one detection interval, which meets req 7.

**[ruling]** Every shard must register, not each shard as it comes; C's per-shard variant is rejected. Scenario: a deposed home still holds unused versions inside its lease. Suppose the new home acknowledges T1 at `v > lease_v` on a shard that has registered. A zombie could then grant T2 at `v' ≤ lease_v` on a shard that hasn't, and acknowledge it after T1. That breaks strict serializability.

A frame granted by the old home stays valid across failover iff:
1. its version and time are at or below `lease_v` / `lease_t`;
2. its shard's own Logkeeper epoch is current;
3. no grant above `lease_v` was ever issued (the lease is durable before any grant above it);
4. no grant **to a shard other than home** was issued above an uncommitted gating global (§5) (B);
5. any home-coordinated `Xact` it depends on is at or below home's installed end.

A TLA+ model that includes the zombie must check that no frame granted under an old epoch lands above the successor's first beacon version, and that strict serializability holds across failover.

### 7.1 Fork, restore and declared loss at N > 1 (R60, owner-approved 2026-12-11)

Until R60 lands, restore, fork and declared loss of a sharded database are refused (`rtdb.shard/restore-unsupported-sharded`). `rtdb-shard/src/fork.rs` already holds the machinery (`roots_for_fork`, `child_catalog`, `restore`, `apply_restored`) but nothing calls it. The full note, with three review rounds and every finding mapped, is `reviews/r60/NOTE-final.md`. Nothing here is built.

**The cut.** An incarnation boundary is one version C on home's line, and the new state is the **whole database's** state at C.
- RC1: the new state equals the state at some C.
- RC2: each `Xact(v)` is applied whole or not at all. For v ≤ C every share is durable; for v > C every share is undone at every owner.
- RC3: an `Xact(v > C)` that names a lost owner is decided **undone by cut**, never `Void` over a `Commit`.
- RC4: every owner is complete through C (V5′) from durable state alone.
- RC5: C is at or above the history floor. The floor raise is clamped to the minimum owner durable frontier.
- RC6: C := `batch_at(t(C+1) − 1µs)`, so the time cap never keeps a frame above C (V11).
- Restore to T uses `batch_at(T)`. A fork at c uses c. A loss of owners L with home alive uses min over s ∈ L of c_s, where c_s is the head if `issued_s` ≤ f_s, else f_s (the frontier of s's Logkeeper `DurablePoint`).
- **F1: `issued_s`** is a durable, monotone upper bound on every version at which s owes or receives a record. It rides home's Mark with `lease_v`'s discipline and is never retracted. A giver trims a handed-over tail only after the receiver's checkpoint covers `Adopted`.
- **F2: age-bounded flush.** At each full Mark, home sends `FlushThrough{w_prev}` to every owner whose root lags and holds issued versions, which bounds the lag at about 2·`MARK_FULL_EVERY` Marks. No decision reads a clock.

**In place while home survives** (restore, or loss of owners). The database keeps its name, id and layout. Restoring only the lost cells is rejected: it can keep an effect whose cause was lost, because a read-only shard is never a participant.
- **L1, `ShardLossDeclared{shard, lost_db, successor_db, c0}`.** Logkeeper seals `End{Lost{successor}}` and the successor is born by `fork_lost`. The record gates grants but skips A20. From it on, *Restoring* is derived: client commits are refused Busy `rtdb.shard/restoring`, V9′ counts s as failed over, and coordinators `Refuse` any `Xact` naming s. L1 completes only when **every surviving owner has acknowledged with a keyed reply**, holding every acknowledgement above c0. From then on, no acknowledged version is undone.
- **L2, `ShardSuccession{shard, db, epoch: e+1, cut: C}`.** At its version it decides every `Xact(v > C)` naming s as undone by cut, discharges grants to s, releases the X9 floor, and invalidates s's items above f_s. It does not take the `Place` path.
- **L3.** The successor issues no X6/X7 decision above C and re-sends decisions only for v ≤ C.
- **L5.** Identity is (shard, v) or (shard, item). Authority is (database, epoch), and home rejects a zombie seat.
- **L6.** Once A20 holds, home appends `Restored{cap: t(C), position: C, cause: OwnersLost{…}}`. **L7:** a later declaration before `Restored` joins the procedure and lowers C.
- **M2.** Once X8 has expired for an unreachable owner, home refuses gating globals that would wait on `Xact`s naming it (Busy `rtdb.shard/owner-unreachable`) and withdraws armed ones through `PendingGlobal::drop`. Only work naming that owner stalls.
- **L8.** A `Place` involving s: a lost receiver re-adopts from the giver's retained tail, and a lost giver gives `AdoptedTail::Lost`.

**Home lost: a new database D′ at N = 1.** H1: the desk declares D lost. H2: each surviving shard database gets a transient seat that fences the orphan writer, runs X6 and flushes to C. H3: D′'s root is `child_catalog(home's durable root, roots, P*)`, born by `fork_lost`. H4: D′'s first version is F′. H5: every database a `Prepare` created is retired, disposed only after `ForkMaterialized` and every carried R62 hold passes C or lapses. A fork child is built the same way at N = 1 and is re-split by policy with no copy. P* is the current placement for a fork and `owner_at(·, C)` from the placement trail for D′.

**Guarantees.**
- The new state is exactly the state at C, and no `Xact` is half applied.
- No version is reused. In place, vr comes from home's sequencer and (C, vr) stays named and undone. For D′, F′ = max(`version_ceiling` of D's ended head, highest surviving shard version) + 1 (RV2). `version_ceiling` is a v5 `HeadAnnex` field raised by CAS in strides of 2^32, and a resumed home grants nothing above it (RV3).
- **Erasure is never rewound** (RE1 to RE5). The ledger and mask live outside every log. Every owner folds the ledger above an inherited root before it serves (RE2). Successors re-register their anchor cells (RE4). A purge receipt at N > 1 lands only after a checkpoint covers its K11 rewrite, and an inherited file is re-purged against the purge frontier before it is served (RE5).
- After a home loss, survivors' acknowledgements above C made before H2 fall into the undone interval, the same contract as N = 1 declared loss today.

**Inheritance.** In place, `Restored` lapses every live reservation turn in the same batch (`Lapsed{reason: Restored}`), the incarnation rule refuses old tickets (`rtdb/reservation-restored`), receipts are `rtdb$receipts` rows and rewind with the data, held answers are retired, R59 headroom is folded by `fold_own_headroom` at every owner, and R62 holds are kept. A new database carries holds as ancestor holds, refuses cursors in (C, F′) with `feed-restored`, and runs `fold_absent_owners`.

**Cost.** No data is copied.
- Restore and loss cost a write pause: one keyed-reply round, one flush round of the owners holding rows, and the A20 wait (≤ X8).
- A loss undoes at most the lost owner's lag (F2); nothing is undone if `issued_s` ≤ f_s.
- Steady state is one annex CAS per 2^32 versions. `issued_s` rides the lease Mark, and a purge receipt at N > 1 waits for one checkpoint.
- An undeclared lost owner stalls only work naming it (M2).

**The receipt.** `RestoreReceipt` and the `Lost` outcome gain optional `cut`, `undone` (the undone interval and the owners with writes in it) and `cause` (restore, named lost shards with durable frontier and successor, or lost home with successor and first version). Change feeds report one restore marker.

**N = 1 is unchanged byte for byte.** No Mark, `ShardLossDeclared`, `issued_s`, ceiling or *Restoring* exists. `HeadAnnex` writes v4 while `version_ceiling` is absent, and the v5 decoder ships first. The new receipt fields are optional. RC6 is the identity, and a byte-identity test covers N = 1 restore, fork and loss.

**Seams.**
- S1: `Forks::{restore_to, fork_root, fork_point, cold_fork_point, fork_lost, retained_root}` route to new `Plane` hooks served by `ShardedCore::{restore_shards, shard_fork_roots}`.
- S2: `apply_restored` checks the live index is empty (`RESTORE_UNFLUSHED` otherwise), folds headroom, reconciles deadlines and retires held answers. A2: home sends `FlushThrough{vr−1}` and awaits each `PublishShardRoot` before the record commits.
- S3: `FlushThrough{c}` mail, additive in `rtdb.shard.v1`.
- S4: desk `DeclareLost` takes a shard target. `ShardLossDeclared` and `ShardSuccession` are additive `ShardRecord` tags exempt from `decided_below`. The successor opens through `fail_over_own` and `adopt_received` accepts `AdoptedTail::Lost`.
- S5: home loss uses `loss_successor_root` with transient seats, `child_catalog(…, P*)`, the offset to F′ and carried holds.
- S6: `Mark.issued`, the giver-trim rule, F2 mail, the RC5 floor clamp, and the v5 annex with RV3 in `Home::resuming`.
- S7: the receipt fields. S8: RE2, RE4, RE5, a per-unit purge frontier in roots, and `Lapsed{Restored}` in `Reservations`.

## 8. Laws

- **Unchanged:** V1–V4, V8.
- **Restated:** A13, A20 (for `Xact`), A21.
- **Changed:**
  - V5′: completeness from the Mark, including owed copies (§3);
  - V6′: the narrowed gate, with erase by unit removed from it (§5, §5.1 K1);
  - V7′: cross-shard atomicity by `Xact`, X1–X10;
  - V9′: home failover (§7).
- **New:**
  - X11, X12, X18, X19, X20: scoped erase (§5.1);
  - V10: a shard's log bytes are independent of other shards' traffic;
  - V11: time (§6);
  - RC1 to RC6: the cut C is a prefix, each `Xact` is whole or undone, every `Xact` is decided, every owner is complete through C, C is at or above the floor, and ties snap down (§7.1);
  - RE1 to RE5: erasure is never rewound, and no pre-purge file is served (§7.1);
  - RV1 to RV3: no version is reused across an incarnation (§7.1);
  - L1 to L8, M2: declared loss in place, with a keyed completion and an unreachable-owner rule (§7.1).
- **Removed:**
  - A1;
  - A2 (replaced by the stated X cost);
  - A7, A10, A12, A14, A19;
  - the §8 trim laws.

## 9. N = 1

At N = 1 there is:
- no Mark, lease, `Xact`, hold, `Place`, extra database or epoch record;
- the grant is today's in-process reservation;
- strict time emission;
- frames byte-identical to today's apart from the version-flag bit.

Deleting stage 1 changes no N = 1 byte.

### 9.1 Why grants are never leased to shards (owner decision, 2026-12-11)

Bijection's round 52 (R54) asked for "batched or leased" version grants. Only batched grants are adopted: one grant per batch, with no home append per batch, since the Mark is coalesced and `lease_v` is only a durable bound on home's own sequencer. Per-shard leased version blocks are rejected, because they break strict serializability (requirement 2).

Counterexample: shard A holds the leased block 100–199 and shard B holds 0–99. T1 commits on A at v = 100 and is acknowledged. T2 starts after that acknowledgement and commits on B at v = 50, so T2 is ordered before T1. Nothing can repair this except a clock-based commit wait, and §1 excludes those: no safety decision reads a clock.

## 10. Open: to measure, not to design

- The cross-shard stall at 0.1, 1, 5 and 10% cross-shard traffic. This decides whether range holds are built.
- `Xact` payload size.
- The participant stall across AZs. The fallback is a Calvin-style input exchange.
- Erase-campaign throughput through the §5 gate (now for definitions, custody revocation and `Restored` only).
- **[PRE] Erasure under restore, fork and history (R56).** Five scheduled, tracked items; item 1 first.
  1. Purge breadth beyond data and derived files: log segments, seal archives, staged storage, `Xact` payloads, backups (including anchor history) and uncatalogued copies. Key puncture closes what is sealed under unit keys. Trimming meets the legal bound only if log and archive retention is shorter than `LEGAL_ERASURE_BOUND`.
  2. Closure markers rewound by `Restored`: test at N = 1 and N = 2 (erase U, `Restored{cap < v}`, write U; expect `unit-erased`). Drop if it passes.
  3. Versions addressed by database name across a successor that replaced a lost database.
  4. Old-cut aggregates. No gap found; confirm and record.
  5. A keyed unit digest against dictionary reversal. It changes every ledger, the marker rows, the shard ledgers and the anchor table's placement, so it needs both digests live while the change runs.
- **[PRE] R60 open items (§7.1).**
  - Erasure [PRE] 1 at N = 1: bare cursor positions across a successor.
  - Erasure [PRE] 3: purge breadth on the destroyed disks of lost keepers.
  - A tracked check that every unit byte, derived files included (index sections, witness files, held copies), is sealed under the unit key, so keyring puncture alone meets the legal bound. RE5 at N > 1 and the N = 1 position both rest on it.
  - N = 2 tests: owner-loss and home-loss variants of restore-then-write (4c9f471c56 covers the base case), X7 under a loss with no `Void` over a `Commit`, L1's keyed completion, an undeclared owner past X8 (M2), and the receipt fields.
  - TLA+ for Codex: L1 to L6 with a zombie seat and a home failover at every step, RC2 under a loss, and M2's withdrawal keeping V6′.
- Whether the sequencer needs its own process.
- The cost of creating a database at the first split, against req 6's "no data copy".

## 11. Implementation order (RTDB)

Each wave lands on RTDB main commit by commit. Waves overlap only where their files are disjoint.

1. **Wave 1**
   - *stage-2 only*: delete stage 1. Home becomes a shard with its own database (§2).
   - *Xact*: replace Slot/Settle/Apply/Void (§4), with A20 restated (§1).
   - *time*: V11 and timed cross-shard admission (§6).
2. **Wave 2**
   - *Mark*: delete idle markers. Write the home Mark with its triggers and full vectors, including owed participants. Apply V5′ in reads and feeds (§3).
3. **Wave 3**
   - *gate*: V6′ narrowing and batched gate windows (§5).
   - *failover*: V9′, the registration round, and the rules for which frames stay valid (§7).
4. **Wave 4**
   - Testkit model laws for V5′, V7′, V9′, V10 and V11.
   - TLA+ obligations for §4 and §7, filed in PROOF-TASKS and owned by Codex.
   - Shell rules rebound to the v2 law text, landed with their code.
   - The §13 as-built record.
5. **Final build pass**
   - R56's tests and proofs (§5.1: K1–K13, X11, X12, X18–X20) come first, as the highest-risk change.

## 12. As built (RTDB main, 2026-12-09)

Every commit below was written without a build, per the owner's implement-first rule. The final build pass runs each commit's `VERIFY-DEBT.md` line. Proofs are filed in `PROOF-TASKS.md` for Codex.

| Section | Commits | As built |
|---|---|---|
| §2 one database per shard | 464b35c565, 768b94e210, 8f47b4c4f9, d781bd3bb5, 4d55430275, 1e3e9bb38c | Trim ledger and gate, the 2U bound and `batch-too-large` deleted. Each shard flushes on its own `UnpublishedGate` (unflushed bytes > U). Every split creates the receiver's database. Home appends only its own stream and refuses a foreign frame (`SHARD_STALE`). tx replay folds one stream. Park merges each own database into home. V10 test: a shard's log bytes don't depend on other shards' traffic. |
| §4 Xact | 2f01e72b57, d3ba2b23aa, 89529aab92, c173987b35 | `ShardRecord::{Xact, Copy}` (tags 52, 56); tags 43–46 retired. `shard/xacts.rs` replaces `slots.rs`. Hold acknowledged via `Home::ack_holds` (X1). `SLOT_WINDOW_MAX` drives liveness only (X8). A20 via `Home::decided_below`. X10 in `FollowerMerge::shares`. Timed cross-shard writes admitted, with `admit_before` on the Xact append. |
| §6 V11 time | d6b05076d4 | `check_record` and `SubmitFrame::decode` accept a tie. The change feed windows by position. `batch_at` documented as last `t ≤ x`. The model gets a `with_ties` mode and the `version-time` shell. |
| §3 Mark | d79735e1a1, d0476dcf81, 536b1c97bd, 95708aa9fa, af76091a78, a41ddceaba | `ShardRecord::Mark` (tag 57) replaces `VersionLease` (tag 51). Idle markers, the marker table and the multi-ordinal stream index deleted. `home/mark.rs` holds the triggers; `shard/marks.rs` holds V5′. A landed owed entry is retracted to 0. `ShardPort::register` is a TTL lease. |
| §5 V6′ gate | f945e05db2 | `shard/gate.rs` (`Armed`, `Reach`) and `reach_of`. Windows spaced `GATE_WINDOW_GAP` sequencer rounds apart, waived when no non-home shard holds a grant. |
| §7 V9′ failover | b2e51287cf | A resumed home holds a registry and grants nothing until every shard has registered or been failed over (`await_registration`). Shards refuse older home epochs (`register_home`). `HomeState::admit_granted_before` checks the five conditions. |

**Readings taken where the text left room** (each is noted in its commit):
- A "keeper round" in §5 is one sequencer grant batch, so no decision reads a clock.
- Gate globals take consecutive versions only within one grant batch.
- A globals-only window joins an open window rather than queueing behind it, which avoids a writer deadlock.
- `last_grant_s` may decrease after a release. Release is tied to admission plus a fence or takeover, never to a timeout. A strictly monotone value would leave an idle shard Busy after a trailing release. A model check must cover a lost reply on an own-log append followed by a release.
- Home's Mark is not held back by home's own open copy; readers exclude Marks from home's reach.
- A merge copies a tail of at most U bytes into home; data files are re-admitted by `Place` without copy (§10, req 6).
- Home's control frames no longer count toward its flush trigger.

### 12.1 Completed 2026-12-09 to 2026-12-10

| Area | Commits | As built |
|---|---|---|
| Wave 4 model laws | 30cd204b0c, fccce72723 | `model/protocol.rs`, a seeded simulator at N ∈ {1, 2, 4}. Laws V5′, V6′ (including "no grant to a non-home shard passes an armed global"), V7′ (home may coordinate), V9′ (deposed home, strict real-time order) and V10, with 13 `ProtoBugs` mutation controls. The v1 harness is deleted. |
| §7 condition 4 | f96369d007 | `HomeResume::gating_over` rebuilds the set from the old home's in-memory state. Ruling: production needs no durable witness, because condition 4 follows from the V6′ gate invariant, which the model checks. |
| Group commit | d44b2468a1 | One grant and one append per shard batch. Refusals are per request. A batch waits behind an open Xact. |
| Remote `ShardPort` | f34956e514, ba5ca69de0, c7dd391be0, 40099237a9, 2afb96671c, 6a7a39bde6, 27821a4e09 | The internal `rtdb.shard.v1` service (crate `rtdb-shard-api`, tonic) runs on the node's peer front. Only home listens and mail is pulled, so every call is keyed and safe under a lost reply. A batch is two calls, grant then submit. The role comes from the node certificate and the recorded seat. Remote split, adopt, failover, merge and peer reads are covered, with repeats judged by durable records. `adapter.v1` is unchanged. |
| Production runtime | 6cc27b803a, 92e76d78a7, a3196a41e5, 406cc8e345, eeeaac13df, 0b1cbe8d63, 6df3da78a1 | The writer seat lives in the same `Place` record. The operator `rtdb split` / `rtdb merge` go through the admin API and the lifecycle desk, and are not in `cell.v1`. The writer's wake starts the seated shards through the one `start_shards_with`. Merge re-admits the giver's files as a durable step, keyed by the `Place` version, before the giver is disposed of. |
| Errors | 5550c5cf8f, 2766bca675, 4d66723031 | Every shard error is a declared `Code`, and each text maps to exactly one kind. Decisions that cross a process match on Kind only. No new ErrorKinds; 101–119 are reserved for SHARD. |
| Index model (I10) | 898d8f4ca4, 3d848c5b9a, 3d659a59df, b8c5094b36 | `owner_at(place, cut)`. `PinnedCut` at every N holds retention, and `ReadPins` feed the flush and compaction floors. `PlacementChange` feed events. A pinned cut reads index sections through `repaired_sections_at`; a missing section refuses `section-missing`. Every shard apply path prefetches its index reads. |
| Erasure | 8fe22a78d6, e8c143b32c, a4884ed5b3, aa6b52cff9, 0896b8cc5f | `Erased{unit}`: an erase by unit is a gating global, and each shard keeps its own ledger of `UnitDigest`s. Every shard decides under the fork-family closure, read afresh before each batch on a family chain. Home resolves a family erase as a gating global, and a non-home batch before it gets `FAMILY_ERASE_UNRESOLVED`. The erase job purges every shard database of a member. |
| History floor | 7527c663ee, 64a0bad8cd, f3a0a0e438 | Shard roots record `writer_history_floor`. RaiseFloor is a gating global, and its reply waits for every shard's keyed acknowledgement; a silent shard gets Busy `floor-unacked`. The clamp is the minimum across shards and the reply names the shard. Every shard read path refuses CutRetired below the floor. |
| Expiring rows | 0986c44b0a | Already satisfied by `judge_at` at the granted time and `read_typed_at`; tests and a shell only. |

### 12.2 Completed 2026-12-10 to 2026-12-11

| Area | Commits | As built |
|---|---|---|
| Exact seals, flush resolution | 16cd377a14, 7018087eae | Exact-seal submits batch, because the seal runs off the actor loop. Shard flush and park resolve family erasure first. |
| Follower admission | fae3848e03 | Shard followers admit through RTDB's single `admit_replica_read` (live floor and family closure). Family erase dues are armed at ack (`ledger_sharded_erase`). |
| Row deadlines | ec35630f6b, fce0ee0ca8, f7ad7dbb97, 79f15ef750, 887731f058, 9774d59db5 | Deadlines settle atomically with shard appends (R12), grouped like the unsharded writer (R16). Each shard sweeps expiry over the places it owns (R11). Dues are armed under home with a typed `DueTarget` hint, and the owner is resolved when the due fires. Slots move with their place (`carry_slots`); a missing slot is a fault. The fired-index checks resolve through the owner. Shard seats feed the capacity estimator. |
| Visibility | 9ae89ff173 | Restricted commits decide on shards and coordinators under the caller's authenticated visibility (R18). shard.v1 is unchanged. |
| Index | b96a6af371, 4a44dc0b5a, 8c060d950e, edef17735e, 56872b047a, c607e4bd50, f376076117, ace42feb36, e58f716142, e5d9409fda, 17f9bab81c, 9adeccd1ec | Router generations are committed under the owner's fence and move with their place (I3). `ranked_cut` routes by owner at the cut (I4). A retained cut repairs sections with the cut's definitions. R26 witnesses span owners under one cut. R28 kept totals are confirmed per owner. Typed `total` has `partial`/`combine`/`finish` (R35), and Fuse ordering stays in the typed engine (R34). R27/R36 label epoch sets move whole and are summed across owners under one cap, judged at the cut's time. The carry/epoch handoff is published durably before `Adopted`, and merge disposal waits for it. |
| History floor | 62231caff6, ce01fd55ff, e62e048f30, f6a9889b83, 9a15b91490, b78e1ea723 | Per-shard collection evidence lies on home's line. `Gone` comes only from RTDB's settled-disposal receipt (ac09c94b32). Shard segment drops are journalled, and retired and unplaced databases are driven to the receipt. Receivers hold nothing before their `Place`, and receiver ids are unique per `Prepare`. |
| Remote runtime | 1b95cf46c6, 76f981de37, 5681b99aa2, 52deb1a91a, 623da0e166, ce3561caf7, ae035700e7, e3b071f686 | Home opens the shard front eagerly. One level-triggered reconciler per node verifies `SeatHint`s against placement, and the seat intent is recorded before the `Place`. `admit_forwarded` answers `Moved` (ErrorKind 101) on a stale hint. A seated node adopts before serving, starts from its giver's flushed base by reference, publishes its root through `PublishShardRoot`, and trims its own log below its listed root. Every trim respects X9 (`XactFloor`). |
| Erasure | 8fe22a78d6, a4884ed5b3, aa6b52cff9, 0896b8cc5f, 2c5df91761, 076a0525f4 | Erased units and family resolution apply on shards, and the erase plan covers every shard database. R30 paging filters before the merge. R33 holds fail closed off home until the place-owner port exists. |

shard.v1 additions since series-final (all additive, relayed to Bijection): `PublishShardRoot` and `XactFloor`. error.v1 gained `ConflictKind::ShardMoved` = 101.

### 12.3 Completed 2026-12-11

| Area | Commits | As built |
|---|---|---|
| Placed typed tables | 86d5840225, 3d4939b79f, 51f467c94a, 5834f1b14b, 3d47cb607d, d0cd761e9a, a91ad87554 | `data.v1 TableDef.place_by = 7` is an empty `PlaceBy{}` (column 1 reserved). Its presence places the table by the key's `_place` component. It is immutable and lowered to the single `Declaration::Place` SQL uses. One table-aware placer (`tx::typed::placer`). A single-owner typed submit goes to its owner. Typed submits across owners are Xacts. Define, drop and erase of placed tables are globals. R33 holds are decided by the source place's owner. Typed Total, ordered, spatial and feed reads run across owners at one cut; the only Total path is `owner_sections`, then partial/combine/finish. |
| Coverage | 69005b216b, 17a4391dd9 | `ReadKey::Coverage` is answered per owner from signed sections and combined as a conjunction across every owner (`require_every_owner`). SQL declarations resolve at the cut. A placed read with `peers: None` at N > 1 refuses `rtdb.shard/incomplete`. |
| Remote pins, time, calibration | 4d1f126474, 92bf4cf878, 863b3c45d6, b30ca473da | A read lease at home (TTL 30 s, at most 600 s) holds remote and follower retention. The cut time is the greatest batch time on the version line, so it doesn't depend on which owners are read. Calibration runs at each owner through the router port. |
| X9 liveness | bfd60008e7, 35b8302819, ba0f43cf65 | `fail_over_stalled` and `complete_registration` are driven by a 10 s timer in `failover_driver.rs`. Seats are chosen from pool membership (`SeatCandidates`) by rendezvous hashing on (database, shard, epoch). Bound: the X9 floor advances within one failover time once the participant's seat is reassigned. |
| R56 scoped erase | f727688379, deebd62ea9, 48dc99f3d8, afaa1f1e4a, 9359480124, fefb2e77d9, 8c6d6cca13 | Hard cutover to §5.1: scoped means placed, so a database registers from its first `Place` and an unplaced N = 1 database registers nothing. The first split runs a durable, restartable registration scan of home's files and staged parts between `Prepare` and `Place`, and registration is one-way. Anchors live in catalog-named anchor-table files, rewritten to tombstones by K11 after purge. The R53 receipt is independent of wake dues and peer replies and covers staged payloads matched by unit. |

shard.v1 additions since series-final (all additive, relayed to Bijection): `PublishShardRoot`, `XactFloor`, `TakeReadLease`, `RenewReadLease`, `ReleaseReadLease`, `ReadFloor` and `CutTime`. data.v1 gained `TableDef.place_by`.

**Open (queued or waiting on RTDB):**
1. **An erase whose R33 hold's source place is on another shard** is refused `rtdb.shard/global-mixed`, because §5 forbids a global mixed with placed writes. If it is ever needed, the sound shape is two ordered steps: the hold commits at its owner first, then the erase global references that committed hold.
2. **A read at an old cut, or after a home restart,** waits on every shard to fix its time. If that cost matters, persist grant times in home's stream.
3. **Followers use only the newest folded Mark.** Sound but conservative.
5. **Test gaps, all recorded in VERIFY-DEBT:**
   - a flushed giver's files in home's catalog after merge;
   - a host-level wake test with `options.node`;
   - shard follower reads;
   - an adopted-tail replay over an indexed table;
   - an end-to-end Purged state for a sharded member.
6. **Proofs** are filed for Codex: the TLA+ models `XactAtomic.tla` for §4 and the zombie model for §7, plus the Lean re-points.
7. **Nothing is built yet.** Every commit above waits for the final build pass.

### 12.4 R60 guard (2026-12-11)

| Area | Commits | As built |
|---|---|---|
| Sharded lifecycle guard | 32727d2bfe, 1e16928f76, a79b2ea41f | Every lifecycle path that would reach the unwired `fork.rs` machinery is refused for a sharded database (`rtdb.shard/restore-unsupported-sharded`) until R60 (§7.1) lands. The design is `reviews/r60/NOTE-final.md`. |
