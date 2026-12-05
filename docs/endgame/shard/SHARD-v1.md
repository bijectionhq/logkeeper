# SHARD-v1: one database, N shards, N = 1 as the base case

Draft 1 by the coordinator, 2026-12-05. Status: **proposal**. It is tested by three blind designs (`reviews/design-*.md`) and reconciled in `CONVERGENCE.md`. Requirements: `REQUIREMENTS.md`.

Code citations are against RTDB `/Users/sachaichbiah/code/rtdb/rust/crates/` (as `crate/path:line`) and Logkeeper main.

## 0. The idea in one paragraph

**Keep one log. Shard execution, not the order.** A database has one Logkeeper log and one holder of the `Writer` capability, called the **orderer**, exactly as today. Resolution (prefetch, the `NeedReads` rounds, decide) is split by iid range over **N shard resolvers**. Resolvers decide **without knowing their final position or system time**. The orderer assigns both when it appends, and it is the only gate to the log. At N = 1 the orderer and the single resolver are one process joined by a direct call, and the binding is exact before resolve, so the system is today's. Logkeeper does not change. Striping the log itself is a separate, optional, later stage, needed only when one log's bandwidth is the limit.

```text
                       clients ── edge (routes by locality prefix → shard)
                         │             │              │
                   ┌─────▼─────┐ ┌─────▼─────┐  ┌─────▼─────┐
                   │ resolver 0│ │ resolver 1│…│ resolver N-1│   prefetch, decide, position-free
                   │ (range P0)│ │ (range P1)│  │ (range Pn) │   own LiveIndex ≤ U_s, own flush
                   └─────┬─────┘ └─────┬─────┘  └─────┬─────┘
                         │ Submit{shard, epoch, meta_at, grant, deps, sealed payload}
                         ▼
                   ┌───────────────────────────────────────┐
                   │ orderer = holder of Writer (today's)  │   binds (position, system time),
                   │ global scope: DDL, custody, erase,     │   fences stale epochs, appends,
                   │ stores, rtdb$batches, roots, layout    │   forwards bindings back
                   └───────────────────┬───────────────────┘
                                       ▼
                       Logkeeper: one head, one hot segment, 3 keepers (unchanged)
```

At N = 1, the three boxes are one process, `Submit` is a function call, the grant is exact, and `deps` is empty.

## 1. Concepts

| Concept | Meaning for N shards | At N = 1 |
|---|---|---|
| **Part** | A node of the iid trie: a base-4 digit path, as in today's file `part` (`format/src/trie/metadata.rs:228-234`, `trie/bucketer.rs:11-23`) | The empty path, which is the whole keyspace |
| **Shard** | A set of disjoint parts, with one resolver and a **shard epoch** | One shard, `{ε}`, epoch 0 |
| **Layout** | `ShardMap{epoch, shards: [(parts, holder)]}`, a global fold value in `FoldMeta`, changed only by a `Layout` log record | **Absent**, meaning `{ε}` held by the orderer. No record is written |
| **Scope** | Every record and every write is either `Global` or `Ranged(part)` | Everything resolves in one place |
| **Binding** | `(position, system_time)` of a batch, assigned by the orderer at append and carried in the frame header | Assigned just as today; the value is identical |
| **Grant** | An interval `[lo, hi]` of system time that the orderer promises a resolver: any batch resolved under the grant is bound inside it, or refused with `Rebind` | `lo = hi =` the exact time today's `decide` would choose |
| **Orderer** | The holder of the `Writer`. It binds, fences, appends, owns the global scope and the catalog root | Today's writer |
| **Resolver** | Resolves transactions on its shard's parts, holds that range's `LiveIndex`, flushes that range | Today's writer |

## 2. Laws

| Law | Statement | At N = 1 |
|---|---|---|
| **L-Serial** | The applied state at position `p` is the serial fold, in log order, of every batch at `≤ p`. Sharding never changes the meaning of the log, only who computes the batches | Today's fold |
| **L-Scope** | A resolver reads and writes only its shard's parts plus **immutable or replicated global state** (committed batch times; `FoldMeta` as of `meta_at`). Anything else is the typed refusal `CrossShard{parts}` and the transaction takes the cross-shard path (§4) | `CrossShard` cannot happen |
| **L-Bind** | Resolve is a function of `(request, ReadSet, meta, grant)`. Its output refers to its own position and system time only through placeholders (`PosRef::Own`, `TimeRef::Own(+offset)`), which apply fills from the frame header. A decision that reads time must give the same result for every `t ∈ grant`; otherwise it asks for a narrower grant | The grant is exact, so every decision is today's decision |
| **L-Gate** | The orderer appends a submitted batch only if (1) its shard epoch is current, (2) no meta-changing global record lies in `(meta_at, now]`, (3) the binding fits the grant, and (4) every batch in `deps` and every earlier batch of the same shard is already appended (per-shard FIFO). Otherwise it refuses with `Stale` / `Rebind`, and also refuses that shard's later batches in flight | Checks 1, 2 and 4 hold trivially; check 3 holds because the grant is exact |
| **L-Lock** | A cross-shard transaction holds locks on the keys it read or wrote on each foreign shard from `Prepare` until that shard has applied its outcome. Single-shard transactions never take these locks; they wait on them | No locks exist |
| **L-Layout** | The layout changes only by the orderer appending a `Layout` record. A resolver's authority is `(shard, epoch)`, checked by L-Gate | No record exists |

