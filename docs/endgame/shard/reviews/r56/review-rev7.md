# Adversarial review: SHARD-v2 §5.1 rev 7 (a delta over revs 5 and 6)

Read against NOTE-rev7.md, NOTE-rev6.md, NOTE-rev5.md, SHARD-v2 on origin/main (a19d52b3), R57 RECONCILED rev 3, and the reviews of revs 2–6.

## Summary

Rev 7 is a real simplification:
- **The restore as an X6 successor** closes H1 and H8 cleanly.
- **The epoch rule `r′ = 1 + max`** closes H2(a).
- **The complete-cut rule** closes H3.
- **The re-parent rule** closes H5.

What remains:
- **Version floor.** `v_floor` is computed from versions that appear in `Λ`, and most granted versions never do. So versions *are* reused.
- **Compaction and the catalogue.** Folding a catalogued file into a compacted file can lose the cap's history.
- **Contribution trail.** Exact for sums and counts, but not for epoch counters. "Exclusive place" is ambiguous over time, and the trail must move with handoffs.
- **Migration.** Quiescing does not cover forks that are already in flight.

---

## K1. `v_floor` misses every version that never reached `Λ`, so versions are reused (BREAKS)

§1.3: `v_floor = 1 + max(v of any record of D in Λ, the source's cap)`. `Λ` holds only erase-related records. Interleaving:
1. D's old incarnation has granted versions up to 900. Its last `Λ` record is at 300.
2. D is restored from a backup at cap 400, so `v_floor = 401`.
3. Versions 401–900 are granted again, to different content.

Consequences:
- **Positions held by clients.** Feed cursors, R30 continuations, `CutTime` answers and leased cuts from the old incarnation now name different states. A feed resumed at 850 skips or misreads.
- **Erase replies.** A retry of an old erase `(D, 850)`, whose `Λ` append was fenced (so it never landed), now matches a *new* `Xact(850)` and answers `erased` for a different transaction.
- **External keys.** Any receipt or external ledger key derived from a version is reused. The claim "no key ever reused" is false.

**Time.** V11 needs `t` non-decreasing in v, and SHARD-v2 V9′ resumes above `lease_t` for this reason. A restore that runs its home on a node whose clock is behind the old incarnation's `lease_t` would hand out times the old line already used.

**Forks.** Rev 5 drops the `Join` base from `Λ`. If a fork reads its parent's files by reference at base b and D's new line reuses b, the meaning of b changes under it. Nothing in `Λ` constrains b.

**Fix:**
- During the fence (§1.2), read the old incarnation's installed end on every shard database, and home's last durable Mark (`lease_v`, `lease_t`).
- Set `v_floor = 1 + max(those, Λ, cap)` and `t_floor = lease_t`.
- If the old databases are lost (disaster), record `lease_v` and `lease_t` durably outside the database: in the restore catalogue at every lease extension, or in `Λ` at a coarse interval with slack added.
- Put the fork base b in `Join`, include it in `v_floor`, and have the catalogue pin the parent files a fork references.

## K2. The restore catalogue: placement, atomicity, and compaction losing the cap's history (BREAKS)

**(a) Placement and durability.** It is said to be "a restore-exempt metadata store outside every database", but rev 7 never says which store. Restore safety rests on it, so specify it:
- a Logkeeper database per installation, or a per-family part of `Λ`;
- its durability and failover;
- that it is updated only by keyed CAS;
- that it is never rewound, short of the X17 DR boundary.

**(b) "In the same step" spans two stores.** The file rewrite publishes a new root in D's shard database, and the catalogue is a separate store. No single step covers both. The protocol must be an ordering:
1. write F′;
2. CAS-rewrite the catalogue entry for each source that names F;
3. publish the live root naming F′;
4. delete F once neither the live roots nor the catalogue name it.

The purge receipt waits for step 2.

