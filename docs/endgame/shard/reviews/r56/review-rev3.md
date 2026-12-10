# Adversarial review: SHARD-v2 §5.1 rev 3

Read against NOTE-rev3.md, SHARD-v2 on origin/main (a19d52b3), R57 RECONCILED rev 3, and review.md.

## How rev 3 closes each earlier finding

The replacement mechanisms are mostly better than mine:
- Freezing the closure at the anchor does remove the livelock in my validate-and-retry fix.
- The read-index check against the ledger horizon does cover followers and continuations, which participation by former owners could not.
- The CAS-ordered family log does avoid registering admitters.

But each of the three new mechanisms has an edge that doesn't close. Two of them are breaks:
- the anchor's identity and the lifecycle of the `Erasing` record (R1, R2);
- a family log that doesn't exist yet, and a member's admission between `Wake` and its derived erase (R3, R4).

| Earlier finding | Rev 3 mechanism | Closed? |
|---|---|---|
| F1 | E2 freeze at `a(U)` | Yes, but only if R1 and R2 are fixed |
| F2 | E3, `cells(T)` | Yes |
| F3(a) and (b) | S1/S2, AD1–AD6 | Yes for reads. Open for write decisions (R5) and for the batching in the read-index (R6) |
| F4 | H1 | Yes, if the anchor cell lies in a `Fam` place (R1) |
| F5 | E3.1 | Yes |
| F6 | X12 | Yes, if attaches anywhere in the family write `a(U)` (R1) |
| F7 | H2, E5 | Yes |
| F8 | H3 | Yes, except merge or disposal of the coordinator (R8) and restore sources (R9) |
| M1 | FM2, E7, E8 | Yes, except the case with no `Λ` (R3) |
| M2 | FM4, AD3 | Yes, except a member's own home answering `ε` before it applies owed erases (R4) |
| M3 | FM8 | Yes |
| M4 | FM3 | Yes, except the publication cascade (R10) |
| M5 | FM5 | Yes, except the first fork (R3) and parking after an `Erase` (R7) |
| M6 | FM7 | Yes |

---

## R1. The anchor's identity is underspecified, and the freeze only holds if it is one cell per family tree that moves with the family (BREAKS as written)

E2's guarantee rests on one claim: every attach that could grow `FamilyClosure(U)` is judged at `a(U)`. X12 says an attach "writes the closure record at `a(U)`". But `FamilyClosure(U)` includes U's descendants, and §0 defines `a(U)` as "the cell of U's family closure record". If a unit's record lives at its own anchor, a fork of a *descendant* `U′` writes `a(U′)`, not `a(U)`.

Interleaving:
1. `p₀` commits `Erasing{U}` at `v₀`.
2. At u, with v₀ < u < v, `Q` forks `U′` (a child of U) into a new place `F′`. It writes `a(U′)`, owned by `Q`. Nothing is frozen there.
3. Home computes `P` from the frozen `Fam`, which lacks `F′`, so `Q ∉ P`.
4. `Xact(v)` commits. `Q` serves `F′`'s inherited U bytes at cuts ≥ v with no S1 mask.

Under S2, old-cut reads are masked, but current-cut reads use only the server's own S1 ledger, and `Q`'s has no entry.

A second dependency: H1 carries an `Erasing` record only if "its `Fam` meets the moved range". That reaches the anchor's range only if the anchor cell lies in a place of `Fam`.

**Fix:** state two things as law.
- `a(U) = a(root(U))`: one closure record per family tree, and every attach anywhere in the tree writes it.
- The anchor cell lies in the root's place, which is in `Fam`.

Then:
- erases of different units of one tree serialize at one anchor (which is acceptable);
- H1 carries the anchor's records;
- E3.1 defers on a pending `Place` of the anchor.

## R2. `Erasing` lifecycle: clearing it races the coordinator's late grant, and the coordinator can end up no longer owning the anchor (BREAKS)

E5 says: "If `p₀` failed before requesting a grant, the `Erasing` record is left dangling. The anchor owner's successor resolves it by retrying or clearing."

Interleaving:
1. `p₀` commits `Erasing{U, plan₁}`. It stalls before its grant request, for example because of a partition. It has not failed.
2. Something presumes `p₀` dead, and the anchor owner's successor, or a new owner after a `Place`, clears `Erasing`.
3. An attach of `F′` commits at u.
4. `p₀` wakes and asks for `(v, v+1)` with the stale `Fam`, which lacks `F′`.
5. Home grants, the transaction commits, and `F′`'s owner is not in `P`. This is R1's leak again.

A "retry" by the successor gives a second coordinator with `plan₂` while `plan₁` can still be granted. There are then two erase `Xact`s for U with different `P`, each publishing.

Separately, an anchor `Place` that is adopted between `v₀` and the grant leaves `p₀` coordinating without owning the anchor. That is allowed, but X11(a) writes `{anchor owner}` as if it were `p₀`.