What does **not** change: the Logkeeper laws (K1–K8, T1, T2, HEADS-v1, the one reader rule, `Checkpoint`, `RootBasis`), the IDEAL laws L1–L9, and RTDB's fold, roots, forks, restore and erasure semantics. The database still has one writer in Logkeeper's sense, because the orderer is the only `Writer`.

## 3. Life of a single-shard write

1. The edge routes the request by its route key (§6) to the resolver of the shard holding that part. A stale route gets `WrongShard{layout}`.
2. The resolver admits it (`admit_bytes` against its own `U_s`), takes a grant, prefetches, and resolves. The rounds are today's `resolve_rounds` (`writer/src/multi/pipeline.rs:1346`), with the binding replaced by the grant.
3. The resolver seals the payload, exactly as today's `pack_record` → `protection.seal` (`log/src/db_log.rs:505-528`), and sets the masking bit. It sends `Submit{shard, epoch, meta_at, grant, deps: ∅, payload}` to the orderer. It keeps the batch staged speculatively, as today's `WritePipeline` does (`CAPACITY = 64`).
4. The orderer applies L-Gate, binds `(p, t)`, frames the batch, and appends it with today's `Writer::append`. Batches from many resolvers fill one Logkeeper append.
5. After the quorum ack, the orderer returns `Bound{p, t}`. The resolver applies the batch to its `LiveIndex` (filling placeholders), releases receipts, and replies to the client. The orderer folds the global effects: the batch time, plus the `FoldMeta` effects of global records.

**Cost.** At N = 1, the same as today. At N > 1, one extra LAN hop each way (resolver to orderer), no extra keeper round, and no abort. A `Stale` or `Rebind` refusal triggers an **internal** re-resolve, never an error to the client.

**Strict serializability.** A position is assigned at append, after resolve, so there are no reserved slots. A transaction acknowledged before another starts is appended before it. Reads are correct by the L-Serial argument in §11.

## 4. Life of a cross-shard write

The coordinator is the resolver the request was routed to.

1. Resolve until `CrossShard{parts}` on foreign shards F.
2. Send `Prepare{tx, keys_f}` to each `f ∈ F` in parallel. Shard f takes the **locks**: shared on read keys, exclusive on write keys. It answers with values read at its **speculative head** (its staged batches included) and `frontier_f`, the id of its last staged batch.
3. The coordinator resolves. Further `NeedReads` on F means more `Prepare` rounds while the locks are held.
4. Submit **one batch** carrying all the writes, with `deps = {f: frontier_f}`. L-Gate orders it after those batches. Per L-Lock, f's later batches do not touch the locked keys, so they commute with it.
5. After `Bound`, each f applies its part of the writes and releases its locks. If any dependency was refused, the transaction is refused too, and it re-resolves.

**Cost.** One prepare round trip plus one per extra read round, with locks held for about one log append plus those round trips.

**Aborts.** A cross-shard transaction aborts (retryable `Busy`) only when it conflicts with another cross-shard transaction under wound-wait by age. Single-shard transactions never abort; at worst they wait up to one cross-shard duration on a locked key. **Choice:** locks rather than optimistic validation, because RTDB's read sets are discovered round by round (`NeedReads`), so validation would abort hot keys repeatedly.

## 5. Time and positions (L-Bind in detail)

The inventory found many sites where today's resolve reads its own binding. Today `now` is sampled and the position taken **before prefetch** (`pipeline.rs:1371`, `2050-2061`; `writer.frame` in `multi.rs:215-218`), and `cut.system_time = max(now, prev+1)` is computed in `tx/src/transact/decide.rs:165` via `tx/src/system_time.rs:108-137`.

