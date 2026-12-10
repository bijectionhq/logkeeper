# Adversarial review: SHARD-v2 §5.1 rev 5

Read against NOTE-rev5.md, SHARD-v2 on origin/main (a19d52b3), R57 RECONCILED rev 3, and the reviews of revs 2–4.

## Summary

These are closed:
- **R1, the descendant-fork escape.** It is closed by the path reads.
- **The clock-free mode.** It is genuinely clock-free, and B8 is closed.
- **B1–B5.** All closed, with one new liveness constraint on `poll_period`.
- **`Λ` idempotency against trims.** It holds, because every append is a CAS on the head.

What remains centres on the **restore boundary**:
- a `Λ` append in flight when a `Restored` happens;
- a substitution map that is itself rewound;
- restores into a new database;
- backups RTDB does not catalogue.

`Λ` as one CAS head per family is also a database-wide serialization point for erases.

---

## G1. `Restored` racing an in-flight `Λ` append leaves D half-erased (BREAKS)

E8 arms the `Λ` append from the durable `Xact(v)`. E9 says that if a `Restored` rolls `Xact(v)` back "before (1)", a retry answers `rolled-back`. But "before (1)" is not something D can observe. The append is a CAS in flight from a process that survives the restore.

Interleaving:
1. `Xact(v)` is durable at coordinator `p₀`. The due sends `CAS(h → h + Erase{(D,v),U})`.
2. The operator runs `Restored{cap}` with `cap < v`. H6 reads `Λ`'s head, sees no `Erase{(D,v)}`, re-applies nothing, and D starts admitting.
3. The due's CAS lands, or its retry from the same process does. `Λ` now holds `Erase{(D,v)}`. The in-memory due continues to E8.2 and D's home appends an `L_D` entry for an `Xact` that no longer exists in D.
4. D is now inconsistent:
   - Old-cut reads mask U, by S2 through `ε`.
   - Current-cut reads show U, because AD2 uses only S1, and the tombstone and copies at v were rolled back.
   - X12 accepts writes into U.
5. S2 is reached and the purge runs, so current-cut reads of U now hit substituted files.
6. Other members derive and erase U.
7. The client's retry of `(D, v)` is answered `rolled-back`.

Nothing in rev 5 makes D apply an `Erase` that it originated itself. FM3 delivers only to members that owe one.

**Fix:**
- **Fence by restore epoch.** Every restore first appends `Restored{D, epoch′}` to `Λ` by CAS, and only then reads `Λ` for re-application. Every append D makes carries D's epoch. An appender's CAS is valid only if no newer `Restored{D}` lies between its observed head and its record (the CAS on the head forces it to see such a marker).
- **The originator counts as owing.** `Λ`, not D, decides whether an erase stands. D's home long-polls `Λ` like any member, and applies any `Erase` that names D and that its state lacks, its own included.
- **E9 answers from `Λ`.** The reply is `erased` if `Erase{(D,v)}` is in `Λ`, and `rolled-back` only once a `Restored{D}` marker that excludes it is durable.
- **State the exception.** A restore below v can keep U erased while rolling back T's writes. Erasure is never rewound, so atomicity holds only modulo restore. Put this in X15 and the API docs.

## G2. The `F → F′` substitution is recorded in the catalog the restore rewinds (BREAKS)

H5 records the substitution "in the database's catalog". `Restored{cap}` with `cap < (substitution version)`, or a restore from a backup, returns a catalog that predates the substitution. That catalog names F, and F is deleted once its last reference goes.

The restore then fails, or, if F survives somewhere, brings U back. The case rev 4 raised (B7) is exactly the one this fix does not cover.

**Fix:** the substitution map `(F → F′, (D, v))` must be **restore-exempt**. Keep it next to `Λ`, keyed by the erase, or as a durable side table that restore reads before it opens any file. Restore resolves every file reference through it. F is deleted only after the map entry is durable.

## G3. A substitution plus re-application subtracts aggregates twice (GAP; wrong counts)

R51 subtracts U's contribution from the per-owner partials at v. A restore to `cap < v` brings back the catalog roots at cap, whose partials still include U's contribution. H6 then re-applies the erase at `v_r`, which subtracts again. That is correct only if the substituted files still carry U-inclusive partials at cap.

