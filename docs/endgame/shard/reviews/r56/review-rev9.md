# Review: SHARD-v2 §5.1 rev 9 (rebased on the existing erase ledger)

Checked against RTDB e5466b6542 (origin/main is now cffd11a766, six commits later; none of them changes the paths below):
- `fold-persisted/src/ledger/erase_ledger.rs`;
- `writer/src/multi/erasure.rs`;
- `shard/src/family.rs`, `shard/src/sharded.rs` (`ledger_sharded_erase`);
- `tx/src/transact/candidate.rs` and `adapter_resolve.rs` (`ErasedUnits`);
- `index/src/section.rs` (`EraseMask`);
- `fold-core/src/erasure/policy.rs` (`T_INFLIGHT`).

## Summary

Rev 9 is the right shape. §1 describes the code accurately, the read side is unchanged, and K7 (mark order) and K9 (derived erase) are sound in principle.

**One premise is missing.** It decides whether scoping is safe at all: units are **not** bound to places in the engine. A write on **any** shard can carry any unit. `Candidate::is_erased` checks `lineage_erasures().closes`, `shard_placement().is_unit_erased`, or home's marker row, and today's gate is what makes every shard fold `Erased{unit}` before it decides above `vg` (the comment cites A13).

Rev 9 drops X13 (containment) from its laws, and derives `Fam` from the anchors' closure tree, not from where U's rows actually sit. So a non-participant can hold, and can write, rows of U. Three findings follow from that, and one of them (K8) is where it shows most directly.

---

## Core findings

### N1. Containment is unstated and unenforced, so a non-participant can hold U's rows (BREAKS S1)

`Fam` is the places of `FamilyClosure(U)` (anchor tree). Nothing forbids a row carrying unit U in some other place on shard Q. Interleaving:
1. At u₀ < v, Q writes a row with unit U into place X ∉ `Fam`. `is_erased(U)` is false, so it is allowed today.
2. The erase `Xact(v)` commits over `P` (Q ∉ `P`). Participants fold the erase at v, and T's writes are visible at cuts ≥ v.
3. Before the mark is raised, a read at c ≥ v sees T's writes **and** Q's row of U. S1 ("erase and writes atomic at v") is broken. Today, every shard folds at `vg`, so this cannot happen.
4. After the mark, the read admission masks it (unit closure, R52). Reads recover, but purge coverage depends on N3.

**Fix:** restore X13 as an **enforced write rule**, as K2/K10 assumed. A row carrying unit U may be written only in a place of U's closure: `Candidate` checks it beside `is_erased`. Existing data is backfilled or audited before the switch. Without the rule, `P` would have to include every shard that may hold U, which is every shard, and that defeats R56.

### N2. K8 folds at decision time, but a shard decides before it has the grant that carries the mark (BREAKS "no row of a closed unit lands after the acknowledgement")

SHARD-v2 batches as "grant then submit", and shards resolve their work against their own head (the adapter has speculative submits; cffd11a766 "retain scoped erasure admission for speculative submits"). The mark in a batch's own grant arrives **after** the decision. Folding "before deciding" can only use an earlier grant's mark. Interleaving:
1. Shard Q decides batch B under mark m < v, so `is_erased(U)` is false.
2. Erase v commits, the mark is raised to v, and the erase is acknowledged.
3. Q requests the grant for B. It gets version u > v, with mark ≥ v, and submits B anyway.
4. A row of U lands at u > v, after the acknowledgement.

This contradicts the ledger's own contract ("none lands a row carrying a closed unit once the erase is acknowledged"), and rev 9's K10/X12 ("a write into an erased unit is refused", decisions at u−1). The batch was decided on a state that lacks an erase ordered before it.

Calling it "today's `T_INFLIGHT` rule" is a misreading: `T_INFLIGHT` bounds how long **reads** of open work may miss an erase. It does not license writes into a closed unit.

**Fix:** validate at submit. Q compares the batch's decision mark with the grant's mark. If the entries between them close a unit the batch writes, Q refuses those requests (per request, as group commit already does) before the append. This keeps pipelining. Alternatively, home refuses the submit. State it as X19: a shard appends nothing decided under a mark below its grant's mark without this check.

### N3. In-flight versions above v are outside the entry's exact versions (GAP; a break if the purge goes by exact versions)

The entry carries the participants' reported versions. A non-participant's row of U (N1), or one that slipped through (N2 before the fix), lies outside that list. Today the gate keeps every non-home shard's in-flight work below `vg`, and each shard's fold computes its versions of U at `vg`.

Reads are masked by unit closure (`EraseMask` hides by a predicate over versions). Physical removal depends on whether the purge and compaction remove by unit closure or only by the listed versions. I could not confirm that the erasure job purges by unit closure.

**Fix:** once N1 and N2 are fixed, no such versions exist. If any remain, either the purge removes every version carrying a closed unit in `shards`, or K6 adds them to a supplementary entry.

### N4. K6 needs a new path for writing the entry: today's comes from home's single owed notice (GAP)