Two concurrent rewrites of one catalogue entry (two erases' purges, or a purge and a compaction) need a CAS on the entry. Otherwise one overwrites the other, and the entry ends up naming a deleted file.

A restore that reads an entry still naming F, after step 1 but before step 2, restores U's bytes physically. Masking is still correct, because the restore catches up from `Λ`. But re-application at `v_r` must also **arm purge dues in the restored database**, and rev 7 doesn't say it does. Without them, the restored files keep U for good.

**(c) Compaction is not content-preserving for a cap.** "A compaction folding F′ into G rewrites the entry." But compaction can merge files across version ranges and garbage-collect old versions below the live history floor. Interleaving:
1. A backup at cap 400 names F′, which holds row R at its version-300 value.
2. R is updated at 700. Compaction folds F′ and the newer file into G and keeps only R's value at 700, because 300 is below the live floor.
3. The catalogue entry is rewritten to G.
4. Restoring to cap 400 yields R's value at 700, or no row. The restored state is silently wrong.

**Fix:** only content-preserving rewrites may rewrite a catalogue entry: a purge substitution, which removes exactly U's rows and derived entries, or a compaction that preserves every version at or below the source's cap. Any other compaction must leave a catalogued file alone. This is what pinning backup files means today; keep it.

## K3. The contribution trail is exact for invertible sums but not for epoch counters (GAP; leak for epoch-style aggregates)

| Aggregate | Exact under §3? |
|---|---|
| SUM, COUNT, kept counts (R28), length | Yes. These are group sums, and the trail is per (place, owner, label). |
| df and text statistics | Yes, **if the trail is per term**. Its size is U's vocabulary times U's writes in the window. State it. BM25 inputs derive from these and stay exact. |
| Label visibility, caps, retirement (R27/R36) | Yes, because R57 §3.1 makes each a pure function of the per-label sum at the cut. Apply the function to the corrected sum. |
| **Epoch counters** (R50 per-term epochs; any count of label transitions 0→1) | **No.** An epoch number counts history, not the sum at c. U-driven transitions before c are baked into it. `partial(c) − trail(c)` doesn't remove them, so an old-cut epoch read reveals U's activity. Classify these as non-invertible: computed from rows under AD1, or refused at old cuts over `Fam` places. |
| min/max, distinct, top-k, R34 ordering statistics | Not invertible. They are already computed from rows under AD1 (R57 §3.1), which is exact. |

**Other derived statistics.** Zone maps, filters, router calibration quantiles (R57 I3) and other data-derived statistics:
- Where they live inside a file, F′ recomputes them.
- Where they are kept per place or per owner, they are U-influenced state at old cuts. Router quantiles encode U's values.

**Fix:** X13's shells classify **every** stored data-derived statistic as row-derived (purged), invertible (trail) or non-invertible (computed from rows, or refused at old cuts). Each read path that returns one must use the class's rule.

## K4. "Exclusive place" must be judged per cut, or the leak returns (BREAKS as worded)

§3 says that "a `Fam` place where every unit is masked contributes nothing at any cut after S2". When is "every unit masked" judged?
- **Judged at the erase, or now.**
  1. The place held only U at v, so it dropped out, and no trail was computed.
  2. Later, unit W (not erased) writes into the place. The place is no longer exclusive.
  3. An old-cut aggregate at c < v now uses `partial(c)`, which includes U, with no trail. The leak returns.
- **Judged at the erase, other direction.** If W's rows were in the place at an old cut c and later deleted (not erased), dropping the place at c returns 0, while the admitted rows give W's contribution. The answer is wrong.

**Fix:** "exclusive" is judged **per cut c**, from the units present at c. Alternatively, and more simply, always compute the trail, with "exclusive" as an optimisation that is valid only while the place stays exclusive through the whole retention window. If a non-U write later lands in a place that was dropped, the trail must already exist. So compute it at the erase whenever the place *could* admit other units.

## K5. The trail must move with handoffs, and must survive key shredding (GAP)

- **Carry.** The trail is keyed by (place, owner, label). A `Place` that moves the last cell of a place carries the partials (R57 §3). The trail entries for the moved owner must move with them under the same absorption key, `(giver, Place version)`. Add them to H1.
- **Retention and shredding.** The trail is U's per-label contributions over time, that is, a copy of U's values. Rev 6 already accepts that old roots physically keep U's contributions in the aggregates until the window passes, so the trail is no worse. But:
  - X17 and X13 must state that it is retained, and never readable except through the correction.
  - It must not be encrypted under U's unit key. Shredding at FM6 would destroy it while old cuts are still readable, and the leak would return. Encrypt it under a system key.
- **Trail floor.** It should be `min(history floor, oldest pin)` in the live database. Restored databases compute their own at `v_r` (§3), which is correct.

## K6. Migration: quiescing misses forks already in flight (GAP; a break for a fork in flight)

§5.1's step 1 refuses *new* forks and erases with `family-migrating`, but:
- **No single place to set it.** "In the family" is spread across member homes and the forking desk, and `Λ` doesn't exist yet. A desk that checked before the flag was set can finish a fork after step 2 enumerated the members. That member gets no `Join`, so it is never masked.
- **The wait covers erases only.** Step 1 waits for in-flight gating erases to be decided, not for in-flight forks.

**Fix:** use `Λ` itself as the flag.
1. First CAS-create `Λ(φ)` holding a `Migrating` record.
2. From then on, every fork must CAS a `Join` into `Λ` (the fork desk checks for `Λ`'s existence linearizably, as in rev 4's store-buffer pattern), even while migrating.
3. The backfill enumerates members from `Λ` and from the recorded parent links, and enters `Erase` records for erases still open.
4. Then append `Migrated{φ}`.

A fork that started earlier either `Join`s by CAS, or finds `Λ` and joins.

## K7. Nits

- **New-id restores.** Rev 7 §1 covers restores in place and from backup. State that rev 6 RS6 still applies: a new-id restore is a fork.
- **Old appends between the fence and the marker.** The old home is still alive and can append to `Λ` after the Logkeeper fence and before the marker, for example an `Erase` for an `Xact(v)` with `v > cap`. Step 5 then re-applies it (U stays erased; atomicity holds modulo restore, as stated). The retry reply answers `erased`. This is consistent, but say so.
- **Restore catalogue and `Λ` retirement.** H7 ("no restorable source below v") is now judged from the catalogue. State that `Λ` `Erase` retirement reads it.

## Does the delta reopen anything?

- **G1 (restore racing an append):** still closed. Fence the writers, then the marker by CAS, then the X6 replay, then the catch-up.
- **B6/G2 (restore-exempt map):** closed only if K2's catalogue really is never rewound and its rewrites are ordered.
- **B7 (restore over purged files):** closed by catalogue rewrites, except for compaction under K2(c).
- **The G3 leak:** closed for sums. It reopens for epoch counters (K3) and for "exclusive" judged at the wrong time (K4).
- **H2(b) (reused versions):** **not closed** (K1).
- **Everything else** (F1–F10, M1–M6, R1–R12, B1–B12, G4–G9, H3, H5, H8, H10): unchanged and closed.

## Verdict: SOUND WITH FIXES

Three breaks remain:
- **K1:** `v_floor` and `t_floor` must come from the old incarnation's installed ends and `lease_v`/`lease_t`, not from `Λ`; fork bases go in `Join`.
- **K2(c):** only content-preserving rewrites may rewrite catalogue entries; others leave catalogued files alone.
- **K4:** judge "exclusive" per cut, or always keep the trail.

K2(a, b), K3, K5 and K6 are gaps with direct fixes:
- name the catalogue store and its CAS ordering, and arm purge in restored databases;
- classify epoch counters as non-invertible;
- carry trails with handoffs, under a system key;
- quiesce migration through `Λ` itself.
