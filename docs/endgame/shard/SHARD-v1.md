# SHARD-v1: one database, N shards, N = 1 as the base case

**Draft 2**, 2026-12-05. Status: **proposal for the owner's decision.**
- It reconciles draft 1 (git `fc55b1ae`) with three blind designs; see `CONVERGENCE.md` and `reviews/`.
- Requirements: `REQUIREMENTS.md`.
- RTDB paths are relative to `rtdb/rust/crates/`.

## 0. The idea

**One version line, many streams.**
- A database's history is one line of **versions**. Today's writer, the **home** writer, hands them out together with system time, but only to work that has **already arrived**.
- Each **shard** owns a set of places, resolves its own work serially with today's resolve code at its exact `(version, time)`, and writes a **version-ordered stream**.
- The history is those streams merged by version.

At N = 1 there is one stream, every version is its log position, and the "grant" is today's in-process reservation (`writer/src/multi/pipeline.rs:563`, `tx/src/system_time.rs:108-138`). Logkeeper does not change.

```text
 clients ─► edge: place → shard (from placement; a stale route gets a typed `Moved`)
                │
   ┌────────────┴──────────────────────────────────────────────────────────┐
   │ HOME writer                              SHARD k writer                │
   │  sequencer ◄── grant(arrived batch) ──►  admit → grant → prefetch →    │
   │  (last v, last t, lease)                 resolve(v, t) → frames        │
   │  global writes, placement                                              │
   └─────┬────────────────────────────────────────────┬────────────────────┘
         │ stage 1: shard frames multiplexed           │ stage 2: own Logkeeper
         ▼   into the home's one log                   ▼   database per shard
   Logkeeper (unchanged): head, segments, seals, one reader rule
   Catalogs: one root per shard + the home root listing shard roots
   Readers: per shard (root + stream suffix), merged by version when reading across shards
```

## 1. Concepts

