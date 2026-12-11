# Adversarial review of R60: fork, restore and declared loss at N > 1

Checked against RTDB origin/main 7c7a0f63f4 (fd076cca68 plus 7 commits, none of which touch fork, restore or loss) and logkeeper origin/main. Nothing was built or run. Each finding gives an interleaving, a severity and a fix.

## A. The claim "today's N > 1 fork, restore and loss is UNGUARDED"

**True, and worse than the note says.**
- `ports.rs:607–634` dispatches `ForkImage`, `ForkRoot`, `PinForkRoot`, `ForkAt` and `RestoreTo` straight to `db.forks()`, with no `is_sharded()` branch.
- `writer/multi/{restore,fork}.rs` have none either.
- The only N > 1 refusals (`SHARD_UNSUPPORTED` in `writer.rs:437, 2872`, `erasure.rs:114`) are on other paths.
- fd076cca68's "restore at N > 1 stays refused" has no code behind it.

**What can go wrong on main today:**
1. **`RestoreTo` at N > 1.** `shard_runtime` (`runtime.rs:105–170`) clones the segment log into `SegmentHomeLog` ("from here home is the one appender"). It does **not** take `WriterCore.write_state.writer`.
   - `restore_to` → `fork_point` → `retained_root` → `flush_as`, then `append_restore` → `reserve_control` → `authority.append`. All of this runs over the WriterCore's own writer and head, under the **same writer epoch** as `Home`.
   - Outcome (a): the Lsn is stale. The append conflicts at the keepers and `begin_write_recovery` runs on the core while `Home` keeps appending.
   - Outcome (b): `refresh()` brought the core current. `Restored` then lands in home's log at a version that `Home`'s sequencer never granted, with no A20 and no V6′ gate. It is never shipped to the other shards, and `Home`'s next append collides at that Lsn.
   - (b) is a half-applied restore: home is restored and the shards are not (RC1 broken). I could not tell (a) from (b) without running it.
   - `retained_root` also runs `publish_catalog` from the core's stale catalog, which can publish a root of roots that lacks the shards' roots.
2. **`ForkImage`/`ForkAt` at N > 1.** The child is cut from home's root alone. Its listed shard roots are whatever home's root last named, and their frontiers may be below c. The child then holds home's share of an `Xact(v ≤ c)` without the participant's share.
3. **`DeclareLost` of the home database (by name).** `seats.rs:1236` `loss_successor_root` → `fork_lost` over home's checkpoint only.
   - It does not call `child_catalog`, so nothing clears `places`. The listed shard roots may lag home's `through`.
   - D's shard databases and their seated writers are left running: there is no disposal and no fence.
4. **Loss of a non-home shard database.**
   - `DeclareLost` takes a pool name, and shard databases appear to be unnamed, so there seems to be **no path at all**.
   - Fail-over of s needs s's log, which is gone, so V9′/X8 never completes. The database then stalls instead of corrupting, which is an availability failure rather than a safety one.

**Fix now, independent of R60.** Add a hard guard: refuse `RestoreTo`, `Fork*`, `PinForkRoot`, `RetainedRoot` and `DeclareLost` with `SHARD_UNSUPPORTED` when `is_sharded() || options.shards > 1`, until S1 lands. **Severity: HIGH (live on main).**

## B. Findings on the design

### 1. HIGH: X7 under a declared loss contradicts durable Commit copies (RC2, X7)
**Interleaving:**
1. s coordinates `Xact(v)` with participant q, and v > f_s.
2. s's record is durable at the keepers. q writes and durably frames its **Commit** copy. Its K6 report reaches home, so a scoped erase's entry may even be written (K8).
3. s's keepers are lost. s's installed end is now the `End{Lost}` durable point, which is f_s.
4. §2 step 4: s′ "voids" v and re-sends decisions, so q receives `Void(v)` over a durable `Commit(v)`.
5. Home's `XactLedger` has v as Commit (from the report) and now Void (from s′).

The copy is keyed by v and idempotent, so q either faults or flips an outcome it already exposed. A20 can wedge on a conflicting decision. The note's own counterexample 2 shows X7 is unsound under loss, yet step 4 still runs it.

**Fix:**
- From `ShardSuccession{cut: C}` on, s′ issues **no** X6/X7 decision for any v > C. Every v ∈ (C, vr) is decided "undone by cut".
- `undecided_below` counts those versions as decided once the succession commits.
- No participant writes a `Void` over a `Commit`.
- s′ re-sends decisions only for v ≤ C, which are all in its root by the definition of u_s.

