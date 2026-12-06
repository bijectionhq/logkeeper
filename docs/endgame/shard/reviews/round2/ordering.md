# Round 2 red-team of SHARD-v1 draft 2: ordering, authority, failure

2026-12-05, by the "ordering" designer. I read every file under `docs/endgame/shard/`.

Notation:
- `seq` is the sequencer in the home writer.
- `A`, `B`, `H` are shards.
- `g(s)` is the set of versions `seq` granted to shard `s`.
- `RTT_k` is one keeper quorum round trip.

Severity:
- **Blocker:** breaks a numbered requirement or a law of the draft.
- **Major:** breaks one under a reachable failure, or a claim in the draft is false.
- **Minor:** a gap in the text.

## Summary table

| # | Severity | Finding |
|---|---|---|
| B1 | blocker | Completeness is undecidable from what the draft says. A multi-shard read can miss a version that is granted but not yet known to its shard |
| B2 | blocker | Neither the stage-1 frame nor the grant names the shard writer's epoch. A slow shard writes a version that was already closed as a hole |
| B3 | blocker | After home failover, the versions at or below the old lease have unknown owners and unknown system times. Holes are never closed, and V1 (`t` rises with `v`) can break |
| M1 | major | A single-shard fresh read "at that shard's head" is not strictly serializable once versions commit out of order across shards |
| M2 | major | A participant that decides a cross-shard outcome by "fence and read E" can disagree with another participant. Fence certificates differ |
| M3 | major | V6's resolve-visible class omits `Restored` and the erase ledger, so a fresh read can show undone or erased data |
| M4 | major | Stage 1 → stage 2 is not transport-only: authority, hole closing, the witness and the location of streams all change |
| M5 | major | Split under crashes: the prepared B leaks (in stage 2, a whole Logkeeper database). The `Fork` basis spends fork depth and the proof budget. A failover `Place` cannot use the participant protocol |
| M6 | major | §6 holds only footprint work, which contradicts V1 ("versions strictly increase along every stream") |
| M7 | major | "Logkeeper unchanged" is false in three places: the place tag is not plaintext to Logkeeper; forks of a sharded database have one parent checkpoint; `masking_base` comes from home only |
| m1 | minor | A deposed shard writer can still serve fresh reads from its `LiveIndex` |
| m2 | minor | The giver H may hold granted versions above the `Place` version for moved places |
| m3 | minor | Stage-1 receipts need home's exact seal (SEALREC-v1, H6) |
| m4 | minor | The multi-shard fresh read never states the one reader rule per stream |

---

## B1. Completeness needs the sequencer's grant record (blocker)

**Scenario** (a multi-shard fresh read racing a version that is granted but not yet written):
1. B's batch reaches `seq`, which grants `v = 12` to B. The grant reply is still on the wire.
2. Reader R asks `seq` for `v_r` and gets 12. R pings A and B: "are you complete through 12?"
3. B has not received its grant, so it knows of no outstanding version at or below 12 and answers "complete through 12".
   R reads at 12 without B's transaction T.
4. B receives `v = 12`, executes T, commits it and acknowledges it.
5. An exact read at version 12, or any later read, shows T.

The answer "at 12" was not exact. R1 requires exact past reads, and requirement 2 is broken, because T is serialized at
12, before R's read point, yet R did not see it.

**Cause.** Draft §1 defines completeness by "every version ≤ v granted to that shard", but nothing durable or reachable
records `g(s)`. Only `seq` knows it, in memory.

**Fix.** Replace the "Complete through v" row in §1 with:

> | **Complete through v** | `seq` records `last_grant(s)` for each shard. Shard `s` is complete through `v` when its committed stream contains `lg = max{ x ∈ g(s) : x ≤ v }`, or `lg` has been closed (a `Closed` record, §9). Every frame carries `prev_v`, the previous version granted to its shard, so `g(s)` is a chain verifiable from the stream itself, as `previous_last` is for seals | The commit point |

