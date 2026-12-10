# Review: SHARD-v2 §5.1 rev 10

Checked against RTDB origin/main 95ba256bce, including:
- 6101b737f9, speculative submits;
- 226efb0a9d, Stage, Publish and Abandon;
- 95ba256bce, the fence on speculative delivery;
- `shard/src/writer/adoption.rs`, `shard/src/index_read.rs` and `shard/src/sharded.rs`, for positions.

## Summary

Registered containment (B) closes N1. The questions about positions in N4 resolve favourably. K11 is the right shape.

**The core is not yet SOUND.** As written, the submit check (K9) compares only D's **ledger mark**. That misses two decide-before-grant paths:
- at a **participant**, a batch decided before its copy at v but appended above v (the mark isn't raised yet);
- in a **fork member**, where the relevant mark is the issuer's lineage mark, not M's.

Speculative pipelining also needs the refusal to cascade to every request decided over a refused one. Each fix is small.

---

## N1: registered containment (closed, with three gaps)

**The freeze race.**
- A first write of U into X is an attach: it writes `a(U)`, so `a(U)`'s owner is a participant.
- By X4 at that owner, an attach below the freeze is decided before `Erasing` is framed. One at or above the freeze reads `Erasing` and is refused.
- A write into an already registered X needs no attach, but X's owners at v−1 are in `P` (K5), so they fold at v.
- A write by a non-owner of X is impossible: writes go to the cell's owner.

So containment holds. **Closed.**

**A `Place` after registration.**
- Registration is per place, and `P` takes `owners_at(X, v−1)` over **all** of X's cells. So a split X (R57) puts every owner in `P`, which is sound.
- K5 defers the grant while a `Place` on X is pending. A `Place` after v carries the fold (K12).
- **Cell granularity is not needed for safety.** It would only narrow `P` for split shared places, which is a cost question.
- **The marker under R57's range filter.** A place-level marker has no cell, so a range-filtered adopt may drop it, as the mask could in F4. The cost is only a repeat attach, which is idempotent and safe. To avoid the extra `Xact`, state that place-level markers are copied to every receiver of any range of X.

**Gaps.**
- **G-a. Where `a(U)` lives.** "In U's own place" assumes that U has a place. For units that only appear in shared tables (a user column in an audit table), there is no such place. **Fix:** an anchor table placed by unit digest, so `a(U) = cell(anchor_table, digest(U))`, created by the first registration.
- **G-b. A race in the switch-over backfill.** §5 says "writes stay on today's gated path until the scan completes". A write of U into a *new* place X after the scan has passed X is never registered, and after the switch an erase misses X. **Fix:** turn on K3 registration for every write **before** the scan starts (the gate still runs), then scan the existing rows, then switch.
- **G-c. Staged parts.** A part carrying U staged into an unregistered X sits at X's owner, which is not in `P`. It is not discarded at v (K6 discards only at participants), so the bytes stay until Abandon or expiry. **Fix:** staging a part carrying U registers `(U, X)`, which is an attach, refused under `Erasing` or a closed unit. Alternatively, K10's purge covers staged parts by closure. As of 226efb0a9d, staged *erasure* is refused at the hosted boundary, but staged parts carrying *units* are not.

## N2: the X19 submit check (BREAKS as written; the fixes are small)

**(a) Participants decide before their copy.**
1. Participant p decides batch B, which writes U, at its speculative head. This happens before the hold for v arrives, or before the decision of v is known.
2. X1 makes B's grant come above v. X4 makes B's append come after p's copy at v.
3. The mark is not yet raised, because publication follows the commit. So B's grant carries the same mark B was decided under, and K9 passes.
4. A row of U lands at u > v, at a participant, after the erase.

**Fix:** the check compares the request's decision **fold set** (copies folded plus ledger entries applied) with the shard's fold set **at append**. That covers both:
- copies at v applied since the decision, the local case;
- entries through the grant's mark, the non-participant case.

**(b) Speculative pipelining.** 6101b737f9 has the writer decide over speculative heads and stream advisory `Decided` frames. Refusing request r₁ at submit invalidates every later request decided over r₁'s speculative writes. **Fix:** a refusal under K9 cascades to the speculative suffix that read r₁'s effects. Re-decide them, or refuse them as the pipeline does on any fence. State that the `Decided` advisory frames for refused requests are withdrawn, never confirmed.

**(c) Staged Publish (R37).**
- Parts are decided at Stage and installed at Publish. Each part must record its stage-time fold set, and the install at u must run the check of (a) against it. "A Publish re-validates its parts" covers this only if the re-validation includes `is_erased` at u−1 **and** registration (G-c).
- State this for wr-stage.

**(d) Cross-shard `Xact`s.** These are covered: decisions read at u−1 under X2 holds, and any new `(U, X)` is an attach. No change is needed.

## N3: purge by closure (sound; cost gap)

**Correctness in every shard.**
- Shard flush runs `refresh_ledgers_now` before writing (`shard_flush`). Non-home shards' flushes get masks pushed from home's refresh (`plane().erasures`).
- `EraseMask` hides by a predicate over each version's units.
- So any compaction that runs after the mark drops versions of closed units in every shard. Sound.

**The cost.** "The erase job … remove[s] every version carrying a closed unit … in every database in `shards`", read literally, means scanning every file of D for each erase, because there is no index from unit to file. Routine erasure can't afford that. Under K3 and the fixed K9, no version of U can exist outside the reported list.

**Fix:**
- The erase job targets the reported versions, which is today's cost.
- The closure predicate is applied wherever compaction already runs, as a backstop.
- Add an audit invariant (a sampled scan) that no closed-unit version survives outside the list.
- Check that the backstop fits inside `LEGAL_ERASURE_BOUND` together with the rewrite bound (`policy.rs`).

## N4: the owed-entry map, reports, positions

**Positions are versions at N > 1. Verified.**
- `shard/src/writer/adoption.rs`: `Version(self.pipeline.durable().cut().basis.position())`.
- `index_read.rs` builds `Basis::new(db, cut.0)` from a `Version`.
- `ledger_sharded_erase` calls `applied_through(receipt.basis.position())` on home's version line.

So K7's "positions are versions" already holds, and the seam task to verify it is done.

**The owed map under home failover (GAP).** The map lives in home's memory. After a failover, the successor must know which versions below its mark are scoped erase `Xact`s that are still open, or K8's "every erase below v decided" can't be judged, and K8 can't make progress.

**Fix:**
- Home records each scoped grant durably: the grant record, or the Mark delta, carries "v is a scoped erase, with these participants".
- Each participant's report is a **durable due armed by its copy**. Mail is pulled, so it is redelivered until home acknowledges the entry written.
- The successor rebuilds the map from those durable records plus the redelivered reports, keyed `(v, participant)`, idempotently. Reports carry the outcome too, so a `Refuse` or `Void` decides v without the coordinator.

## Fork members: derived erase plus a per-member check (GAP; part of the N2 break)

K11 runs K9 inside M **against M's mark**. Interleaving:
1. A batch in M is decided before the **issuer's** mark is raised.
2. M's derived erase commits at `m_v`, but M's mark is raised only once M publishes. In between, M's grants carry M's old mark.
3. A batch decided under the old chain state is granted above `m_v` with no M-mark change, and passes.

That is the case in N2(a): a row of U lands in M after the issuer acknowledged. Reads are masked by R52, and K10's backstop removes the row eventually.

**Fix:** the decision fold set in M includes the **lineage `LedgerMark`** (`FamilyClosure::mark()`). The submit check runs `overtaken(decision_mark)` (which already exists: "a change planned before that entry is planned again") together with the fold of M's own copies. Grants in M can stay unchanged, because the shard reads the lineage mark through `hold`.

Today's R5c gating didn't close this either, since the issuer's acknowledgement never waited for M. With the fix, the core is **stricter** than today here.

## Other checks

- **K8 head-of-line, and the bound of X8 plus one failover.** Correct, and stated. No deadlock.
- **Multi-unit rows** (a message carrying U₁ and U₂). These register per unit, and K3 checks each unit. Fine.
- **[PRE] reclassification.** Agreed:
  - item 1 is narrow;
  - item 2 needs a test (as specified);
  - item 3 is real, and its K10 part is in the core;
  - item 4 has no gap.

## Verdict: SOUND WITH FIXES

The fixes, all local to K9, K11 and K7:
1. **N2(a) and members.** K9 compares **fold sets** (local copies plus the lineage `LedgerMark`) between decision and append, not only D's ledger mark.
2. **N2(b) and (c).** The refusal cascades through the speculative suffix. Staged parts carry their stage-time fold set and are checked at install.
3. **N4.** Scoped grants and participants' reports are durable dues, so a successor home can rebuild the owed map.
4. **Gaps.**
   - G-a: anchors placed by unit digest.
   - G-b: registration enabled before the backfill scan.
   - G-c: staging registers.
   - N3: the targeted purge plus the compaction backstop, within the legal bound.

With these, the core is sound and at least as safe as today on every path.
