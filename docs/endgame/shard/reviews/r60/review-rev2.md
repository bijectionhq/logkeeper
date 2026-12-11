# Adversarial review of R60 rev 2

Checked against RTDB origin/main f695b32467, which includes the guard (32727d2bfe, 1e16928f76). Nothing was built or run. Each finding gives an interleaving, a severity and a fix.

## Summary of the open findings

| # | Severity | Finding |
|---|---|---|
| R1 | HIGH | `ShardLossDeclared` and `ShardSuccession` deadlock on A20. |
| R2 | MEDIUM | A survivor's in-flight commit is acknowledged during *Restoring* and then undone. |
| R3 | MEDIUM | (shard, database, epoch) conflates identity with authority, so K8 publication stalls. |
| R4 | MEDIUM | The book fold contradicts the incarnation binding. |
| R5 | HIGH (legal) | RE5 filters by masking position, which misses pending physical purges. |
| R6 | MEDIUM | `issued_s` must cover receipts of a `Place`, and a giver's tail trim must wait for the receiver's checkpoint. |
| R7 | MEDIUM | A quiet owner never sees the full Mark that should flush it. |
| R8 | MEDIUM | P\* for D′ is the placement at f_H, not at C. |
| R9 | LOW | X8 does not bound the wait on an owner that is lost but not yet declared. |
| G1 | MEDIUM | `RetainedRoot` is still unguarded on main. |
| G2 | MEDIUM | A database that split after its newest checkpoint passes the guard and orphans its shard databases. |

## G. The guard on main (32727d2bfe, 1e16928f76)

**What is covered.** `fork_point`, `fork`, `fork_root`, `restore_to`, `fork_lost` (when sharded), `fork_over` (a parked root with a `Place`), `open_restore_base`, and the unflushed-loss path (`require_unplaced_birth`). Finding A is closed for those paths.

**G1. MEDIUM: still unguarded, `AfterCutControl::RetainedRoot` → `Forks::retained_root(None)`.**
- With `at = None`, it runs `flush_as(Trigger::Park)` and then `publish_catalog` on the WriterCore's own writer while `Home` is "the one appender". This is the same stale-writer and stale-catalog hazard as review A.1.
- Fix: call `refuse_sharded` in `retained_root`, or route it to the root of roots.

**G2. MEDIUM: a split after the newest checkpoint passes the guard.**
- Interleaving:
  1. D runs at N = 1 and checkpoints at L.
  2. A `Prepare` creates shard database db_q, a `Place` gives it places, and db_q takes writes.
  3. Home's keepers are lost, and `DeclareLost(D)` runs.
- Home's durable root at L names no placement, so `fork_over` admits the loss, and the unflushed-birth case (`require_unplaced_birth`) admits it the same way.
- The successor is a correct prefix at L. But db_q stays outside D′'s lineage, outside the R53 window and outside the K11 erase plan. Its files keep rows of units that are erased later, with no bound and no disposal, and its seated writer is never fenced.
- Fix (in the guard, now): on a declared loss, enumerate the shard databases that D's `Prepare` records derive (`database_of(home, shard, version)`, which is deterministic), and refuse while any exists. Later, H5 must retire every database a `Prepare` created, not only those in P\*.

## R60 rev 2

### R1. HIGH: `ShardLossDeclared` and `ShardSuccession` deadlock on A20
`PendingGlobal::commit` (`home.rs:343`) calls `decided_below(version)` for **every** gating global. Rev 2 makes both L1 and L2 gating globals.

**Interleaving:**
1. s coordinates `Xact(v)` with v > f_s and participant q, and q is held (X1).
2. s's keepers are lost.
3. L1 begins `ShardLossDeclared` at vg > v, and its commit waits on `undecided_below(vg)`.
4. `Xact(v)` can be decided only by s's successor (X6/X7) or by L3, and L3 starts "from `ShardSuccession` on", which is L2, which follows L1.
5. X8 does not break the cycle: it ends in a fail-over of s, which needs s's log.

If L2 reuses the `fence`/`Place` path, `begin_record`'s `xacts.holds(shard)` check also refuses it with `HOME_SLOT_HELD`.

