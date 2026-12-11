# Adversarial review of R60 rev 3

Checked against RTDB origin/main, fetched today. Nothing was built or run. No HIGH finding remains. Two MEDIUM and three LOW findings follow, each with an interleaving and a fix.

## Your questions, answered

**R1: the loss records skip A20, plus the `undecided_below` exclusion. Deadlock or safety gap left?**
- **No deadlock left.** `ShardLossDeclared` and `ShardSuccession` gate grants without waiting on A20, and they don't take the `Place`/fence path, so `HOME_SLOT_HELD` never applies.
- From L2's version on, `undecided_below` excludes the `Xact`s that name s above C.
- `Restored` then waits only on decisions that can actually be made:
  - coordinators that survive;
  - s′ for v ≤ C;
  - L2 for v > C.
- **No safety gap for v ≤ C.**
  - An undecided `Xact(v ≤ f_s)` that names s cannot exist with s's frontier at or above v. s owes a copy at v (V5′), so X5 makes that copy durable, which means the record was durable and the outcome decided. So s′ can always re-send it from its root.
  - Lowering C under L7 only moves decisions that were already re-sent into the undone interval.

**R2: is the acknowledgement hold safe, and is the home-loss receipt enough?** The hold has a gap (M1 below). For the unholdable home-loss case, the receipt's statement is sufficient and breaks nothing:
- It is the N = 1 declared-loss contract: writes acknowledged after the durable point are lost.
- No version is reused: F′ is above the ceiling.
- Cursors in (C, F′) get `feed-restored`.
- A client retry finds no receipt row at D′, because `rtdb$receipts` rows above C are not inherited. The retry therefore re-executes, which gives exactly one effect in the surviving history.
- A sealed frame the client holds stays a true statement about D.

**R4: does `Restored` lapsing turns, plus `check_not_undone` in replay, settlement and dedup, hold?**
- Sound. Home's book already enforces the incarnation rule: `home/reservations.rs:188–214` compares `incarnation_at`.
- The added dedup checks are redundant but harmless:
  - Adapter retry receipts are rows of `rtdb$receipts`, written in the transaction's own write (`tx/transact/receipts.rs`), so `Restored` caps them like data.
  - Turn `Replay` sits behind the incarnation check.
  - wr-order settlement keeps no receipt.

**R6: `issued_s` coverage.**
- Complete: plain grants, `Xact` pairs, owed copies, `ScopedGrant` membership (which covers R56 attaches and K12 resolutions), and `Place`/`Adopted`.
- Escrow system `Xact`s are `Xact`s, so they are covered too.
- Gating globals that s applies need no coverage, because s′ catches them up from home's log (L4).
- The giver-trim rule closes the re-adopt hole.

**R9: is a stall until declaration, with an alert, acceptable liveness?** Not as stated (M2 below). The stall is not confined to work that involves s.

**N = 1: is checkpoint-before-receipt needed for K11, and is there a live N = 1 purge bug?**
- I found no live N = 1 purge bug, and checkpoint-before-receipt is not needed for the legal bound at N = 1.
- An N = 1 purge settles only after the erase job has punctured the unit's keyrings, including the recovery region's copy (`database/src/adapter.rs:206–252`, "found the recovery region's copy of every keyring it punctured holding the punctures").
- So a pre-rewrite file that a loss successor inherits holds only ciphertext under a destroyed key.
- Caveat: this holds only if every row byte and every derived byte of the unit (index sections, witness files, held copies) is sealed under the punctured unit key. I did not prove that. Verify it once, and RE5(a) can stay out of N = 1.
- At N > 1 the same holds once every owner's keyring is punctured, which "the erase job purges every shard database of a member" provides. RE5 is then defence in depth there as well.

**The §8 premise is wrong for dedup.** §8 says "At N = 1 an adapter or turn dedup can still return a receipt from an undone interval". It can't, for the reasons under R4. Close that filed item instead of filing it.

## Findings

### M1. MEDIUM: the acknowledgement hold can't stop batches already granted
Only grants are gated (V6′), and an acknowledgement needs nothing from home after the grant.

**Interleaving:**
1. Survivor q holds a grant at v > c0, issued before L1.
2. L1 commits.
3. q has not yet received L1, because globals ship with the next grant. It appends v and acknowledges it.
4. L2 then fixes C < v, and v is undone.

The rev's claim "No acknowledged version is undone after the declaration" is false for this window.

**Fix:**
- L1 completes only once every surviving owner has acknowledged it with a keyed reply, as `RaiseFloor` already does (`floor-unacked`).
- An owner acknowledges L1 only after it holds every acknowledgement above c0.
- State the guarantee from L1's completion, not from its append. An owner that never acknowledges is itself unreachable, so R9/M2 applies to it.
- Apply the same rule to A1 for a restore to time.

### M2. MEDIUM: an undeclared lost owner stalls every healthy shard, not only work that involves it
`begin_record` arms the gate when the global's version is assigned, and `PendingGlobal::commit` waits on `decided_below`.

**Interleaving:**
1. s is lost, undeclared, and coordinating an open `Xact(v)`.
2. Any visible-class global begins at vg > v: a definition, a custody revocation, a floor raise or an erase-family resolution.
3. The global is armed, so every non-home grant on every healthy shard stops until s is declared.

An alert alone leaves a whole-database write outage waiting on an operator. The behaviour comes from SHARD-v2 A20 + V6′, but R9 now relies on it.

**Fix:**
- Once X8 has expired for an owner (`rtdb.shard/owner-unreachable`), home **begins no new gating global** whose A20 set contains an undecided `Xact` naming that owner. It refuses such a global Busy `owner-unreachable` instead of arming it.
- A global that is already armed and waiting past X8 is **withdrawn**: its version is released as a hole, as `PendingGlobal::drop` already does, and its gate disarmed. It is retried after the declaration.
- Healthy shards then stall only on `Xact`s that name s.

### L1. LOW: c0 as defined does not always bound C
The rev defines c0 = min f_s and states C ≤ c0. But c_s = head when `issued_s` ≤ f_s, so C can exceed c0. Nothing breaks: acknowledgements are just held longer than needed.

**Fix:** c0 := min over declared owners of c_s, which L1 can compute because it has both `issued_s` and f_s.

### L2. LOW: §8's N = 1 filing
Close the dedup item, because there is no N = 1 bug. File RE5(a) at N = 1 only as "verify that every unit byte is sealed under a punctured key".

### L3. LOW: wording of RE5(b)
"Below that unit's completed purge (or absent)" should name the comparison concretely: compare the inherited root's per-unit purge frontier with the newest K11 completion recorded in the ledger or settlement for that unit. Otherwise an implementer may compare against the ledger position again, which is the rev-2 R5 bug.

## Reopened checks

Nothing in rev 3 reopens a closed item:
- The book fold is gone, and the incarnation rule is the one main already has.
- Identity and authority are now split, so K8 no longer stalls on inherited dues.
- P\* := `owner_at(·, C)` closes R8.
- `issued_s` closes R6.
- `FlushThrough` mail closes R7.
- RE5(a) and its purge-frontier filter close R5.

## Verdict: SOUND WITH FIXES

The core is sound: the cut, undone by cut, the loss records exempt from A20, `issued_s`, the identity/authority split, P\*, and RE5. Two MEDIUM amendments remain:
- **M1:** L1 completes only on every survivor's keyed acknowledgement, before the "no acknowledged version is undone" guarantee is claimed.
- **M2:** don't arm, and withdraw, gating globals blocked by an unreachable owner past X8.

L1–L3 are wording.
