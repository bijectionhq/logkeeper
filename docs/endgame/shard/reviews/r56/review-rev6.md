# Adversarial review: SHARD-v2 §5.1 rev 6 (a delta over rev 5)

Read against NOTE-rev6.md, NOTE-rev5.md, SHARD-v2 on origin/main (a19d52b3), R57 RECONCILED rev 3, and the reviews of revs 2–5.

## Summary

Rev 6 closes most of what it claims:
- **Fencing a restore with a CAS marker** works in the race it targets.
- **Routing every `Λ` record through D's home** fixes the contention.
- **The steward and the schema-versioned `Snapshot`** are sound.

Five things are still wrong:
- **Abandoned records.** "Home abandons its pending records" also drops the `Λ` records of erases that the restore *keeps*.
- **Restore epoch and version keys.** The new epoch and the `(D, v)` keys break under a restore from a backup.
- **Aggregates at old cuts.** The ruling of G3 leaks U's values by differencing, so it is not acceptable under R52.
- **Re-parent.** It writes the wrong anchors if child lists live at the parent.
- **Substitution targets.** Garbage collection does not hold the files the substitutions point to.

---

## H1. RS2 abandons the `Λ` records of erases the restore keeps (BREAKS)

RS2: on seeing a newer `Restored{D}`, home "abandons every pending record, never re-appends". RS1.4 re-applies only `Erase` records **already in `Λ`**. That leaves out an erase whose `Xact(v)` lies at or below the restore point and whose `Λ` append was still pending.

Interleaving:
1. `Xact(v)` commits at v = 480. Its due reaches home, and home's CAS for `Erase{(D,480)}` is in flight.
2. The operator runs `Restored{cap = 500}`. The desk appends `Restored{D, r′}`, and home's CAS fails.
3. Home re-reads, sees the marker and abandons `Erase{(D,480)}`.
4. RS1.4 finds no `Erase{(D,480)}` in `Λ`, so there is nothing to re-apply.
5. The restored state at cap 500 *contains* `Xact(480)`: the tombstone, the S1 copies and T's writes.

Consequences:
- `Λ` never holds the erase, so other members are never masked.
- `L_D` never gets the entry, so S2 is never reached and D's old-cut reads show U.
- RS4 answers the client `rolled-back` ("a `Restored` exists and `Λ` holds no `Erase`"), although D's state carries the erase and T's writes.

The same happens to pending `Substituted` and `Applied` records.

**Fix:**
- The restored writer at `r′` **re-arms every due of its restored durable state**: each `Xact(v) ≤ cap` whose `Λ` records are absent is re-appended at `r′`, idempotent on the erase key (H2).
- Only records whose source lies above the restore point are abandoned.
- RS4 answers `rolled-back` only if `Λ` lacks the erase **and** the restored state lacks `Xact(v)`.

## H2. The restore epoch and the `(D, v)` keys break under a restore from a backup (BREAKS)

**(a) The epoch can go backwards.** RS1.1 appends `Restored{D, r′ = r+1}`, where `r` is "carried in its root". After a restore from a backup, that is the *backup's* `r`.

Interleaving:
1. D is at `r = 5` after earlier restores.
2. D is restored from a backup taken at `r = 2`, so the new marker is `Restored{D, 3}`.
3. The old home at `r = 5` sees a marker that is *not* newer than its own epoch, so it doesn't abandon. Its in-flight appends land after the marker, unfenced.

That is G1 again.

**Fix:** `r′ = 1 + max(r of any record of D in `Λ`)`, read from the head the marker's CAS observes. The `Snapshot` keeps the latest `Restored` per member, so this is cheap.

**(b) Versions are reused, so `(D, v)` keys collide.** A restore from a backup at version b resumes D's line above b, unless something forces it above every version ever granted. A new erase at a reused v then collides with an older `Erase{(D,v)}` from an earlier epoch:
- the idempotency check treats the new erase as a duplicate and never appends it, so it is never published;
- RS4 answers the new erase's retry from the old record.

