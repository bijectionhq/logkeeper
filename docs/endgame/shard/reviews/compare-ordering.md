# Comparison: the "ordering" design against the coordinator's draft SHARD-v1

2026-12-05. Written by the "ordering" designer.
- **Mine** is `reviews/design-ordering.md`: shard data segments plus cut records in an order log.
- **The draft** is `SHARD-v1.md`: one log, an orderer that binds every batch, position-free resolvers.
- I read no other file in `reviews/`.

**Notation.**
- `RTT_k`: one keeper quorum round trip.
- `h`: one hop on the pool LAN.
- `B`: the database's write bytes per second.
- `lk:` paths are in the Logkeeper worktree. `rtdb:` paths are under `rtdb/rust/crates/`.

## 1. Where the two designs agree

| Topic | Common ground |
|---|---|
| One order, one authority | One head register, one Logkeeper `Writer`, held by the orderer (draft) or order writer (mine). It decides every position. Neither design runs independent orders or 2PC across logs |
| N = 1 | At N = 1 the orderer and the single shard are one process, call each other in-process, and write no layout or shard record. Both claim today's cost |
| Shard authority | A shard's right to decide is a record in the one log: the draft's `Layout{epoch}`, my `ShardHead`. Stale holders are fenced by checking that record (L-Gate (1), my O3). Neither needs a per-shard S3 register |
| Execution | Execution is split by key range into one serial resolver per shard, which is today's `resolve_rounds` (`rtdb:writer/src/multi/pipeline.rs:1346`) |
| Time | System time and positions are assigned by the orderer at the order position, monotone by `max(now, prev+1)`. Resolved effects must not embed them, so both need placeholders (`rtdb:tx/src/log_entry.rs:71–76`). This is a fix-now item in both |
| Locality | Optional `LOCALITY (col)`, a keyed-hash prefix on keys, receipts placed by route key, local indexes by default and global indexes as cross-shard work |
| Split and merge | One log record is the commit point. No data is copied: files are shared and filtered by range, and the new owner replays a tail of at most `U`. Only the moved range pauses |
| Scale to zero | Parked at `Cold{root}`. Wake shrinks to N = 1 |
| Whole-database failover | Today's seal, at today's speed. Shards resubmit or re-report |
| `Ending::Split` | Both call it unrelated: it splits a lineage into separate databases |

## 2. Where they differ, and which side is better

### 2.1 Where shard bytes go

The draft sends every byte through the orderer into the one log, binding at append. I send them to per-shard data segments and put only cuts in the order log.

| Criterion | Draft | Mine | Better |
|---|---|---|---|
| **R3** (N = 1 costs nothing extra) | Exact; no Logkeeper format change | Exact, plus 9 bytes of framing (`shard` in the header and checkpoint, a kind byte) | **Draft**, slightly |
| **Latency of a single-shard write at N > 1** | 1 RTT_k + 2h. The resolver submits, the orderer appends once and returns the binding | 2 RTT_k + 2h. A data append, then the cut append | **Draft** by one keeper round (about 1–3 ms) |
| **R4: the orderer's network ceiling** | Every byte crosses the orderer's NIC: B in, then 3B out to the keepers, plus B out again when it forwards each resolver its frames (Q6). All of it lands on **one keeper trio**, which fsyncs B each. At 1 KiB per transaction and 25 Gb/s of egress, 4B ≤ 3.1 GB/s gives B ≤ about 0.8 GB/s, so **about 3–7·10^5 tx/s**. That is the low end of the target, on keepers shared with other tenants | The order log carries 204 B per shard *batch*. Data spreads over N keeper trios, so the ceiling grows with N and 10^6 tx/s is reachable | **Mine**, for the top of R4 and for isolation from noisy neighbours on one keeper trio |
| **R7 (failures)** | A dead resolver costs its range one detection interval plus a `Layout` append plus replay. The log is never stalled by a shard. The orderer's single `LogBudget` (`rtdb:writer/src/multi.rs:175`) and the global `RootPublish` minimum couple shards (§3, D6) | Same isolation, and shards keep appending while the order writer fails over. Budgets are per data segment | About even. Mine has no shared retention budget |
| **Logkeeper reopened** | None in stage 1. Stage 2 (striping) "reopens the head, seals and the one reader rule", so the reopening is postponed, not avoided | Shard fields, checkpoint verification, KS-ORPHAN, a third `Writer` producer, `Reads::expand`, two-level proofs. Not K1–K8, T2's rule, the head or seals | **Draft** for stage 1. Mine is the cheaper stage 2 (its reader rule stays unchanged) |
| Shard failover mechanics | No data segment to fence; replay the filtered tail from the one log | Fence the data segment, then append a shard head | **Draft**, simpler |

