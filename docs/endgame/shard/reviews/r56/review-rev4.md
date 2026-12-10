# Adversarial review: SHARD-v2 §5.1 rev 4

Read against NOTE-rev4.md, SHARD-v2 on origin/main (a19d52b3), R57 RECONCILED rev 3, review.md and review-rev3.md. For the question about existing read leases, I also read RTDB origin/main (f6c7088626): `shard/src/home/read_leases.rs`, `shard/src/read_lease.rs` and `database/src/sharded_read.rs`.

## Summary

Every fix for R1–R12 in rev 4 is correct in shape. The weak point is the horizon lease:
- **Drift factor.** As written, the home's expiry factor `(1+ρ)` is too small for the per-node ρ it defines.
- **TTL change across failover.** A post-failover wait sized from the successor's configuration breaks if the TTL changes between homes.
- **Pushes.** Home cannot push in this architecture, because mail is pulled.
- **Clock choice.** The monotonic clock that ρ bounds must include suspend time, and Rust's `Instant` on Linux does not.

The `Restored` fix also has a hole for unforked databases restored from a backup.

The existing read leases do **not** establish a precedent for using a clock in a safety decision (§Q).

---

## B1. The drift factor `(1+ρ)` is unsound under the per-node definition of ρ (BREAKS as written)

The assumption in X14 is "each node's monotonic clock has a rate error of at most ρ", which is a per-node bound against real time.

- The holder stops at `t_send + ttl` on its own clock. A slow holder clock (rate 1−ρ) stretches that to up to `ttl/(1−ρ)` of real time after `t_send`.
- Home judges expiry at `t_recv + ttl·(1+ρ)` on its own clock. A fast home clock (rate 1+ρ) shrinks that to as little as `ttl·(1+ρ)/(1+ρ) = ttl` of real time after `t_recv`.

With `t_recv ≈ t_send`, home can declare the lease expired at real `t + ttl`, while the holder still admits until `t + ttl/(1−ρ)`.

Interleaving:
1. The holder renews.
2. An erase's `L_D` entry e becomes durable. The holder is partitioned, so its acknowledgement is lost.
3. Home judges the lease expired at `t + ttl`. The S2 point is reached, and the erase is acknowledged.
4. At `t + ttl + δ`, with δ < `ttl·ρ/(1−ρ)`, the holder admits an old-cut read showing U.

**Fix:** home judges at `t_recv + ttl·(1+ρ)/(1−ρ)`. Alternatively, define ρ as the bound on the *relative* rate between any two nodes' clocks, and keep `(1+ρ)`. State whichever is chosen in X14.

## B2. The monotonic clock must count suspend time; Rust's `Instant` on Linux does not (BREAKS in deployment)

`std::time::Instant` on Linux is `CLOCK_MONOTONIC`, which stops while the machine is suspended (including some VM suspend and live-migration modes). On macOS it uses the uptime clock, which also excludes sleep. The existing lease code uses `Instant` (`read_lease.rs`, `read_leases.rs`).

Interleaving:
1. A follower holding a lease is suspended for 5 minutes.
2. On resume, its clock shows only a few milliseconds elapsed, so it believes the lease is still valid.
3. Meanwhile home judged the lease expired, reached S2 and acknowledged the erase.
4. The follower admits U.

That violates ρ without limit. The assumption as stated ("rate error ≤ ρ") hides it.

**Fix:**
- Specify the clock: `CLOCK_BOOTTIME` on Linux, and the continuous clock (which counts sleep) on macOS.
- State that a hypervisor pause the guest clock does not account for violates the assumption.
- On resume, a holder treats a detected suspend (a jump between the boot-time clock and the monotonic clock) as lease loss.

None of this is needed when `horizon_ttl = 0`.

## B3. The post-failover wait uses the successor's `horizon_ttl`, not the one the deposed home granted under (BREAKS under a configuration change)