**Fix:** key every erase by `(D, r, v)`. Alternatively, make a restore resume D's line above the largest version recorded for D in `Λ`, as `Restored{cap}` in place already does.

## H3. RS1.4's "lacks" judged at the anchor alone needs a consistent cut (GAP; a break for per-shard backups)

"Lacks" means "no tombstone at that unit's anchor". Suppose a backup of a sharded D is taken shard by shard rather than at one complete cut (V5′ through the cap). Then the anchor's shard can carry the tombstone and the commit copy at v while another participant's backup predates v.

RS1.4 skips the re-application, and that participant serves U at cuts ≥ v with no S1 entry.

**Fix:** a restore source must be complete through its cap at every shard (by V5′), or RS1.4 must judge "lacks" per participant, re-applying to each shard whose ledger lacks the entry.

## H4. Aggregates at old cuts that count U leak U's values (BREAKS R52; refusing or correcting is required)

§4 lets an aggregate at `c < v` include U, on the grounds that "aggregates are sums, not content". Under R52, no read may observe a masked row's content, and differencing an aggregate against masked row reads reveals that content exactly:
1. After S2, at an old cut `c < v`, read `SUM(salary)` over a place from the stored partials. U is included.
2. At the same c, read the rows and sum them. The rows are masked (AD1), so U is excluded.
3. The difference is U's salary.

The same works with `COUNT` (U's existence), df and text statistics (U's terms), R28 kept counts and label epochs. A place holding only U's rows gives U's value directly. These old-cut reads are exactly what S2 is meant to close; the current cut is fine. The aggregate and the row-level answer at the same cut also disagree, which by itself makes old cuts incoherent.

**Required:** at minimum, old-cut aggregate reads over `Fam` places must refuse, with a typed `aggregate-erased`, for any cut below an open or retained erase's v.

**Better, and bounded:** the subtraction at v already computes each owner's delta `δ(e, owner)`. Keep `δ` with the ledger entry while any cut below `e.v` is readable, that is, until the history floor (or the oldest retained pin) passes `e.v`. Answer an old-cut aggregate as `partial(c) − Σ δ(e)` over the masked entries with `e.v > c`. The state is bounded by the erases in the retention window, which answers §4's "unbounded" objection: it is not "keys forever". Re-application at `v_r` reuses the same `δ`.

Non-invertible aggregates are already computed from rows under AD1 (R57 §3.1), so they are fine.

## H5. A re-parent must write both parents' anchors, not only its own (BREAKS if child lists live at the parent)

Rev 5's E1 says "an attach under X writes `a(X)`", so the record of a child's existence is written at the **parent's** anchor, and `Fam` is built from child lists. Rev 6 §8 says a re-parent "writes the unit's own anchor, and reads the old `anc` and the new `anc`". If Y moves from `P₁` to `P₂`, with `P₂` under U:
- `a(P₂)` doesn't list Y, and `a(P₁)` still does.
- With no erase running, the path check refuses nothing.
- A later erase of U computes `Fam` from U's subtree of child lists, misses Y, leaves Y's owner out of `P`, and serves Y's bytes unmasked at cuts ≥ v.

**Fix:** a re-parent writes `a(P₁)` (removing Y), `a(P₂)` (adding Y) and `a(Y)` (the parent link), and reads both paths.
- Refuse a re-parent that makes a cycle (Y on `anc(P₂)`).
- If child lists live elsewhere, state where, and make the re-parent write there.

## H6. Substitution targets aren't held by retention, so compaction can delete F′ (BREAKS)

`Substituted{F → F′}` lets an old catalog that names F resolve to F′. Normal compaction later merges F′ into G and deletes F′. That is safe for live catalogs, but nothing counts F′ as referenced by the **restore sources and old caps** that name F.

A later restore resolves F to F′, and F′ is gone, so the restore fails. Chains have the same problem: F → F′ → F″ after a second erase.

**Fix:** the reference counting that drives file deletion treats every source naming F as a reference to `resolve*(F)` (the end of the chain), for as long as that source is restorable. Compaction substitutes too: a compaction that consumes a substitution target records `F′ → G` in the same map, or keeps F′.