### 2. HIGH: u_s cannot be computed from home's state; the "nothing undone" shortcut is unsound (RC4, RV1)
**Background.** The design says "Home knows every grant from its sequencer state and Marks." In fact:
- The sequencer's per-grant state is in memory and is lost on a home failover.
- The Mark carries only `last_grant_s`, and that value **decreases**: §12 says "`last_grant_s` may decrease after a release", and `home/mark.rs:114–120` retracts a landed owed entry to 0.

**Interleaving:**
1. T1 is granted to s at v1 > f_s. It lands in s's log and is acknowledged.
2. A later Mark retracts s's entry to 0.
3. T2 on q reads T1, commits at v2 and is acknowledged.
4. Home fails over. Then s's keepers are lost.
5. The new home sees `last_grant_s` = 0 ≤ f_s, so "s had no grant above its durable root, C is the head, nothing is undone".
6. s′ lacks T1 and q keeps T2. That is the non-prefix state the note set out to exclude.

**Fix:** add a **monotone** per-shard high-water mark `issued_s`, the greatest version ever granted to s. It is never retracted, carried in full Marks and in the root-of-roots vector.
- If `issued_s` ≤ f_s, set C = head.
- Otherwise set C = f_s. That is conservative and needs no per-grant history.

The exact u_s − 1 is an optimisation that is valid only while the live sequencer that issued every grant above f_s is still running.

### 3. HIGH: *Restoring* is entered before anything durable records it (§2 step 2 before step 3)
**Interleaving:**
1. s is declared lost (`End{Lost}` on its head).
2. Home enters *Restoring*, in memory only.
3. Home fails over before `ShardSuccession` is appended.
4. The new home runs V9′: every shard must register or be failed over. s cannot register, and an ordinary fail-over cannot install a writer on an ended head.

There are two bad outcomes:
- The database stalls forever.
- If the failover driver treats an ended head as "failed over", the new home grants and acknowledges commits. A resumed procedure then undoes them, which breaks "nothing acknowledged after the declaration can be undone".

**Fix:** make the first act a durable gating home record `ShardLossDeclared{shard, lost_db, successor_db}`. *Restoring* is derived from that record on replay, and V9′ counts a shard named by it as failed over. `ShardSuccession` then adds the cut.

### 4. MEDIUM-HIGH: a new database (fork child or D′) needs the placement at C, not the current one (RC1)
**The gap.**
- `roots_for_fork` and `shards_to_flush` iterate the **current** placement.
- `child_catalog` drops `places` and lists one root per current shard at frontier ≥ C.
- A `Place` or merge in (C, head] means the shard that owned place X at C may no longer be listed, or may no longer list X's files: a merged giver is disposed, and a giver's root after the give has dropped X.
- The receiver's root lists X's files by reference, but may also carry the adopted tail.
- Reading every listed root under `time(C)` is not shown to yield each place exactly once, from its owner at C.

**Interleaving:**
1. Merge q into home at vM > C, then disposal of q.
2. Home is lost, with C = f_H < vM.
3. D′ lists home's root at f_H, which does not yet hold the re-admitted files, plus the surviving shards' roots.
4. q is not among them, so X at C is missing.

The design does not say whether `child_catalog` can recover X here.

**Fix:**
- `child_catalog(parent, roots, placement_at(C))` records, for each listed root, the ranges its shard owned at C (`owner_at(place, C)`, I10), and the reader filters each root to those ranges.
- Flush every shard that owned a range at C, including retired givers still inside the R53 window.
- Refuse a fork or loss cut below a merge whose giver is already disposed.

### 5. MEDIUM: a quiet shard leaves C unbounded in time (cost, RC5)
**The gap.**
- Shards flush on `UnpublishedGate` by bytes (U), never by age.
- A shard that receives one small write and then idles keeps f_s at that version indefinitely.
- Its loss then undoes everything every shard wrote since (C = f_s, see 2). The table's bound "s flushes at U unflushed bytes" is a byte bound, not a time bound.
- RC5's new clamp, min over owners' durable root frontiers, then pins the **whole database's** history floor to that quiet shard.

**Fix:** flush each owner by age as well, for example whenever its oldest unflushed grant is older than one full-Mark period or a `max_unflushed_age`. Bound the undone interval and the floor pin in time, and state it in §7.