And in §4, "Fresh read, several shards":

> Ask `seq` for `v_r` and, for each touched shard, `lg_s = max{x ∈ g(s) : x ≤ v_r}` (one hop). Then, on each touched stream, apply the one reader rule until its committed stream contains `lg_s` or a `Closed` record covering it, and read at `v_r`.

The format fix belongs now: F2 adds `prev_v` to the frame header (at N = 1 it equals `v − 1`, so the flag-encoded delta
stays 0).

## B2. The epoch is missing from grants and frames (blocker)

**Scenario, stage 1** (a slow shard that is not dead):
1. A is granted `v = 11`, then pauses (a GC stall).
2. Home misses A's heartbeats and appends `Place{A's places → A′}` at `v = 20`. Per §4 this closes A's holes, so 11 is
   now void, and reader R reads across shards at 25 with 11 void.
3. A wakes up and sends its frame `v = 11`. Home's `Writer::append` takes any frame: draft 2 dropped draft 1's L-Gate,
   and F3 binds `(database, shard, v, t)` with no epoch.
4. Home appends it. History now contains 11, after R observed 11 as void, and it was written by a non-owner at version
   11 < 20. Repeating R's read at 25 gives a different answer, and A′ resolved 21 without 11. V3 and V8 are broken.

**Scenario, stage 2:**
1. B's Logkeeper writer is fenced, and a new B′ is sealed in.
2. The deposed B still holds its connection to `seq` and requests grants. `seq` does not know it was deposed, so it
   grants `v = 30` to "B".
3. B cannot append (K2), so 30 is never written. B′ cannot close it either, because it was granted after B′ installed.
   Every read across shards through ≥ 30 and every feed stalls forever.

**Fix.** Add to §2:

> **V9 Epoch.** Every grant names `(shard, epoch)`, where `epoch` is the shard's `Place` version in stage 1 or its head version in stage 2. `seq` grants only to the current epoch. A shard's failover first appends `Closed{shard, epoch_old, through = v_c}`, where `v_c` is a version `seq` issues for it: every version in `g(shard)` with epoch `epoch_old` that is not in the stream is void. `seq` installs the new epoch atomically with issuing `v_c`. In stage 1 home appends a frame only if its `(shard, epoch)` is current and its `v` is not covered by a `Closed` record; otherwise the frame gets the definite refusal `Stale`.

The format fix belongs now:
- F3 binds `(database, shard, epoch, version, time)`;
- F9 reserves `Closed`.

## B3. Home failover leaves the lease range undecided (blocker)

**Scenario:**
1. The old home granted up to 900 under `VersionLease{through: 1000}`. Versions 901–1000 were never granted. Some
   versions at or below 900 went to A and B, and some of them are unwritten.
2. Home dies. The new home starts at 1001 (V7).
3. Completeness through any `v ≥ 901` now waits on versions nobody will write. Per B1, the new `seq` has lost
   `last_grant(s)` for everything at or below 1000. Every multi-shard read and every feed stalls **for good**, not for
   one detection interval.

**Scenario on time:**
- The old home stamped `t = 10:00:00.400` at `v = 900`. The new home's clock runs 250 ms behind, so it stamps
  `t = 10:00:00.200` at `v = 1001`.
- V1 ("`t` strictly increases with `v`") is broken, and "as of system time" no longer maps to a version prefix.
- Draft 2 §5 says skew is irrelevant because `t` is stamped in one place, but after failover it is stamped in two.

**Fix.** Replace V7 with:

> **V7 Lease.** `VersionLease{through_v, through_t}` is durable on home before any version above the previous `through_v` or any time above the previous `through_t` is granted. A new sequencer:
> 1. collects every live shard's outstanding grants at or below `through_v`, fencing a shard that does not answer within `q` by its failover (V9);
> 2. appends `Closed{through: through_v, outstanding: [(shard, versions)]}`, which voids every other version at or below `through_v`;
> 3. then grants from `through_v + 1` with `t > through_t`.
>
> No lease is written at N = 1.

The format fix belongs now: F9 reserves `VersionLease{through_v, through_t}` and `Closed`.

## M1. A single-shard fresh read at the shard's head (major)

**Scenario:**
1. C2's transaction T0 on B is granted `v = 9` and is not yet written.
2. C1's W on A is granted `v = 10`, committed and acknowledged with basis 10.
3. C1 then fresh-reads a key on B. Per §4 the read is answered at B's head, `v = 8`, so T0 is absent.
4. T0 commits at 9.
5. C1's exact read "at basis 10" on B shows T0.

C1's fresh read, invoked after the acknowledgement of basis 10, returned an older state than basis 10. In the version
order (T0 < W < read) the read must include T0. At N = 1 this cannot happen, because positions are dense and 10 cannot
commit before 9.

**Fix.** Replace the "Fresh read, one shard" row in §4 with:

> The one reader rule on that shard's stream. Then wait until the shard has committed every version granted to it for work that reached it before the read (the shard knows its own pending grant requests, so no hop is needed). Answer at `v_r = ` the shard's newest committed version, which by then is at least every version this shard was granted before the read. **Report the basis as `max(v_r, the client's session basis)`.** If that basis exceeds `v_r`, also wait until the shard is complete through it (B1).

The cost is up to one batch round on the shard; there is no `seq` hop. It is a no-op at N = 1.

## M2. "Fence and read E" is not a decision (major, §6)

**Scenario, stage 2:**
1. Coordinator C's segment has keepers k1, k2 and k3. C's `Settle` reached k3 only, then C died.
2. Participant P1 fences and gets its certificate from {k1, k2}. `E` excludes the `Settle`, so P1 decides "abort".
3. Participant P2 fences and gets its certificate from {k2, k3}. `E` includes the `Settle`, so P2 decides "commit".
4. C's successor installs one of the two ends.

SPEC §2.2 and IDEAL §2.1 define `E` per certificate (the maximum accepted in it). Only the successor installation fixes
the end (API-v1 `Recovered::Fenced(Cut)`, "re-replicated to a quorum").

**Fix.** Replace the "On failure" paragraph in §6 with:

> If the coordinator is silent past `q`, a participant does not decide from a fence. It waits for, or itself drives, the coordinator shard's failover (stage 2: `seal(Next::Hot)` on its head; stage 1: home's `Closed`, V9). It reads the end that the installation fixed: the successor's `Predecessor::Segment` end, or the `Closed` record. A `Settle` at or below that end commits; otherwise the transaction aborts.

