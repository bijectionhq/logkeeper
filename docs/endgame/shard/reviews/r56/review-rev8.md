# Review: SHARD-v2 §5.1 rev 8, the [R56] core and the [PRE] split

Read against NOTE-rev8.md (with revs 5–7), SHARD-v2 on origin/main, and **RTDB origin/main (f6c7088626)**:
- `fold-persisted/src/ledger/erase_ledger.rs`;
- `writer/src/multi/erasure.rs`;
- `shard/src/family.rs`;
- `database/src/read.rs`;
- `keys/src/keyrings.rs`.

## The finding that decides both questions

**Today's erasure already has an admission-time mask that is clock-free, outside the log, and family-wide.** The [R56] core and most of [PRE] rebuild it without referring to it. From `erase_ledger.rs`:

> "The entries of a fork family's root are the family's one record of which units are closed: every database of the family, a fork taken before the erase, one taken after it and every restore-chain incarnation alike, reads them (`ErasureReader`) before it decides a write, so none lands a row carrying a closed unit once the erase is acknowledged. **The entry is written, and the masking mark raised past it, before the acknowledgement.**"

From `database/src/read.rs`:

> `admit_replica_read`: "The capture uses the member's current durable family masks, **even before its replica folds them**."

It calls `read_masks`, which refreshes every ledger of the chain with **`AncestorMarks::Fresh`**.

From `shard/src/family.rs`:

> `FamilyClosure::admit`: "every ledger of the chain, the database's own included, **read afresh through its masking mark**, the family's publication boundary, so a read admitted after an erase by unit was acknowledged anywhere in the family holds its closure".

This holds "at every owner across shards (SHARD-v2 R52)".