If the purge rewrite of F′ also rewrote aggregate sections (partials, df, text statistics, R28 kept counts) to exclude U, the re-application subtracts twice.

**Fix:** F′ removes U's rows and derived row entries, but never rewrites place aggregates. Aggregates change only through the versioned subtraction at v (or at `v_r`). Alternatively, key the subtraction by `(D, v, owner)`, so a re-application is idempotent with the original.

## G4. A restore *into a new database*, and backups RTDB doesn't catalogue (GAP)

H6 covers `Restored{cap}` in place and restore from a backup. It does not cover two cases:
- **Restore or clone as a new database** (a new id). Which `Λ` does it apply? Unless it **joins the source's `Λ(φ)`** as a member, nothing masks U in it, and it is also unpurged. **Fix:** every restore to a new id is a fork. It appends `Join` to the source's `Λ`, and applies at birth (FM5).
- **Copies outside RTDB's catalog**, which H3.5 and H7 cannot see:
  - object versioning in the bucket;
  - cross-region replicas;
  - snapshots of the storage operator.

  An installation-wide DR restore of the bucket rewinds `Λ` along with every D, so "`Λ` outside every restorable database" holds only within RTDB's own restore tools. **Fix:** state the boundary. RTDB's guarantee covers the sources it catalogues, and everything else is closed only by unit-key shredding, with keys in a KMS that is not rewound. Require noncurrent-version expiry on the buckets, or put purge through the version API.

## G5. Where `Λ` lives, and what can rewind or corrupt it (GAP)

`Λ` is a Logkeeper database written by keyed head CAS, and its durability and failover come from storage. That is sound. But:
- **"Any appender may append `Snapshot`".** An appender running older code, which drops record kinds it doesn't know, or a buggy one, can write a `Snapshot` that omits an open `Erase` or its owers, and then trim. That rewinds `Λ` logically. **Fix:** only one role writes `Snapshot` (for example, the erase driver at the family root's home). A `Snapshot` must carry the record-schema version, and refuses to drop an unknown kind.
- **Long-pollers across a trim.** A long-poller whose position is below the trim must be answered with the `Snapshot` (and re-derive what it owes from it), never with a silent jump.
- **Migration.** Databases created before rev 5 have no `Λ`. Enabling the feature requires a create-if-absent backfill before the first erase or fork. That backfill is a gate on the feature, not on each erase.

## G6. One CAS head per family serializes erases database-wide (GAP, throughput)

FM1/E8 append every originating erase to `Λ` by CAS from its own coordinator, the anchor owner. In an unforked D, each erase of a disjoint subtree runs from a different coordinator, and all of them contend on `Λ(D)`'s one head. With k concurrent erases, that costs O(k²) CAS attempts. The throughput is roughly one storage CAS round per erase, *per family*.

This brings back the serialization point the R56 constraint ruled out ("an erase must not be an installation-wide serialization point"), now at the scale of one database or family. Backoff and "batching" are claimed, but appends from different coordinators have nothing to batch them.

**Fix:** route `Λ` appends through D's home. Home already appends `L_D`, so it batches every erase of D into one CAS per keeper round, and appends `L_D` in the same step. That is one appender per database, not k. Measure CAS contention across the members of a family.

## G7. Lease mode: `poll_period` against `ttl` (GAP, liveness)

HL1 answers a long-poll "on a new entry, or after `poll_period`", and the holder's lease runs from that call's `t_send`. Under steady state:
1. A call is sent at `t₀` and answered at `t₀ + pp`.
2. The next call is sent at `t₀ + pp` and answered at `t₀ + 2pp + δ`.

The holder is without a valid lease from `t₀ + ttl` to `t₀ + 2pp + δ` whenever `ttl < 2pp + δ`. Safety holds, but followers repeatedly refuse `horizon-expired`.

**Fix:** require `ttl ≥ 2·poll_period + max RTT`, validated against the durable `HorizonCeiling`. Alternatively, let the holder keep a short renewal call outstanding beside the long-poll.

**Clock-free mode:** a call carrying waiting admissions must be answered **at once**, never held for `poll_period`. Otherwise every old-cut admission waits up to one poll period.

## G8. Lowering the ceiling: when the wait starts (NIT)