## M3. V6's class is incomplete (major)

**Scenario:**
1. A hot restore `Restored{cap c}` is a global write at `v = 50`.
2. Shard A is not obliged to apply it before executing versions above 50, because V6 lists only definitions, custody
   revocations and placement.
3. A serves a fresh read at 55 that shows history undone by the restore.

The same happens to an erase whose request is "global" (§7) when its ledger record is not applied before A serves later
versions: an acknowledged erase still reads as present.

**Fix.** Replace V6's list with:

> **resolve- or read-visible** global writes: definitions, custody revocations, placement, `Restored`, erase-ledger records, and every record whose masking bit is set.

And replace the §7 "Erasure" row with:

> An entity erase is a masking transaction on the entity's owner shard (single-shard). A predicate erase is a global masking write (V6).

## M4. Stage 1 → stage 2 is not transport-only (major)

| Aspect | Stage 1 | Stage 2 |
|---|---|---|
| Authority of a shard | `Place` epoch at home; the shard holds no `Writer` | Its own head register and `Writer` (A1) |
| Who closes holes | Home, unilaterally (V9) | The shard's successor after `seal`, plus `seq` (V9) |
| Before-T witness | Home's keepers | The shard's keepers (§5) |
| Failover cost | `q` + 1 home append | `q` + `seal` (an S3 CAS) |
| Where a stream lives | Home log, per place tag | Shard database |
| Fresh-read rule | One log | One rule per stream |