## H7. The substitution map's volume and where it sits (GAP)

Open erases stay open while any restorable source below v exists, typically for the backup retention (weeks). Routine per-user erasure touches many files, so the inline map in `Λ` and in every `Snapshot` grows with (erases over retention) × (files per erase). Every poller after a trim receives it.

**Fix:** store map segments as immutable, content-addressed objects referenced from `Λ`. `Snapshot` carries only their roots, and resolution looks up a segment on demand.

## H8. Who appends `Restored` (GAP)

§1 R-HOME lists `Restored` among the records that go through D's home. RS1.1 has the restore desk CAS-append it. If home appended it:
- a restore from a backup while D's home is down could never write the marker;
- a home would be fencing its own pending appends.

**Fix:**
- The desk appends `Restored` directly. It is the one record D's home does not append.
- Before the marker, the desk fences D's old writers at Logkeeper (head CAS on every shard database of D), so the old incarnation can no longer commit anything to fence.

## H9. Migration: an erase straddling the switch (GAP)

"A database whose `Λ` is not yet backfilled stays on §5's gating erase." Interleaving:
1. The backfill builds `Λ(φ)` and enters the open gating erases.
2. A gating erase commits in D.
3. D switches to §5.1.
4. A fork joins `Λ` and never sees that erase.

**Fix:** switch per family, atomically. Either quiesce erases in the family while the backfill runs, or, once `Λ` exists, make the gating path also append `Erase` through home (a dual write) until the switch.

## H10. The steward (GAP, liveness only)

"Live member with the lowest `Join` position":
- **Parked members.** "Live" must exclude parked members, judged from `Park`/`Wake` in `Λ`. Otherwise a parked steward leaves `Λ` untrimmed indefinitely.
- **A failed steward's home.** It trims nothing until its own failover. That only delays trims, so it is liveness only.
- **Stale stewards.** The CAS on the head makes the stewardship check atomic with the `Snapshot`. A stale steward's trim below its own durable `Snapshot` is still safe. Sound.
- **Older pollers.** A poller on older code that receives a newer-schema `Snapshot` must refuse and fail over rather than misread what it owes. State this.

## Purge held until S2: no deadlock (checked)

S2 depends on:
- the `Λ` acknowledgement;
- the durable `L_D` entry;
- lease acknowledgements, or expiry: bounded in lease mode, immediate in clock-free mode.

None of these depends on a purge. The things that do wait on purges are:
- retiring entries (H7 in rev 5);
- shared-object deletion (FM6);
- disposal of a giver that carries purge dues (H4 in rev 5).

None of those is on S2's path. A disposed holder that stops polling only delays S2 until its lease expires. A placement wait (E3.1) never waits on a purge. **No cycle.**

## Checked and closed

- **G1, the race it targets.** Home's CAS against the desk's marker: the winner is ordered. An `Erase` that lands before the marker is re-applied, and one that lands after is fenced. The only exceptions are the cases in H1 and H2.
- **G6.** One appender per database. `L_D` is appended in the step that observes the `Λ` acknowledgement, so `L_D` never runs ahead of `Λ`.
- **G4, RS6.** A restore into a new id is a fork, and the catalogue boundary and KMS shredding are stated.
- **G7 and G8.** The ceiling fields and the lowering order are right.
- **G9.** Purge is armed at the copy and held until S2. Nothing irreversible precedes the `Λ` record.
- **G3's arithmetic.** There is no double subtraction for current-cut aggregates. The leak at old cuts is H4.

## Verdict: SOUND WITH FIXES

Four breaks need concrete fixes:
- **H1:** the restored writer re-arms the dues of its restored state, and RS4 checks that state.
- **H2:** take `r′` from `Λ`'s maximum, and key erases by `(D, r, v)` (or resume D's line above the largest version recorded).
- **H4:** refuse old-cut aggregate reads that span an erase, or correct them by the per-erase `δ` kept while the cut is retained.
- **H6:** reference counting holds substitution targets for every source that names the original.

H5 breaks if child lists live at the parent: the re-parent must write both parents' anchors.

H3 and H7–H10 are gaps.
