# SHARD-v1: one database, N shards, N = 1 as the base case

> RTDB design record. See the [Logkeeper owner feed specification](../SPEC.md#11-pool-change-feed)
> and [consumer contract](../CONTRACT.md#7-owner-feed) for the Logkeeper boundary.


**Draft 3**, 2026-12-05. Status: **proposal for the owner's decision.**
- History: draft 1 `fc55b1ae`, draft 2 `323b3a78`.
- Reviews: `CONVERGENCE.md` (round 1 and round 2), `reviews/` and `reviews/round2/`. Requirements: `REQUIREMENTS.md`.
- RTDB paths are relative to `rtdb/rust/crates/`.

## 0. The idea

**One version line, many streams.**
- A database's history is one line of **versions**. The **home** writer (today's writer) hands out versions together with system time, but only to work that has **already arrived**.
- Each **shard** owns a set of places. It resolves its work serially with today's resolve code at the exact `(version, time)` it was granted, and writes a **stream** whose versions strictly increase.
- The history is the streams merged by version.

**At N = 1** there is one stream, `version − lsn` is constant (0 for a database that never split), and the grant is today's in-process reservation (`writer/src/multi/pipeline.rs:563`, `tx/src/system_time.rs:108-138`).

**Two stages, one history.** They carry the same history but differ in authority and failure handling.
- **Stage 1:** shard streams are multiplexed into home's single Logkeeper log, and home appends for every shard.
- **Stage 2:** each shard has its own Logkeeper database.

Logkeeper is unchanged in both.

**Limits:**
- Stage 1 is bounded by home's NIC and one keeper trio.
- Strict µs system time caps any stage at 10^6 tx/s (§12 Q2).
- A segment holds at most 2^30 records, so at that rate it rolls about every 18 minutes.

```text
 clients ─► edge: place → shard (from placement; a stale route gets `Moved`)
   ┌─────────────────────────────────────────────────────────────────────┐
   │ HOME writer: sequencer (v, t, epochs) · global records · placement  │
   │      ▲ grant(batch: floors, slots)  │ grants + committed globals    │
   │      │                              ▼                               │
   │ SHARD k writer: admit → grant → prefetch → resolve(v, t) → frame    │
   └──────┬──────────────────────────────────────────────┬───────────────┘
          │ stage 1: frames → home → Writer::append       │ stage 2: own Logkeeper db
          ▼                                               ▼
   Logkeeper (unchanged)          catalogs: a root per shard, plus the home root of roots
```

## 1. Concepts

| Concept | Meaning | At N = 1 |
|---|---|---|
| **Version** `v` | The total order. Every transaction and control record has one. `tx_id = v`; bases and feed cursors are versions | `lsn + d` |
| **Lsn** | A physical position in a Logkeeper segment, typed separately from `Version` | — |
| **Place** | The unit of ownership: a 4-byte iid prefix range of a placed table, or `HOME` | Everything is `HOME` |
| **Shard / stream** | One serial writer, a set of places, a version-monotone stream, and its own catalog root | The database |
| **Home** | The shard whose head is the database's identity. It hosts the sequencer and global records, and owns `HOME` | The database |
| **Epoch** | A shard's authority: its `Place` version in stage 1, its head version in stage 2. Home's own epoch is its writer epoch | Constant |
| **Placement** | The global, versioned map `places → (shard, epoch)` | Absent |
| **Stream-local table** | A system table owned by the stream that writes it, keyed by version and never placed (`rtdb$batches`) | Today's table |

## 2. Laws

| Law | Statement | At N = 1 |
|---|---|---|
| **V1 One line** | Versions are unique per database and strictly increase along every **stream**. `t` strictly increases with `v`. The only records that name an earlier version are `Apply` and `Void` of a cross-shard `Slot` (§6) | Positions and times as today |
| **V2 Arrival** | A version is granted only to work that has already reached the sequencer | Reservation after admission |
| **V3 One owner** | At every version each place has exactly one owning `(shard, epoch)`. That owner executes its versions in order on its exact state at `v − 1` | The serial writer |
| **V4 One commit point** | A single-shard transaction commits when its frame commits in its stream. A cross-shard transaction commits at its coordinator's `Settle` (§6) | Today |
| **V5 Completeness** | Shard s is complete through `v` iff its stream holds a frame with version ≥ `v`, or the sequencer's `last_grant(s, ≤ v)` is in the stream or voided by an epoch fence (V9) | The commit point |
| **V6 Global records** | A global record is a record of home's own stream at version `vg`. Until `vg` commits the sequencer grants nothing above it, and it ships `vg` with the next grant to every shard, which applies it before executing any version `> vg`. **No shard participates.** The **visible class** is: definitions, custody revocations, placement, `Restored`, erase-ledger records, and every masking record. Retention state (holds, pins, the window) is global but never gates grants. **The gate applies only to shards other than home: home is the owner of `vg`, so its own pipeline speculates past an in-flight global record as today's writer does** | **No gate:** with only home, a global record is an ordinary staged write, and later writes pipeline behind it exactly as today. There is no pause |
| **V7 Lease** (stage 2 only) | `VersionLease{through_v, through_t}` is durable on home before any version or time above it is granted. A new sequencer starts above both and issues one **beacon** version to every shard. Monotonicity then closes every lower hole; a shard that does not answer is failed over (V9) | Not written |
| **V8 Handoff** | At the version of a `Place` record, the receiving shard's state for the moved places equals the giving shard's state, filtered to those places | No `Place` |
| **V9 Epoch** | Every grant names `(shard, epoch, home epoch)`, and so does every frame. The sequencer grants only to current epochs. In stage 1, home appends a frame only if both epochs are current; otherwise it refuses with a definite `Stale`, and the shard re-admits the work. A shard's failover bumps its epoch, which voids every unwritten version of the old epoch | One epoch, never stale |

**Unchanged:** Logkeeper K1–K8, T1, T2, HEADS-v1, `Checkpoint`, `RootBasis`, the one reader rule, and IDEAL L1–L9.

**Changed in RTDB:**
- `tx_id = Pos` becomes `tx_id = Version`.
- The strict time step in `check_record` (`tx/src/transact/state.rs:355-359`) holds per stream, and database-wide by V1.
- The `exact` cut lookup (`state.rs:118-137`) is by version.

## 3. Life of a single-shard write

1. The edge routes the request by its anchor place. A wrong guess gets `Moved{placement}`.
2. The shard admits it against its own `U`, then asks for a grant for its whole arrived batch. For each transaction the request carries:
   - its **time floor**: receiver time and store reading floor (`decide.rs:163-168`, `pipeline.rs:2050-2061`);
   - its `TimeReq`;
   - whether it is **timed**. A timed transaction gets a framed `(v, v+1)` (`writer/src/multi.rs:215-226`).

   The sequencer computes the next version as `max(last + 1, next home Lsn + d)` and `t` as `assign` against the database-wide predecessor and the batch's maximum floor. It is one pipelined round trip per batch, overlapped with prefetch.
3. The shard resolves with today's `resolve_rounds` (`pipeline.rs:1346`) at the exact `(v, t)`. Every time-dependent decision keeps today's meaning.
4. It seals the frame. The associated data and the keyring unit name bind `(database, stream, version, ordinal)`, never the Lsn (today `keys/src/record_payload.rs:229-236`). The frame carries `v` as a delta from its Lsn, plus the stream tag and both epochs.
5. It appends the frame:
   - stage 1: home checks V9, then calls `Writer::append`, and returns home's committed seal for the batch;
   - stage 2: the shard appends with its own `Writer`.
6. Once it has the quorum ack, it applies the write, releases the receipt and replies.

**Cost:**
- **At N = 1:** none.
- **At N > 1:** one grant round trip per batch, plus one hop to home in stage 1.
- **Aborts:** never.

**Strict serializability.** If T1 is acknowledged before T2 starts, T2 reaches the sequencer later, so `v2 > v1` (V2). T2's owner executes it on the exact state at `v2 − 1` (V3).

## 4. Reads and feeds

| Read | How |
|---|---|
| **Fresh read, one shard** | Apply the one reader rule to the shard's stream. Before answering, the shard waits until every grant it **requested before the read** is committed or voided. This needs no hop, and at N = 1 it already holds at the head, because the stream is dense. Answer at the shard's head; if the client sent a basis, answer at `max(head, basis)`, after waiting for completeness through it. Only a writer whose `(shard, epoch)` is current at the read's version may answer |
| **Fresh read, several shards** | Apply the rule above on each touched shard. `v_r` is the maximum of their heads. Wait until each touched shard is complete through `v_r` (V5), then read at `v_r`. A busy shard needs no hop; an idle shard needs one hop to the sequencer for `last_grant` |
| **Exact read at a past `v`** | For each shard, take its root with `frontier ≤ v` and add its stream suffix up to `v`. Any pool node can serve this |
| **Change feed** | A k-way merge of the streams by version. Cross-shard versions are emitted once. Progress is the minimum completeness of the merged streams. Cursors are versions, so feeds resume across splits |

**Stalls:**
- **Single-shard reads:** never stall.
- **Multi-shard reads and feeds:** stall for at most one detection interval while a dead shard's epoch is fenced.
- **Writes:** never stall on another shard (V6).

**Stage-1 tailing.** Every byte is under `K_S`, so home forwards each shard writer its own frames and the global records. A shard writer never decrypts the whole log. Readers of past versions read the log as today.

## 5. Time

- **Who assigns:** the sequencer assigns `t` at grant, using today's `assign` with the batch's floors.
- **Control records:** they take versions but no time.
- **Time-dependent decisions:** every one in `decide.rs` and `store_resolve.rs` sees its exact `t`.
- **Append-time checks stay with the appender:**
  - the keeper witness against `admit_before`;
  - a timed transaction's `Settle` or `Refuse`.
  
  The appender is home's witness in stage 1, and the shard's own witness in stage 2.
- **No safety property depends on a clock.**
- **After home failover:**
  - stage 1: the new home resumes above the maximum `(v, t)` in the log;
  - stage 2: it resumes above the lease `through_t`.

  Either way, `t` never goes backwards.

## 6. Cross-shard transactions (built; amended in §13)

The full text is in `reviews/round2/engine.md` Part 2a. It is adopted with two changes: the decision rule in 6.6 below, and global records taken out of it (V6).

- **Serialization:** T is serialized at version `v` and reads every shard **exactly at `v − 1`** (MVCC). T itself can never see a phantom.
- **Holds:** they cover T's possible **writes** on each participant p. `H_p` is the keys T writes plus the ranges of its `Range`, `Count` and `Receipt` reads on p. Each read served on p extends `H_p`, and a range already touched by later work is marked **tainted**.
- **Protocol:**
  1. An optional reconnaissance pass at a recent version, for dependent transactions only.
  2. A framed grant `(v, v+1)` naming the predicted participants. Before granting anything above `v`, the sequencer delivers `Slot v` to each of them.
  3. Each participant appends `Slot{v, T, C, epoch_C, H_p}`.
  4. The coordinator C runs `NeedReads` rounds as exact reads at `v − 1`.
  5. Validation: T aborts if it writes on a shard with no Slot, or into a tainted hold.
  6. C appends `Settle{v+1, outcome, shares}` once every Slot is durable. That is the commit point.
  7. Each participant appends `Apply{v}` or `Void{v}` and releases its hold.
- **Bystanders:**
  - later work that conflicts with a hold is **voided** (its version becomes a free hole) and re-granted after `Apply`;
  - work that does not conflict proceeds (**amended, §13 A2:** as built, a participant takes no version above an open slot until that slot's ending lands);
  - readers at versions ≥ `v` on a participant wait for its `Apply` or `Void`.
- **Deadlock:** waits follow version order, so no cycle can form and no wound-wait is needed.
- **6.6 Failure:**
  - A participant never decides from a fence certificate. It waits for, or drives, the coordinator's failover, and reads the **installed** end: the stage-2 successor's `Predecessor::Segment` end, or, in stage 1, home's `Place` that bumped `epoch_C`. A `Settle` at or below that end commits; otherwise every participant voids.
  - A participant that dies after its Slot is durable is replaced by its successor, which finishes the job.
- **Cost:**
  - **Stage 1:** the client sees about today + 1 hop + k read hops. Slot, Settle and Apply are home appends.
  - **Stage 2:** grant + max(Slot, reads) + 1 keeper round.

  At N = 1 there are no Slot, Settle or hold records.
- **Earlier defects:**
  - **Closed:** draft 1's lock defects (ordering D1–D4; minimal D2, D3, D8, D9).
  - **Mitigated:** minimal D1, by retrying with an all-shard grant after two aborts.

## 7. Data model and global state

| Item | Decision |
|---|---|
| **iid** | Placed tables: `place(4) ‖ HMAC(K_iid, schema, table, id)[..12]`, where `place = HMAC(K_place, locality value)[..4]` and `K_place = HKDF(lineage, "rtdb/place/v1")`. Undeclared tables keep today's 16-byte derivation (`types/src/id.rs:241-276`) at `HOME`. The placement class is stored in the definition and is **immutable** |
| **Declaration** | `PLACE BY (col)` on a table, or a named locality group shared by several tables. Spreading by entity is opt-in, as `PLACE BY (id)` |
| **Receipts** | Placed at the request's anchor place as `place ‖ hash(ns, key)[..12]`. Home-anchored receipts keep today's id (`fold/src/temporal/time_map.rs:55-68`) |
| **`rtdb$batches`** | Stream-local, keyed by version (`time_map.rs:37-47`). A merge unions it |
| **Indexes** | Local by default; an index query fans out over shards. A global index, or a unique constraint without the locality key, is placed by its value, and maintaining it is cross-shard |
| **Stores** | Owned by the shard of the store's place. The fence and the clock floor travel with it |
| **Schema, custody, placement, format floor, `Restored`, erase ledger** | V6 global records in the visible class |
| **History window, pins, holds** | Global records that never gate grants |
| **Erasure** | Erasing an entity is a masking transaction on its owner shard. Erasing by predicate is a V6 global record. A page is punctured once every shard catalog referencing it either has a successor or excludes the iid by range |
| **Scope test** | All global state is a keyed row or a definition. A record's scope is derived from its kind |

## 8. Flush, roots, park, wake, fork, restore

- **Flush:** each shard flushes its own places into its own catalog, named under its catalog id (`fold/src/pages/pages.rs:68-96`). L0 files carry their place prefix as `part` (`fold/src/pages/publish.rs:60-83`).
- **Root of roots.** The database root is the home root plus `shards: [(shard, places, root ref, frontier: Version, through: Lsn)]`. The field is absent at N = 1 (`fold/src/pages/pages/root.rs:47-56`).
  - `frontier` is what readers and completeness use. `through` is where replay resumes and what trim uses.
  - `RootPublish` gains `frontier`. Today one field plays both roles (`types/src/kernel.rs:270`).
- **Trim, stage 1:**
  - The shared log trims below `min over shards of replay_start`, where `replay_start` is the Lsn after the shard root's `through`. A shard with no frames above its root counts as the log tail.
  - A shard is forced to flush when **its own** frames above its root exceed `U`.
  - Home admits shard frames only while the log above the minimum `replay_start` is under `2U`. Above that, frames from shards other than the laggard get `Overloaded` until its flush lands. **Amended, §13 A1:** terminals are never refused, so the bound is `2U` plus one terminal per shard.
- **Trim, stage 2:** each shard trims its own log below a root the root of roots lists (§13 A5).
- **Merging B into H** (park merges every shard into home):
  1. A global record `Place{R_B → H}` at `v`.
  2. B, caught up through `v`, hands its unflushed tail to H as `Adopted`. In stage 1 that is a reference into the shared log; in stage 2 it copies at most `U`.
  3. H's catalog **re-admits** B's live files at `v` with `producer = H` and `first` unchanged, in a catalog-only `Publish`. This keeps producer-relative erase checks correct (`fold/src/pages/publish.rs:36`).
  4. B ends Terminal; in stage 2 its database is disposed of under its last checkpoint.
  5. The root of roots drops B.
- **Park:** a parked database is one head plus one root. **Wake** is at N = 1, in aligned mode with `d` read from the highest version in the log (§13 A6). A stage-2 database wakes each own-log shard from its own database (§13 A5).
- **Fork at c:**
  - Every shard first flushes to a frontier ≥ `version(c)`, as IDEAL already requires a root with `through ≥ c`.
  - The child is born at N = 1. Its Logkeeper basis is `RootBasis::Fork` on home's checkpoint, and its RTDB catalog lists each parent shard's root under the cap.
  - It inherits no shard log record, so Logkeeper's single-parent fork proof and `masking_base` stay correct.
- **Restore to c:** a V6 global record `Restored{cap}`, which every shard applies before any later version.

## 9. Split, failure, stage moves

**Split** (H gives places R to a new shard B):
1. **Stage 2 only:** home first appends `Prepare{B, DbRef}`, then creates B with `Heads::create` (`RootBasis::Empty`). B is never a Logkeeper fork, so no fork depth is spent. A new home disposes of any prepared B that has no `Place`.
2. B tails H's stream for R.
3. Home appends `Place{R → (B, epoch)}` at `v`.
4. H answers `Moved` for R work at versions above `v`. Those versions become holes, closed by H's next frame.
5. Once H is complete through `v`, B appends `Adopted`. It is idempotent, keyed by the `Place` version.
6. **Pause:** only R pauses, for about one keeper round plus two round trips. No file is copied.

**A shard writer dies:**
- **Stage 1:** home appends a unilateral `Place{places → (new holder, epoch + 1)}`. That record is the fence: home refuses older-epoch frames from then on (V9).
- **Stage 2:** the shard's Logkeeper failover, after which the new writer registers its epoch with the sequencer.
- **Effect on the rest:** the shard's places stall for one detection interval. Other shards keep writing. Multi-shard reads and feeds wait for the fence.

**Home dies:**
- **What it is:** today's whole-database failover.
- **Stage 1:** the new home bumps the home epoch, so grants from the old one are refused and re-admitted. It resumes above the log's maximum `(v, t)`.
- **Stage 2:** V7.
- **Effect:** shards get no grants for one detection interval. Reads continue.

**Moving a shard to stage 2:** a global record `Stream{shard → DbRef}` at `v_s`. Readers then find that shard's versions above `v_s` in its own database.

## 10. Verification

| Item | How |
|---|---|
| `grant_aligned_is_reserve` (Verus) | In aligned mode, `grant` returns `(next_lsn + d, smooth(max(clock, floor)))`: today's reservation |
| One participant ⇒ one record (Verus) | No `Slot`, `Settle`, `Apply`, `Place`, `VersionLease` or global-record gating at N = 1 |
| Base case | No order records ⇒ merging the streams is the identity |
| V5 and V9 (TLA+) | Completeness and epoch fencing, in `rtdb/verification/future/ShardedOrder.tla`, with holes, slow shards, home failover and leases. Its N = 1 instance refines the one-order spec |
| Differential replay | Recorded workloads through the old and new builds at N = 1. **Plaintext** frames are equal apart from the version flag, keyring names are equal modulo the naming scheme, and roots are byte-identical with empty optional fields elided |
| N-shard testkit | In-process shards over `MemoryLog` streams. The whole suite runs at N ∈ {1, 2, 4}, with random placements, splits during runs, slow and dead shards, and home failover. It joins the gate when it lands |
| Verus specs touched by F1 | `accepts_erase_position`, `expected_readiness`, `may_acknowledge`, `image_complete` (engine audit). Queued for Codex |

## 11. Fix now, build later

**Tier A: required now.** These formats outlive the log.

| # | Item | Current code |
|---|---|---|
| F1 | **`Version` and `Lsn` types,** with the engine audit's classification (`reviews/round2/engine.md` Part 2b, A1–A63).<br>• Logical (`Version`): `tx_id`, basis, receipts, `rtdb$batches`, feed cursors, `last_write`, `flushed`, the flush tail, freeze and absorb keys, erase and revocation positions, store versions, a root's `frontier`.<br>• Physical (`Lsn`): a record's position, a root's `through` and object name, checkpoint, trim, seal and witness positions, segment bases, a fork's `at`.<br>The seam is `LogCoordinates` (`tx/src/replay.rs:29-39`), which becomes a per-stream map. In aligned mode an assertion checks that `version − lsn` is constant | audit order: types → `RootPublish` split → field renames → comparisons → allocation by grant |
| F4 | `WireBasis{database_id, version}` (a rename) | `types/src/kernel.rs:94-100` |
| F5 | The iid `place ‖ entity` for placed tables; the `PLACE BY` grammar; the immutable placement class in the definition; `K_place` | `types/src/id.rs:104-118, 262-276`; `fold/src/pages/pages/root.rs:96-104`; the DDL parser |
| F8 | Receipts at the anchor place | `fold/src/temporal/time_map.rs:55-68` |
| F9 | Reserved record kinds: `Slot`, `Settle`, `Apply`, `Void`, `Place`, `Adopted`, `Prepare`, `Stream`, `VersionLease` | `format/src/db_log/wire.rs:14` |
| F10 | `collect_at` becomes `version % 64`, which equals today's rule at N = 1 | `resolve/src/resolver/retention.rs:39-43` |
| F12 | The stream-local system-table class (`rtdb$batches`) | `fold/src/temporal/time_map.rs:37-47` |
| F11 | The N-shard testkit in the gate | testkit |

**Tier B: chosen now.** These formats are transient or additive; doing them now finishes the foundations in one cutover.

| # | Item | Current code |
|---|---|---|
| F2 | The frame carries the `v` delta (flag-encoded when 0), the stream tag (elided for home) and both epochs | `log/src/db_log.rs:231-238, 683-690` |
| F3 | The frame's associated data and its keyring unit name bind `(database, stream, version, ordinal)` | `log/src/db_log.rs:505-528`; `keys/src/record_payload.rs:229-236`; `writer/src/record_protection.rs:49-51` |
| F6 | `RootPublish.frontier`; the root's `shards` with `(frontier, through)`; the top page's `places`; per-shard catalog ids | `types/src/kernel.rs:268-278`; `fold/src/pages/pages/root.rs:47-56`; `fold/src/pages/pages.rs:64-96, 204-236` |
| F7 | L0 files carry their place prefix as `part` | `fold/src/pages/publish.rs:60-83` |
| F13 | The grant request carries floors, `TimeReq`, the slot count and the timed flag; the sequencer computes `max(last + 1, next Lsn + d)` | `writer/src/multi.rs:215-226`; `pipeline.rs:563, 1923`; `decide.rs:156-168` |

**Build later:**
- the sequencer RPC;
- epochs at runtime;
- stage-1 multiplexing, frame forwarding and trim;
- completeness, merged feeds and multi-shard reads;
- §6;
- split, merge, failover and placement policy;
- stage 2 and `VersionLease`.

## 12. Open questions

| # | Question | Recommendation |
|---|---|---|
| Q1 | When the cross-shard holds are built, should the footprint cover ranges or whole participants? | Ranges, with taint (§6) |
| Q2 | Should system time allow ties above 10^6 tx/s? | Not now; the `lead` bound refuses instead. If revisited: non-decreasing time, ties broken by version |
| Q3 | Which stage should come first when N > 1 is turned on? | Stage 1. Move to stage 2 when home's NIC or one keeper trio is the measured limit |
| Q4 | Is a 96-bit entity hash enough for placed tables? | Yes. The birthday bound is about 2^48 entities per place, and widening it later would be the costliest change |
| Q5 | Home is a single point of failure for writes | That is inherent. Co-locate writers by availability zone; a standby only shortens the restart |
| Q6 | Should Tier B be trimmed? | The owner decides. Tier A alone is enough to keep N > 1 possible with no data rewrite |

## 13. As built (2026-12-07)

The implementation landed on RTDB main from 2026-12-06 to 2026-12-07. Nothing was built or run during it; the verification pass runs once, at the end (`VERIFY-DEBT.md`, `PROOF-TASKS.md`). These are the points where the code departs from or settles this text.

| # | Point | As built | Why |
|---|---|---|---|
| A1 | Trim bound (§8) | The trim gate never refuses a terminal. The log above the minimum `replay_start` is bounded by `2U` plus one terminal per shard | Refusing a terminal would strand a write whose original already committed |
| A2 | §6 bystanders | A participant takes no version above an open slot until the slot's `Apply` or `Void` lands. Holds and taint are carried in `Slot` but have no effect in stage 1 | `Apply` folds at `v`, and replay needs strictly increasing positions per stream, so non-conflicting work cannot pass an open slot |
| A3 | §6 scope | Refused with a definite `rtdb.shard/cross-shard`, permanently: scoped and scoped-funded transactions, global records, timed writes, and largest-group counts across shards | A scoped receipt counts batches across every stream; §6 reads rows, not batches across streams |
| A4 | §6 reads | A single-shard write that only reads other shards needs no slot. Session writes resolve against every shard's part at the held version and commit as one §6 transaction | The writer re-checks the claim on every shard at `v − 1` |
| A5 | Stage 2 (V7, §9) | Home still grants every version; the lease is a durable bound in home's log, with a 2 s time window. Home builds a participant's §6 frames and mails them to its port; their landing is the ack. A wake reads `Stream` records, takes each own database over, replays each shard from its listed root plus its frames above the root's frontier (by version, across both logs), writes a new lease and owes each shard a beacon. Each own log trims only through a root the root of roots lists, whose frontier is above `Stream` | The spec names the lease a bound; per-shard version blocks were not needed |
| A6 | Park hand-back (§8) | `d` is taken from the highest version in the log, not from the last frame | A later shard frame must not be undercut; after a park the two agree |
| A7 | Follower completeness (V5) | An idle shard behind home's latest real frame writes a marker after 100 ms. Markers do not count as real frames | A follower sees only the log, so `last_grant` must reach the stream |
| A8 | Defence in depth | A shard writer refuses a placed row it does not own (`rtdb.shard/misrouted`), whatever the anchor | |
| A9 | Moves | An UPDATE that changes a row's `PLACE BY` value is a delete of the old placed iid plus an insert of the new one; across shards, one §6 transaction | The placed iid is derived from the place |
| A10 | Keeper witnesses (§5) | In stage 1, home folds the keeper witness of every frame of its multiplexed log, from every stream; its replay does the same whenever it replays home's log; a shard scope folds none. In stage 2 each own log folds its own (pending law) | A witness is a physical fact of the log its owner holds; writer and replay must fold the same set (0acedd5dd7) |
| A11 | `not_before` at N > 1 (E-WINDOW) | A shard decision judges `not_before` on home's keeper-witnessed lower bound, carried on the grant (`ShardGrant::witnessed_lo`), never on the shard's clock. No shard decision reads a wall clock; a grant expires once the witnessed upper bound reaches its expiry | A committed write is never before `not_before` (bcac89c74f, 7ba9c91cd2) |
| A12 | Idle markers are never client-visible | The A7 marker (and `close_holes`) carries an `IdleMarker` section; `is_idle_marker` reads the section, never the Beacon shape. No client-visible version or basis is a marker version; a follower maps a marker basis to the last real version below it; a reported time is one a follower can prove on every shard. Park, tip-seal and lease beacons stay real. The schema is admitted at a database's first `Place`, never at N = 1 | A marker carries no data; a client holding a marker basis would otherwise wait forever on an idle shard (539ecfa0a3, 93d81dd073) |
| A13 | Global records on a shard | A non-home shard stamps home's global records at their own version `vg`, and records home's restores, so claims compare against home's versions (`claim_cut` with `check_not_undone`, at or below `v − 1`) | Stamping at the shard's own head let a stale claim pass (fdd0923f23, ea0b28878b, 058d228b87) |
| A14 | §6 exits | Every exit after a cross-shard grant settles its slot refused; exits after the Settle is submitted are resolved by the lost/reopen path (O-M2) | A live coordinator's transient error must not block participants (d5849e2bc5) |
| A15 | Timed writes after pass A | A timed global is one record at its own Tx version (no Settle/Refuse pair); an expired one refuses and ships nothing. Cross-shard timed writes stay refused (A3); lifting them is a separate change that judges the window once at the Settle on home's witnessed bounds | The two-record protocol was deleted by the redesign (67f2e3c84e) |
| A16 | Genesis | Every genesis (created, forked, empty-loss) is sealed at offset 0, the birth address its filter is staged at | Every reachable fork is born at d = 0; this enforces it (0b5c605e38) |
| A17 | Shard roots | A shard's flush publishes its root only when its image is complete, as home's does | The union of shard roots for exact reads assumes complete images (aefdb657d6) |
| A18 | N = 1 invariant | Proved against the pre-SHARD build on 2026-12-07 (5571cbfb42); since then guarded by a frozen golden of N = 1 bytes (re-captured only by a named format change) and a structural test that no multi-shard protocol trace appears at N = 1 | Later passes changed the encodings, so the pre-SHARD build is no longer a baseline (fccdced4bc) |
| A19 | §8 trim, stage 1 | Home's shared log is trimmed below the stage-1 trim point after each flush round, behind a root checkpoint at the root group's committed batch end. The ledger counts every frame on home's log (control frames counted, never refused); an unrooted shard is rooted below its batch's first frame. Bound on retained bytes: 2U + (CONTROL_FRAMES_PER_ROUND + MAX_GROUP_FRAMES) × CONTROL_FRAME_BYTES_MAX + one segment rollover + 2 × (U + FRAME_OVERHEAD_MAX × MAX_FRAMES_PER_BATCH). Admission reserves atomically before answering; a shard batch over its cap is refused `rtdb.shard/batch-too-large` | The stage-1 trim was never wired before c9fb64f44a; every term is now enforced (c9fb64f44a … fdd4888e36) |
| A20 | Home's open slot | A restore or placement change waits on a §6 slot that holds home; only the fence's epoch-bumping Place (the §6.6 installed end) is exempt | An Apply must fold against the state its decision saw (9ee84c9a10) |
| A21 | V6 globals | A possibly-landed home global keeps its version gating until recovery reads it back; retention-only globals ship to shards (non-gating), so a live shard folds what its replay folds; a resumed home's time covers every adopted frame | Lost-reply holes and live/replay divergence (1169e281fd, 969bcfb292, 33fb694bdb) |
| A22 | Home's flush | Home's shard-path flush checks `image_complete` like a shard's | Exact reads across shard roots assume complete images (2de839ddcb) |

On 2026-12-07 the redesign's pass E deleted the shard runtime; the owner ruled "Keep SHARD-v1" and it was restored onto the redesigned core (c5e8f8b299, 67f2e3c84e, cd7bd330f5, f6e9dc3606).
