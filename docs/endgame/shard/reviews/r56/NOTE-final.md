# SHARD-v2 §5.1: atomic erase-with-writes as a unit-scoped Xact (Bijection R56)

**Status:** final design, after 13 adversarial review rounds; the [R56] core was reviewed SOUND at rev 13. It is ready to amend SHARD-v2 §5. It was checked against RTDB origin/main a88ca2c04f.

## Owner summary

**What changes in §5.** An erase by unit, and a fork member's resolution of it, leave §5's gating list (V6′). An erase by unit becomes an `Xact` scoped to the owners of the unit's family. That family is the set of places the unit has been written into, registered and frozen at the unit's anchor. A transaction can erase and write in the same commit.

**The guarantee.**
- The erase and the transaction's writes are atomic at one version v of the erasing database.
- From the acknowledgement on, the unit is masked at every cut on every node, through the existing erase ledger and masking mark. The read path is unchanged.
- No row of the unit can be appended after its erase has been folded.
- A fork member resolves the erase with its own scoped `Xact`. Its rows may land up to one append round after the acknowledgement, and the existing read mask hides them.
- Every version of the unit is physically removed from the database's data and derived files within `LEGAL_ERASURE_BOUND`. If rewriting falls behind, new writes to that database are throttled. Erases are never refused.

**The cost.**
- Unrelated shards are never held or gated.
- Each erase holds only its participants. It adds one write-ahead home append round, then the ledger entry and mark. Publication runs in version order, so it may wait up to X8 plus one failover.
- The first write of a unit into a place, at each owner, is one extra attach.
- Every file carries a unit fingerprint set behind a small Bloom filter. Each deadline window reads about one Bloom filter per file.

**What this design leaves to other work ([PRE]).** These gaps exist today with the global erase as well:
1. clients addressing versions by name across a successor that replaced a lost database;
2. a restore-then-write test for closure markers;
3. purging logs, seal archives, staged storage, `Xact` payloads, backups and uncatalogued copies. Key puncture closes these, or trimming does if their retention is shorter than the legal bound;
4. old-cut aggregates, which have no gap;
5. a keyed unit digest, which needs a migration window with both digests.

## 1. What exists today

These facts are checked in the code, and the design builds on them.
- **The ledger.** Each database has a create-only erase ledger and a masking mark (`erase_ledger.rs`), both outside its log.
  - The single writer writes the entry and raises the mark before the acknowledgement.
  - Readers list a ledger only through its mark. Every entry at or below the mark is committed.
  - Positions are versions on the database's line.
- **Units by digest only.** Ledgers, marker rows and shard ledgers name units only by `UnitDigest` (`unit_digest.rs`).
- **Reads.** Every read admission re-reads the chain's ledgers afresh (`admit_replica_read` → `read_masks` with `AncestorMarks::Fresh`, and `FamilyClosure::admit`). `admit_owner` applies the committed mask plus the owner's own folds, at every cut and on every surface. This covers writers, owners, former owners, followers, fork members and restore-chain incarnations.
- **Write decisions.**
  - `Candidate::is_erased` refuses a closed unit.
  - Forked chains `hold` afresh, and `FamilyClosure::overtaken` detects a newer entry.
  - Writers decide over a speculative head, and stream advisory `Decided` frames. A speculative read is released only at its captured generation.
  - R37 parts are decided at Stage and installed at Publish.
- **Gating today.** An erase by unit is a gating global that every shard folds before it decides above it (A13). A sharded member resolves each family erase as a gating global (R5c).
- **Aggregates.** `EraseMask` hides entries and retractions by a predicate over units, at every cut. Published statistics fall back to the exact summary below an erase. Kept totals retain erased contributions by declaration.

## 2. Containment by registration

The engine does not tie a unit to a place. So the family of U is defined as the set of places U has been written into, and that set is made exact at the erase.