| Class | Sites | Under L-Bind |
|---|---|---|
| **Stamped own position** | `WRITTEN_BASIS_COLUMN` and `system_from` (`candidate.rs:348-352`); custody occurrence, ranked-index position and Drop generation (`candidate.rs:273-277, 580, 616`); `StoreStamp.version` (`store_resolve.rs:212, 325-335`); adapter `at_log_position` (`adapter_resolve.rs:280-284`); `TxId = position` (`db_writer.rs:44-48, 330`); receipt basis at the terminal slot `p+1` (`decide.rs:156-162`) | `PosRef::Own`, filled at apply from the frame. The terminal slot becomes "the position of my `Settle`", not `p+1` |
| **Stamped own time** | default valid-from (`candidate.rs:110, 163, 322, 690-691`); TTL expiry split (`candidate.rs:335, 584, 736-741`); receipt `system_time` and `admitted_at` (`decide.rs:253-256`); `Cell::TxTime` (`transact.rs:399`) | `TimeRef::Own(+offset)` |
| **Decision on time** | `window.before` / `not_before` (`decide.rs:186, 327-332`); `guard_time` defaults and `CountAtMost` (`decide.rs:335-343, 414-426`); workload cutoff (`decide.rs:233`, `workload.rs:250-251, 538-539`); scoped hold (`decide.rs:227-229`); store clock verdict (`store_resolve.rs:145-179`); adapter receipt expiry (`adapter_resolve.rs:32-36`); funded clock (`funded.rs:72-103`) | Evaluate over the grant. If the outcome is the same at `lo` and `hi`, decide; otherwise request a narrower grant (an exact one at worst). Valid-time slices at `t` (Guard::Version default) are ambiguous only if a version boundary of that key lies inside the grant |
| **Decision on own position** | the order check `position > head` (`decide.rs:153-154`, `store_resolve.rs:206`); funding validity against the offer's position (`funding.rs:228-233`) | The first is replaced by L-Gate. The second must be restated as a predicate on committed positions only (open question Q4) |
| **Append-time checks** | witnessed-lower against `admit_before` (`pipeline.rs:606-610`), workload/custody cutoff (`pipeline.rs:1596-1625`), timed transact `Settle`/`Refuse` (`state.rs:43-53`, `pipeline.rs:1154, 1664`) | Move to the orderer. They depend only on the keeper witness and the binding, never on range state |
| **Legacy resolver** | `collect_at` (`tx_id % 64`) decides **which effects are written** (`resolve/src/resolver/retention.rs:39-43`); hour buckets for receipts | Must become position-free (retention triggered by flush policy, not by `tx_id`) or stay N = 1-only. Recommendation: make it position-free now |

**The grant.** The orderer keeps `t_max`, the last system time it assigned. A grant is `[max(now, t_max+1), +W]`. It assigns `t = max(t_max+1, lo_grant, now)` clamped to `≤ hi_grant`. If `t_max ≥ hi_grant` it answers `Rebind`. W is a tuning value, not a safety value. No safety depends on a clock: the clock only picks values inside a monotone counter, exactly as `max(now, prev+1)` does today.

**At N = 1** the resolver asks for the grant at the moment today's `decide` computes `max(now, prev+1)`, and the orderer answers with that exact value. Same value, same decision, same bytes, minus the stamped fields that are now placeholders.

## 6. Data model and routing

| Item | Decision |
|---|---|
| **iid layout** (fix now) | `iid = pre ‖ ent`, 16 bytes as today (`types/src/id.rs:241-276`). `pre = HMAC(K_loc, locality value)[..4]`, independent of the table so that a locality group co-locates across tables. `ent = HMAC(K_iid, schema, table, id)[..12]` when a locality key is declared; otherwise `iid` is today's full 16-byte HMAC and the table spreads uniformly |
| **Declaration** | Optional `LOCALITY (col)` per table, or a named locality group shared by several tables. A table that declares nothing is sharded by entity hash: correct, but its multi-entity transactions cross shards |
| **Route key** | The request names its locality value, or the edge derives it from the first key written. This replaces nothing at N = 1: everything routes to one shard |
| **Receipts** | Receipt iid = `pre(route key) ‖ hash(ns, key)` instead of a pure hash (`fold/src/temporal/time_map.rs:55-68`), so a retry finds its receipt in the shard that decides it |
| **`rtdb$batches`** | Global; written by the orderer at flush (`writer/src/flush_cut.rs:145-185`). Its iid is already position-ordered (`time_map.rs:40-52`). Resolvers read batch times as immutable global state (L-Scope), forwarded by the orderer with each `Bound` |
| **Secondary indexes** | Local by default: an index entry takes its row's `pre`, so maintaining it never crosses shards and an index query fans out over shards. A **global** index is placed by the index value's own prefix, and maintaining it is cross-shard |
| **Unique constraints** | Local and free when the unique columns include the locality key; otherwise a global index, which makes every insert cross-shard. The DDL must say which |
| **Stores** | A store is pinned to one home shard (declared, default the orderer). Its writer fences stay global in `FoldMeta`. `StoreStamp.version = PosRef::Own` |