So today, every read admission does the following:
- it reads, afresh from the object store, every erase ledger and masking mark of its lineage chain (its own, its ancestors', and the ids of lost databases it succeeds);
- it applies the result to the owner's state, whichever node serves it: writer, shard owner, follower, a fork member, or a restore-chain incarnation.

The erase entry is create-only, lives outside every log, and is written with its mark raised **before** the acknowledgement. That is S2, clock-free, already built.

---

## Q2. Does each [PRE] gap exist today?

| [PRE] area | Present today? | Evidence |
|---|---|---|
| **Followers and partitions** ("a follower admits from its own lagging ledger") | **No.** | `admit_replica_read` masks with the *durable* family masks read fresh, "even before its replica folds them". A partitioned follower that can't reach the object store can't admit, so it fails closed. |
| **Fork members across databases** (`Λ`, ordering forks against publication) | **No**, as a visibility gap. | Members, forks taken before *and* after the erase, and restore-chain incarnations all read the issuer's ledger by reference at every admission and before every write decision (`hold_family_closure`). Nothing is published per member, so there is no ordering race between forks and publication. Members resolve each family erase (`EveryMemberResolvesTheFamilyErase`; `family_resolutions`), and the purge waits for every resolution. |
| **Restore and backup** | **Mostly no.** | The ledger and the masking marks live outside the log, so `Restored{cap}` doesn't rewind them, and reads stay masked. A restore-chain incarnation "is a fork of the lost id" and reads its ledger. What remains: (i) write decisions in a database whose chain is alone read "its own closures from its own log's markers" (`hold_family_closure`), which an in-place restore can rewind; (ii) version reuse after a restore (K1), which has nothing to do with erasure. |
| **Aggregates at old cuts** | **Unverified; possibly covered.** | `admit_owner` hides a closed unit's versions "in rows, signed sections **with their retractions**, ranked statistics and change pages alike, … at every cut the owner retains". Whether R57's per-owner stored partials go through that path needs a check. If they bypass it, the gap is real. |
| **Purge breadth** | **Yes, partly.** | The erase job purges every shard database of a member and every member's resolution. Uncatalogued copies, backups and the payloads of untrimmed `Xact` records are not obviously covered. |

**Corrections to my own earlier reviews:**
- **review-rev4 §Q ("the first clock use in safety").** That holds only for *admission masking*. Today's erasure already relies on boot-time-clock leases: keyrings are kept "for at most `L_KEY` on the boot-time lease clock … so a puncture … stops opening on every node within it", and `MaskingMarks` holds ancestors' marks for at most `L_KEY` (the `Leased` mode, used on replay and writer-refresh paths). So the owner has already accepted bounded-rate boot-clock leases for the physical closure of erasure (key puncture), though not for the admission mask.
- **Earlier findings M1–M6 and the whole `Λ` line of fixes** (revs 3–7). They assumed members learn erasures only by publication. In fact the as-built ledger is read by reference. Most of that machinery duplicates something that already exists.

### Which [PRE] items scoping makes worse

1. **Followers and former owners, if the core replaces the ledger path.**
   - Rev 3's AD1 *replaced* "the live closure read afresh". Rev 5's seams delete `FAMILY_ERASE_UNRESOLVED`. The core's S2 is "a home `L_D` plus a ReadIndex **for shards**".
   - If the core is built that way, followers (and feed workers, R30 continuations, `PinnedCut` leases on other nodes) lose today's fresh-ledger mask. A follower of a *former owner* then never learns of the erase.
   - That is strictly worse than today, where it is masked from the acknowledgement onward.
2. **Fork members.**
   - Today each member resolves a family erase as a **gating global** in its own line (R5c: `awaits_resolution`, `FAMILY_ERASE_UNRESOLVED`).
   - The core removes "erase and masking" from the gating list and puts the derived erase (a scoped `Xact` with no writes, inside M) in [PRE].
   - Landing the core alone leaves member resolution either:
     - still gating, so the scale benefit of R56 never reaches forked families; or
     - un-gated with no replacement, which is a regression.

   The derived erase is scoping applied to members. It is [R56], not [PRE].
3. **Write-decision closure.** Today, a shard that has not folded home's family resolution refuses its batch. The core needs the equivalent for scoped erases at participants (X12 judges writes at the owner at u−1, which covers it) and at non-participants. X13 says non-participants hold no `Fam` bytes, which is fine, but X13's shells don't exist yet. Until they land, scoping relies on an unproven containment that today's global gate didn't need.

## Q1. Is the [R56] core sound and self-contained?

Its scoping logic (E1–E7, X11, X12, H1, H2, H4, S1) has drawn no break since rev 4, and I still find none. It is **not** self-contained or at least as safe as today in three places:

**C1. S2 must be the existing ledger and masking mark, not a new `L_D` with a ReadIndex (BREAKS "at least as safe" as written).**
- **Fix:** the scoped `Xact(v)`'s due writes the database's erase-ledger entry (keyed by v), publishes its keys, and raises the masking mark, **before the acknowledgement**, exactly as `ensure_owed_ledger_entry` and `publish_and_mark` do today. Admission is unchanged (`FamilyClosure::admit`, `admit_replica_read`, reading fresh).
- **Result:** followers, former owners, fork members and restore-chain incarnations are all covered exactly as today, with no `L_D`, no home ReadIndex, and no lease. The core gets *smaller*.

**C2. The masking mark must be published in version order (BREAKS with concurrent scoped erases).** The mark is one position per database, and readers re-read a ledger only "where a mark moved".

Today, erases are globals at home, so their entries are written in order. With scoping, erases at v′ < v run from different coordinators and can finish out of order.

Interleaving:
1. Home writes the entry for v and raises the mark to v.
2. A reader refreshes, holding mark v.
3. The entry for v′ < v is written, and the mark stays at v (it does not move).
4. Leased readers never re-read the ledger, so v′ is invisible to them. The mark's meaning, "every entry ≤ mark is present", is false. The erase-job checks (`missing the entry at its masking mark`) also assume it.

**Fix:** home publishes entries and raises the mark strictly in version order. An entry for v waits until every erase `Xact` below v is decided, and its entry written (the A20 pattern). Alternatively, make the mark a count of entries rather than a position.

**C3. Member resolution must be in the core (GAP for self-containment).**
- **Option (a):** the core includes the derived erase in M (a scoped `Xact` with no writes, on M's own anchors, publishing M's resolution entry and mark). That is the same machinery, and the core then applies to forked families.
- **Option (b):** the core states that member resolution stays a gating global (R5c) until a later change, so forked families keep today's cost.

Either is sound. Silence is not, because the rev 5 seams delete `FAMILY_ERASE_UNRESOLVED`.

Everything else in the core stands:
- irreversible effects only after the durable `Xact(v)`, with the purge after the mark is raised;
- the dues carried on merge;
- the closure frozen at the anchor;
- `P` exact.

## K1–K7 (brief)

All are closed as written, but they belong to a [PRE] design that should be **rebased on the as-built ledger**:

| Finding | Status |
|---|---|
| **K1** (floors from installed ends, `lease_v`/`lease_t`, fork base in `Join`) | Correct. Version reuse is genuinely [PRE], independent of erasure. Mirroring `lease_v` into the restore catalogue is sound. |
| **K2** (`Cat(D)` with CAS per entry, the ordered purge, only content-preserving rewrites) | Correct. Check it against the existing backup index and `erase_progress` before adding a store. |
| **K3–K5** (classes, trail always kept, system key, carry) | Correct. First verify whether R57 partials already pass through `admit_owner`'s "signed sections with their retractions". If they do, the trail may be unnecessary. |
| **K6** (`Λ` as the migration flag) | Correct for `Λ`. But `Λ` itself is likely unnecessary given the ledger read by reference, so migration may reduce to nothing. |
| **K7** | Fine. |

## Verdicts

**[R56] core: SOUND WITH FIXES.**
- **C1:** use the existing erase ledger and masking mark for S2, not `L_D` with a ReadIndex. Otherwise followers and members regress below today.
- **C2:** publish the mark in version order.
- **C3:** put member resolution (the derived erase) in the core, or keep R5c gating explicitly.

With these, the core is self-contained and at least as safe as today's global erase everywhere.

**The [R56]/[PRE] split: UNSOUND as drawn.**
- Two [PRE] gaps don't exist today: followers, and the visibility of fork members. Restore is mostly covered by the as-built ledger.
- Two items are made *worse* by scoping if the core is built as written: followers of former owners, and member resolution.
- The derived erase is [R56], not [PRE].

**Genuinely [PRE]:**
- version reuse after a restore (K1);
- the catalogue and backups, and purge breadth (K2, H3);
- write-closure markers in an unforked database rewound by an in-place restore;
- old-cut aggregates, *if* the partials bypass `admit_owner`.

Rebase [PRE] on the existing ledger, and drop `Λ`, `L_D` and the horizon leases unless a check shows the ledger path can't carry them.