### 6. MEDIUM: the reservation book is never rewound, so a single-use redemption is burned by an undone attempt (R40)
**Interleaving:**
1. The client's conflict k is redeemed at home (`redeem_conflict`, `reservations.rs:265`) at v ∈ (C, vr).
2. Its attempt settles at v′ ∈ (C, vr).
3. The restore undoes both.
4. The client retries `redeem_conflict(k)` and is refused `RESERVATION_REDEEMED`. Its priority is gone, though its write never happened.
5. Worse, a dedup of the settled turn can answer with a receipt that lies in the undone interval.

**Fix:** `Restored` folds the book by position.
- A `Reserved`, `Redeemed` or `Ended` event above C reopens: the turn lapses with a reason and the redemption becomes available again.
- A turn settled above C answers a restore-kind refusal that names the marker, never its receipt.

### 7. MEDIUM: the kept fork and S2 are ordered against each other (S1, S2)
**The conflict.**
- `keep_undone` must pin `fork_roots(vr−1)`, which needs every owner's root at frontier ≥ vr−1, inside the same `Restored` record. At N = 1 that is the invariant "never a kept fork without its name".
- S2 has a remote owner flush only when the `Restored` ship arrives, which is after the record commits.
- So the kept fork's root of roots does not exist when the record is written.

**Fix:**
- Between `begin_global_after_slot` and `commit`, send S3 `FlushThrough{vr−1}` to every owner with live rows, as `fork::restore` already does for local writers. Wait for each answering `PublishShardRoot`.
- Keep S2 only as a check that refuses `RESTORE_UNFLUSHED`, not as the trigger.

### 8. MEDIUM: restore-to-time lacks *Restoring*, and home speculates past `Restored`
**The gap.**
- §5 and V6 let home's own pipeline speculate past a gating global.
- For `Restored`, a home decision at v > vr, made over the pre-restore head, reads rows in (C, vr) that are about to be undone. That is counterexample 1 again, on home.
- At N = 1 the writer holds the database for the whole restore. N > 1 has no equivalent.

**Fix:** a committed `Restored` bumps home's speculative generation and re-decides the suffix (as K10 does). Alternatively, use the *Restoring* refusal for every restore, not only for a loss.

### 9. MEDIUM: physical erasure can be undone at s′ and D′ (RE3, X20, R53)
**The gap.**
- s′ is born on s's DurablePoint **checkpoint**. Suppose a K11 rewrite of a closed unit U's file F, or the anchor-table compaction after a purge, reached s's catalog only through log records and a root above that checkpoint.
- Then s′'s root names the pre-purge F.
- If F was collected, s′ cannot open. If F was kept, U's rows are back on disk past `LEGAL_ERASURE_BOUND`, and the purge receipt has already landed, so the K11 pass never revisits U.
- RE3 claims fingerprint sets find "undone, capped versions in survivors' files". It says nothing of **inherited** files whose unit has already settled.

**Fix:** pick one of two.
- Define K11 completion, and the R53 `Purged` state, as covered by each owner's durable checkpoint.
- Or, at every succession and every birth over an inherited root, re-run K11 over the inherited files for every closed unit whose purge completed after that root's frontier.

### 10. MEDIUM: reusing the same `ShardId` aliases keyed completions
**The gap.**
- Many protocol items are keyed by shard, or by (shard, version), with "repeats judged by durable records":
  - `PublishShardRoot`, `XactFloor`, read leases, `SeatHint`s;
  - pulled `StagingWork` and `ScopeWork` answers;
  - K6 report dues `(v, participant)`;
  - `DueTarget`, R62 cursor-hold delivery.
- A zombie node still seated for s at epoch e has dead keepers but a live process. It can still:
  - answer pulled mail;
  - accept a `StagingWork` against object storage;
  - renew a read lease.
- Home then credits s′ with work that s′ never did, for example a staged part that s′ does not hold, which faults at Publish.
- The reverse also happens: s′ meets s's completed key and is answered "already done".

**Fix:**
- Key every shard mail item, answer and completion by (shard, database id, epoch).
- `ShardSuccession` rejects epoch e outright, and invalidates every completion of s above f_s (staged parts, leases, X9 floors), so they are redone or refused.

### 11. MEDIUM: a cursor at p ≤ C does not survive at D′
**The gap.**
- §3 says a D cursor at p ≤ C "continues" at D′.
- But (p, C] of D's history lives in D's shard streams and files, and §2 disposes D's shard databases once `ForkMaterialized` lands.
- R62 holds are dropped (`fork_child` drops pins), so the feed from p to C can be collected out from under the cursor.