## 7. Global state

| State | Lives | How it stays correct |
|---|---|---|
| Definitions and schema (DDL) | Global; DDL resolves at the orderer | Batches carry `meta_at`. L-Gate refuses a batch resolved before a meta-changing record; it re-resolves. DDL is a barrier only for batches in flight |
| Custody groups, revocations, holds, pins, history window | Global, in `FoldMeta` | Same as DDL; revocation is meta-changing |
| Erase requests (`EraseRecorded`, `Punctured`) | Global records. The erase **effects** are `Ranged` to the entity's part | The erasure passes run per part (parts are already file partitions) |
| Receipts | Ranged, by route key | §6 |
| Batch history | Global, derived from the bindings | §6 |
| Stores | Home shard; fences global | §6 |
| Layout | Global (`FoldMeta.shard_map`) | L-Layout |
| Roots and catalog | Global, written by the orderer from the resolvers' `Publish` records | §8 |

The record framing classifies scope (fix now). Following `format/src/db_log.rs:49-176`:
- `Tx` gains `shard, epoch, meta_at`.
- `Settle` and `Refuse` stay position-addressed.
- `Publish` gains its `part`.
- Everything else (`RootPublish`, `Removed`, `FlushCut`, `Pin`*, `History*`, `Fork*`, `Restored`, `FormatFloor`, `Commissioned`, `Store*`, `Beacon`, `Layout`) is `Global`.

## 8. Flush, roots, park, wake

- **Flush is per shard.** Resolver s freezes its range at a global position `hi_s`, writes L0 files whose `part` is its shard's part (today every L0 file has the empty part: `fold/src/pages/publish.rs:60-83`), and submits `Publish{table, part, tail, outputs}`. Keyrings stay one per publication (`keys/src/keyrings.rs:352-368`).
- **Watermarks per (table, part)** (fix now). `TopTable.flushed` / `last_write` (`pages/tables.rs:228-244`) move to the table's leaf entries.
  - `image_complete` becomes: every (table, part) has `last_write ≤ flushed ≤ through`.
  - At N = 1 there is one part, `ε`, so it is today's rule.
- **The root is global.** The orderer folds the `Publish` records, writes the changed catalog pages, and appends `RootPublish{through = min over shards of flushed}`. Trim and `Checkpoint.through` use that minimum. Open replays a tail filtered per part, bounded by `U` per shard.
- **Park.** Every shard flushes to `image_complete`, then `Cold{root}` as today. The layout is in the root's `FoldMeta`; a parked database costs nothing extra.
- **Wake.** The orderer wakes with the stored layout. **Policy:** shrink to N = 1 on wake unless the tenant pins N. Shrinking is one `Layout` record.

## 9. Split, merge, failure

- **Split** shard a, moving parts P to a new shard b:
  1. The orderer appends `Layout{epoch+1}` (one append).
  2. Any batch from a under the old epoch that arrives after that record is refused `Stale`, and a re-resolves its remaining work under the new epoch.
  3. b installs P's state from the catalog plus the log tail filtered to P, through the `Layout` position (≤ U bytes). No data is copied.
  4. P pauses for one append plus that tail replay; the rest of a never pauses.
- **Merge** is the same record in reverse.
- **Crash safety:** the record is the only commit point. Before it, nothing changed; after it, any new orderer reads the layout from the fold.
- **Resolver failure.** The orderer detects it (heartbeats, about one detection interval) and appends `Layout` with a new holder (`rank(db ‖ shard)` on the pool ring).
  - Batches already bound are durable.
  - Unbound submissions are lost; their clients see `Unknown` and retry through receipts.
  - Other shards are unaffected, except cross-shard transactions holding locks on the failed shard, which abort.
  - A slow, not dead, resolver is fenced at once by L-Gate.
- **Orderer failure** is today's whole-database failover (seal, `reseal`, the claim rules), at today's speed. Resolvers re-register with the new orderer and re-submit their unbound batches.

## 10. Ceiling, and when striping is needed

Stage 1 removes today's bottleneck: resolve CPU and memory in one process. What remains is one log's bytes, since every byte passes through the orderer's NIC and each keeper.
- At about 1 KiB per transaction, a 10–25 Gb/s path gives about 10^5–10^6 transactions per second.
- Batching amortizes the 152-byte seals.