HL5: the new home waits `horizon_ttl·(1+ρ)` after reading its installed end. It keeps no lease table, so it uses its own configured `horizon_ttl`.

Interleaving:
1. The old home runs with `horizon_ttl = 60 s` and grants a 60 s lease.
2. Home fails over to a node configured with `horizon_ttl = 5 s`, or the operator lowers it during a rolling restart.
3. The new home waits 5 s, appends `L_D` entry e and reaches S2.
4. The erase is acknowledged, while the holder still admits U for another 55 s.

This is the same class of problem as R57's "`MAX_SLICES_PER_PLACE` is validated in the trail, not only configured".

**Fix:** make the TTL ceiling durable on home's line (in the Mark, or with `lease_v`) before any lease above the previous ceiling is granted. The successor waits for the largest ceiling durable at or below its installed end. Lowering the ceiling takes effect only after the old ceiling's worth of time has passed.

## B4. HL3 "home pushes" doesn't fit shard.v1: only home listens, and mail is pulled (GAP)

SHARD-v2 §12.1 says: "Only home listens and mail is pulled, so every call is keyed and safe under a lost reply." Home cannot open a connection to a holder.

**Fix:** make HL3 a pull, a long-poll `AwaitErasures(lease, from)` that also renews the lease. Then:
- the holder's acknowledgement is its next poll naming the prefix it has applied;
- S2 latency is the poll period, not one push round;
- §7's "one push to each live lease holder" becomes one answered poll.

## B5. A renewal racing an `L_D` append (GAP; a break if implemented naively)

Three requirements are not stated:
1. **The lease table and the S2 scan must be one home step.** Home reads `ε` for a grant, and in the same actor step records `(lease, ε, t_recv)` in the table that HL4 scans.

   If they are separate, this happens:
   1. Home reads `ε` (which lacks e) for a renewal.
   2. e becomes durable, and the S2 scan finds no lease with `ε < e`, because the renewal is not yet recorded.
   3. S2 is reached and the erase is acknowledged.
   4. The renewal is recorded and answered with the stale `ε`. The holder admits U.
2. **The holder's `ε` is monotone.** A delayed renewal answer carrying `ε_old` must not lower `ε` below an entry the holder already pulled through HL3. Take `max`.
3. **Acknowledgements are cumulative and in order.** A holder applies `L_D` as a prefix. An acknowledgement of e means every entry at or below e.

Also: a renewal of a lease that home has already judged expired must be answered as a **fresh** grant, with the current `ε` and a new `t_recv`. It must never "extend" a lease with the holder's old `ε`.

The existing `RenewReadLease` extends by id. Horizon leases must not reuse that code path's judgement. The existing code has no ρ margin, and a resumed home answers `CUT_RETIRED` for leases it doesn't know.

## B6. `Restored` from a backup in an unforked database: the carried-forward ledger has no home (BREAKS)

H5: "A restore from a backup applies the carried-forward ledger, and `Λ`, before its first admission." For an unforked D, FM2 says publication costs "one storage read per erase and no append", so `Λ(D)` does not exist. `L_D` lives on home's line *inside D's database*.

Interleaving:
1. D (unforked) erases U at v, and `L_D` records it.
2. The purge rewrites live files. A backup taken at b < v is "closed by unit-key shredding" (H3.5), or simply not rewritten yet.
3. D is restored from that backup. `L_D` and the shard tombstones are those at b, without U. There is no `Λ` to carry anything forward.
4. U's rows are admitted. If the key was shredded, reads fail loudly instead, but X12 no longer refuses writes into U, so U can be written again.

**Fix:** keep the erase ledger somewhere a restore cannot rewind. Either always create `Λ(φ)` and append every `Erase` to it (which drops the unforked fast path), or use a per-database erase journal outside the restorable database. Restore applies it before its first admission.