**Fix:**
- Both records gate grants, but neither waits on A20: they are the records that decide what A20 waits for.
- Concretely, `ShardLossDeclared` fixes the lower bound C₀ = min f_s. `ShardSuccession{C}` then decides every `Xact` naming s at v > C as "undone by cut" **at its own version**, before any other global's `decided_below` is evaluated.
- `undecided_below` excludes those `Xact`s from the moment `ShardSuccession` is assigned its version.

### R2. MEDIUM: acknowledgements of doomed versions during *Restoring*
*Restoring* refuses new commits at admission. A survivor's commit already granted at v ∈ (C, vg) still lands and is **acknowledged after** `ShardLossDeclared`. Its Definite outcome is then undone by L6.

The same holds for a survivor coordinator q whose `Xact` naming s had its X2 answer before the loss: q may still append `Commit` after L3 and acknowledge it.

**Fix:**
- From `ShardLossDeclared`, hold every acknowledgement of a version above C₀ (min f_s over the declared owners).
- Once C is fixed, answer each held acknowledgement Definite-committed if v ≤ C, else a definite `rtdb.shard/restoring` refusal (undone).
- Coordinators refuse to commit an `Xact` naming a declared owner: they append `Refuse`.

### R3. MEDIUM: the L5 keys conflate identity with authority
Keying every completion by (shard, database, epoch) breaks a completion that s′ legitimately **inherits**.

**Interleaving:**
1. A scoped erase is committed at v ≤ f_s. Its K6 report due is armed at s, so it sits in s's root.
2. s's keepers are lost before the report is delivered.
3. s′ inherits the due and re-delivers it under (s, db_s′, e+1).
4. Home's owed map waits for (s, db_s, e).
5. K8 raises the mark only in version order, so **every** later erase's acknowledgement stalls.

The same applies to `XactFloor` and to R62 delivery for state at or below f_s.

**Fix:**
- Identity stays (shard, v) or (shard, item).
- (database, epoch) is the **authority**: home accepts it only from the current one, and rejects epoch e.
- The succession invalidates only the items above f_s.

### R4. MEDIUM: the book fold contradicts the incarnation binding (reopens finding 6 in a new form)
On main, `redeem_local_conflict` (`writer/multi/turns.rs:118–124`) refuses `InvalidTicket` when `conflict.incarnation() != incarnation_at(basis)`, or when `incarnation_at(deciding.predecessor)` differs. A restore at vr makes the incarnation vr, so at N = 1 **every** pre-restore conflict and turn is already void.

Rev 2 instead re-opens redemptions and turns "at or below C" and keeps them live:
- That requires accepting old-incarnation tickets.
- Doing so makes a conflict **minted** in (C, vr), against a decision that never happened, redeemable once more.
- `RedemptionState::Replay(receipt)` (`shard_placement.rs:652`) can then answer a receipt from the undone interval.

The fold also lives in the placement map, which N = 1 shares (`placement.reservation_book`), so it changes N = 1 behaviour unless it is gated.

**What else is keyed to an undone redemption.** This paragraph is corrected after a later check of the code. Adapter retry-key receipts are rows of `rtdb$receipts`, written in the transaction's own write (`tx/transact/receipts.rs`). `Restored` therefore caps them like any other data, and they cannot answer for an undone write. Turn settlement keeps no receipt. The exposure is `RedemptionState::Replay`, but only if the incarnation check is relaxed, as the fold would require.

**Fix:**
- Drop the fold. Keep N = 1's rule at N > 1: a restore is a new incarnation, every turn and conflict from before vr is refused with a restore-kind reason (not a bare `InvalidTicket`), and a new conflict redeems fresh.
- Keep the incarnation check ahead of `Replay` at every N.

### R5. HIGH (legal): RE5 filters by the wrong position
RE5 re-runs K11 only for units whose **ledger position** lies above the inherited root's masking position. This misses an erase at p below that masking position whose physical rewrite came after the root.

**Interleaving:**
1. U is erased at p.
2. s's root R at f_s ≥ p masks U logically but still names an old file F that holds U's rows.
3. K11 rewrites F after R. That is not checkpointed, and s is lost.
4. s′ inherits R, which names F. RE5 skips U because p ≤ the masking position.
5. F outlives `LEGAL_ERASURE_BOUND`, and U's purge receipt has already landed.