HL6 appends `CeilingRetired{old}` "after `old·(1+ρ)/(1−ρ)` has passed". Correctness needs two things:
- Home stops granting at the old TTL **before** it appends the lowered ceiling.
- The wait counts from the **last** grant at the old TTL (its `t_recv`), not from the time of the append.

State both. As in HL4, a successor uses the largest effective ceiling, including its ρ.

## G9. E5 arms purge dues at copy time; E8.3 says "only after the `Λ` acknowledgement" (NIT, consistency of the text)

The two agree only because each purge is *executed* after its database's S2 point, which follows the `L_D` entry, which follows the `Λ` acknowledgement. State that in E5: armed at the copy, held until S2. Otherwise an implementation following E5 alone could run an external ledger effect before `Λ`.

## Checked and closed

- **R1, per-unit anchors with path reads.** An attach under X reads every anchor in `anc(X)` at u−1, so `a(U)`'s owner is a read participant in every attach below U.
  - By X4 at that owner, any attach granted below the freeze is decided before `Erasing` is framed.
  - Any attach at or above the freeze reads `Erasing` and is refused.
  - A descendant fork under U′ reads `a(U)` on its path. The escape is closed.
  - Computing `Fam` reads the descendants' anchors at v−1, and their owners are in `P`, since each anchor lies in its unit's `Fam` place.
  - This assumes the parent links are immutable (no re-parenting). State that, or treat a re-parent as an attach on both paths.
- **`Λ` idempotency against trims.**
  - Every append is a CAS from an observed head, so a delayed duplicate request fails once the head has moved. It cannot land after a trim.
  - A desk that crashes and retries with the same durable op id is judged against the tail and the `Snapshot`.
  - `Leave` requires that M started, and M starts only after `Join` was acknowledged. So no `Join` revives after a `Leave`.
  - A revived `Erase` would be benign anyway: a derived erase of an erased unit does nothing.
- **Clock-free mode (B8).**
  - An admission that began before the call was sent uses an `ε` read in the single answering step. That step lies inside the admission's interval and before any S2 point that excludes it.
  - The answered lease expires at once, so S2 waits for nothing beyond the step.
  - The HL6 wait is 0, and the park drain is immediate. The only timers left are X8 and `poll_period`, and both are liveness only.
  - No safety decision reads a clock.
- **B1.** `ttl·(1+ρ)/(1−ρ)` on a fast home clock spans at least `ttl/(1−ρ)` of real time, which is at least the holder's span, and `t_recv ≥ t_send`.
- **B2.** `CLOCK_BOOTTIME`, the macOS continuous clock (`CLOCK_MONOTONIC` on macOS counts sleep), and the hypervisor caveat with a fallback to clock-free.
- **B3.** `HorizonCeiling` with ρ is on the line. The successor uses the largest effective ceiling.
- **B4.** `AwaitErasures` is pulled.
- **B5.**
  - The grant record and the S2 scan are one actor step.
  - `t_recv` (receipt) is at or before the answer time, so it is conservative. `ε` is read at the answer, so it is fresh.
  - `ε` is monotone and the acknowledgements are cumulative.
  - Renewing an expired lease is a fresh grant.
- **Irreversible effects armed after the `Λ` append.**
  - A crash after the `Xact` but before the append is replayed by X6.
  - A crash after the acknowledgement but before `L_D` is replayed idempotently against the tail and `Snapshot`.
  - Purge, shredding and external effects are all downstream of S2 or FM6.
  - The only hole is the restore race in G1.

## Verdict: SOUND WITH FIXES

Two breaks remain, both at the restore boundary:
- **G1:** a `Λ` append in flight across a `Restored`. Fix: a `Restored{D, epoch}` marker in `Λ` fences D's appends, and the originator applies its own `Erase` from `Λ`.
- **G2:** the substitution map is rewound with the catalog. Fix: a substitution map that restore cannot rewind.

G3–G7 are gaps:
- G3: aggregates subtracted twice after a restore;
- G4: restore into a new id must `Join`, and the boundary of uncatalogued copies must be stated;
- G5: who may write a `Snapshot`, long-polls across a trim, and the migration;
- G6: route `Λ` appends through D's home, to avoid a CAS head shared by every erase in D;
- G7: the `poll_period` versus `ttl` constraint.

R1, B1–B5, B8 and `Λ` idempotency are closed.