| Concept | Meaning for N shards | At N = 1 |
|---|---|---|
| **Version** `v` | The database's one total order. Every transaction and every control record has one. `tx_id = v`; a basis and a feed cursor are versions | `v = Lsn` (a "dense" log) |
| **Lsn** | The physical position in a Logkeeper segment, a distinct type from `Version` | The same number |
| **Place** | The unit of ownership: a 4-byte iid prefix range of a placed table, or `HOME` | Everything is `HOME` |
| **Shard** | One serial writer, a set of places, a version-ordered stream and its own catalog root | The database |
| **Home** | The shard whose head is the database's identity. It hosts the sequencer and the global state, and owns `HOME` | The database |
| **Sequencer** | `grant(batch) → [(v, t)]`. Versions are contiguous per grant and system time strictly increases with `v` (today's `assign`) | The next Lsn plus `smooth(clock)` |
| **Placement** | The global, versioned map `places → shard` | Absent |
| **Complete through v** | Every version ≤ `v` granted to that shard is durable or has been closed as a hole | The commit point |

## 2. Laws

| Law | Statement | At N = 1 |
|---|---|---|
| **V1 One line** | Versions are unique per database and strictly increase along every stream. `t` strictly increases with `v` | Positions and times as today |
| **V2 Arrival** | A version is granted only to work that has already reached the sequencer | Reservation happens after admission, as today |
| **V3 One owner** | At every version each place has exactly one owning shard, which executes its versions in order against its exact state at `v − 1` | The serial writer |
| **V4 One commit point** | A transaction is committed when the record at its version is committed in its owner's stream. A cross-shard transaction commits at its coordinator's `Settle` (§6) | Today |
| **V5 Read** | A read at version `v` on shard `s` is answered only once `s` is complete through `v`. A read across shards uses one version for all of them. A fresh read uses the Logkeeper one reader rule on each stream it touches | Today's fresh read |
| **V6 Global replica** | A global write is one version applied by every shard. A shard executes a version above a pending **resolve-visible** global write (definitions, custody revocations, placement) only after applying it. Retention state (holds, pins, the window) never blocks resolve | DDL is an ordinary write |
| **V7 Lease** | A new sequencer starts above the last durable `VersionLease{through}` on home, so no version is ever issued twice | No lease is ever written, because versions never run ahead of the log |
| **V8 Handoff** | At the version of a `Place` record, the receiving shard's state for the moved places equals the giving shard's state, filtered to those places | No `Place` record exists |

Unchanged: Logkeeper K1–K8, T1, T2, HEADS-v1, `Checkpoint`, `RootBasis`, the one reader rule, and IDEAL L1–L9. RTDB's own records are unchanged too, apart from the `tx_id` change below.

Changed:
- `tx_id = Pos` becomes `tx_id = Version` (bounded-writer-cutover §7).
- The strict time step in `check_record` (`tx/src/transact/state.rs:355-359`) holds per stream and, by V1, database-wide.
- The `exact` cut lookup (`state.rs:118-137`) is by version.

## 3. Life of a single-shard write

1. The edge routes the request by its anchor place to the owning shard. A wrong guess is answered `Moved{placement}`.
2. The shard admits it (`admit_bytes` against its own `U`), then asks the sequencer for a grant covering its whole arrived batch. This is one pipelined round trip per batch, overlapped with prefetch.
3. It resolves with today's `resolve_rounds` (`pipeline.rs:1346`) at the exact `(v, t)`. Every class-b decision about time keeps its meaning.
4. It seals the frame. The associated data binds `(database, shard, v, t)` and never the Lsn; the frame carries `v` as a delta from the Lsn plus a plaintext place tag.
5. It appends the frame:
   - stage 1: through the home writer's `Writer::append`, into the one log;
   - stage 2: into its own Logkeeper database.
6. After the quorum acknowledgement it applies the write, releases the receipt and replies.

**Cost:**
- **At N = 1:** none.
- **At N > 1:** one grant round trip per batch, plus in stage 1 one hop to the home writer.
- **Aborts:** none; a single-shard transaction never aborts.

**Strict serializability.** If T1 is acknowledged before T2 starts, T2 reaches the sequencer later, so `v2 > v1` (V2). Its owner executes it on the exact state at `v2 − 1` (V3).

## 4. Reads and feeds

| Read | How |
|---|---|
| Fresh read, one shard | The one reader rule on that shard's stream (in stage 1, the home log filtered by place tag), then answer at that shard's head. It may be served by the shard's own writer, which holds the range's `LiveIndex` |
| Fresh read, several shards | Take `v_r`, the sequencer's latest granted version (one hop), wait until each touched shard is complete through `v_r`, then read at `v_r` |
| Exact read at a past version | Each shard: its root at a frontier `≤ v` plus its stream suffix up to `v`. Any pool node can do it |
| Change feed | A k-way merge of the shard streams by version. A cross-shard version is emitted once. Progress is the minimum completeness of the merged shards. Resuming works across splits because cursors are versions |
| `rtdb$batches` | Kept per shard, with rows keyed by version (`time_map.rs:37-47` already orders its iid by position) |

**Completeness.**
- A version granted to a shard that dies before writing it becomes a **hole**.
- The shard's failover closes its holes: it fences the old writer, reads the stream end, and every granted version above that end is void.
- Holes cost nothing, because versions need no gap fill.
- **What can stall:** reads across shards and feeds, for at most one detection interval. Writes and single-shard reads never do.

## 5. Time

- **Who assigns:** the sequencer assigns `t` at grant, with today's `assign` against the database-wide predecessor.
- **Control records:** they take versions but no system time.
- **Class-b decisions:** every time-dependent decision in `decide.rs` and `store_resolve.rs` sees its exact `t`, exactly as today.
- **Append-time checks stay with the appending writer, as today:** the keeper witness against `admit_before`, and the timed `Settle` or `Refuse`. In stage 1 that is the home writer; in stage 2, each shard's own witness.
- **Clocks:** no safety property depends on a clock. `t` is a label stamped in one place, and skew between home and the shards is irrelevant.
- **Rate cap:** strict µs per transaction caps a database at 10^6 tx/s. The existing `lead` bound refuses work rather than letting `t` drift (CONVERGENCE §3 D).

## 6. Cross-shard transactions (built later; formats reserved now)

**Candidate (E, `reviews/design-engine.md` §4.2):**
1. The coordinator obtains a framed grant `(v, v+1)` naming its participants.
2. Each participant appends `Slot{v, footprint}` when it reaches `v`, and holds back only later local work that touches that footprint.
3. The coordinator reads participants' state at `v − 1` (MVCC, so keys discovered by `NeedReads` work), resolves, and appends `Settle{v+1}`. That record is the commit point.
4. Participants then append their own share and release their holds.

**On failure:**
- If the coordinator dies, a participant fences it after writer silence `q` and reads its stream end. No `Settle` means abort.
- Aborts otherwise happen only when a dependent transaction's footprint changed between its reconnaissance and `v`.

**What remains to settle when it is built:**
- whether holds cover keys and ranges (to close phantoms), or whole participants;
- the reconnaissance rules;
- whether a `Settle` may land out of order.

**Fix now:** reserve the record kinds `Slot`, `Settle`, `VersionLease`, `Place` and `Adopted`.

## 7. Data model and global state

| Item | Decision |
|---|---|
| **iid** | Placed tables use `place(4) ‖ HMAC(K_iid, schema, table, id)[..12]` with `place = HMAC(K_place, locality value)[..4]`, where `K_place = HKDF(lineage, "rtdb/place/v1")`. Undeclared tables keep today's 16-byte derivation (`types/src/id.rs:241-276`) and live at `HOME`. The placement class is stored in the definition and is **immutable** |
| **Declaration** | `PLACE BY (col)` per table, or a named locality group shared by several tables. Opt-in spreading by entity is `PLACE BY (id)` |
| **Receipts** | Placed at the request's anchor place: `place ‖ hash(ns, key)[..12]`. Home-anchored receipts keep today's id (`fold/src/temporal/time_map.rs:55-68`) |
| **Indexes** | Local by default: an entry takes its row's place, and an index query fans out. A global index or a unique constraint without the locality key is placed by its value's prefix, and maintaining it is cross-shard |
| **Stores** | Owned by the shard of the store's place. Its fence lives in that shard's `FoldMeta`, and its clock floor (`pipeline.rs:2050-2061`) travels with it |
| **Schema, custody, placement, format floor** | Global writes coordinated by home and replicated into every shard's `FoldMeta` (V6) |
| **History window, pins, holds** | Global, but retention-only, so they never block resolve |
| **Erasure** | Requests are global; effects land on the owning shard. A page is punctured once every shard catalog that references it either has a successor or excludes the iid by range |
| **Record scope** | Every record kind is `Global` or `Placed`. The test: all global state is either a keyed row or a definition |

## 8. Flush, roots, park, wake

- **Each shard flushes its own places into its own catalog.** Each shard names its pages and roots under its own catalog id (`fold/src/pages/pages.rs:68-96`). L0 files carry their place prefix as `part` (today it is empty: `fold/src/pages/publish.rs:60-83`).
- **The database root** is the home root plus `shards: [(shard, places, root ref)]`, an absent field at N = 1 (`fold/src/pages/pages/root.rs:47-56`). `FoldImage` records the version it covers.
- **Trim:**
  - stage 1: the shared log trims below the minimum shard frontier, and any shard lagging the log tail by more than `U` is forced to flush, so the tail replayed on open stays bounded;
  - stage 2: each shard trims its own log.
- **Park:** every shard merges back into home (catalog only, no data rewrite), the shard heads end, and home parks. A parked database is one head plus one root.
- **Wake:** at N = 1; splitting again happens online.

## 9. Split, merge, failure

**Split** (shard H gives places R to a new shard B):
1. B is prepared as a filtered view of H's latest checkpoint and starts tailing H's stream. In stage 2 it is a pre-created Logkeeper database.
2. A global write `Place{R → B}` at version `v` commits the change. H stops working on R at `v`. B, caught up through `v`, appends `Adopted{from H, R's unflushed tail}`.
3. A crash before the commit changes nothing, and the prepared B is disposed of. A crash after it rolls forward.
4. Only R pauses: about one keeper round plus two round trips. No file is copied.

**Merge** is the same process in reverse.

**A shard writer dies:**
- Its places stall for one detection interval, its failover closes its holes, and its in-flight work is `Unknown` until recovery resolves it, as today.
- Other shards keep writing.
- In stage 1, a shard's failover is a home-side reassignment by `Place`; in stage 2, it is that shard's Logkeeper failover.

**Home dies:** this is today's whole-database failover. Shards cannot get grants for one detection interval, while single-shard fresh reads and past reads continue. This is the inherent price of a clock-free sequencer; a standby shortens the restart, not the detection.

## 10. N = 1 is today: verification

| Item | How |
|---|---|
| `grant_dense_is_reserve` (Verus) | On a dense log, `grant` returns `(next_lsn, smooth(clock))`: the identity on today's reservation |
| One participant ⇒ one record (Verus) | With one participant, the transaction protocol writes exactly today's record: no `Slot`, `Settle`, `Place` or `VersionLease` |
| Base case (O's lemma) | No order records ⇒ the merge of streams is the identity |
| Differential replay | Recorded workloads through the old and new builds at N = 1: logs equal apart from the frame's version flag, and roots byte-identical once empty optional fields are elided |
| TLA+ | `rtdb/verification/future/ShardedOrder.tla` extended with Slot/Settle, leases and holes. Its N = 1 instance refines the one-order spec |
| N-shard testkit | Shards in one process over `MemoryLog` streams. The whole scenario suite runs at N ∈ {1, 2, 4} with random placements and splits during runs, and it joins the gate when it lands |

## 11. Fix now, build later

**Fix now (formats, types and laws, built and run at N = 1):**

| # | Item | Current code |
|---|---|---|
| F1 | Distinct `Version` and `Lsn` types. Logical positions (`tx_id`, basis, batches, feed cursors, `last_write`, freeze and absorb keys) are `Version`; physical ones (`through`, flush tail, checkpoint, trim) are `Lsn`. At N = 1 an assertion checks `version == lsn` | `tx/src/resolve.rs:89`; `tx/src/transact/pipeline.rs:58-71`; `writer/src/multi/pipeline.rs:595`; bounded-writer-cutover §7 |
| F2 | The frame carries `v` (a delta from the Lsn, flag-encoded when 0) and a plaintext place tag | `log/src/db_log.rs:231-238, 683-690` |
| F3 | The frame's associated data binds `(database, shard, version, time)`, never the Lsn | `log/src/db_log.rs:505-528` |
| F4 | The basis names the logical database plus a version: `WireBasis{database_id, version}` | `types/src/kernel.rs:94-100`; `state.rs:355`; `log/src/db_log.rs:258` |
| F5 | iid `place ‖ entity` for placed tables; the immutable placement class in the definition; `K_place` | `types/src/id.rs:104-118, 262-276`; `fold/src/pages/pages/root.rs:96-104` |
| F6 | Catalog shape: the top page gets `places` (absent = all), the root gets `shards` (absent), `FoldImage` gets a version, and catalog ids are per shard | `fold/src/pages/pages/root.rs:47-56`; `fold/src/pages/pages.rs:64-96, 204-236` |
| F7 | L0 files carry their place prefix as `part` | `fold/src/pages/publish.rs:60-83` |
| F8 | Receipts placed at the anchor place | `fold/src/temporal/time_map.rs:55-68` |
| F9 | Record scope tags; reserved kinds `Slot`, `Settle`, `VersionLease`, `Place`, `Adopted` | `format/src/db_log.rs:49-176`; `format/src/db_log/wire.rs:14` |
| F10 | The legacy resolver's `collect_at` (`tx_id % 64`) decides which effects are written. It must use `Version`, or a policy that is not based on positions | `resolve/src/resolver/retention.rs:39-43` |
| F11 | The N-shard testkit in the gate | testkit |

**Not needed** (dropped from draft 1): position and time placeholders, time grants, the rewrite of `decide.rs`, a global `meta_at`, and global watermarks per (table, part).

**Build later:**
- the sequencer RPC and `VersionLease`;
- shards on separate nodes, stage-1 multiplexing, and routing by place;
- completeness tracking, merged feeds and multi-shard fresh reads;
- the cross-shard protocol (§6), split and merge (§9), and placement policy;
- stage 2, with one Logkeeper database per shard.

## 12. Open questions

| # | Question | Recommendation |
|---|---|---|
| Q1 | Holds in the cross-shard protocol: on the footprint (keys and ranges), or on the whole participant? | Footprint, with range holds for `Range`, `Count` and `Receipt` reads. Decide when it is built |
| Q2 | Should system time allow ties above 10^6 tx/s? | Not now; keep the `lead` refusal. If it changes: non-decreasing time, ties broken by version |
| Q3 | Stage 1 or stage 2 first when N > 1 is turned on? | Stage 1. Move to stage 2 when the home NIC or one keeper trio is the measured limit |
| Q4 | A 96-bit entity hash in placed tables | The birthday bound is about 2^48 entities per place. Accept it, because widening the iid later would be the costliest change of all |
| Q5 | The home writer is a single point of failure for writes | Inherent. Co-locate shard writers with home by availability zone; a hot standby only shortens the restart |
