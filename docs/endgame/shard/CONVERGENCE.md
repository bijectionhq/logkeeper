# Convergence: SHARD-v1 draft 1 against three blind designs

2026-12-05. Inputs, all in `reviews/`:

| Lens | Blind design | Comparison with draft 1 |
|---|---|---|
| Ordering and authority (**O**) | `design-ordering.md` | `compare-ordering.md` |
| Engine, storage and time (**E**) | `design-engine.md` | `compare-engine.md` |
| Minimality (**M**) | `design-minimal.md` | `compare-minimal.md` |

Each designer read only `REQUIREMENTS.md` and the baseline (both repositories, IDEAL) while designing, and saw draft 1 only for the comparison. The result is SHARD-v1 **draft 2** (`SHARD-v1.md`). Draft 1 is in git (`fc55b1ae`).

## 0. The three blind designs in one line each

| | Topology | Who orders | When the transaction learns its position and time | Logkeeper |
|---|---|---|---|---|
| Draft 1 | One log; resolvers ship batches to an orderer | The orderer (today's writer) | **Late**, at append, so payloads use placeholders and time is a grant interval | Unchanged |
| **O** | The order log plus a data segment per shard; cuts admit committed shard batches | The order writer (today's writer) | Late, at the cut | Small reopening: shard fields, cut reads, two-level proofs |
| **E** | One Logkeeper database per shard; a sequencer in the home writer | The sequencer (today's writer) | **Early**, granted on arrival before resolve, so resolve is unchanged; version ≠ Lsn | Unchanged |
| **M** | One Logkeeper log per shard; history ordered by `(system time, shard)` | Nobody: a frontier gates acknowledgements | Early (own log, own clock) | Unchanged |

## 1. Confirmed by all three, reached blind

| Decision |
|---|
| **One total order per database for every N, with one ordering authority: today's writer.** O and E put it in the writer that holds the head; M orders by time instead, and in its comparison concedes this costs a database-wide stall when one shard fails (fails requirement 7) |
| **Logkeeper's laws, head, seals and one reader rule stay unchanged in the first stage.** E and M change nothing at all; O's changes are only shard fields |
| **The iid is `prefix(4) ‖ entity(12)`**, 16 bytes as today. The prefix is a keyed hash of a declared locality value, independent of the table, so a locality group co-locates across tables. Shard ranges are subtrees of the existing iid trie, so a split filters files and copies nothing |
| **Undeclared tables stay on the home shard** and never become cross-shard. Spreading is opt-in. *Draft 1 spread them by entity hash and is overruled* |
| **Single-shard transactions never abort and cost about today's price.** Cross-shard transactions may abort |
| **A split or merge commits with one log record.** No data is copied, the new owner replays at most a `U`-bounded tail of the moved range, and only that range pauses |
| **Parking ends at one shard and waking starts at N = 1**, so a parked database costs what it costs today |
| **Secondary indexes are local by default.** A global index or a unique constraint without the locality key is placed by its value and is cross-shard to maintain |
| **Receipts are placed with the request's place,** so a retry finds them and they move with a split |
| **Schema, custody and placement are global,** written by the home writer and replicated to every shard. DDL is the one operation allowed to pause every shard briefly |
| **Strictly increasing per-transaction system time at µs resolution caps a database at about 10^6 tx/s.** It must be decided before data exists |
| **N = 1 ≡ today** is proved by refinement plus a differential replay of recorded workloads through the old and new pipelines |

## 2. Draft 1 overruled, unanimously

| # | Draft 1 | Finding | Draft 2 |
|---|---|---|---|
| 1 | **Late binding:** grants of a time interval, placeholders `PosRef`/`TimeRef`, every time-dependent decision evaluated over the grant | **All three found it unsound or too costly:**<br>• Exact grants race other shards and are refused (`Rebind`) again and again on hot keys (M-D1, O-D7, E).<br>• "Same outcome at `lo` and `hi`" holds only for convex predicates, and a test is not a proof (O-D7).<br>• Placeholders cannot express interval splits (E).<br>• It rewrites more than 25 sites in `decide.rs`/`store_resolve.rs` even at N = 1, for no benefit at N = 1 | **Early binding (E):** the sequencer grants `(version, system time)` to work that has **already arrived**, before resolve. Resolve is unchanged. Strict serializability holds because a transaction that starts after another is acknowledged arrives after it |
| 2 | The resolver seals the payload before its binding is known | RTDB's frame seal binds `lsn` and `time` (`log/src/db_log.rs:519`), so the resolver cannot produce it (O-D8, M-D7) | Under early binding the resolver knows its version and time. The frame's associated data binds `(database, shard, version, time)`, never the Lsn. Logkeeper's `K_S` seal is still done by `Writer::append` |
| 3 | `meta_at`: any change to `FoldMeta` refuses every in-flight batch on every shard | Holds, pins, store fences and erasures cause refusal storms (O-D5, M-D4, E) | Global writes are versions. A shard waits only on global writes in the **resolve-visible** class: definitions, custody revocations, placement. Retention state (holds, pins, the window) never blocks resolve |
| 4 | One global root with `through = min` over shards; watermarks per (table, part) | An idle shard pins trim and the replay at wake grows past `U`, and the root is not exact at `through` (O-D6, M-D5, M-D6, E) | **Each shard has its own catalog root and frontier** (E). The database root is `{home root, shards: [(shard, places, root ref)]}`. While shards share one log (stage 1), a shard whose frontier lags the log tail by more than `U` is forced to flush |
| 5 | Prepare-round locks on foreign keys only | Concrete defects: the coordinator's own keys are not locked (O-D1); range reads let phantoms in (O-D2, E); locks leak when the coordinator dies (O-D3, M-D2); `deps` point at speculative batches (O-D4); a foreign shard's epoch is not checked (M-D3); wound-wait after `Submit` (M-D9) | The cross-shard protocol is **built later**. Draft 2 fixes only its formats and its laws (§3 C below) |
| 6 | Receipts routed by the first key written | A retry that writes a different first key misses its receipt (E) | The receipt is placed at the request's **anchor place**, which the request names; otherwise it is home |

## 3. Split decisions and the coordinator's resolution

### A. When the binding happens: late (draft 1, O) or early (E, M)

- **Late:** log order is the history, no completeness rule is needed, and nothing stalls when a shard dies. But resolve cannot know its own position or time: §2 #1.
- **Early:** resolve is literally today's code at every N, as in FoundationDB's and Calvin's sequencers. But at N > 1 the history order is the version order, not the log order, so a read across shards waits until every shard is **complete** through its version. A dead shard's granted versions become holes that its failover closes.

**Resolution: early binding.** The owner's goal is to build the foundations now at N = 1 with today's code as the base case:
- early binding changes types and framing only, and `decide.rs` keeps its exact `(position, time)`;
- late binding rewrites the decision code now for a benefit that exists only at N > 1;
- every lens found late binding's grants to be the weakest part of draft 1.

The cost of completeness lands at N > 1, in new read and fold code, and it stalls only cross-shard reads and feeds, never writes or single-shard reads.

### B. The transport: one log (draft 1, and the O and M comparisons) or one Logkeeper database per shard (E, M)

Under early binding, both transports carry the **same history**: per-shard streams, each version-monotone, merged by version. So the choice is no longer semantic.

**Resolution: both, staged, behind one port.**
- **Stage 1** multiplexes the shard streams into today's single log through the home writer, with no new Logkeeper databases and a split costing one record.
- **Stage 2** gives each shard its own Logkeeper database (E), once the home NIC or one keeper trio is the measured limit.
- O's cut records are unnecessary under early binding: versions are in the frames, so no cut has to assign them.
- The formats to fix now are identical for both stages.

### C. The cross-shard protocol: locks (draft 1, endorsed by O for `NeedReads`) or a slot at an exact version (E)

E executes a cross-shard transaction at version v:
- participants record a `Slot`;
- the coordinator reads their state at `v − 1`, which works for any key discovered by `NeedReads` because the store is multi-version;
- the coordinator's `Settle` is the commit point.

Its cost is that participants hold back later local work (W3).

**Resolution: deferred to the N > 1 build.** Draft 2 records the candidate (E's slot, with holds narrowed to the keys and ranges the transaction touched) and reserves the record kinds (`Slot`, `Settle`). Nothing at N = 1 depends on the choice.

### D. System-time strictness

**Resolution: keep it strict per transaction at µs resolution** (E's recommendation), with the existing `lead` bound refusing work instead of letting system time drift from real time. This is no code change. Revisit before 10^6 tx/s is a real target. If it changes, the new rule is "non-decreasing, ties broken by version".

## 4. What each lens contributed that the others missed

| From | Adopted in draft 2 |
|---|---|
| **E** | Early binding. `Version` and `Lsn` as distinct types. The version in the frame. The basis naming the logical database. A catalog root per shard plus a root of shard roots. Per-shard catalog ids. `VersionLease` for sequencer failover. The `Place` and `Adopted` records for splits |
| **O** | The stage-2 analysis showing that per-shard logs need not reopen the one reader rule. The base-case lemma "no order records ⇒ identity" as the refinement proof. Pre-specifying stage 2 now |
| **M** | Undeclared tables at home. Narrowing the class of meta changes that block resolve. The plaintext place tag in the frame, so a tailing reader skips other shards' frames without decrypting them. Fresh reads at N > 1 served by the shard that holds the range. "All global state is a keyed row or a definition" as the scope test |
| **Draft 1** | The time-site inventory (now used as the audit list for `Version` against `Lsn`). Record-scope tags. L0 files tagged with their place. The N-shard testkit in the gate |

---

# Round 2: red-team of draft 2

2026-12-05. Inputs: `reviews/round2/ordering.md`, `reviews/round2/engine.md` and `reviews/round2/minimal.md`. In this round the same designers read everything, including each other's work. The result is **draft 3**; draft 2 is in git (`323b3a78`).

**Verdicts:**
- **All three:** early binding stands and fixes every draft-1 defect they raised.
- **None:** found a blocker at N = 1.
- **Ordering:** found three blockers for N > 1.
- **Minimal:** six major gaps.
- **Engine:** four fidelity errors of severity S1, a full candidate §6, and a 63-entry `Version`/`Lsn` audit.

## R2.1 Found by two or more reviewers

| Finding | Reviewers | Draft 3 |
|---|---|---|
| Grants and frames carry no **epoch**, so a slow or deposed shard writes versions that were already voided (stage 1), or holds grants it can never write, which stalls readers for ever (stage 2) | O-B2, M-R4, E-FD3 | **V9 Epoch.** Every grant and frame names `(shard, epoch)` and the home epoch. Home appends only current-epoch frames, and a stale one gets a definite `Stale` refusal. In stage 1 a failover is a home-side `Place` with the epoch bumped |
| **V6 is wrong in both directions.** As an all-shard transaction, one dead shard stalls every write and every split pauses every shard (M-R3). Its class also misses `Restored`, erase-ledger and masking records (O-M3) | O-M3, M-R3, E-§6.7 | **V6:** a global write is **home's own record**. The sequencer grants nothing above it until it commits, and ships it with the next grant to every shard. No shard participates, so none can block. The class is: definitions, custody revocations, placement, `Restored`, erase-ledger records, and every masking record |
| **`v = Lsn` at N = 1 holds only until the first split** | M-R5, E-FD2, E-FD8 | **Aligned mode:** at N = 1, `v − lsn` is a constant `d` (0 for a database that never split). The assertion checks that the difference is constant. Byte-identity with today holds for databases that never split, semantic identity for all |
| **Split under crashes,** and the shard handoff | O-M5, M-R8, E-FD3 | `Adopted` is idempotent, keyed by the `Place` version. In stage 1 it is a reference into the shared log, with no bytes copied. A failover `Place` is unilateral. In stage 2: a `Prepare` record precedes the creation of B, B is created with `RootBasis::Empty` (no fork edge), and a new home disposes of any prepared B with no `Place` |
| **Stage-1 trim and forced flush** | M-R7, E-FD5 | Trim below `min replay_start` (an Lsn). An idle shard's replay start is the log tail. A shard is forced to flush when **its own** frames exceed `U`. Home admits shard frames only while the log above the minimum replay start is below `2U` |
| **The grant request lost its inputs:** time floors (receiver time, store reading floor), slot count, and the timed-write frame `(v, v+1)` | M-R9, E-FD7 | Restored in §3 |
| The **place tag** is ill-defined for a frame that batches several places. As plaintext it links a tenant's writes, and it is in fact inside `K_S` | M-R2, O-M7 | A **stream tag** (the shard ordinal, elided for home). Home forwards each shard its own frames, so shard writers never tail the whole log |

## R2.2 Single-reviewer findings, adopted

| Finding | Draft 3 |
|---|---|
| **O-B1:** completeness has no durable record of which versions were granted | **Completeness rule:** shard s is complete through `v` iff its stream holds a frame with version ≥ `v` (streams are version-monotone, so every lower version is then final), or the sequencer's `last_grant(s) ≤ v` is in the stream or closed by an epoch fence. A busy shard needs no hop; an idle one, one hop to the sequencer |
| **O-B3:** home failover leaves the versions below the lease undecided, and system time can go backwards | **Stage 1** needs no lease: the new home bumps the home epoch, refuses frames granted under the old one, and resumes above the maximum `(v, t)` in the log. **Stage 2:** `VersionLease{through_v, through_t}`, and a new sequencer issues one beacon version to every shard. Monotonicity closes all lower holes; a shard that does not answer is failed over |
| **O-M1:** a single-shard fresh read "at the head" breaks strict serializability across shards at N > 1 | Before answering, a shard waits until every grant it requested before the read is committed or voided. No hop is needed. At N = 1 this holds at the head, because the stream is dense |
| **E-FD1:** a multi-shard fresh read needs no sequencer hop for `v_r` | `v_r` is the maximum of the touched shards' heads after the rule above, then completeness through `v_r` |
| **O-M2:** "fence and read E" is not a decision, because two participants' certificates can differ | A participant decides from the **installed** end: the coordinator's failover (`seal` in stage 2, the home `Place` in stage 1), never from a fence certificate |
| **O-M4:** stage 1 → stage 2 is not transport-only | Admitted. Authority, hole closing and the witness differ; §0 now says "same history, different authority". A `Stream{shard → DbRef}` global record moves a shard to stage 2 |
| **E-FD4:** a shard root needs `frontier: Version` and `through: Lsn` | Adopted; `RootPublish` gains `frontier` |
| **E-FD6:** merged files become "inherited" (`fold/src/pages/publish.rs:36`), which skews erase checks | A merge re-admits B's files under `producer = H` in a catalog-only `Publish` |
| **E-FD8:** the F1 classification is wrong for the flush tail and `RootPublish.through` | The engine audit's corrected classification; work list `reviews/round2/engine.md` Part 2b |
| **M-R6:** the keyring unit name `log-records/<db>/<position>` collides under versions | The frame AAD and the unit name bind `(database, stream, version, ordinal)` |
| **M-R10:** `rtdb$batches` "per shard" contradicts V3 | A **stream-local** system-table class: owned by its stream, keyed by version, never placed; a merge unions it |
| **E Part 2a:** the full cross-shard protocol | Adopted as §6, the candidate, with O-M2's decision rule substituted, and global writes taken out of it (V6) |

## R2.3 Coordinator rulings

1. **Forks and restore at N > 1** (M-R1, O-M7). The ruling keeps Logkeeper unchanged:
   - A fork is taken from roots: every shard first flushes to a frontier ≥ version(c), as IDEAL already requires root `through ≥ c`.
   - The child is born at N = 1. Its Logkeeper basis is `RootBasis::Fork` on home's checkpoint, and its RTDB catalog lists each parent shard's root under the cap.
   - No shard log record is inherited, so Logkeeper's single-parent fork proof and `masking_base` stay correct. In stage 1 every frame is in home's log anyway.
   - Restore is a V6 global write.
2. **The fix-now set is split into two tiers.** The minimal lens argued that only persisted bytes must be fixed now; the owner chose "everything now".
   - **Tier A**, required: formats that outlive the log.
   - **Tier B**, chosen: formats that are transient or additive, done now to finish the foundations in one cutover.

   Both are listed, so the owner can still trim Tier B.
3. **The `collect_at` rule (F10)** becomes `version % 64`, which equals today's rule at N = 1. It is not a new policy, so the differential replay stays exact.
4. **Differential replay** compares **plaintext** frames and keyring names modulo the naming scheme, not ciphertext (M-§3).
5. **The `prev_v` chain in frames** (O-B1) is not adopted: the completeness rule in R2.2 does not need it.
6. **Logkeeper limit noted:** 2^30 records per segment is about 18 min at 10^6 tx/s, so segments roll by count (O-D9).
