# Review: SHARD-v2 §5.1 rev 13

Checked against RTDB origin/main a88ca2c04f (`unit_digest.rs`, `writer.md`, the ledger, read leases and the erasure modules cited in earlier reviews).

## Verdict up front: the [R56] core is SOUND

I found no interleaving that breaks safety:
- S1;
- the mask before the acknowledgement;
- write closure (K3, K9, K10);
- home failover (K5, K8);
- members (K12);
- the plaintext principle.

The remaining points are specification refinements and cost choices in K11 and the anchor table. None of them is a correctness hole in the core.

---

## 1. Post-purge compaction of `a(U)`, pins and read leases (sound)

**Content.** The anchor table now holds only `UnitDigest`s and opaque place ids, so no version, live or retained, holds plaintext. The post-purge compaction removes **linkage**: which places U was written into. It doesn't remove plaintext.

**Pins and read leases.** A `PinnedCut` or a home read lease (`read_leases.rs`: TTL 30 s, at most 600 s) holds the old anchor files only until it ends. During that time, an old-cut read of the anchor table could return the pre-compaction place list. That list is opaque ids, and the window is bounded by `READ_LEASE_MAX`. That is acceptable.

**Fork members.** They share D's anchor-table files by reference, and inherit `a(U)` with its registrations. M's derived erase (K12) must also run the anchor compaction for M's own reference. Otherwise M keeps the linkage until M's own purge. Add the anchor compaction to K12's list of jobs explicitly.

**Restorable floor and backups.** Retained anchor history there is covered by [PRE] 3, and holds no plaintext.

**A spec gap: "opaque place id".** `P` needs `owners_at(place, v−1)`, so the id must resolve to the place's cells. If it is a random id with a lookup table back to the key text, the linkage survives in that table. **Use the iid's place prefix** (`iid[0..4]`, already a digest of the place key):
- it resolves directly to the place's cell range;
- it is no more reversible than the iids already stored;
- prefix collisions only widen `P`, which is safe (R57: "places that collide on a prefix share the cell space").

**Nit.** After compaction, `a(U)` reads as the tombstone at old cuts too: anchor history is rewritten into a state that never existed. No decision reads anchors at old cuts (decisions read at u−1), so this is harmless. State it, and exclude the anchor table from witness and certified-read surfaces.

## 2. Markers only at the writing cell's owner (sound)

- **Correctness.** `P` takes every owner of each registered place, never the marker holders, so a missing marker only costs an attach. A marker can't exist without its registration, because both are written in one `Xact`. A false marker is impossible. Carries on a split and the union on a merge keep markers sound.
- **Cost.** One attach per (unit, place, owner) actually written. For a wide split shared place, a unit written at k owners costs k attaches, once each. That matches the stated bound.

## 3. K11: exact 64-bit fingerprint sets

| Point | Finding |
|---|---|
| **Correctness** | Exact sets over the base row's units mean no false negatives. A 64-bit fingerprint collision only causes an extra rewrite. A file with no set (the fail-safe) is rewritten once, and then has a set. Sound. |
| **Size per file** | 8 bytes per distinct unit. For a shared-table file of small rows, that approaches 8 bytes per row (about 5–10% of the file). Per-user places are tiny. Delta-encode the sorted set. |
| **Cost per window** | "F metadata reads" understates it. The pass reads **every set byte in D**, so it scales with the number of distinct (unit, file) pairs, which for shared tables is a noticeable fraction of D per window. **Refinement:** a two-level filter. A small per-file Bloom (no false negatives) skips most files, and the exact set is read only on a Bloom hit. That keeps exactness, and the cost becomes about F × the Bloom size, plus a few set reads. |
| **Derived files** | Index sections and witness files take the base row's units, which is correct. **Statistics and partial files** hold aggregate contributions, not row content. Kept totals keep erased contributions by declaration, and R51 subtracts by version. If they carry sets over base units, nearly every erase hits every statistics file of a `Fam` place, and it gets rewritten to no effect. **Exclude aggregate state from the sets and from X20**, as already-accepted residue. |
| **The window batch** | The deadline `t_e + LEGAL_ERASURE_BOUND − rewrite_bound − W` falls in the next window, and the hits are rewritten before it. Bounded and correct. |
| **Capacity and overload** | See below. |

**Capacity: is "never refuse, alert, best effort" acceptable for a legal deadline?**
- Refusing erases is wrong, and the note is right to reject it.
- An alert alone makes the bound a target. The endgame mechanism is **backpressure on new writes**, of the same class as the existing flush debt (`UnpublishedGate`). When the projected completion of the hits due passes their deadline, admission of new writes to D is throttled, with Busy `erasure-behind`, until the projection is back inside. Writes create the compaction load that competes with erasure, so throttling them is the lever that actually restores the guarantee.
- K11's own load is small: true hits only, most of them already purged by the targeted job. So throttling should almost never fire. It turns "guaranteed under stated capacity" into "guaranteed, at the cost of write availability under sustained overload", which is the right trade for a legal duty.

**Recommendation:** add the throttle. Keep earliest-deadline-first ordering and the alert as its first stage.

## 4. Narrowed X20 and the five [PRE] items

- **X20 narrowed to D's data and derived files.** Correct. Add "excluding aggregate state", per §3.
- **[PRE] 1 (narrow), [PRE] 2 (the test), [PRE] 4 (no gap).** Agreed.
- **[PRE] 3.**
  - The list is complete for what X20 excludes: logs, seal archives, staged storage, `Xact` payloads, backups, uncatalogued copies.
  - Note that "trimmed by retention" meets the legal bound only if the log and archive retention (the restorable floor) is shorter than `LEGAL_ERASURE_BOUND`. Otherwise key puncture is the only closure.
  - Anchor-table history in backups also belongs here.
- **[PRE] 5 (keyed digest).** Correct. Migrating to it changes:
  - every ledger's unit names;
  - the marker rows;
  - shard ledgers;
  - the anchor table's **placement** (it is placed by digest).

  So it needs a dual-digest window. Its own design.

## Verdict: SOUND

The [R56] core (K1–K13) is sound and at least as safe as today on every path checked across revs 9–13.

**Refinements that are not blocking:**
1. Define the "opaque place id" as the iid place prefix.
2. Add the anchor compaction to each member's derived erase.
3. K11:
   - a two-level filter (Bloom, then the exact set);
   - aggregate state excluded from the sets and from X20;
   - write backpressure (`erasure-behind`) instead of best effort under overload.
4. In [PRE] 3: state the condition on log and archive retention against `LEGAL_ERASURE_BOUND`.
