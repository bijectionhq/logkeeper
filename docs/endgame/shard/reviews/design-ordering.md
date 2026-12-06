# Shards under one order: design through the lens of ordering, authority and failure

2026-12-05. Blind design pass, designer "ordering". The only input was `docs/endgame/shard/REQUIREMENTS.md` and the
baseline it lists. Paths starting `lk:` are under `/Users/sachaichbiah/code/logkeeper/.claude/worktrees/shard-v1-design/`.
Paths starting `rtdb:` are under `/Users/sachaichbiah/code/rtdb/rust/crates/`.

---

## 0. The design in one page

> **One register picks the order writer. The order log is the history. A shard is a Logkeeper log whose head is a
> record in the order log. Shards make bytes durable in parallel. The order writer decides only where they fall in
> the one order.**

### Concepts

| Concept | What it is | At N = 1 |
|---|---|---|
| **Order log** | Today's database log: the segment chain behind `head/<pool>/<hh>/<db>`, under one `Writer` | It is the whole log |
| **Order writer** | Holder of the order log's `Writer` (A1). It is also the writer of shard 0 | Today's writer |
| **Shard** | A writer of one set of locality ranges, with its own serial decision path (today's pipeline) | Shard 0 only |
| **Root shard (shard 0)** | The shard whose batches are written **inline** into the order log | The only shard |
| **Delegated shard (k ≥ 1)** | A shard whose batches go to its own **data segments**: Logkeeper segments with three keepers, a writer key and `K_S`, but **no head register** | None |
| **Shard head** | `Head::Hot{segment, writer, genesis}` or `Head::End{..}` for shard k, stored as a **record in the order log** and changed only by `law::transition` | None |
| **Cut** | An order-log record that includes committed batches of delegated shards, each as `(shard, segment, BatchSeal)` | Never written |
| **Shard map** | Folded root state: locality ranges mapped to shards, versioned by order position | `[0, 2^64) → 0` |
| **Locality** | `lid = HMAC(lineage secret, locality value)`. A table declares its locality column; rows are keyed `(lid, iid)` | One range |
| **Intent / Commit** | The order records of a transaction across shards: its durable ticket, then the position where it becomes visible | Never written |

### Laws (new: O1–O8; every existing law is kept)

| # | Law |
|---|---|
| **O1 One order** | The history of a database is `expand(order log)`. An inline record expands to itself. A cut expands to its entries' batches in entry order. A `Commit(T)` makes T's parts visible. Shard heads, intents and the shard map change control state only. A basis is one order position. |
| **O2 Authority chain** | The head register decides the order writer (T1, unchanged). Only the order writer appends to the order log, so shard heads in it change by a linearizable read-modify-write. Each change is decided by the existing `law::transition`. |
| **O3 Inclusion** | A cut entry `(k, S, seal)` is admitted only if three things hold. `S` is shard k's current head segment, or a fenced predecessor up to its fence end. `seal` verifies under `S`'s segment key with `seal.commit ≥ seal.last`. `seal.previous_last` equals shard k's last included position, so there is no gap or overlap. |
| **O4 Acknowledgement** | A transaction is acknowledged only once the order position that makes it visible is committed in the order log. That position is its inline position, its cut, or its `Commit`. |
| **O5 Ownership** | At every order position each locality range has exactly one owner shard. A range moves only after the old owner's release batch is included. |
| **O6 Visibility across shards** | The parts of T are invisible until `Commit(T)`. Every participant derives T's outcome deterministically from committed inputs, so the outcome never depends on a process surviving. |
| **O7 Time** | The order writer assigns system time at the order position, strictly monotone (`automatic_time`, `rtdb:tx/src/system_time.rs:26`). Decisions that depend on time read only folded, keeper-witnessed intervals. |
| **O8 Base case** | When the shard map is `{all → 0}`, the order writer emits no cut, shard-head, intent or commit records. Then `expand` is the identity and the system is today's. |

### Diagram

```mermaid
flowchart TB
  HEAD["S3 head/&lt;pool&gt;/&lt;hh&gt;/&lt;db&gt; (CAS)<br/>Hot{order segment} | Cold{composite root} | End<br/><b>decides the order writer</b>"]
  subgraph ORDER["Order log = today's log (3 keepers)"]
    direction LR
    r1["root txn"] --> c1["Cut{A:seal, B:seal}"] --> h1["ShardHead A v2"] --> i1["Intent T"] --> r2["root txn"] --> c2["Cut{A:part T, B:part T, A:seal}"] --> m1["Commit T"]
  end
  OW["Order writer = shard 0 writer<br/>decides root txns inline · includes · seals shard heads"]
  A["Shard A writer<br/>serial resolve over its ranges"]
  B["Shard B writer"]
  DA[("data segment D_A<br/>3 keepers, K_S, segment key")]
  DB[("data segment D_B")]
  HEAD -- "seal(next): fence → prepare → CAS" --> OW
  OW -- "append (1 keeper RTT)" --> ORDER
  A -- "append" --> DA
  B -- "append" --> DB
  A -- "report(seal, commit ≥ last)" --> OW
  B -- "report" --> OW
  OW -- "committed through g" --> A
  OW -- "committed through g" --> B
  R["Any reader: one reader rule on the order log,<br/>then expand cuts from data segments"] --> ORDER
  R -.-> DA
  R -.-> DB
```

At N = 1 the picture is the top box, the order writer and the order log, with only "root txn" records. That is
`rtdb:writer/src/multi/pipeline.rs:1053` (`burst`) appending through `Authority::append` (`:583`) to one log, as today.

### Why this shape, from the lens

- **One total order needs one sequencing authority.** Without clocks and without consensus among shards, some single
  writer must decide the order. Logkeeper already has a verified single-writer log with fast failover, the order log,
  so I reuse it rather than add a sequencer service.
- **Ordering is cheap; durability and execution are not** (`lk:docs/design-issues-2026-12-02.md` §D11). Shards
  parallelize execution (one serial resolver per shard) and durability (one keeper ensemble per shard). The order
  writer handles about 200 bytes per shard batch, not data.
- **Authority has one root.** Today's head register decides one writer. That writer decides the shard heads. No second
  register, no shard-level S3 CAS, no second reader rule.
- **Failures are contained by inclusion, not by coordination.** A batch enters history only once it is committed in
  its data segment. So a dead shard never stalls a cut, a fresh read or a feed. It only stalls its own ranges.

---

## 1. Every mechanism for general N, and what it reduces to at N = 1

| Mechanism | General N | N = 1 | Equal to today? |
|---|---|---|---|
| Authority | head register → order writer → shard heads (records) | head register → writer | Yes: no shard head exists |
| Write path, root shard | resolve, then append inline to the order log, then ack at commit | same | Yes (`pipeline.rs:1053–1190`) |
| Write path, delegated shard | resolve, append to the data segment, report, cut, then ack | not used | n/a |
| Positions | order Lsn. Data segments have shard-local Lsn | order Lsn | Yes (`LogCoordinates` is identity, `rtdb:tx/src/replay.rs:29`) |
| Basis | one order position (`rtdb:types/src/kernel.rs:75`) | same | Yes |
| Fresh read | `Log::fresh` on the order log, then apply through target, expanding cuts | `Log::fresh`, then apply | Yes (`lk:contract/src/api.rs:47`) |
| System time | assigned by the order writer at the order position | assigned by the writer at decision, which is its position | Yes |
| Shard map | folded root state, `≤ MAX_SHARDS` ranges | one range, about 20 B in the root | +20 B in the root |
| Failover of a delegated shard | fence its data segment, then append a new shard head | not used | n/a |
| Failover of the database | `seal(Next::Hot)` on the order log, then shards re-report | `seal(Next::Hot)` | Yes |
| Park / wake | drain shards, composite root, `seal(Next::Park)`; wake at N = 1 | today's park/wake | Yes |
| Checkpoint | today's, plus a `shard` field (0 for the order log) | `shard = 0` | +4 B |
| Segment header | today's, plus `shard: u32` | `shard = 0` | +4 B |
| Order-log record kind | 1-byte kind at the start of the plaintext payload (0 = host record, 1 = cut, 2 = shard head) | always 0 | +1 B per record, inside ciphertext |
| Cross-shard transactions | intent, parts, commit | impossible: one shard | n/a |

Requirement 3 at N = 1 is met: no extra hop, keeper round, object or memory. The only additions are 4 + 4 + 1 bytes of
framing and a one-range shard map.

---

## 2. Answers to requirements 1–13, with cost

Notation: `RTT_k` is one keeper quorum round trip (about 1 ms in a zone, a few ms across zones). `h` is one hop inside
the pool (about 0.1–0.3 ms). `RTT_s` is one S3 conditional request (10–30 ms).

### R1. One database, one history

| Guarantee | How it holds for every N | Cost at N > 1 |
|---|---|---|
| One totally ordered history | O1: `expand(order log)`. Within a cut, entries are ordered and each entry's batch is a prefix-contiguous range (O3) | — |
| Linearizable fresh reads | The one reader rule on the order log, unchanged. Every cut entry is committed in its segment before inclusion (O3: `commit ≥ last`), so applying through the target never needs a second quorum query | 1 order round + data fetch for the cuts not yet applied |
| Exact reads at any past point, any node | `read(composite root, order suffix, cut)`. A reader expands the cuts in the suffix from data segments (verified against the seal's chain) or from files | +1 keeper read per data segment in the suffix |
| Ordered, resumable feeds | Walk the order log; a cut is one feed unit; the cursor is an order position | per-cut fan-out to data segments |
| Forks / restore without copy | Fork at order position c: `Cold{Fork(composite checkpoint ≥ c, cap c)}`, as today. Restore: `Restored{cap, at}` as an all-shard barrier transaction (R5) | Restore costs one barrier |
| Erasure within the deadline | Each data segment has its own `K_S` and rolls within `D_seg`. It is dropped under a shard checkpoint (§5), which deletes `K_S`. Ledger and puncture work as today | none |
| Scale to zero, pool/domain isolation, no control plane | Shard writers run on pool nodes, chosen by `rank(db‖shard, members)`. Data segments are scoped `{cell, pool}`. The shard map lives in the fold, not in a service | none |
| No clock in safety | O2, O3, O4 use no time. Silence `q` is liveness only. O7 assigns time monotonically by construction | none |

### R2. Strict serializability

- **One shard.** The shard's serial resolver orders its own transactions. Transactions on different shards touch
  disjoint keys, so any interleaving that respects each shard's order is serializable. **Real-time order:** T1 is
  acknowledged only after its cut is committed (O4). T2 starts later, so its batch is reported later and lands in a
  later cut, because the order writer includes only batches reported before it builds a cut.
- **Across shards.** Intents are totally ordered in the order log. Every participant places them in that order and takes
  deterministic locks in that order, so the conflict graph is acyclic and deadlock-free. T's serialization point is
  `Commit(T)`. Local transactions that could be reordered against it are blocked by locks (R5).
- **Root and control state** (definitions, custody, shard map) change only by barrier transactions (R10), so every shard
  decides against the version that is current at its own position.

Cost: the acknowledgement waits for the order position to commit. At N = 1 that is the same round as the append.

### R3. N = 1 costs nothing extra

At N = 1, the root shard's path is the only path, and it is today's code (§1 table). The record kinds of O1 never appear
(O8). Memory is unchanged: the order writer's extra state is the shard map (one entry) and empty report and lock tables.
Format overhead:

| Field | Bytes | Why it is needed now |
|---|---|---|
| `SegmentHeader.shard: u32` | 4 | Coverage must never cross shards: a checkpoint of shard B must never drop shard A's `K_S`. Keepers check it in trim and drop |
| `Checkpoint.shard: u32` | 4 | Same |
| `K_S` envelope AAD gains `shard` | 4 (AAD only) | KS-ORPHAN per shard |
| Order-log payload kind byte | 1 per record, in ciphertext | So readers, feeds and proofs find cuts and shard heads without host parsing |
| Shard map in the folded root | about 20 | One range |

### R4. Throughput scales with N for partitionable work

- **Execution:** one serial resolver per shard: today's `stage_batch` and `resolve_rounds`
  (`pipeline.rs:1227`, `:1346`) over that shard's ranges.
- **Durability:** one keeper ensemble per data segment, placed by SCALE-v1 S2, so appends spread over the keeper fleet.
- **Ordering:** the order writer receives one report per shard **batch** (a group commit), not per transaction. It
  appends one cut per pipeline step carrying up to N entries of 204 B each (`shard 4 + segment 16 + BatchSeal 184`).
  At 10^6 tx/s with about 100 tx per batch there are 10^4 reports/s. With N = 32 that is about 10^3 cut appends/s of
  about 6 KiB, far below one ensemble's ceiling. The sequencer work per report is a contiguity check and one map lookup.
- **Single-shard transaction:** never aborts on concurrency, because one shard resolves serially. Its cost:

| | N = 1 / root shard | Delegated shard |
|---|---|---|
| Latency | 1 RTT_k | 2 RTT_k + 2 h (data append, report, cut append, notify) |
| Keeper rounds | 1 | 2, but the cut round is shared by every shard batch of that step |
| Bytes | today | + 204 B per batch in the order log |
| Aborts | none | none |
| CPU on the decision path | today | today |

The added `RTT_k` is the one cost of requirement 4 I could not remove without weakening R7 (§6, point 1).

### R5. Transactions across shards

**Choice: they never abort on concurrency or failure; only their own logic aborts them (a failed `ASSERT`).** That
follows Calvin and §D11 step 2, and needs the read and write sets declared up front, which RTDB batches already do.

Protocol for T over participants P:
1. The client sends T to any node, which forwards it to the order writer. The order writer appends `Intent{T, P}` to the
   order log (1 RTT_k). The intent's position is T's **ticket**.
2. Each participant p receives the intent: it is pushed, and p also tails the order log. p places T after its last
   decided local transaction and **locks** T's write set against all access and T's read set against writes. It does
   this in ticket order, so p never waits for a gap.
3. p reads T's keys once its own prefix up to T's slot is **committed** in its segment, usually already done (≤ 1 RTT_k).
   It sends the values to the other participants (one exchange, h).
4. With all reads in hand, every participant computes the same outcome. Each appends `Part{T, ticket, outcome, writes}`
   to its own log (1 RTT_k) and reports it.
5. The order writer appends `Commit{ticket, outcome digest}` once every part is included. It rides the next cut, so
   there is no separate round (1 RTT_k). The participants release their locks and the client is acknowledged.

| Cost | Value |
|---|---|
| Latency | 3 RTT_k + about 4 h (+ ≤ 1 RTT_k when a participant's prefix is not yet committed) |
| Stalls | Only local transactions that conflict with T wait, until `Commit(T)`. Non-conflicting ones continue, are included before the commit, and commute with T |
| Aborts | Logic only. If a participant fails, its successor re-executes T. Its committed prefix is recovered by the fence, and keys under T's locks have not moved, so it reads the same values and produces the same part |
| Bytes | intent (T's body, bounded by admission) + parts + 40 B commit |
| Exception | A transaction whose key set depends on what it reads (interactive, across shards) must first read its keys and then validate them at the intent. If they changed, it retries. **This is the only abort caused by concurrency in the design**, and only for that class |

### R6. Switching N is one online act

Each switch is one order-log append that changes the shard map and a shard head. Files are shared and filtered by range,
like a fork cap, so nothing is copied. The moved range pauses from the old owner's release to the new owner's readiness:
about `RTT_k` plus a tail replay of at most `U` bytes. Other ranges never pause. Crash safety is in §3.4 and §3.5.

### R7. Failures

| Failure | Detection | Effect on its shard | Effect on the rest | In-flight transactions |
|---|---|---|---|---|
| Delegated shard writer | silence `q` on its data segment, or missed reports at the order writer | Its ranges are unavailable for `q` + fence `RTT_k` + shard-head append `RTT_k` + replay of ≤ U. There is **no S3 CAS**, so this is faster than today's failover | **None** for cuts, fresh reads, feeds and other shards. Transactions waiting on locks held by cross-shard T with this shard wait | A batch durable at a quorum of the data segment is recovered by the fence and included: it commits late, and the client learns it by `TxStatus` or a retry with receipt. A batch that is not durable never happened. Cross-shard T is completed by the successor, with no abort |
| Order writer (root shard) | silence `q` on the order segment | Root ranges are unavailable, as today | **Acknowledgements of every shard stall** for `q` + `seal` (today's whole-database failover). Shards keep deciding and appending up to their `U` and pipeline bounds. Nothing durable is lost | Root shard: as today. Delegated shards: their committed but not yet included batches are reported again to the new order writer. Intents are durable, so cross-shard T continues |
| Whole database (order writer and shards) | as above | — | — | as above, each independently |
| Keeper loss in a data segment | as today, `Lost` | `Ending::Lost` handling, applied to the shard head through `law::transition` | none | as today |

Whole-database failover is exactly today's `seal(Next::Hot)` on the order log (SPEC §4), plus one push per live shard
asking for its pending reports.

### R8. Scale to zero

A parked database is `Head::Cold{composite root}`. The composite root lists the shard map and one catalog root per shard.
Data segments are fenced, covered by shard checkpoints, then dropped by the drop timer, which deletes their `K_S`. Once
parked, no keeper holds anything for the database and no process runs. The cost is the bytes, including N small catalog
roots, plus today's constant. **Wake is always at N = 1:** every range maps to shard 0, which is free because the whole
state is in files. Shards are split again on demand (R6), at about 1 RTT_s each, in parallel.

### R9. Bounded memory

| Process | Bound |
|---|---|
| Shard writer, root or delegated | today's `U` (unpublished plus tail) + pipeline + cache share, per shard (`rtdb:writer/src/multi.rs:150–190`, `LogBudget`) |
| Order writer's extra state | shard map ≤ `MAX_SHARDS` (config, e.g. 256) + reports ≤ N × pipeline depth + open intents ≤ `MAX_CROSS_INFLIGHT` (admission) |
| Locks at a participant | ≤ open intents × declared keys (admission) |
| Reader | per shard it reads: files + ≤ U tail. A read of every shard is bounded by N × U, so readers fetch only the shards their plan needs |

### R10. Global state

| State | Where it lives | Why it stays correct for every N |
|---|---|---|
| Schema and definitions | Root (inline order records, `FoldMetaEffect::Define`, `rtdb:fold/src/meta/fold_meta.rs:332`) | A change is a barrier transaction over every shard that holds the table. Each shard decides against the definitions at its position |
| Shard map, shard heads | Root (order log) | O2, O5 |
| Custody groups | Create and revoke at the root, as a barrier. Sealed values sit in shard rows | A revocation is a masking order record. The read filter applies at every position after it, on every shard |
| Erase requests (ledger) | An entity erase goes to the entity's shard, as a masking batch. A predicate erase is an all-shard transaction | A cut's masking bit is the OR of its entries' masking bits, so the order log's `last_masking` stays the one exact-cache guard |
| Idempotency receipts (`rtdb$receipts`) | On the shard of the transaction's **primary locality** (its first declared key), keyed by retry key | A retry carries the same request, so it routes to the same range. When the range moves, the receipt rows move with it |
| Write-batch history (`rtdb$batches`) | Each shard flushes rows for its own batches, keyed by their global position `(order position, entry index)` | The feed is `expand(order log)` |
| Stores and their writer fences (`StoreWriterFence`, `fold_meta.rs:345`) | A store's locality is its store id, so the store and its fence rows live on one shard | Its fence checks are single-shard transactions |
| Unique constraints, secondary indexes | **Local** when they include the locality column, maintained in the same transaction. **Global** otherwise: an index table whose locality is the indexed value, maintained by a cross-shard transaction | Correct by R5. The cost is explicit |
| History window, pins, holds, format floor | Root, changed by barrier transactions (rare) | — |
| Witnessed time | Order-log appends: the cut's acknowledgements carry `[lo, hi]` | O7 |

### R11. Data model

- **Declaration:** `LOCALITY (column)` per table. The column's value is immutable per entity; changing it is a delete
  plus an insert, which is a cross-shard transaction. Child tables declare their parent's locality column (for example
  `orders LOCALITY (user_id)`) so related rows land together. `LOCALITY (_id)` scatters rows one per locality, for
  independent single-row workloads.
- **Mapping:** `lid = HMAC(lineage secret, locality value)`, a keyed hash because personal data can sit in keys (IDEAL
  §5). Storage keys become `(lid, iid)`, so a shard's range is a contiguous key range in every file. The shard map is an
  ordered list of `lid` boundaries.
- **Tables that declare nothing** belong to **shard 0** as a whole (`lid = 0`). They keep today's behaviour and cost.
  Their write rate stays near one machine's, as §D11 concludes when there is no natural locality key.
- **Routing:** a point read or write routes by `lid`. A predicate without the locality column spans every shard, so an
  `ASSERT NOT EXISTS` on it is a cross-shard transaction.

### R12. Time

| Question | Answer |
|---|---|
| Who assigns positions | The order writer: inline positions and cut positions. Shard-local positions are assigned by each shard writer in its own data segments and only order its bytes |
| Who assigns system time | The order writer, at the order position: `automatic_time(previous, observed)` (`rtdb:tx/src/system_time.rs:26`, `:108`), stepped once per transaction in entry order. Strictly monotone along the history by construction, whatever the clocks say |
| When | Root shard: at decision, which is its position (today). Delegated shard: when the cut is built. The resolved effects carry no time; "valid from now" and similar defaults are symbolic and resolved when applied. **Today the decided record embeds `receipt.system_time` (`rtdb:tx/src/log_entry.rs:71–76`), and that must change now** |
| "After T" decisions (expiry, scheduled work) | Need `lo ≥ T` from a folded witness. A shard's own append acknowledgements give a valid lower bound, because time only moves forward. Applying at the later cut is late, never early |
| "Before T" decisions | Judged by the **cut's** witness `hi ≤ T`, which is folded into the next order batch, as today's terminal record (`pipeline.rs:1154`, `decide_terminal`). It costs one more cut, as today it costs one more append |
| Determinism | Replay reads time only from order frames and folded witnesses, never from a node's clock |

### R13. Verification

- **New laws (pure, in `law`, Verus):** `admit_cut_entry` (O3), `expand` (O1), `shard_transition`, which is
  `transition` (`lk:law/src/head.rs:371`) applied to a shard-head register, `range_move_admitted` (O5),
  `acknowledged` (O4), `cross_visible` (O6) and `emits_order_records(shard_map) ⇒ delegated(shard_map)` (O8).
- **Changed laws:** checkpoint verification gains `genesis.shard == checkpoint.shard`. `drop_admitted` and trim coverage
  compare the shard. `listed_orphan_deletable` (`lk:law/src/segment.rs:918`) takes `(shard, version)` for `expected`.
  The rest of K1–K8, `transition`, `BatchSeal` and the one reader rule are unchanged.
- **How N = 1 is proved equal to today:**
  1. O8 lemma: the shard map `{all → 0}` means no emitter of kinds 1–2 or intent/commit is enabled.
  2. `expand` of a log with only kind-0 records is the identity, so T1–T10 apply verbatim to the order log.
  3. TLA+: one model, parameter N. A refinement mapping with N = 1 maps onto today's seal-and-extend model, by identity
     on the order log.
  4. Tests: the conformance history at N = 1 must be byte-identical to the pre-shard build after the format bump. The
     SCALE-v1 S5 request counts (`tests/scale.rs`) at N = 1 must be equal. A deterministic simulation with
     N ∈ {1, 2, 4} injects splits, merges and failures.

---

## 3. Lives

Notation: **authority carrier** is the object or record whose state licenses the step.

### 3.1 Single-shard write (delegated shard A)

| # | Who | Act | Authority carrier |
|---|---|---|---|
| 1 | edge / node | Route by `lid` with the cached shard map. A stale map gets a redirect, never a wrong commit | — |
| 2 | A's writer | Admit (`U`), resolve serially against A's state, as today's `stage_batch` | the `ShardHead(A)` record that installed this writer |
| 3 | A's writer | `Writer::append` on `D_A` (1 RTT_k). K1: only `D_A`'s writer key, contiguous | `D_A`'s genesis (segment key) |
| 4 | A → order writer | `Report{A, D_A, seal}` with `seal.commit ≥ last` | — |
| 5 | order writer | `admit_cut_entry`, then append the cut (1 RTT_k, shared) and assign system time | head register (`Head::Hot`) → order `Writer` |
| 6 | order writer → A | "committed through g". A acknowledges with basis g | O4 |

At N = 1, step 2 is followed by an inline append of the order log, then the acknowledgement: today's `burst`.

### 3.2 Cross-shard write T over {A, B}

| # | Who | Act | Authority carrier |
|---|---|---|---|
| 1 | order writer | Append `Intent{T, {A, B}}` at ticket t | order `Writer` |
| 2 | A, B | Lock in ticket order. Wait for the own prefix up to the slot to commit, then read and exchange values | `ShardHead(A)`, `ShardHead(B)` |
| 3 | A, B | Compute the same outcome, append `Part{T, t}` to `D_A` and `D_B`, report | segment keys |
| 4 | order writer | Include both parts (any cuts), then `Commit{t}` | order `Writer` |
| 5 | A, B | Unlock, acknowledge the client with basis at the `Commit` position | O4, O6 |

### 3.3 Fresh read

1. `Log::fresh(db)` on the order log: one post-invocation, all-unfenced quorum with `commit ≥ target` (SPEC §5,
   unchanged).
2. Apply through the target. For each cut in `(applied, target]` that touches the read's shards, fetch the batch
   range from any member of its data segment (or a shard writer's cache) and verify the chain against the seal. No quorum
   is needed, because the seal proves commitment and the segment's records are immutable (K3).
3. Serve at cut = target.

At N = 1, step 2 has no cuts: today's read. Authority carrier: the order segment's quorum (T2).

### 3.4 Split from 1 to 2 shards (move range R from shard 0 to new shard 1)

| # | Who | Act | Crash here leaves |
|---|---|---|---|
| 1 | order writer | Choose the node by `rank(db‖1, members)` | nothing |
| 2 | node N1 | Create `K_S` (key home, create-only, `expected = (shard 1, version 1)`) in parallel with keeper genesis of `D_1` (`Predecessor::Empty`, `base 1`, `shard 1`). About max(RTT_s, RTT_k) | an orphan `K_S` and segment, collected by KS-ORPHAN per shard |
| 3 | order writer | **Release:** stop deciding R. Its own pending R transactions are inline before step 4, because it is their writer | nothing (the order writer still owns R) |
| 4 | order writer | Append, in one order batch, `ShardHead(1) = Hot{D_1}` (transition `Cold/none → Install`) and `ShardMap: R → 1` (1 RTT_k) | committed means the split happened; not committed means it did not. The successor of a dead order writer reads which one from the log |
| 5 | order writer → N1 | Proof of installation: the order writer's committed seal over the record plus its plaintext opening | — |
| 6 | N1 | `install(proof)` gives a `Box<dyn Writer>` for `D_1`. Load R's state: files filtered by R plus the order-log tail ≤ U filtered by R. Then serve | if N1 crashes, run shard failover (§3.7) |

The pause for R lasts from step 3 to step 6: about one RTT_k plus a replay of ≤ U. Nothing is copied, and every range
outside R never pauses.

### 3.5 Merge (shard 1 back into shard 0)

| # | Who | Act | Crash here leaves |
|---|---|---|---|
| 1 | order writer | Ask shard 1 to release. Shard 1 stops deciding, reports its last batch and fences its own segment, or after silence `q` the order writer fences `D_1` (1 RTT_k) | nothing yet |
| 2 | order writer | Include `D_1` through its fence end `E` | — |
| 3 | order writer | Append `ShardHead(1) = End{Terminal{last: D_1, memo: "merged→0"}}` and `ShardMap: R → 0` in one batch (1 RTT_k). The transition is today's terminal row | committed or not, as in §3.4 |
| 4 | order writer | Load R: files plus `D_1`'s tail ≤ U, then serve | as root failover |
| 5 | drop timer | Once a shard-1 checkpoint covers `E(D_1)`, `drop_segment` deletes its `K_S` | — |

The pause for R is about 2 RTT_k plus replay.

### 3.6 Park and wake

**Park:**
1. The order writer runs a barrier: every shard stops, flushes, and produces a **shard checkpoint** at its final end.
2. Each shard fences its segment and reports. The order writer includes the reports, then writes the composite
   `RootPublish`.
3. `seal(Next::Park{root, through E, chain})` on the order log: today's code.
4. Data segments are dropped by the timer under shard checkpoints.

**Wake:** `seal(Next::Hot)` from `Cold`: today's code. The fold restores the shard map, rewritten as `{all → 0}`, as
part of the first batch. Shards are split again on demand.

The authority carrier is the head register in both cases.

### 3.7 Failover of one delegated shard A

1. Silence `q` is detected by the order writer, or by any in-scope node, which tells the order writer.
2. The order writer (or that node) fences `D_A` (K2, after silence `q`) and recovers `E` with its fence certificate
   (1 RTT_k).
3. A successor is chosen by `rank`. It prepares `D'_A` with `Predecessor::Segment{D_A, E, fence}`: today's predecessor
   link, in parallel with step 2.
4. The order writer includes `D_A` through `E`, then appends `ShardHead(A) = Hot{D'_A}` via
   `transition(Hot, Next::Hot, Recovered{E})` (1 RTT_k).
5. The successor installs, rebuilds A's state (files + tail ≤ U), takes back the locks of open intents involving A,
   and re-executes any part that is not yet included.

The authority carrier is the order log. The old writer's appends are refused `Fenced` (K2), so it can never
acknowledge again.

### 3.8 Failover of the whole database (order writer lost)

1. Today's path: any in-scope node fences the order segment after `q`, recovers it, and calls `seal(Next::Hot)`, which
   does the S3 CAS.
2. The new order writer folds the shard map, shard heads and open intents from root plus tail.
3. Live shard writers learn the new head (on their next report, `HeadMoved`) and report again every committed batch
   after their last included position.
4. Cuts resume. Shards that died in the meantime follow §3.7.

The authority carrier is the head register.

---

## 4. What changes, what is reused, what is deleted

### 4.1 Logkeeper

| Item | Change | Reopen proofs? |
|---|---|---|
| K1–K3, K5, K7, K8 | None. A data segment is a segment: writer key, contiguity, monotone fence, immutability, repair, seal chain | No |
| K4 (`last_masking`) | None per segment. The order log's `last_masking` advances through the masking bit of the cut record, which the order writer sets | No |
| K6 (trim) and guarded drop | Coverage must match the shard: `coverage.shard == header.shard` | Small: one more equality |
| T1 | Restated: one writer for the order log (unchanged), plus one writer per shard decided by records of that log (O2, O3) | Extended by a new theorem; the old one is reused as a premise |
| T2 | Rule unchanged. New lemma: data named by a committed cut is committed in its segment | Lemma added |
| Head register, annex, `HeadRecord` | Unchanged; the order log is the head's log | No |
| `seal` and `law::transition` | Unchanged for the order log. **Reused** for shard heads by the order writer. A merge reuses the `Terminal` row with a memo | No (reused) |
| `BatchSeal` (184 B, `logkeeper/batch/v3`) | Unchanged, and embedded as is in cut entries | No |
| `Checkpoint` (`lk:contract/src/checkpoint.rs:32`) | + `shard: u32`. `verify` checks `genesis.shard == shard`. Shard checkpoints are ordinary checkpoints over a data-segment chain | Small |
| `SegmentHeader` (`lk:contract/src/segment.rs:139`) | + `shard: u32`. Segment id tag `v21 → v22`. `LOG_FORMAT` 20 → 21 | Encoding injectivity |
| `Predecessor` (`lk:contract/src/basis.rs:45`) | No new variant. A shard's first segment uses `Empty` (`base 1`); later ones use `Segment`. `Checkpoint` and `Segment` predecessors must also match the shard | Small |
| KS-ORPHAN | `expected` becomes `(shard, version)`. The envelope AAD binds the shard | Small |
| `Writer` (A1, `lk:contract/src/roles.rs:361`) | A third producer, `Shards::install(prepared, InstallProof)`. The proof is the order writer's committed seal plus the opening of the `ShardHead` record. A writer still exists only after its authority decision is committed | New, small |
| Order writer API | `Writer::include(reports) -> Appended` (runs `admit_cut_entry`) and `Writer::seal_shard(shard, expected, next)` (runs `transition`, appends the record). These keep O2 and O3 in Logkeeper's verified kernel | New |
| `Reads` | + `expand(cut entry) -> Page`. `feed` follows cuts. `InclusionProof` gains a cut step: data-segment chain → seal → cut record's plaintext commitment (HEADS-v1 plain commit, so no `K_S` is needed) → order chain → anchor. Proof tag bump | New |
| Pool change feed (SCALE-v1) | Data segments copy the database's `FeedKey`. A watcher authorizes them by `ShardHead` in the order log | Later |
| `EndCause::Split` (HEADS-v1 §Split ending) | Kept: it splits a database into separate databases, a different act. It may become rarely needed (§6) | — |

### 4.2 RTDB

| Area | Change |
|---|---|
| Write pipeline | `Authority` (`rtdb:writer/src/multi/pipeline.rs:558`) gets two forms. `Root` appends inline (today). `Delegated` appends to the data segment, reports, and acknowledges on cut commit. `publish_staged` (`:1143`) waits for the order position |
| Order writer role | New module in the writer crate: report intake, cut building, shard-head seals through Logkeeper, intents and commits, barrier transactions |
| `Writer::next` "the writer is its log's sequencer" (`rtdb:writer/src/multi.rs:196`) | Stays true for the order log. A delegated shard's `next` is shard-local |
| Resolve | Declared lock sets for intents, deterministic re-execution, symbolic system time |
| Records | `Tx` stops embedding `receipt.system_time` for delegated batches (`rtdb:tx/src/log_entry.rs:71–76`). New `Intent`, `Part`, `Commit` and barrier records |
| Fold | Shard map in `FoldMeta` (`rtdb:fold/src/meta/fold_meta.rs:475`). A range filter in `read`, next to the fork cap. Composite roots |
| Storage | Keys become `(lid, iid)`. Erasure locators are aware of `lid`. Compaction separates ranges over time |
| Schema | `LOCALITY` declaration |
| Receipts, batches | Keyed by primary locality and by global position respectively |
| Cell | `rank(db‖shard, members)` for shard placement. The shard map is cached in the edge like the route |

**Reused unchanged:** keepers and the wire, the head register and seal, the one reader rule, `BatchSeal`, `K_S` and
erasure by drop, fork/restore roots, `Basis` as one position, the serial resolver per shard, witness time, the scale
rules.

**Deleted:** nothing in Logkeeper. In RTDB, `LogCoordinates` (already marked TODO at `replay.rs:29`). Step 2 of §D11
("executors each read the same ordered log") is replaced, because shards resolve and write their own batches. The
2PC/independent-orders option was already off the roadmap.

### 4.3 Must be fixed now, while N = 1

| # | Item | Why now |
|---|---|---|
| 1 | `SegmentHeader.shard`, `Checkpoint.shard`, `K_S` AAD shard, coverage checks compare the shard | Format and safety. Adding them after production data means a format migration and reopened drop proofs |
| 2 | 1-byte kind at the start of the order-log plaintext payload | Format; feeds and proofs must recognize cuts |
| 3 | System time assigned at the order position, not baked into decided effects; symbolic "now" defaults | Resolver semantics and record format; this is the deepest RTDB change |
| 4 | Storage key `(lid, iid)` and `LOCALITY` in the schema (with `lid = 0` for undeclared tables) | Otherwise splits read whole files and erasure locators change later |
| 5 | Shard map in `FoldMeta` and a range filter in `read` (trivial at N = 1) | The root format and the read law |
| 6 | Pure laws `admit_cut_entry`, `expand`, `emits_order_records`, and the generalized `listed_orphan_deletable` | Cheap; the proof of O8 can land while N = 1 |
| 7 | Receipts keyed by primary locality | Receipt row format |

### 4.4 Can be built later, when a tenant needs N > 1

The order writer's report intake and cut building, `Shards::install`, `Writer::include` and `Writer::seal_shard`,
delegated authority in the pipeline, shard failover orchestration, split and merge, composite roots and shard
checkpoints, `Reads::expand`, feeds following cuts, cross-shard intents and locks, the two-level inclusion proof, the
TLA+ model with parameter N, and the simulation.

---

## 5. Cost summary

| Act | N = 1 | N > 1, root shard | N > 1, delegated | Aborts | Stalls |
|---|---|---|---|---|---|
| Single-shard write | 1 RTT_k | 1 RTT_k | 2 RTT_k + 2 h | none | none |
| Cross-shard write | — | 3 RTT_k + 4 h (+ ≤ 1 RTT_k) | same | logic only; interactive key sets may retry | conflicting local transactions wait until `Commit` |
| Fresh read | 1 order round | 1 order round | 1 order round + data fetch | — | — |
| Split | — | max(RTT_s, RTT_k) to prepare + 1 RTT_k append; R pauses about 1 RTT_k + replay | same | — | only R |
| Merge | — | about 2 RTT_k + replay | same | — | only R |
| Shard failover | — | = database failover | q + 2 RTT_k + replay | — | only that shard's ranges |
| Database failover | today | today, plus re-reports | acks stall for q + seal | — | all acknowledgements |
| Park / wake | today | park: barrier + N flushes; wake: today | | — | — |

---

## 6. Open questions and the weakest points of this design

1. **A delegated write costs one more keeper round (2 RTT_k instead of 1).** That is the price of O4. Two alternatives
   I rejected:
   - **Overlap the cut with the data append.** Treat a cut as a claim, valid only if the batch commits. Readers would
     then need a second quorum query per data segment, and a failed claim would be voided by a later shard head, so a
     read at g would depend on a record after g.
   - **Sequencer stamps (one hop, about 0.2 ms) and acknowledgement at data durability.** A dead shard would then
     stall the global stable point, which blocks fresh reads, feeds and cross-shard reads for one detection interval.
     That breaks R7.

   I chose failure isolation over the millisecond. If the owner rules otherwise, the overlapped cut is the next design
   to study.
2. **The order writer is also shard 0's writer.** Its failure stalls acknowledgements of every shard for one detection
   interval. That is today's whole-database failover, as R7 allows, but it is the one shared fate. At large N the owner
   may keep shard 0 empty (only global tables), which makes it a light sequencer. This is a placement policy, not a
   second mode.
3. **Cross-shard transactions take 3–4 rounds and need declared key sets.** Interactive transactions across shards fall
   back to reconnaissance and validation, and can retry. Hot keys still serialize.
4. **System time moves from decision to order position.** For delegated batches the resolver cannot know the system
   time when it decides, so it needs symbolic "now". This changes RTDB's transaction semantics at N = 1 too (only in
   form) and touches funded and timed paths (`decide_terminal`, `WitnessDecisionClock`). It carries the most risk of
   anything in "fix now".
5. **The storage key change to `(lid, iid)`** reaches catalogs, locators and compaction. Without it, splits stay
   correct (a range filter) but slow until compaction.
6. **Erasure by `(table, id)` for a table whose locality is not `_id`** must locate the row's shard. It becomes an
   all-shard lookup, which is rare but costs N reads.
7. **Readers that read every shard** use up to N × U memory. Plans must project to the shards they need.
8. **The order writer trusts a shard's masking flag** when it sets a cut's masking bit. It is auditable from the data,
   like today's writer, but it is one more trusted claim.
9. **Relation to `EndCause::Split` (SC-SCALE-9).** If one database scales by shards, splitting a database into several
   may become rare. I keep both, and the owner should decide.
10. **New verification surface:** O3 inclusion, O4 acknowledgement, O6 determinism under failover, and lock-order
    deadlock freedom. They need the TLA+ model (§D12) before N > 1 is turned on. The O8 base case can be proved now.