**Verdict.** At the stated targets the draft's single log wins on R3, on single-shard latency and on the amount of
Logkeeper reopened. It loses at the top of R4 (one NIC, one keeper trio). The right answer is staged:
- **Stage 1** is the draft's single log.
- **Stage 2** is my design: data segments plus cuts.

Stage 2's formats should be reserved now (§4), so that it is not a format break later. The draft's own stage-2 sketch
("per-shard segments under one head, with `Cut` as the vector form of `BatchSeal`") is my design. My design shows it
does **not** need to reopen the one reader rule or the head: cuts include only batches already committed in their
segment (O3).

### 2.2 Cross-shard locks

The draft takes locks at `Prepare`, discovered round by round, with wound-wait. I take locks in intent order,
deterministically.

| Criterion | Draft | Mine | Better |
|---|---|---|---|
| **RTDB's `NeedReads` rounds** (`pipeline.rs:1346`: decide may name more keys after reading) | Handled naturally: each round is another `Prepare` under growing locks (two-phase locking) | Not handled. The intent must declare its whole key set, so a `NeedReads` that names a key outside it forces reconnaissance (read at a snapshot, declare, then re-check at execution) and a **retry** when the set changed | **Draft.** Mine cannot run RTDB's resolve as it is without OLLP-style retries |
| Aborts | Wound-wait aborts between cross-shard transactions. A participant failure aborts | Never on failure; only logic aborts, plus OLLP retries when the key set is discovered | Mine for failure, draft for discovered key sets |
| Latency | 1 append + one `h` round per read round, and locks are held for that long | 3 RTT_k + about 4h | **Draft** |
| Coordinator failure | Unspecified: locks at foreign shards leak (D3) | The intent is durable in the order log; a successor completes it | **Mine** |

**Verdict.** Adopt the draft's prepare-round locks, because they fit `NeedReads`. Repair them with D1–D4 below, and
take from mine the durable record of who holds the locks (D3).

### 2.3 Smaller differences

| Topic | Draft | Mine | Better and why |
|---|---|---|---|
| Undeclared tables (R11) | Spread by entity hash | Pinned to shard 0 | **Mine as the default.** Turning on N > 1 never makes an untouched application's multi-entity transactions cross-shard. The draft adds wound-wait aborts and Prepare latency to every such transaction. Offer spreading as opt-in `LOCALITY (_id)` |
| Key layout | `iid = pre(4) ‖ ent(12)`, `pre` independent of the table (locality groups), still 16 bytes | `(lid, iid)`, longer keys | **Draft.** Same width as today, and groups span tables |
| Meta changes | `meta_at`: any meta-changing record refuses every in-flight batch of every shard | Barrier transactions that lock only what they change | **Mine** (D2) |
| Global batch history and flush | Orderer-written; `RootPublish.through = min` over shards | Per-shard checkpoints plus a composite root | Draft is simpler, but needs D6 |
| L0 `part` and watermarks per (table, part) | Concrete and cited | Hand-waved | **Draft** |
| Placeholder inventory | Complete (§5 table) | I covered only time and missed the stamped own positions (TxId, `WRITTEN_BASIS_COLUMN`, `StoreStamp`) | **Draft.** My design needs the same `PosRef` work for delegated batches |