**Fix:**
- `Erasing` carries a plan id.
- The anchor owner at v−1 is always in `P`. X2 at that owner checks that `Erasing{U, plan-id}` still stands at v−1, and `Refuse` otherwise. This makes clearing safe.
- Clearing or retrying is done only by the anchor's current owner. It is a write in the anchor cell, so the X2 check orders it.
- `P` names `owner_at(a(U), v−1)`, not `p₀`. The coordinator is whoever holds the plan id. If ownership moved, the plan is refused and restarted by the new owner.

## R3. First-fork race: "an unforked database has no `Λ`" is decided without a CAS (BREAKS)

FM1: "An unforked database has no `Λ`; §2–§4 alone apply." So S3 checks for a fork family at some point. That check is not ordered against `Λ`'s creation.

Interleaving:
1. `D` commits the erase of U at v. D's due looks for `Λ(φ)`, finds none, and skips publication.
2. Concurrently, a fork `M′` of `D` is taken at base b < v. `Λ(φ)` is created with `Join{M′}`.
3. `D` reaches S2 and acknowledges.
4. `M′` never sees an `Erase`, and serves U at every cut, forever.

FM5's ordering (`Join` before or after `Erase`) only works once both records are in the same log.

**Fix:** either make `Λ` exist for every database that can be forked, or make creating `Λ` a CAS that publication also takes part in. For example:
- The publication due always runs `create-or-append Erase` on `Λ(φ)`.
- The first fork's `Λ` creation includes every `L_D` entry whose purge is incomplete.
- The fork's base is fixed only after `Join` is durable.

## R4. A woken or newly joined member's home answers `ε` before it has applied its owed `Erase`s (BREAKS)

X16 says "a joiner after an `Erase`, and a woken member, apply every earlier `Erase` before their first admission." But admission in M is driven by AD3, and `ε_M` comes from `L_M`. An `Erase` that M owes from `Λ` is not in `L_M` until M's derived erase reaches its S2 point.

Interleaving:
1. `M` is parked. `Erase{(D,v), U}` lands in `Λ`, and `D` acknowledges, because parked members owe nothing.
2. `M`'s home restarts to run the derived erase. That needs a writer, grants and the `Xact` machinery.
3. A follower of `M` sends an AD3 read-index. `M`'s home answers `ε_M`, which lacks U.
4. The follower admits an old-cut read showing U after D's acknowledgement.

The same happens to a joiner whose home comes up before it has applied the earlier `Erase`s. FM4 says no admitter is registered, so nothing else stops this.

**Fix:** a member's home answers no `ε`, and admits no current-cut read on any family place, until it has read `Λ`'s head (by read-index) and its derived erases for every owed `Erase` have reached S2. The only safe gate is `ε` itself, so put the condition there. State it in X16.

## R5. Write decisions can read old cuts in the S1–S2 window and copy U out of `Fam` (BREAKS if old-cut reads are allowed in writes)

S1/S2 is argued only for reads. Suppose a transaction at u > v can read at an old cut (time travel, a pinned cut, or an R30 continuation inside a write) that was admitted before S2.

Interleaving:
1. A transaction reads U's row at c < v, admitted with `ε` taken before U's `L_D` entry.
2. It writes the content into a row of unit V, in a place not in `Fam`, at u > v.
3. The write commits. U's bytes now sit outside `Fam`, which breaks X13, and survive the purge and the acknowledgement.

**Fix:** X14 states that a write decision reads only at its own u−1 (X2). Either an old-cut read inside a write transaction is refused, or the read takes `ε` at or after its X2 point and the commit re-checks that no `L_D` entry was appended in between. State which.

## R6. The read-index needs a head read started after the request arrives; batching can reuse a stale one (GAP)

AD3: "Home confirms its epoch by a Logkeeper head read, batched, before it answers."

Interleaving:
1. Old home `H₁` starts head read `h₁`, which confirms its epoch.
2. New home `H₂` takes the head by CAS, appends U's `L_D` entry, and the erase is acknowledged.
3. A follower's request reaches `H₁`, which answers from `h₁` with an `ε` that lacks U.
4. The follower admits U after the acknowledgement.

**Fix:** state the ReadIndex rule. An answer may ride only on a head read that *started after the request was received*, and `ε` is read after that head read completes.

Also state two things for failover:
- A successor home answers `ε` only after reading its installed end (V9′ step 1).
- It may answer before registration completes; no grant is needed.

## R7. Parking after an `Erase` blocks the acknowledgement forever (GAP, liveness)

Interleaving:
1. `Erase` lands at position k.
2. `M` stops admitting. Its `Park` CAS loses the race and lands at k+1.
3. Under FM6, M was active at k, so it owes `Applied`. But M is parked and runs nothing until `Wake`.
4. D's acknowledgement is Busy indefinitely.

