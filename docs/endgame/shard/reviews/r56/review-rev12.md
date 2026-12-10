# Review: SHARD-v2 §5.1 rev 12

Checked against RTDB origin/main e233010574, including `value/src/unit_digest.rs`, `dev/architecture/writer.md`, and the ledger and erasure modules already cited.

## Summary

Writing the `ScopedGrant` ahead closes the rev 11 break, and the successor rule is sound. Marker exactness on a split is sound. K9 and K10 stand.

Two issues remain, one in each of the other areas:
- **The anchor table can hold erasable content.** Its exemption from the purge would retain it. That breaks today's principle "no store keeps a plaintext unit once the erase is purged" (`UnitDigest`).
- **K11's filters, as specified, either over-claim or cost too much.** As a Bloom-style superset, the false-positive rewrites grow with the erase rate. X20's "every version … physically removed" also covers files the filters never see.

Both fixes are local.

---

## 1. `ScopedGrant` written ahead (closed)

- **Durability.** `ScopedGrant{v, P, scope}` is durable before the holds and the reply. A grant that took effect therefore has its record in home's installed end.
- **A record that never became durable.** The grant never took effect: no holds and no reply were sent, so no participant is held and no `Xact(v)` can commit.
- **A deposed home.** Its append fails once the takeover CAS completes, so it can't make a new `ScopedGrant` durable, and so it can't issue a scoped grant.
- **The successor.** Once it has read its installed end, every version up to `lease_v` is classified: it either has a durable `ScopedGrant`, or it is not a scoped erase. The only "possibly landed" state lies before that read, and K8 already forbids raising the mark until the read is done. So the rule "never past an unclassified version" can't stall after recovery, and it is never violated. Sound.
- **Ordering.** The mark rises only after every `ScopedGrant` below v is decided. An outcome comes from a report or from C's stream (K7). Consistent with X7.
- **Nit.** Say that `ScopedGrant` is a control record in home's own batch, not a version on the line, so that write-ahead adds one home append round to each erase grant's latency and nothing else.

## 2. K11: per-file unit-digest filters with a forced rewrite

**The deadline logic is sound and bounded, given capacity.** The forced rewrite is scheduled by `t_e + LEGAL_ERASURE_BOUND − rewrite bound`, so the job finishes within the bound if rewrite throughput covers the candidates. State the capacity requirement, and what happens on overload: alert, and prioritise by deadline. Otherwise the bound is only a target.

**Collisions.** A collision of the 32-byte `UnitDigest` is negligible. Collisions inside a probabilistic filter only produce false positives (extra rewrites), never misses.

**False negatives.** None, provided every file is built with its filter from every unit it holds. That condition fails for file kinds K11 doesn't name:
- **Derived files:** index sections, witness and statistics files, held copies. They hold U-derived bytes (keys, terms), so their filters must include the units of the **base row**.
- **Log segments and seal archives.** `writer.md`: `SealedFrame`, and "`Archive::cut`" serves frame evidence. Log segments sit in retention below the restorable floor. They are append-only, so no rewrite reaches them.
- **Staged-part storage and coordinator `Xact` payloads.**

Either filter and handle each kind (logs and archives by key puncture, or by trimming at the deadline), or restrict X20's claim to "the data and derived files of D". The rest stays in [PRE] 3.

**Cost at scale (GAP; a design defect if the filter is a Bloom filter).** "Superset, false positives allowed" suggests a Bloom filter. With false-positive rate p, E erases per deadline window and F files, a file holding none of the erased units is rewritten with probability about 1 − (1−p)^E. At routine erasure rates (E ~ 10⁴ per window, p ~ 1%), that is nearly every file of D in every window, a full rewrite of D each time.

**Fix:**
- Use an **exact** per-file set of digests, or 64-bit fingerprints (false-positive rate about n/2⁶⁴ per lookup), stored in the file's metadata.
- Run the deadline job **batched**: one pass over the filters per window, matching every erase due in it.

The cost is then F metadata reads per window, plus rewrites of the files that truly hold an erased unit.

**Files from before the switch.** "Candidate, rewritten once" means the first erase after the switch forces a rewrite of all of D within one legal bound. **Better:** the switch-over scan (§5) already reads every retained version, so it writes the filter as a sidecar for each existing file, with no rewrite. Then no file lacks a filter after the switch. Keep "no filter means candidate" only as the fail-safe.

**Shared files.** A file shared by reference with a fork, or held by a pin: D's rewrite produces F′, and F lives on until the member's own purge and the pins release. Each member's K11 (or today's job, for an unsharded member) bounds that, and pins are capped at 600 s. Fine, but say so.

## 3. Marker exactness on a split (sound; one clarification)

- **Carry.** A `Place` copies **all** of X's markers to every receiver of any range, and the giver keeps its own. Merges take the union. So no owner of X lacks a marker that a registration wrote for it.
- **Ordering.** A registration and a `Place` on X are ordered by A20 and K5.
- **Clarification:** "one per (unit, place, owner of X)" implies that the registration `Xact` writes markers at **every** owner of X, which is costly for a wide split place. Alternatively, it writes only at the writing cell's owner. Both are safe:
  - A missing marker leads to a repeat attach, which is idempotent.
  - A marker without a registration can't exist, because the two are written atomically in one `Xact`.

  State which one, so the cost bound in §2 is accurate.

## 4. The anchor table's exemptions: erasable content sits there (BREAKS today's principle)

`unit_digest.rs`: "so no store keeps a plaintext unit once the erase is purged". Today the ledger, the marker rows and the shard ledgers name units only by their domain-separated SHA-256. The anchor table is **exempt from `EraseMask` and the purge**, and it holds:
- **The registered places of U.** Place keys are often identifiers: for example, a conversation place keyed by (U, W), or a place named by U's id. Keeping them reveals U's identity or relationships for ever.
- **The child list and parent link.** If these name units in plaintext, they keep plaintext units.
- **The row history.** Every version of `a(U)` stays in the history files within retention.

**Fix:**
1. The anchor table keys and refers to units **only by `UnitDigest`**, for children and parents too. It refers to places by an opaque place id, or a keyed digest, never by key text.
2. Once U's purge receipt lands, a **post-purge compaction** reduces `a(U)` to `{digest, closed, plan history}`. That drops the registered places and links in the live row **and** in its history. They are needed only until the erase commits: afterwards, X12 refuses every write of U through the tombstone, and the anchor's place list is moot.
3. State the exemption as "exempt from the mask, **not** from the post-purge compaction".

`Erasing` records hold the plan id and digests only. Fine.

The digest is unkeyed SHA-256, so a low-entropy unit (an email) can be recovered by dictionary. That is **today's** exposure too, not a regression. A keyed digest belongs in [PRE].

## 5. Everything else

K9, K10 (the cascade and the generation bump), K12 (the member window stated as one append round) and K13 stand as reviewed in rev 11. The switch-over now scans history and staged parts.

## Verdict: SOUND WITH FIXES

1. **The anchor table (§4).** Store digests and opaque place ids only, and compact `a(U)` to the tombstone after its purge, history included.
2. **K11 (§2).**
   - Use exact or 64-bit fingerprint filters, not a Bloom filter.
   - Run a batched pass over the filters per deadline window.
   - Write filters for pre-switch files during the switch-over scan.
   - Cover the derived files, or narrow X20, and leave logs, seal archives and `Xact` payloads to key puncture or [PRE] 3.
   - State the capacity requirement.
3. **Clarify** where a registration writes markers.

`ScopedGrant` written ahead, the successor rule and marker exactness are sound. With items 1 and 2, the core is sound.