The second bullet of RE5 ("advance the checkpoint within the bound") also leaves a window in which the receipt has landed while only the log holds the rewrite.

**Fix:**
- Filter on each closed unit's **purge frontier**, the position of the K11 completion recorded in a root, against the inherited root.
- Require a durable checkpoint covering a rewrite **before** the purge receipt lands, not merely within the bound.
- With that, the first bullet becomes defence in depth.

### R6. MEDIUM: `issued_s` and a `Place` received by s
`issued_s` counts "every version granted to s". If a `Place` whose receiver is s, and s's `Adopted` at vP, are not counted:

**Interleaving:**
1. s adopts a tail at vP, which lands in s's log above f_s.
2. The giver trims its log below its listed root (remote runtime: "trims its own log below its listed root").
3. s is lost, with `issued_s` ≤ f_s, so C = head.
4. L8 has s′ re-adopt, but the giver's tail is gone, so the received places lose acknowledged rows at C = head (RC4 broken).

**Fix:**
- Count every version at which s owes or receives a record (plain grant, `Xact` pair, owed copy, `ScopedGrant` member, `Place` receipt) in `issued_s`.
- Have a giver trim its tail only once the receiver's **durable checkpoint** covers `Adopted`.

**Can `issued_s` lag a grant?** No, given the stated rule: it is durable before any grant to s above it and raised to `lease_v` on the first grant per lease. A zombie home cannot grant past it without an append. Only the coverage question above remains.

### R7. MEDIUM: the F2 trigger never reaches the quiet owner
F2's ask rides the full Mark, and Marks reach an owner with its grants. A quiet owner by definition takes no grants, so it never sees the ask and f_s stays where it was, which is the case F2 exists for.

There is also no Mark while home is idle (§3). That is harmless: then the line does not advance either. The bound is therefore in versions (about 2K·`LEASE_VERSIONS`), not time; §7 should say so.

**Fix:** home sends S3 `FlushThrough{previous full Mark}` mail to each owner whose listed root frontier is below the previous full Mark and whose `issued_s` is above that frontier.

### R8. MEDIUM: P\* for D′ is home's root placement, not the placement at C
§5 says "for D′, P\* is the placement of home's durable root, which is the placement at C". When another owner is also lost, C = min(f_H, f_s) < f_H, and a `Place` or merge in (C, f_H] makes the two placements differ.

**Fix:** set P\* := `owner_at(·, C)` from the placement trail (I10). Apply P2's disposal rule to the giver of any merge above C.

### R9. LOW: L7's claim about X8
"X8 bounds that wait" is false for an owner that is lost but not yet declared: X8 ends in a fail-over that needs the lost log. The wait is bounded only by the operator's declaration.

**Fix:** state the bound as "until it is declared", and surface the stall as an alert.

## Checked and holding

- **L3 core.** No `Void` over a `Commit`. s′ re-sends decisions only for v ≤ C, all of which are in its root because C ≤ f_s, or C = head when `issued_s` ≤ f_s (but see R6). This is sound once R1 removes the circularity.
- **`ShardLossDeclared` resumption under a home failover.** The seal comes first, then the record. A resumed home that finds `End{Lost}` with no record appends the record before granting, and V9′ counts s as failed over. Sound, given R1.
- **Several losses as one procedure.** Lowering C by a superseding succession only undoes more. Decisions s′ re-sent in (C₂, C₁] fall in the undone interval. Each further lost owner r satisfies C₂ ≤ f_r. Sound, given R1 and R9.
- **Remaining fixes from review.md.** The fixes for 1–3, 7, 8, 10 (with R3), 11, 12, 14 and 15 are correctly mapped. RV3 is fine. The remote driver for `fold_own_headroom` through the `Restored` ship is fine.
- **Reopened items.** Only R4, through the incarnation conflict, and R3's stall, which is new. Nothing else in rev 2 reopens a closed item.

## Verdict: SOUND WITH FIXES

R1 (A20 circularity) and R5 (the purge filter) must be fixed before implementation. R2–R4 and R6–R8 are amendments to state. G1 and G2 are guard holes on main today.