## 3. Soundness defects, each as a scenario

### In the draft

| # | Law | Scenario | Fix |
|---|---|---|---|
| D1 | L-Lock | Coordinator shard c resolves cross-shard T. It reads its own key `x` and waits for a `Prepare` round to f. Meanwhile c's pipeline resolves single-shard U, which writes `x`, and U is submitted first (per-shard FIFO). T is appended after U, but T read the old `x`, so it is **not serializable**. L-Lock locks only *foreign* keys | Lock T's keys on the coordinator's own shard too, or stall c's pipeline during the rounds |
| D2 | L-Lock phantoms | T reads the range `orders WHERE user=7` on f (a `Range` or `Count` read key). Before T is bound, f's single-shard V inserts into that range, which is not a locked key. T's `ASSERT NOT EXISTS` was validated on a state that no longer holds at its position | Use range (predicate) locks for the `Range`, `Count` and `Receipt` read keys |
| D3 | L-Lock, coordinator failure | The coordinator dies after `Prepare`. f holds exclusive locks "until that shard has applied its outcome", which never comes. Single-shard transactions on those keys wait forever: they wait and are never wounded | Release locks when the coordinator's `(shard, epoch)` changes (a `Layout` record), and make the lock set durable or recoverable |
| D4 | L-Gate (4) with `Prepare` from the speculative head | f answers T with values from its staged, unbound batch X, `frontier = X`. X is refused (`Rebind` or `Stale`) and re-resolved as X′ with different writes under the same staged slot or id. T's `deps = {f: X}` is then satisfied by X′, and T was resolved on values that never existed | Make dependency ids content-bound (a digest of the payload), or answer `Prepare` only from bound state |
| D5 | L-Gate (2) `meta_at` | Store writer fences, holds, pins and custody changes are `FoldMeta` and therefore "meta-changing". A store doing a fence claim every few ms, or a funded hold, refuses **every in-flight batch of every shard** (CAPACITY 64 × N). Each refusal also cascades through FIFO and through `deps` into other shards. Under a steady stream of such records, throughput collapses into re-resolve storms. R4's "never aborts because of concurrency" holds only in the letter | Carry the set of meta items read (definitions of tables X, store S, group G) instead of `meta_at`, and refuse only on an intersection. Or use barrier locks, as mine does |
| D6 | Flush per part with `RootPublish.through = min` | Shard 3 holds 2 KiB unflushed and sees little traffic, so it never reaches its flush threshold. Shards 0–2 write 50 GB. The global `min(flushed)` stays at shard 3's old point, so trim is blocked, the keepers retain 50 GB, `LogBudget` returns `log-flush-pressure` Busy to **every** shard, and a wake replays 50 GB. The `U`-bounded tail no longer holds | Force a flush of any shard whose flushed point lags the global tail by more than `U_global`. Let empty `Publish` advance an idle part |
| D7 | Grants | With N × 64 batches in flight and one strict µs step per transaction, `t_max` advances by the number of transactions appended between a grant and its use. If that exceeds W, the batch gets `Rebind`, and lagging resolvers starve. Raising W widens grants, so more decisions become ambiguous (TTL splits, version slices) and need an exact grant, which costs one orderer round each. On a hot key every transaction serializes on `h` (about 5·10^3 tx/s per shard). The "same outcome at `lo` and `hi`" rule is sound only for convex predicates; the random-point test is not a proof | Use one system time per batch (Q1). Prove convexity per decision class, or evaluate symbolically |
| D8 | Placeholders and sealing | The resolver "seals the payload", but RTDB's frame seal binds `lsn` and `time` (`rtdb:log/src/db_log.rs:519`, `protection.seal(lsn, time, kind, ..)`), and the plain commitment that Logkeeper signs (HEADS-v1 `plain_root`) is derived from that frame. A resolver cannot produce either before binding | Have the orderer compute the frame header, commitment and Logkeeper `K_S` seal for every byte (more CPU per byte on the one process), or change the AAD as Q5 says. Either way, "the resolver seals" is wrong as written |
| D9 | "Logkeeper does not change" | It is true in stage 1. But at 10^6 tx/s with per-transaction records, one segment hits `MAX_SEGMENT_RECORDS = 2^30` in about 18 min, so it rolls often, and one keeper trio carries the whole database | State it as a limit; reserve the stage-2 formats now |