Moving a live shard from stage 1 to stage 2 also needs a **versioned stream location**: versions below `v_s` are in
home's log and versions above it in the shard's database. Readers of past versions must follow it.

**Fix.** Replace §0's "stage 2 gives one Logkeeper database per shard" sentence with:

> Stages 1 and 2 carry the same history but differ in authority and failure: V9 states hole closing for each. A shard moves from stage 1 to stage 2 by a `Place`-like global write `Stream{shard → DbRef}` at `v_s`, after which readers find the shard's versions above `v_s` in its own database.

Reserve `Stream` in F9.

## M5. Split under crashes (major)

| Crash point | Draft 2 says | Defect | Fix |
|---|---|---|---|
| After B is prepared, before `Place` | "the prepared B is disposed of" | Nothing durable names B, so a new home cannot find it. In stage 2 it is a Hot Logkeeper head with a segment and a `K_S`, leaked | Home appends `Prepare{B, DbRef}` before creating B. A new home disposes of every prepared B with no `Place` (B's head is set to `End(Terminal)`) |
| `Place` committed, H dies with granted versions < v for R | "roll forward" | B's `Adopted` must wait until H is complete through `v` (B1), so R's pause is a detection interval, not "one keeper round plus two round trips" | §9 step 2: "B, once H is complete through `v` (B1), appends `Adopted`" |
| `Place` committed, B dies before `Adopted` | roll forward | In stage 1 B's failover is itself a `Place`, while the first `Adopted` is pending | `Adopted` is idempotent, keyed by the `Place` version. The successor re-tails H |
| Stage-1 failover of a dead A by `Place` | `Place` as a global write with participants | A dead participant can never write its `Slot`, so the failover deadlocks | A failover `Place` is a unilateral home record together with `Closed` (V9) |
| Stage 2, B created as `Cold{Fork{H checkpoint}}` | — | It adds a lineage fork edge per split and spends `D_fork` and the proof root-fetch budget (SPEC §6), so split-merge cycles exhaust it | Create B with `Heads::create` (`RootBasis::Empty`). Shared files are referenced by RTDB's catalog, never by a Logkeeper fork |

## M6. Stream order against footprint holds (major)

§6 step 2 says a participant "holds back only later local work that touches that footprint". It therefore appends
non-touching work at `v + 5` before its own share at `v + 1`, which breaks V1, and B1's `prev_v` chain becomes
out of order.

**Fix.** Replace §6 step 2's second clause with:

> holds back its **appends** above `v + 1` until its share is written. Execution of non-touching work may proceed speculatively, as staged batches do today.

Then state the cost: participants' append pipelines stall for about 1 RTT plus one keeper round per cross-shard
transaction.

## M7. "Logkeeper does not change": claims checked

| Claim | Against | Holds? | Fix |
|---|---|---|---|
| Stage 1 appends shard frames by `Writer::append` | SPEC §1, API-v1 A1, `lk:src/log/writer_host.rs:88` (contiguous `at`) | Yes | — |
| "Plaintext place tag, so a tailing reader skips frames without decrypting" (F2, CONVERGENCE M) | SPEC §1: a sealed record is `masking ‖ nonce ‖ ct ‖ tag`, and every host byte is under `K_S` | **No.** The tag is plaintext only inside RTDB's frame. Each stage-1 tailer `K_S`-decrypts the whole log, so N shard writers read N·B from one keeper trio | Say "RTDB-plaintext, inside `K_S`". State the stage-1 tailing cost N·B, or keep it within the stated limit by having home push each shard its own frames |
| Stage 2 split by `adopt` with a Fork basis | SPEC §3.3 and §6 | Works, but spends fork depth (M5) | M5 |
| Fork of a sharded database, `Cold{ForkRoot(c)}` | SPEC §3.3: `Fork{parent: Checkpoint, cap: Lsn}` has one parent. §6: inherited records prove through that parent with `p ≤ cap` | **No.** A child cannot prove an inherited record of shard B: its chain does not reach home's checkpoint. `cap` is an Lsn of one log, not a version | A Logkeeper change: `Fork{parents: [Checkpoint], cap}`, or anchor proofs of inherited shard records on shard checkpoints carried in the root. Or state that a fork of a sharded database is proved only through its root |
| Fork child `masking_base = min(parent.last_masking, cap)` | SPEC §3.3 | **No.** It reads home's `last_masking` only, so an erase on B is invisible to the child's exact-cut cache guard | Same fix: masking over every parent stream |
| Stage 2 cross-shard "participant fences the coordinator" | SPEC K2 (in-scope fence after `q`) | The fence is allowed, but its `E` is not a decision (M2) | M2 |
| Merge by `End(Terminal)` | TERM-v1 TM2–TM5 | Yes | — |
| Receipts carry the exact seal (HEADS-v1 H6, SEALREC-v1) | HEADS-v1 | Stage 1: the shard does not hold the `Writer`, so it cannot call `committed_seal` | m3 |

---

## Minor findings

- **m1, a deposed reader.** After `Place{A → A′}`, the old A still holds R's `LiveIndex` and serves a single-shard fresh
  read through the one reader rule on home's log, missing A′'s writes. **Fix, add to §4:** "A shard writer answers a read
  only if placement at the read's version names its `(shard, epoch)`."
- **m2, H after `Place`.** H may have requested a grant for a batch containing an R transaction before it learned of
  `Place` at `v`, and may receive a version above `v`. **Fix, add to §9 step 2:** "H, applying `Place` first (V6),
  answers `Moved` for R work at versions above `v`, and the version becomes a hole closed by H's own next frame
  (`prev_v`)."
- **m3, stage-1 seals.** **Fix:** `Bound` returns home's committed seal for the batch holding the frame, captured before
  the reply.
- **m4.** In §4, the multi-shard row should say "apply the one reader rule on each touched stream", which B1's
  replacement text does.

## My round-1 concerns (compare-ordering.md)

| Concern | Handled in draft 2? |
|---|---|
| D1–D4 (cross-shard locks) | Deferred with the slot protocol. D4 is gone with early binding. D3 is replaced by fence-on-silence, which is unsound as written (M2) |
| D5 `meta_at` | Replaced by V6's class, which is incomplete (M3) |
| D6 global minimum on flush | Fixed: per-shard roots and forced flush |
| D7 grants, D8 sealing | Fixed by early binding |
| Undeclared tables stay at home | Adopted |
| Stage 2 without reopening the reader rule | Adopted as one Logkeeper database per shard. Correct, except for forks (M7) |
| My failure-isolation property (a dead shard never stalls reads or feeds) | **Given up** by early binding. It is now a stall of one detection interval, and **unbounded without B2 and B3**. Acceptable for R7 once B1–B3 are fixed |

## Verdict

**Draft 2 is sound enough to start F1, F4, F5, F6, F7, F8, F10 and F11 now.** They are N = 1 types and formats that none
of these findings changes.

**F2, F3 and F9 should be amended before they are built,** because the blockers add format fields that are cheap now and
expensive once data exists:
- **F2:** the frame carries `prev_v` (B1).
- **F3:** the associated data binds `epoch` (B2).
- **F9:** reserve `Closed`, `Prepare`, `Stream` and `VersionLease{through_v, through_t}` (B2, B3, M4, M5).

B1–B3 and M1–M6 must be fixed in the text before any N > 1 code. M7 needs the owner's ruling on forks of a sharded
database.