**Fix:** pick one of two.
- Carry the R62 holds into D′ as ancestor holds, and delay disposal of D's shard databases until every carried hold is past C.
- Or refuse p < C with `feed-restored` and require a re-snapshot.

### 12. LOW: a time cap cannot split a V11 tie group
**The gap.**
- `Restored` caps by time: `restored_shard` keeps the head if `cut.system_time <= cap`, and files are read under the cap.
- V11 allows ties, and the testkit emits them. Control records take "a version but no time" (`home.rs` `begin_record`).
- If t(u_s) = t(C) (or t(f_H + 1) = t(f_H)), the cap keeps the frames at u_s, so a lost share is "kept" on survivors.

**Fix:** set C = the last version with t < t(u_s) (`batch_at(t(u_s) − 1µs)`). Alternatively, apply the cut by position everywhere: `Restored.position` already exists.

### 13. LOW: several losses, or a loss during a pending restore
**The gap.**
- If r is lost while the procedure for s waits on A20, any `Xact` involving r stays undecided until r is declared, so the wait deadlocks.
- If s is lost while a restore-to-time is pending, s′ applies the pending `Restored` over a root below it, and a second cut is needed.

**Fix:** use one procedure with C = min over every owner declared lost. A declaration that arrives during a pending `Restored` lowers C before commit, or is queued as the next incarnation boundary.

### 14. LOW: X9 and transient seats
**X9.** Coordinators never receive s's copies for v ∈ (f_s, vs).
- Fix: `ShardSuccession` must release the X9 floor for those versions, which are undone.

**Transient seats.** Under a home loss, a transient seat must run X6 before it flushes to C. Otherwise a participant's owed copy at v ≤ C is not in its root, and X5 forbids that root anyway, so the flush stalls.
- Fix: state that `WriterSeat::Transient` runs X6.

### 15. LOW: N = 1 bytes
**The risks.**
- `HeadAnnex` has one `TAG` (`rtdb/head-annex/v4`). A "v5 tag" changes N = 1 heads unless the encoder still writes v4 whenever `version_ceiling` is absent.
- Older readers fail `strip_prefix(TAG)` on v5, which is a hazard during a rolling upgrade.
- `Restored.cause` and the S7 receipt fields (`cut`, `undone`, `cause`) must be absent at N = 1, or the N = 1 `Restored` section and the cell.v1 response change.

**Fix:** keep these fields optional and skipped when absent, and write a test that compares N = 1 restore, fork and loss bytes before and after.

## C. Claims that hold

**`version_ceiling` (RV2) is sound.**
- The Logkeeper head register is independent of keepers. Lifecycle changes, `End{Lost}` included, carry the annex (`contract/src/roles.rs:133`). `set_annex` is a versioned CAS, refused on `End`, so a zombie home cannot raise the ceiling after the loss is sealed.
- CAS before lease survives a crash between the two: at worst the ceiling is higher than needed. A zombie inside its lease grants only up to `lease_v` ≤ ceiling.
- Required: a resumed home must also check that the ceiling covers its new lease before granting, and F′ must be read from the ended head.

**In place, no version is reused (RV1).** Versions in (C, vr) stay named and are refused by `check_not_undone` on every owner.

**RE1 and RE2 hold for the ledger and mask.** They live outside every log, and `DbHead::restored` keeps erasure state. UnitScopes anchors and markers are kept, which only widens what an erase must still reach. RE4 covers s's lost registrations. The physical side is finding 9.

**RC3 and A20.** `Home::decided_below` (`home.rs:2132`) waits on every undecided `Xact` below the version, not only on home's slot. The note understates its own base here. For a loss it needs finding 1's "decided by cut".

**Escrow (R59).** The R59 folds after a restore hold when C is a true cut. Remote owners need a driver for `fold_own_headroom`, since `fork::restore` folds only the writers it was given.

**Placement survives a restore.** Placement is never rewound, and a receiver serves history at C from its giver's files by reference. That holds in place, but not for a new database (finding 4).

## Verdict: SOUND WITH FIXES

The whole-database cut is the right decision, and no design that changes a primitive is needed. Findings 1–3 must be fixed before implementation:
1. Decide every v > C "undone by cut" instead of running X7 under a loss.
2. Base the cut on a monotone `issued_s`, not on retracting Marks.
3. Make *Restoring* durable.

Findings 4–11 are required amendments to state. Separately, main needs an immediate `SHARD_UNSUPPORTED` guard on the lifecycle fork, restore and loss paths at N > 1.
