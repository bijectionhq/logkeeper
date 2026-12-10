# Review: SHARD-v2 §5.1 rev 11

Checked against RTDB origin/main 479b69dd5d, including `dev/architecture/writer.md` (the batchable path, the speculative head, `Decided`), 6101b737f9, 226efb0a9d and 95ba256bce.

## Summary

Rev 11 closes rev 10's N2 paths: participants, members, speculation and staged parts. The fold-set check is the right primitive.

**One break remains.** K5's "durable scoped grant" is carried in the **Mark delta**, which SHARD-v2 writes coalesced and on demand, not before the grant. A home failover can lose the fact that v was a scoped erase. The successor then raises the mark past v without v's entry, which reopens C2.

The rest are gaps: the backfill must scan history, the anchor table must be exempt, and two claims need correcting.

---

## K9: the fold-set check at append (checked path by path)

| Path | Covered? |
|---|---|
| **Grant then submit** | Yes. A participant appends its copy at v in the same batch or an earlier one (X4), so `F_a` contains the copy's fold for any request appended above v. A non-participant can't write U at all without an attach (K3), which the freeze refuses. So the non-participant mark component is redundant inside D, though harmless. |
| **Adapter speculation** | Yes. Decisions are made on the actor over the speculative head. The caller-side prefetch is brought forward "under the head's erasures" (`writer.md`, `ReadSet::bring_forward`). `F_d` is recorded on the actor at decision time. |
| **Staged Publish** | Yes, provided the stage-time fold set is **persisted with the staged part**. Otherwise a successor writer that publishes a part staged by its predecessor has no `F_d`. State: durable with the part. |
| **Fork members: lineage mark after the grant** | Covered for physical erasure and reads. The claim "stricter than today" is **overstated**. The issuer's acknowledgement isn't ordered against M's appends, so any read-then-append leaves a window:<ol><li>M reads the lineage mark at t_R.</li><li>The issuer raises its mark and acknowledges.</li><li>M's batch lands, holding U.</li></ol>Such a row is masked by R52. If it landed before `m_v` at a participant, M's derived erase erases it. If it landed after, K9's copy component refuses it. So the outcome is sound, but "no row lands after the issuer's acknowledgement" doesn't hold, today or under rev 11. Restate it as "narrowed to one append round". |
| **Failover of the deciding shard between decision and append** | Yes. In-memory decisions die with the writer. A successor never appends its predecessor's decisions (retries re-decide, `writer.md` "join a pending submit" goes to the live writer), and fenced appends fail. Only staged parts persist, as covered above. |

## K10: the cascade and `Decided` withdrawal (consistent)

`writer.md`: "`Decided { position }` gives the ordered position and is advisory. The terminal reply can still report a withdrawal or an unknown outcome." Clients already must not treat `Decided` as final, so withdrawal is within the contract.

Speculative reads (95ba256bce) bind release to "the exact captured position … generation and mask". A cascade must therefore **bump the head generation**, or invalidate the captured positions, so that a speculative read over a withdrawn request is never released. State it in K10.

The footprints the cascade needs are already kept: "the speculative head keeps each recent decision's footprint".

## K5–K7: the durable grant and report dues (BREAKS as written)

**Where the record lives.** SHARD-v2 §3 writes Marks "coalesced to one append per keeper round … on demand, at lease extension, as a backstop". Nothing makes the Mark delta at v durable before the grant at v takes effect. Interleaving:
1. Home grants `(v, v+1)` as a scoped erase and sends the holds. The Mark naming v is not yet durable.
2. `Xact(v)` commits at C. Home fails before the Mark lands.
3. The successor resumes above `lease_v` and rebuilds the owed map from the durable scoped grants. v is absent.
4. A later erase v₂ > v completes, and the successor raises the mark to v₂. Its rule is "every scoped erase below v₂ is decided", and v isn't known as one.
5. v's report dues arrive afterwards. Its entry is written **below** the mark.
6. Leased readers (who re-read only "where a mark moved") and `committed_prefix` skip v. C2 is reopened. An erase may also be acknowledged out of order.