- **The anchor table.**
  - `a(U) = cell(anchor_table, UnitDigest(U))`. The anchor table is a system table placed by digest.
  - It names units only by `UnitDigest`. It names places only by their **iid place prefix** (`iid[0..4]`), which resolves directly to the place's cell range and needs no lookup table. A collision between prefixes only widens `P`.
  - It holds U's child list, its parent link, its registered places, `Erasing`, and its closure.
  - It is **exempt** from:
    - registration (K3);
    - `EraseMask`;
    - T's no-write rule (K13);
    - witness and certified-read surfaces.
  - It is **not exempt** from the post-purge compaction. Once U's purge receipt lands, `a(U)` is reduced to the tombstone `{digest, closed, plan history}`, in its live row and in every retained version.
    - An old-cut read of the anchor table then sees the tombstone. That is harmless, because decisions read anchors only at u−1.
    - Pins and read leases can hold the pre-compaction files for at most `READ_LEASE_MAX`. Those files contain only opaque prefixes.
- **Registration.**
  - The first write or stage of a row carrying U into place X, at the owner of the writing cell, is an **attach**: an `Xact` with `a(U)`'s owner that writes `(U, X)` at `a(U)` and a marker at the writing owner, atomically.
  - A marker never exists without its registration.
  - Another owner of X makes its own idempotent attach on its first write of U.
  - A row carrying several units registers each of them.
  - Markers are bounded by the (unit, place, owner) triples actually written. A `Place` copies all of X's markers to every receiver of any range of X, and a merge takes the union.
- **The freeze.** An attach at or above `Erasing` is refused. Every earlier attach is decided before the freeze is framed (X4).
  - So `Fam`, the set of registered places, is exact at v−1.
  - `P` takes every owner of each registered place, never only the marker holders.

## 3. The core (K1–K13)

| # | Rule |
|---|---|
| **K1 (V6′)** | Erase-by-unit globals and members' resolutions leave the gating list. Definitions, custody revocation, `Restored` and `Place` keep gating. |
| **K2 (anchors)** | An attach (a child, or a registration) writes `a(·)` and reads the anchor path at u−1.<br>A re-parent writes `a(P₁)`, `a(P₂)` and `a(Y)`, reads both paths, and refuses a cycle.<br>An attach is refused under `Erasing` or a closed unit. |
| **K3 (registration)** | `Candidate` refuses a write or stage of a row carrying U into X unless `(U, X)` is registered at u−1, by a marker at this owner or by an attach in the same `Xact`. |
| **K4 (freeze)** | The coordinator writes `Erasing{UnitDigest, plan}` at each anchor, in cell order. Each anchor holds at most one plan. Only the anchor's current owner clears it, after X8. |
| **K5 (grant, written ahead)** | Once no `Place` on `Fam ∪ cells(T) ∪ anchors` is pending, home does four things.<br>1. Computes `P` = {coordinator} ∪ anchor owners ∪ `owners_at(Fam, v−1)` ∪ the owners of every cell T reads, guards, claims, writes or stages.<br>2. Appends `ScopedGrant{v, P, scope}` as a control record in its own batch, and waits until it is durable.<br>3. Only then sends the holds and the grant reply.<br>4. Lists `P` in the Mark delta.<br>X2 at each anchor owner refuses unless `Erasing{plan}` stands at v−1. |
| **K6 (copy)** | Each participant's copy at v does four things:<br>• installs its part;<br>• folds U's closure, so `admit_owner` hides U at every cut ≥ v, atomically with T's writes;<br>• discards staged parts that carry U;<br>• arms a durable report due, keyed `(v, participant)`. The report carries the outcome, the erased versions and the R28 confirmations, and is redelivered until home acknowledges the entry. |
| **K7 (entry)** | Home keeps a map of owed entries keyed by v, built from `Xact(v)` and the reports.<br>• `t_e` is v's granted time, and `shards` is every shard of D.<br>• Home learns an outcome only from a report, or from the coordinator's stream through its installed end. Never from a timeout. |
| **K8 (publication)** | The mark rises to v only once every `ScopedGrant` below v is decided and every committed one has its entry written. **The acknowledgement waits until the mark is at or above v.**<br>A successor home reads its installed end and rebuilds the map before it raises any mark.<br>Publication may wait up to X8 plus one failover, in version order across D. That delays acknowledgements, never execution. |
| **K9 (fold-set check at append)** | Each request records the fold set it was decided under: the copies folded, D's mark, and the lineage `LedgerMark`.<br>At append, the shard adds:<br>• the copies folded through the append position;<br>• the grant's mark;<br>• for a forked chain, a lineage mark read after the grant arrived, batched once per append round.<br>A request whose unit was closed in between is refused with the retryable `unit-erased`. |
| **K10 (cascade, staged)** | A refusal cascades through the speculative suffix decided over it. The cascade bumps the speculative generation, and withdraws those requests' `Decided` frames.<br>A staged part persists its decision fold set. Publish runs K9 against it at install. |
| **K11 (physical removal)** | §4. |
| **K12 (members)** | A sharded member M resolves each family erase with a write-free scoped `Xact`: K2–K8 inside M. It also **compacts M's inherited reference to `a(U)`** after M's purge.<br>`awaits_resolution` and R5c are deleted. An unsharded member keeps `apply_resolution`, and the flush gate stays.<br>A row of U may land in M up to one append round after the issuer's acknowledgement. It is masked by R52, and removed by M's erase, K9 or K11. |
| **K13 (own writes, carry)** | T writes no row of a unit in `Fam`. Write decisions read only at their own u−1. `EraseByUnit` counts as a write to every masked row.<br>A `Place` carries folded closures, markers and `Erasing` records, under `(giver, Place version)`, before `Adopted`. A Publish re-validates its parts. A coordinator's merge carries its dues and plans. |