The same applies to restore *in place* (`Restored{cap}`). H5's "re-applies every `L_D` entry with v > cap" needs `L_D` above the cap to survive the restore of home's own stream. State that `L_D` frames above the cap are re-appended, at their original `home_v` order, in the `Restored` record itself.

## B7. `Restored` over purged files (GAP)

After a purge rewrites file F into F′ (without U), a `Restored{cap}` with `cap < v`, or a pinned cut, references F.

**Fix:** a purge rewrite is a by-reference substitution, F → F′, recorded durably. Restore and retention resolve F to F′, and the content is identical except for U. Otherwise a restore to a cap after the purge fails, or forces the purge to be undone.

## B8. The `horizon_ttl = 0` fallback is clock-free only if HL2 is restated (GAP)

As written, HL2 admits iff `clock < t_send + ttl`. At `ttl = 0` that is never true, so the fallback admits **nothing**. It is not "exactly rev 3's read-index", and it still reads a clock.

**Fix:** state the clock-free rule for `ttl = 0`. An admission may use an answer iff the admission began **before** the request was sent (program order on the holder). Home judges such a lease expired as soon as it has answered. The HL5 wait is 0, and FM5's park drain is immediate. Then no decision reads a clock.

With B1–B3, the `ttl > 0` path is sound under its assumption, and the `ttl = 0` path needs none.

## B9. "Only the originating erase publishes", for a member that is down (checked; one GAP)

A member M that has crashed when `Erase` lands is still active at that position in `Λ`, so it owes `Applied`. Its restart runs FM4: read `Λ`'s head, apply the owed erases, then grant leases and cuts. HL5 inside M covers M's old followers. **Sound.**

The gap is a member that is *running* and misses delivery. Under FM2 it is "delivered", but delivery is unspecified, and with pulled mail it can't be pushed. Without a pull, M never applies, and the acknowledgement stays Busy until someone forces M's failover.

**Fix:** each member's home long-polls `Λ` from its last applied position, which is cheap because `Λ` is small. The erase driver requests a failover by head CAS only as the liveness backstop.

## B10. `Λ`: the store-buffer race and appends by CAS alone (checked; GAPs)

**The store-buffer is correct**, provided both writes complete before the reads that follow them:
- D writes `L_D` (and home *knows* the entry is durable), then reads whether `Λ` exists.
- The fork writes `Join` (creating `Λ`), then reads `L_D` under ReadIndex.

At least one side sees the other. If D saw no `Λ`, D acknowledges without waiting for M′. This is safe because the newborn M′ admits nothing before FM4 has applied the erase. An erase whose `L_D` due hasn't run yet when the fork reads is covered, because D's later read sees `Λ`.

The gaps:
- **The "exists" check must be linearizable.** State that `Λ`'s creation and existence check use the storage's strongly consistent create-if-absent and read-after-write.
- **Appends by CAS alone.** Every append is a head CAS. Concurrent appends of `Applied` by k members cost O(k²) CAS attempts in the worst case. Batch or back off; this is liveness only.
- **Idempotency across a `Snapshot` trim.** A delayed retry (a lost reply) of `Join{M}` after `Leave{M}` was trimmed into a `Snapshot` revives M, and the same for `Erase` after it retires.
  - Records need an incarnation key.
  - Idempotency is checked against the `Snapshot` as well as the tail.
  - `Snapshot` must also record, for each open `Erase`, the members that owe it. "Members and states" alone loses who joined before or after it.
- **`Λ` is never deleted** while any member exists, even when the family shrinks back to one member. Otherwise a later fork recreates an empty `Λ` and misses open erases.
- **Catch-up for nested forks** reads the **parent's** ledger, not D's. Erases from other members are already in `Λ`, because `Λ` exists.

## B11. Freezing a whole tree per erase (GAP, throughput)

E1/E2 freeze attaches across the whole tree and serialize erases at one anchor. If Bijection's routine per-user deletions fall under one fork tree (for example, per-tenant roots), the erase rate for that tree is one per X1 window. §7 lists "erase throughput per anchor" as something to measure. Add the question of which units share a tree to the R56 confirmation with Bijection.