**Stage 2 (later, only if measured):** Logkeeper stripes. These are per-shard segments under one head, with `Cut` as the vector form of `BatchSeal` and the orderer signing cuts instead of carrying bytes. That reopens the head, seals and the one reader rule, so it waits for evidence.

**Do not confuse** this with `Ending::Split{successors}` in the Logkeeper revision RTDB pins: that splits a lineage into **separate databases** and is unrelated.

## 11. Verification

- **Main theorem (L-Serial).** For every N, the applied state equals the serial fold, in log order, of the bound batches.
  - Proof sketch: a single-shard batch from shard s reads only s's parts plus global state as of `meta_at`. L-Gate guarantees no meta change in between, and per-shard FIFO plus L-Lock guarantee that every earlier batch touching s's keys is already in s's speculative head. Batches on other parts commute.
  - Model: TLA+ with N resolvers, refinement mapping to the single-writer spec.
- **L-Degenerate.** At N = 1:
  - the grant is exact, `deps = ∅`, there is no `Layout` record, and the scope check is trivially true;
  - `Submit` → `Bound` is an in-process call returning today's `(next, max(now, prev+1))`.
  - Prove by refinement (each step of the new pipeline maps to one step of today's), and test with a differential test that replays recorded workloads through today's and the new pipeline before today's is deleted.
- **Placeholder law.** `apply(fill(payload, p, t)) == apply_today(stamped payload)`: a property test over generated transactions.
- **Grant law.** Every time-dependent decision gives the same outcome at `lo` and `hi`, or asks for a narrower grant. The test runs each decision at random points inside the grant.
- **N-shard testkit.** In-process resolvers over `MemoryLog`, with the whole scenario suite run at N ∈ {1, 2, 4}, random layouts, and random splits mid-run. It joins the gate as soon as it exists.
- **Logkeeper:** no new law and no reopened proof in stage 1.

## 12. Fix now, build later

**Fix now (formats and laws, built and run at N = 1):**

| # | Item | Current code |
|---|---|---|
| F1 | iid = `pre ‖ ent`, with an optional locality declaration | `types/src/id.rs:241-276` |
| F2 | L0 files carry the shard part; watermarks per (table, part); `image_complete` per part | `fold/src/pages/publish.rs:60-83`, `pages/tables.rs:170-173, 228-244` |
| F3 | Frame header carries the binding; payload is position- and time-free (`PosRef`/`TimeRef`) | `tx/src/log_entry.rs:71-84`, `candidate.rs`, `decide.rs` |
| F4 | Scope in record framing: `Tx{shard, epoch, meta_at}`, `Publish{part}`, `Layout` | `format/src/db_log.rs:49-176` |
| F5 | Receipt iid prefixed by the route key | `fold/src/temporal/time_map.rs:55-68` |
| F6 | `FoldMeta.shard_map` (absent = N = 1) | `fold/src/meta/fold_meta.rs:475-545` |
| F7 | Resolve takes `(request, ReadSet, meta, grant)`; every class-b time site evaluates over the grant; append-time checks move to the orderer; the legacy resolver's `collect_at` becomes position-free | §5 table |
| F8 | Writer split into `Orderer` + `Resolver` behind a `Submit`/`Bound`/`Prepare` port, in one process | `writer/src/multi/pipeline.rs` |
| F9 | N-shard testkit in the gate | testkit |

**Build later:** resolvers on separate nodes, cross-shard `Prepare` over the network, edge routing by locality, split/merge policy and placement, and Logkeeper stripes (stage 2).

## 13. Open questions (with recommendations)

| # | Question | Recommendation |
|---|---|---|
| Q1 | System time is strictly increasing per transaction at µs resolution (`max(now, prev+1)`), which caps about 10^6 tx/s per database | One system time per **batch**, not per transaction, or a finer time unit. Measure first |
| Q2 | Where the orderer lives at N > 1 | In shard 0's process; split it out only if its NIC saturates |
| Q3 | A stale `meta_at` refuses every in-flight batch after any DDL | Accept it: DDL is rare, and the refusal is an internal re-resolve |
| Q4 | The funding-validity rule compares the transaction's own position | Restate it on committed positions or on a declared bound |
| Q5 | `Submit` carries ciphertext sealed by the resolver; the orderer adds a plaintext header | The AEAD associated data must not include the binding; the binding is authenticated by the batch seal's chain instead |
| Q6 | Whether resolvers need the whole log tail | No: the orderer forwards each resolver its own frames, the global records and the batch times. Readers still tail the log as today |