## 4. K11: physical removal within `LEGAL_ERASURE_BOUND`

- **Fingerprint sets.**
  - Each data file and each derived file (index sections, witness files, held copies) carries, in its metadata, two things:
    - a small **Bloom filter**;
    - an **exact, delta-encoded set of 64-bit fingerprints** of the `UnitDigest`s it holds.
  - A derived file takes the units of each entry's base row.
  - **Aggregate state** (statistics and partial files) carries no set. It holds contributions, not row content: kept totals retain them by declaration, and R51 subtracts them by version.
  - Flush and compaction build the set as they write. The switch-over scan writes sidecars for older files.
- **One pass per window.** Once per window W, the erase job collects every erase whose deadline `t_e + LEGAL_ERASURE_BOUND − rewrite_bound − W` falls in the next window. Then it:
  1. reads each file's Bloom filter;
  2. reads the exact set only on a Bloom hit;
  3. rewrites every true hit through the `EraseMask` closure predicate before its deadline.

  The reported versions (K6) are purged first, at today's cost.
  - **Cost:** about F Bloom filters per window, a few exact sets, and rewrites of true hits only.
  - A file with no set is a candidate, and gets one once rewritten.
- **Enforcement.**
  1. **First stage:** rewrite hits earliest deadline first, ahead of normal compaction, and alert with `erasure-behind`.
  2. **Second stage:** while the projected completion of the hits due is past their deadline, new writes to D are throttled with Busy `erasure-behind`, until the projection is back inside the deadline. This works like the flush-debt gate (`UnpublishedGate`).
  - Erases are never refused.
  - The bound is guaranteed, at the cost of write availability under sustained overload.
- **Shared files.** A file shared with a fork member lives on until that member's own removal job (K11, or today's job if the member is unsharded) rewrites its reference. A file held by a pin lives until the pin releases, which is at most `READ_LEASE_MAX`.
- **X20.** By `t_e + LEGAL_ERASURE_BOUND`, every version of a closed unit is removed from D's data and derived files, excluding aggregate state, independently of registration and K9. Everything else is [PRE] 3.
- **Why fingerprints, rather than relying on registration being complete.** Completeness depends on K3, K9 and the backfill all being bug-free, and an audit only detects a failure. A fingerprint set is an exact superset that does not depend on them. A sampled audit remains, as a detector.

## 5. Safety against today