Safety holds, because M admits nothing (given R4), but nothing makes progress.

**Fix:** FM6 counts as discharged a `Park` after the `Erase` whose member stopped admitting before it. `Wake` then applies, as FM5 already requires.

Shared-object deletion (H3.4) still waits for the parked member's references. Bound this, or accept it and document it.

## R8. Dues and `Erasing` records are lost when the coordinator merges or retires (GAP)

The dues are keyed by `(D, v)` and live in `p₀`'s stream. `p₀` can be merged back into home and disposed of, or retired after its last cell moves, before the purge receipt, the `Λ` publication or the `L_D` append complete. H1 carries ledger entries and `Erasing` records, but not open dues.

**Fix:** merge and disposal wait for, or carry (keyed by `(D, v)`), every outstanding erase due of the giver, like the "carry before `Adopted`" rule for partials.

## R9. `Restored`, backups and the ledger (GAP)

Rev 3 never mentions `Restored{cap}` (still a gating global):
- If `cap < v`, the restore discards `Xact(v)`, the participants' S1 entries and possibly the `L_D` entry, and U's rows come back.
- AD8 retires the `L_D` entry at the purge receipt "once no retained byte of U remains". Restore sources and backups are retained bytes outside H3's purge set.

**Fix:** state that `L_D` entries and unit tombstones survive any `Restored` (they are re-applied above the cap). Add backups and restore sources to the purge set, or shred unit keys before entries retire.

## R10. A derived erase would publish again: cascade (GAP)

FM3 has each member run "E1–E7 … with no writes". E7.2 arms family publication, so every derived erase appends its own `Erase{(M, m_v), U}` to `Λ`. Every other member then derives again, without end.

**Fix:** a derived erase arms `Applied`, not publication. Only the originating erase appends `Erase`.

## R11. Multi-unit erases (GAP)

E1 routes T by "`a(U)`". A transaction that erases U₁ and U₂ with different anchors needs both closures frozen, the other anchor's owner in `P`, and a single coordinator.

**Fix:**
- Freeze both anchors in a fixed order (by cell), then choose one coordinator.
- Put every anchor owner in `P`, and run R2's plan-id check at each.
- Or refuse multi-unit erases with a typed code.

## R12. `Λ` written by CAS from many writers (GAP)

A Logkeeper database normally has one writer epoch, and a head CAS installs a writer. FM1 makes every member's due, every fork and every park a CAS appender.

State three things:
- **Semantics.** Each record append is a conditional append against the observed head, so a racing appender does not fence another in-flight one.
- **Who may append each record type.**
- **Trimming.** `Λ` grows without bound until `Erase` entries retire after FM6 and the purge receipt.

## Coordinator moved off home: X3/X7, V9′ and the ledger (checked)

- **X3/X7.** These already allow a non-home coordinator (A20 names one). The commit is decided by `p₀`'s installed end, and X6 replays it with its dues. Sound, given R8.
- **V9′.** Condition 5 covered only home-coordinated `Xact`s, and erase no longer gates (condition 4). A zombie home can still have granted `(v, v+1)` within its lease, which conditions 1–3 accept. The new home's grants above `lease_v` don't interact with it. Sound.
- **`L_D`.** Home appends it from a due after the commit, so S2 never comes before S1. An `L_D` append that might have landed delays only the acknowledgement. The new home reads it at its installed end. Sound, given R6.

## Nits

- S1 and S2 are two linearization points for one operation. Before the acknowledgement, a client can see U erased at the current cut and then see U at an old cut. Rev 3's "each view is linearizable" is correct, but the documentation should state this explicitly as allowed behaviour.
- E8's Busy reply must carry `(D, v)` (or the idempotency key), so a retry finds the committed erase.
- In AD1, the horizon test `e.home_v ≤ ε` assumes home appends `L_D` in order and that `ε` counts only durable entries, never speculative ones. State it.
- A follower partitioned from home can no longer serve anything, because every follower read is an old-cut admission. Rev 3 trades availability for S2 and should say so. Measure it with §7's read-index rate.

## Verdict: SOUND WITH FIXES

As written, rev 3 has five breaks:
- R1: the anchor is per unit rather than per family root, so a descendant attach escapes the freeze.
- R2: clearing `Erasing` races the coordinator's late grant.
- R3: the first fork races the "no `Λ`" decision.
- R4: a woken or joining member's home answers `ε` before its owed erases are applied.
- R5: old-cut reads inside write transactions.

Each has a contained fix:
- a root anchor;
- a plan-id check at v−1 at the anchor's owner;
- creating `Λ` by CAS together with publication;
- gating `ε` on applied `Λ` erases;
- write decisions read only at u−1.

R6–R12 are gaps in specification or liveness.