Today `ledger_sharded_erase` calls `applied_through(position)`, then `finish_owed_erasure`, then `write_owed_ledger_entry`, which builds the entry from `owed_notice()` in **home's** folded state. That is one slot, with `versions`, `units`, `kept_totals`, `t_e`, `erase_by`, `source_cursor` and `scope`, at a home position. Under scoping, home is usually not a participant and folds nothing. K6 has to say:
- **The fields.** Every field is built from `Xact(v)` and the participants' reports. `kept_totals` comes from the R28 owners, and `t_e` is the granted time.
- **Several owed entries.** Home holds more than one, since concurrent scoped erases each owe one.
- **Positions.** Entry positions and mark positions are **versions** on D's line. Today's positions are `receipt.basis.position()`. Confirm that they are versions at N > 1, so `masked_under`, `purge_positions` and `committed_prefix` compare like with like.

### C2/K7. Does mark order stall behind a held `Xact`? (checked; one GAP)

The mark for v waits for every erase `Xact` below v to be decided (X8 bounds that: a held participant leads to `Refuse` and then a decision), and for every committed one to have its entry written. The entry needs **every participant's report**. A participant that fails after the commit reports only after its X6 successor applies the copy. So the wait is bounded by X8 plus one failover, not by X8 alone.

It is head-of-line across **unrelated families** in D: one slow participant delays every later erase's acknowledgement in D. Executions are unaffected. Hold-induced deadlock is not possible: publication holds nothing, and no `Xact` waits on the mark.

**Fix:** state the bound (X8 + failover) and the cross-family head-of-line effect. Let the entry be written from the `Xact` record plus the reports, and let the successor re-report idempotently, keyed by `(v, participant)`.

### K9: deleting the R5c gating global for sharded members (checked; same in-flight GAP)

**Writes.** A member's shards decide under `FamilyClosure::hold`, which "re-reads [the chain's erasures] afresh before each batch and each cross-shard transaction where its database's chain holds another ledger". After the issuer's mark is raised, every decision in M refuses U. So deleting `awaits_resolution` opens **no** decision path past the mark. That is sound.

**What R5c also did.** It kept M's non-home shards below the resolution's version `vg`, so M's resolution covered their in-flight versions. With the derived erase scoped to M's owners, two cases are outside M's reported versions:
- a batch at a non-participant of M, decided before the issuer's mark, that lands above `m_v`;
- a row of U at a non-participant of M (N1).

This is the same issue as N1–N3. The same fixes apply inside M: containment, validation at submit (check against the issuer's ledger mark, which `hold` reads), and purge by closure.

**The flush gate.** It stays (`require_family_resolved`), and is correct.

## The §3 safety table, row by row

| Path | Verdict |
|---|---|
| Replica and follower reads | **Holds**: the fresh ledger read, and the entry and mark before the acknowledgement (K6), with K7 order. |
| Owner reads, former owners | **Holds**. |
| Reads at a cut ≥ v before the mark | **Fails without N1.** A non-participant holding U shows it beside T's writes. "Non-participants hold no `Fam` bytes" is exactly the unenforced containment. |
| Leased marks | **Holds** with K7. |
| Write decisions, forked chains | **Holds** for decisions after the mark. In-flight writes: N2/N3, inside members. |
| Write decisions, a chain of one | **Fails without N2.** The fold happens at decision, before the grant. |
| Members | **Holds** for reads and post-mark decisions. In-flight: N3. |
| Flush masking | **Holds.** Shards flush after `refresh_ledgers_now` (`shard_flush`). |
| Aggregates | **Holds.** `EraseMask` hides by a version predicate, so in-flight versions are hidden once their unit is closed. Published statistics fall back. |
| Purge | **Holds** only if purge and compaction remove by unit closure (N3). Otherwise in-flight versions remain physically. |
| Feeds | **Holds.** |

## [PRE], item by item

1. **Versions reused after a restore: partly present.** Restore after a loss creates a **new database id** ("a loss's successor is a fork of the lost id"), so ledger positions, which are per database, never collide. In-place `Restored{cap}` resumes above (SHARD-v2 `v_r`). What remains is client positions addressed by database name across a successor. Not worsened by scoping.
2. **Closure markers rewound by an in-place restore: probably not present.** Writer replay calls `refresh_ledgers` (`writer/src/multi/replay.rs`), which reads the chain's ledgers, its own included. `Candidate::is_erased` checks `lineage_erasures().closes(…)` **first**, before the markers in its own log. So a restored chain of one still refuses U. Confirm with a test (restore below an erase, then write U), and drop the item if it passes. Under scoping, shards' folded copies at v are rewound too, but K8 re-folds from the mark, which is outside the log. Not worsened, given the N2 fix.
3. **Purge and backup breadth: present, and widened by scoping** through N3, unless the purge removes by unit closure. Today's gate keeps in-flight work below `vg`. Scoping lets it land above v, outside the exact versions.
4. **Old-cut aggregates: no gap.** Confirmed (`EraseMask`'s predicate, the fallback for published statistics, and kept totals as an exemption by declaration).

## Verdicts

**[R56] core: SOUND WITH FIXES.**
- **N1:** containment as an enforced write rule (a unit's rows only in its closure's places).
- **N2:** validate a batch's decision mark against its grant's mark at submit.
- **N3:** purge in-flight versions by unit closure, or prove that N1 and N2 leave none.
- **N4:** the entry is built from the `Xact` and the reports, with several owed entries and positions in the version domain.
- **K7:** state the head-of-line bound (X8 plus failover).

**[PRE]: SOUND WITH FIXES on classification.**
- Item 1 is narrower than stated.
- Item 2 is probably already closed; confirm with a test.
- Item 3 is real, and is **widened by scoping** unless N3 is fixed.
- Item 4 is correct.