| Path | With this design |
|---|---|
| Reads (replica, follower, owner, former owner, member, restore-chain) | Unchanged. The entry and mark come before the acknowledgement. |
| A cut ≥ v before the mark | Every possible holder of U is in `P`, and folds at v. |
| Write decisions: participant, non-participant, speculative, staged | K9 and K10. |
| Members | Narrower than today: one append round, masked and removed. |
| Home failover | `ScopedGrant` is written ahead, and the successor rebuilds the map before it raises any mark. |
| Physical removal | Data and derived files within the bound, enforced by throttling. |
| Plaintext units | Never stored, as today. The anchor table holds digests and prefixes, and is compacted after the purge. |

## 6. Switch-over

1. **Turn on** K3 registration for every write and stage, and fingerprint sets on every flush and compaction, with today's gate still running.
2. **Scan** every retained version: live rows, history within retention, staged parts and staged bytes. For each one:
   - register it, writing the registration and its marker in one `Xact`;
   - write the fingerprint-set sidecar for every older data or derived file.
3. When D's scan is durable, **switch D** off the gate. Members switch independently.

## 7. [PRE]: existing gaps, separate work

| # | Gap |
|---|---|
| 1 | Versions addressed by database name across a successor that replaced a lost database. Narrow, and not specific to erasure. |
| 2 | Closure markers rewound by `Restored`. **Test** at N = 1 and N = 2: erase U, then `Restored{cap < v}`, then write U. Expect `unit-erased`. Drop the item if it passes. |
| 3 | Purge beyond data and derived files: log segments, seal archives, staged storage, `Xact` payloads, backups (including anchor history), uncatalogued copies. Key puncture closes whatever is sealed under unit keys. Trimming meets the legal bound only if log and archive retention is shorter than `LEGAL_ERASURE_BOUND`. |
| 4 | Old-cut aggregates. No gap. |
| 5 | A keyed unit digest, against dictionary reversal. It changes every ledger, the marker rows, the shard ledgers and the anchor table's placement, so it needs a migration window with both digests. A design of its own. |

## 8. Bounds, seams, laws

- **Bounds.**
  - `|P|` ≤ 1 + anchors + owners of the registered places at v−1 + owners of T's cells. Unrelated shards: no hold, no gate.
  - Each erase grant adds one home append round.
  - Publication waits at most X8 plus one failover.
  - A forked chain does one batched lineage read per append round.
  - Each (unit, place, owner) costs one attach, once.
  - Each window reads about F Bloom filters.
- **Seams.**
  - **wr-stage:**
    - staging registers;
    - a staged part persists its fold set;
    - Publish runs K9;
    - `PublishDecision{…, scoped}` goes to the coordinator.
  - **er-mask:**
    - the copy fold and the durable reports;
    - the owed map, the in-order mark and the successor rule;
    - fingerprint sets with Bloom filters, sidecars, the pass per window, and the `erasure-behind` throttle;
    - the post-purge compaction of the anchor;
    - the derived erase for members.
  - **Shard runtime:**
    - the anchor table, registration and markers;
    - `Erasing`, and `ScopedGrant` as a control record;
    - the fold-set check at append, the cascade and the generation bump;
    - `gate.rs` and `awaits_resolution` removed;
    - the carries.
- **Laws.**
  - **V6′ (amended):** K1.
  - **X11:** K5 and K6.
    - `P` is exact at grant.
    - `ScopedGrant` is durable before its grant takes effect.
    - The copy folds U's closure at v.
  - **X12:** K2 and K3.
    - Registered places contain U's rows and staged parts.
    - A marker implies its registration.
    - The anchor table holds digests and prefixes only, and is compacted after the purge.
  - **X18:** K7 and K8.
    - The entry is written, and the mark raised in version order, before the acknowledgement.
    - An outcome comes only from a report or the coordinator's stream.
  - **X19:** K9 and K10. No request is appended whose decision fold set misses a fold present at append that closes a unit it writes.
  - **X20:** §4. Data and derived files of D, excluding aggregate state, by `t_e + LEGAL_ERASURE_BOUND`, enforced by throttling writes.