## B12. Commit-time validation versus R5 (NIT, conditional)

R5 holds if every write decision reads at u−1. If any engine path reads at an older snapshot and validates at commit (OCC-style), the mask is an admission filter, not a row write, so validation sees no conflict.

**Fix:** state that `EraseEffect` counts as a write to every masked row for any conflict validation, or confirm that no such path exists.

## Q. Do SHARD-v2's existing read leases already depend on bounded drift for safety?

**No. They are designed so that expiry is liveness only, and the code says so.**

- **Home side.** `read_leases.rs`: "**Expiry is liveness only.** A lapsed lease releases its pin, and a renewal that names one is refused `CUT_RETIRED`". Home judges a lapse at `now + READ_LEASE_TTL`, with **no drift margin**. "Leases are home's memory: a resumed home holds none".
- **Reader side.** `read_lease.rs`: "**Expiry is a liveness trigger only.** The lease records no data … A reader therefore never reads through a lease it cannot show is held: `require_held` refuses `CUT_RETIRED` … once the instant the last answered ttl ends on this reader's clock has passed, counted from the instant the call was sent".

The reader-side check is a guard, but nothing makes it airtight:
- home has no ρ margin;
- a home failover forgets every lease immediately, with no wait, so a seated trim may proceed while a reader still believes it holds a lease;
- `Instant` excludes suspend time.

So the existing design already allows a trim under a reader that believes it holds a lease. It is consistent only because a read of trimmed or compacted data fails loudly:
- `CUT_RETIRED` below the floor;
- `section-missing`;
- `pin-missing`;
- a missing file.

It never returns wrong data. I did not audit every trim path for "fails loudly, never silently". That audit is the real safety obligation of the existing leases, and it is worth filing.

Consequently, rev 4's horizon lease is the **first** decision where a clock rate decides *what* a read returns: a masked or unmasked row, with no loud failure. Treating the read lease as precedent would be wrong twice over: it claims no safety, and it would fail B1–B3 if it did. The owner ratification rev 4 asks for is necessary, and it should be ratified with B1–B3 fixed.

## Rev 3 findings (R1–R12)

| Finding | Rev 4 | Verdict |
|---|---|---|
| R1 | One anchor per tree, in `Fam`; every attach writes it | Closed |
| R2 | Plan id; X2 check at v−1 at the anchor owners; only the current owner clears | Closed |
| R3 | Store-buffer over `L_D` and `Λ` | Closed (B10 for the conditions) |
| R4 | FM4 gates the home's leases and cuts | Closed |
| R5 | Writes read only at u−1 | Closed (B12 conditional) |
| R6 | ReadIndex head-read rule | Closed |
| R7 | `Park` discharges the debt; purge-only wake | Closed |
| R8 | H4 carries dues and plans | Closed |
| R9 | H5, H3.5 | Open for unforked restore from backup (B6), and for files after a purge (B7) |
| R10 | A derived erase arms only `Applied` | Closed |
| R11 | Freeze in cell order, all anchors in `P` | Closed |
| R12 | FM1 | Closed (B10 for the remaining points) |

## Verdict: SOUND WITH FIXES

Four breaks have local fixes:
- **B1:** use the factor `(1+ρ)/(1−ρ)`, or define ρ as a relative rate.
- **B2:** use a clock that counts suspend time.
- **B3:** make the TTL ceiling durable on home's line.
- **B6:** keep the erase ledger where a restore cannot rewind it.

B4, B5 and B8 are specification changes the implementation needs: pull rather than push; one atomic step for grant and scan, with a monotone `ε`; and a clock-free admission rule at `ttl = 0`. B7 and B9–B12 are gaps.

The existing read leases claim no safety, so the horizon lease is the first safety use of a clock rate. It needs the owner's explicit ratification, or `horizon_ttl = 0`.