### In mine

| # | Scenario | Fix |
|---|---|---|
| M1 | A cross-shard T calls `NeedReads` for a key outside its intent's declared set. A deterministic participant cannot lock it in ticket order, so T must abort and re-intend. With RTDB's round-by-round resolve this is frequent: my "never aborts" holds only with declared sets | Adopt the draft's prepare-round locks (§2.2) |
| M2 | Missing position placeholders: a delegated batch stamps `TxId = position` or `WRITTEN_BASIS_COLUMN` with a shard-local position, which is wrong in the global order | The draft's `PosRef::Own` inventory |
| M3 | Every delegated write costs 2 RTT_k. A tenant at N = 2 sees its p50 latency double on shard 1 but not on shard 0: a non-uniform latency that R4 calls "about today" | Stage it: the single log first (draft), cuts only when the NIC binds |
| M4 | Successor re-execution of T ("the locked keys have not moved") assumes the locks covered every key T read. Under M1 they may not, so the successor reads other values and its part disagrees with the other participant's | Same as M1 |
| M5 | Shard 0 is both the order writer and a data shard. A hot shard-0 tenant's load delays cuts for everyone | Keep shard 0 to global tables at large N (a placement policy) |
| M6 | Strict per-transaction µs system time caps a database at about 10^6 tx/s (the draft's Q1), and it applies to mine too | One time per batch |

## 4. Recommended merged design

1. **Stage 1 = the draft:** one log, an orderer that binds at append, position-free resolvers, `Layout{epoch}` as shard
   authority, and Logkeeper unchanged. It is best on R3, single-shard latency and proof reopening, and it reaches the
   low end of R4.
2. **Cross-shard:** the draft's prepare-round locks, which handle `NeedReads`, with these repairs:
   - lock the coordinator's own keys (D1);
   - range locks (D2);
   - release locks on a `Layout` epoch change, with the lock set recoverable (D3);
   - content-bound `deps`, or `Prepare` answered from bound state (D4).
3. **Replace `meta_at`** with a read set of meta items, refusing only on an intersection (D5).
4. **Bound the retained log:** force a flush of lagging parts and let empty `Publish` advance idle parts (D6).
5. **One system time per batch,** and convexity proved per decision class for grants (D7, Q1, M6).
6. **The orderer builds the frame header, commitment and seal after binding,** and resolvers ship plaintext over mTLS
   (D8).
7. **Default for undeclared tables:** shard 0 (mine), with `LOCALITY (_id)` as opt-in spreading.

**What the draft should adopt from mine:**
- **Stage 2 is specified now as my design:** data segments per shard, `Cut` entries = `(shard, segment, BatchSeal)`,
  included only once committed (O3), and shard heads as `law::transition` records in the order log. This shows stage 2
  keeps the head, the seal and the one reader rule unchanged, contrary to the draft's §10.
- **Reserve its formats now,** so stage 2 is not a format break once production data exists:
  - `SegmentHeader.shard` and `Checkpoint.shard`, with coverage checks per shard;
  - the shard in the `K_S` AAD;
  - a 1-byte kind in the log payload.
- **The O8 base-case lemma** (no order records ⇒ `expand` is the identity) as the N = 1 refinement proof for stage 2.
- **The durable intent** as the coordinator-failure answer (D3), in a lighter form: the orderer appends the lock owner's
  `(shard, epoch)`, and nothing else, when the transaction first prepares.