**Fix:** the scoped-grant record (v, `P`, scope) is durable in home's stream **before** the grant takes effect: before the holds and the grant reply. This is a write-ahead rule like A21's for gating globals (one appended record per erase grant; the Mark can still coalesce).

The successor also treats any version up to `lease_v` it can't classify as possibly scoped. It raises no mark past it until it reads C's stream (X6), or until reports or `Void` copies arrive.

**Refuse and Void without the coordinator, under X7: consistent.** Each participant writes exactly one copy per v. Its kind (Commit, `Refuse`, or `Void`) is fixed by C's record or by C's installed end, through X6 and X7. All copies agree. A report carries its copy's outcome, so home deciding from **one** report is just reading X7's decision, not making one.

Home must never decide from the **absence** of reports, such as a timeout. To learn the outcome, it waits for a report or reads C's stream through its installed end. State that.

## The anchor table placed by unit digest (gaps)

- **Exempt it from its own rules.** Anchor rows name U, and an `Erasing` record or tombstone must survive U's erase. So the anchor table must be exempt from:
  - K3 registration (otherwise the first registration would recurse);
  - `EraseMask` and the purge;
  - `T`'s "writes no row of a unit in `Fam`" (E7).

  State it as a system-table exemption.
- **Ordering in the backfill.** A marker at X's owner lets later writes skip the anchor, so **a marker must never exist without its registration at `a(U)`**. In the registration `Xact` they are written atomically. The backfill must either write both in one `Xact`, or write the anchor first. Otherwise a crash in between leaves a marker with no registration, and a later erase misses X.
- **Placement.** Placing by digest spreads the anchors evenly. Splits of the anchor table go through K5's pending-`Place` deferral. Fine.

## Copying markers to every receiver (sound; cost)

It is correct: every owner of any range of X carries the marker, and the givers keep theirs. Two costs:
- **Per owner.** A shared place written by many units holds one marker per unit at every owner.
- **On handoff.** A split copies all of them.

Bound it, or derive it. "Has X's owner ever registered U" could be a compact filter per (place, owner), refreshed from `a(U)` on a miss, because a miss only costs an idempotent attach.

## Registration before the backfill (closed, with one gap)

Switching K3 on first, with the gate still running, means every first write of a (U, X) pair registers during the scan. The scan races only with idempotent registrations. This closes G-b.

**The gap:** the scan must cover more than live rows:
- **history** within retention: the old versions of deleted or updated rows carrying U;
- staged parts;
- unpublished staged bytes.

If it covers only live rows, X holds U's historical versions but isn't registered. X's owner isn't in `P`, so those versions are not reported, and the targeted purge (K11) misses them. Reads are still masked (R52), but physical erasure depends on the backstop. Scan every retained version.

## K11: targeted purge plus the backstop, against `LEGAL_ERASURE_BOUND`

`policy.rs` already requires `T_INFLIGHT` plus the rewrite bound to stay within `LEGAL_ERASURE_BOUND`, which covers the targeted job. The backstop has **no** time bound: cold files may never be compacted. And "force compaction of every file holding a **reported** version" doesn't reach versions that were never reported.

So legal compliance rests entirely on completeness: K3, K9, and the backfill covering history. The sampled audit detects a failure; it does not prevent one. State that plainly: the backstop and the audit are defence in depth, not part of the bound.

## Verdict: SOUND WITH FIXES

1. **Break.** The scoped-grant record (v, `P`, scope) must be durable in home's stream before the grant takes effect. A successor must not raise the mark past a version up to `lease_v` it can't classify.
2. **Gaps.**
   - The backfill scans retained history and staged parts, not only live rows.
   - The anchor table is exempt from K3, `EraseMask`, the purge and E7, and a marker never exists without its anchor registration.
   - Staged parts persist their fold set.
   - A cascade bumps the speculative generation.
   - Home learns an outcome only from a report or from C's stream, never from a timeout.
3. **Claims to correct.**
   - The lineage component narrows the member race to one append round. It does not make the core "stricter than today" in the absolute.
   - The K11 backstop isn't a time bound; the legal bound rests on completeness.

Everything else holds: the fold-set check, the cascade within the `Decided` contract, Refuse and Void consistent with X7, and copying markers to every receiver. With item 1 fixed and the gaps closed, the core is sound.
