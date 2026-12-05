# Engine design compared with SHARD-v1 draft 1

2026-12-05. Compares `reviews/design-engine.md` ("engine") with `SHARD-v1.md` ("draft"), judged against
`REQUIREMENTS.md`. RTDB paths are relative to `rtdb/rust/crates/`. I read no other review.

## 1. Agreement

| Topic | Both designs |
| --- | --- |
| Logkeeper | No law or proof reopened in the first stage. The `Split` ending is not the mechanism |
| One order | One total order per database, assigned by the home or orderer process. At N = 1 it is today's `(next, max(now, prev+1))` |
| Who owns what | Ranges of the iid trie belong to shards (draft: parts; engine: place ranges). The catalog's "leaf pages by iid prefix" is the seam |
| iid | `prefix(4) ‖ entity(12)`, with the prefix independent of the table so that a tenant co-locates across tables. The trie bucketer is not changed |
| Receipts | Receipt iid prefixed by the route or anchor place (`fold/src/temporal/time_map.rs:55-67`) |
| Indexes and uniqueness | Local when keyed by the locality columns; otherwise a global index placed by value, with cross-shard writes |
| Global state | Schema, custody, window, pins and layout are global; a stale resolver is fenced by epoch or slot |
| Single-shard transactions | Never abort for concurrency; cost one extra LAN round trip at N > 1 |
| Park | Shrink to N = 1 on park or wake |
| Verification of N = 1 | Refinement plus a differential replay against today's pipeline; TLA+ with N resolvers |
| µs time | Both see the 10⁶ txn/s ceiling of strict µs system time (draft Q1, engine F8) |

## 2. Differences

### 2.1 Binding: placeholders and grants at append (draft) or exact `(v, t)` before resolve (engine)

The code has two time sites the draft must reproduce.
- **`tx/src/transact/decide.rs`.** Line 165 computes the receipt's `system_time` from `now.max(receiver_time)` against the head. The decision then reads `time = max(now, cut.system_time)`, and nearly every branch depends on it:
  - `window.before` / `not_before` (`:325-332`);
  - the workload deadline (`:228`);
  - `Guard::Version` slices the row at `valid_at.unwrap_or(time)`, which is a **valid-time read at the transaction's own time** (`:405`);
  - `CountAtMost` at `time`;
  - `Candidate` stamps default valid-from and TTL splits at `t`.
- **`tx/src/transact/store_resolve.rs`.** Line 145 takes `sample = now`. Line 148 refuses a sample below the store's `last_reading`. `judge_store_clock` (`:156`) turns `(sample, window, position)` into the Store version. `StoreStamp { micros: sample, version: position }` (`:206-212`). `system_time = automatic_time(last_sql_time, sample)` (`:325`). The receipt position is `position + 1` for timed effects (`:329-333`).

| Criterion | Draft (grant `[lo, hi]`, `PosRef`/`TimeRef` placeholders, bind at append) | Engine (`(v, t)` granted before resolve) |
| --- | --- | --- |
| Correctness of the sites above | Each site is evaluated over the grant. Where the result differs between `lo` and `hi`, it asks for a narrower grant, and ultimately an **exact** one. An exact grant `[t, t]` binds only if `t_max < t` when the batch reaches the orderer. Any bind from another shard in between makes it `Rebind` (scenario D2). The site list is open-ended: valid-time slicing at `t` in `Guard::Version`, interval splitting in `Candidate`, and the Store clock judge all depend on `t` structurally, not just as a stamped value | Unchanged code: `decide` and `store_resolve` run exactly as today with `now := t` and `position := v`. The only adaptation is that the grant request carries each transaction's **time floor** (`receiver_time` in `decide.rs:163-164`, the Store reading floor in `writer/src/multi/pipeline.rs:2050-2061`), and the sequencer applies `assign(observed = max(now, floor))` |
| Own-position decisions | Funding validity compares `original.position() >= position` (`tx/src/transact/funding.rs:228-233`) and stays open (draft Q4). `collect_at` uses `tx_id % 64` (`resolve/src/resolver/retention.rs:39-43`) and must change | Known before resolve, so unchanged. `collect_at` still works because its per-second trigger keeps it bounded when versions are sparse on a shard |
| Code reopened | Every stamping site in `candidate.rs`, `decide.rs`, `store_resolve.rs`, `adapter_resolve.rs` and `db_writer.rs`. Grant-interval semantics need a new law and property tests for every time-reading decision | `tx_id(at)` becomes `tx_id(v)` (`tx/src/resolve.rs:89`), and the Version and Lsn types are separated (engine F1) |
| Latency at N > 1 | Resolver → orderer → keepers → orderer → resolver, plus a grant fetch (cacheable for width W) | One grant round trip per batch before resolve, then the shard appends directly |
| N = 1 | Exact grant, so today | Today |

**Verdict: engine.** It is correct by construction for every time-dependent decision, and it reopens far less code.

The draft binds at append because it has **one log**. There, reserving `(p, t)` before resolve would make a slow shard's reservation block every other shard's appends: head-of-line blocking through the bounded-writer §7.1 reorder buffer. Engine avoids that block by separating Version from Lsn, so each shard's log is ordered on its own. That is why its pre-resolve grant is cheap.

### 2.2 One log and one catalog (draft) or one per shard (engine)

| Criterion | Draft | Engine |
| --- | --- | --- |
| Requirement 4, "well beyond one machine" | Every byte crosses one orderer NIC and one keeper triple. That reaches about 10⁵–10⁶ txn/s at 1 KiB only at line rate, so the target needs stage 2, which reopens Logkeeper (head, seals, reader rule) | Durability scales with N Logkeeper databases, each unchanged. The sequencer only counts |
| Build cost now | Lower: one log, one root | Higher: N heads, a root of roots, merged feeds, multi-shard completeness |
| Roots | `RootPublish.through = min over shards`. The root holds files beyond `through`, so the IDEAL root rule ("a root names the position at which its image is exact") becomes per-(table, part) watermarks. An idle or slow shard holds back trim and checkpoints for everyone (D6) | Each shard root is exact at its own `through`; nothing is held back across shards |
| Keeper and idle cost | One segment and one beacon stream | N segments and N beacon streams while awake; merge-on-park removes them |
| Failure blast radius | One log, so an orderer failover stalls everything (as in engine) | The same for home. A shard's keeper trouble stays in that shard |

**Verdict: engine for the requirement, draft for build cost.**
- The decisive point is the formats. If positions are Lsns everywhere (draft F3 puts the binding into the frame as an Lsn-and-time pair), moving to several logs later means changing every position. With engine F1/F2 (Version as a type, a version delta in the frame), several logs need no format change.

### 2.3 Undeclared tables: spread by entity hash (draft) or kept on home (engine)

Scenario: an application that declares nothing commits `INSERT order; INSERT order_line ×3; UPDATE customer.balance`.
- **Draft at N = 2:** about 7/8 of these transactions become cross-shard: Prepare rounds, locks, wound-wait aborts, and +1–3 RTT. Turning on N = 2 silently degrades an untouched application. That violates the spirit of requirement 6 ("cheap, online and safe").
- **Engine at N = 2:** the transaction stays single-shard on home. Undeclared tables never scale, but they never get worse.

**Verdict: engine as the default, with the draft's spreading as an opt-in** (`PLACE BY ROW`, today's iid). Requirement 4 promises scaling only for partitionable work, which means declared work.

### 2.4 Cross-shard concurrency: locks at Prepare (draft) or deterministic Slot execution at `v − 1` (engine)

| Criterion | Draft | Engine (refined) |
| --- | --- | --- |
| `NeedReads` rounds | Each round is one more `Prepare` that takes more locks. No abort except wound-wait between cross-shard transactions | Each round is an exact MVCC read at `v − 1` on any shard, which always gives the serial value. Participants have not appended past their `Slot` (the timed-write rule, `tx/src/transact/pipeline.rs:18-32`). If the executed writes touch keys outside the footprint, a participant re-decides its staged later work (`take_redecisions`, `writer/src/multi/pipeline.rs:1196`). **No abort**, except when T writes to a shard that has no `Slot` at `v`; then T aborts and retries with that shard added. Reads from non-participants are always safe. My design document overstated the abort case ("footprint changed ⇒ abort"); it is only needed for writes to a non-participant |
| Ranges and predicates (`CountAtMost`, unique checks, `Range` read keys) | Point locks only, so phantoms (D4) | Exact reads at `v − 1` plus hold-and-re-decide cover ranges |
| Locks and deadlock | Wound-wait, so cross-shard transactions abort under contention | No locks and no deadlock: a single version order |
| Bystander cost | A single-shard transaction waits only on a locked key | A participant's later appends wait for the `Settle`, about 1 RTT + 1 keeper round (decisions continue) |
| Failure | Locks live in resolver memory; a dead resolver's locks vanish, and epoch fencing must abort the dependants | The `Slot` is durable. A dead coordinator is fenced by participants (K2) and its log decides |

**Verdict: engine.** It handles `NeedReads` without aborts and without phantoms. The draft's lock design is cheaper only for bystanders.

## 3. Soundness defects as scenarios

### In the draft

| # | Scenario |
| --- | --- |
| D1 **L-Gate (2)** | An erase or custody revocation is a global, meta-changing record. At 10 erases/s, every in-flight batch on every shard whose `meta_at` precedes the erase is refused and re-resolved. A batch whose resolve takes longer than the gap between global records never commits (livelock). Narrowing to "records that touch my footprint" needs footprints, which is the engine's Slot |
| D2 **Exact grants** | A `Guard::Version` reads a TTL row whose `valid_to` lies inside the grant, or a `window.before` falls inside it, so the resolver asks for `[t, t]`. Other shards bind ~10 transactions per 100 µs, so `t_max ≥ t` before it arrives and it gets `Rebind`, repeatedly: starvation of deadline-near and TTL transactions under load. If the orderer instead reserves `t`, then `t` is no longer monotone in append position (A binds `t + 1` at `p`, the reserved batch binds `t` at `p + 1`), which breaks `check_record` (`tx/src/transact/state.rs:358-359`) and `batch_at` bisection |
| D3 **Placeholders** | `Candidate` closes an existing version's valid interval at `t`. If that version is future-dated (`valid_from` inside the grant), whether a split happens depends on `t`, so `TimeRef::Own(+offset)` cannot express the effect. The draft's own escape is an exact grant, which leads back to D2 |
| D4 **L-Lock phantoms** | Coordinator C reads `COUNT(*) WHERE tenant = x AND status = 'open' ≤ 3` on shard f under shared point locks, and gets 3. f's local transaction inserts a 4th open row (a new key, unlocked) after `frontier_f`, and is appended before C's batch. C's batch then commits a 5th row: the count constraint is violated, which is not serializable |
| D5 **Grant monotonicity vs. arrival** | Safe for positions, because they are bound at append. But a cached grant window `W` lets a resolver bind `t` below a time already acknowledged to a client on another shard, unless the bind applies `max(t_max + 1, …)`, which the draft does. No defect, but W cannot be reused once `t_max ≥ hi` |
| D6 **Flushing per part** | `RootPublish.through = min over shards of flushed`. An idle shard that has not flushed for an hour pins the log trim of the whole database at that point: the log tail grows without bound (memory requirement 9 and the keeper retention cost), unless idle shards flush empty publications on every root. Also, a root is no longer exact at its `through` (IDEAL root rule) |
| D7 **Receipts** | The route key is "the first key written", derived at the edge. A retry of a dependent SQL transaction whose first written key changed routes elsewhere, misses the receipt and executes twice. The engine has the same defect (E8) |
| D8 **Q1 time per batch** | Two staged transactions in one append group update the same entity, so both versions carry the same `system_from`. Temporal resolution and `check_record` (strict `>`) are both broken; ties would need `tx_id` tie-breaking in the read path and the file sort order |
| D9 **Q4 funding** | `funding.rs:228-233` needs the own position at decide time; with bind-at-append it is unknown, so funded offers break at N > 1 |
| D10 **Resolver failure** | The lock holder f dies. Its successor installs from the catalog and the log, with no locks. C's batch with `deps = {f: frontier}` must be refused by epoch, otherwise f's successor's later batches touch the keys C read. The draft says "abort", which is correct only if L-Gate checks the dependency's epoch as well as its frontier, and that is not stated |

### In the engine

| # | Scenario |
| --- | --- |
| E1 **Home is a single point for writes** | Home dies, so no versions are issued: every shard's writes stall for one detection interval. Reads continue |
| E2 **Bystander stall** | A shard with 2,000 cross-shard transactions/s keeps its appends blocked behind Slots about half the time. Its local transactions' latency doubles; throughput is kept only by group commit |
| E3 **Footprint miss on writes** | A dependent transaction's execution writes to a shard with no Slot at `v`, so it aborts and retries. Under continuous churn it could repeat (a liveness concern, bounded by the retry policy) |
| E4 **Multi-shard completeness** | A fresh read over shards A and B, where B is idle, needs a completeness ping through the sequencer. If home is in failover, the read waits for it (E1) |
| E5 **Time floors** | If the grant request omits a transaction's floor (`receiver_time`, the Store reading floor), the sequencer can stamp `t` below the Store's `last_reading`, and `store_resolve.rs:148` refuses with `store_time_order`. The grant request must carry the floors. My design omitted this |
| E6 **µs ceiling** | Above 10⁶ txn/s, `t` runs ahead of wall time. `lead` bounds it and refuses explicit times beyond it |
| E7 **Version ≠ Lsn audit** | A missed `Pos` site that mixes physical and logical positions (for example a flush tail compared with a `tx_id`) is a silent bug at N > 1 only. The dense assertion at N = 1 cannot catch it, so it needs the N-shard testkit (take the draft's F9) |
| E8 **Receipts** | As D7 |
| E9 **Shared pre-split files** | An erase on shard B of an entity in a file that A also references needs the new Scope rule. If that rule is wrong, a puncture is delayed past the deadline |
| E10 **N heads** | Ended shard registers persist until disposal, so "a small constant" holds only once disposal runs |

## 4. Recommended merged design

1. **Per-shard Logkeeper databases with a global version line** (engine). This is not a stage-1 single log with stripes later. Logkeeper stays closed forever.
2. **Grant `(v, t)` after arrival and before resolve.** The grant request carries per-transaction time floors (fix E5). There are no placeholders and no grant intervals. `decide.rs`, `store_resolve.rs` and `funding.rs` are unchanged.
3. **Cross-shard execution:** a deterministic Slot at `v`, exact reads at `v − 1`, the coordinator's `Settle` as the commit point, and participants re-deciding staged work. From the draft, adopt the explicit cost accounting and the in-process `Submit`/`Bound`/`Prepare`-style port boundary (draft F8) as the seam where the sequencer and the participants plug in.
4. **Undeclared tables stay at home; `PLACE BY ROW` is an opt-in.** The declaration is named `LOCALITY` (the draft's term) and supports named locality groups.
5. **Receipts:** place a receipt by a declared idempotency namespace, or require the locality value in any idempotent request. Never place it by the "first key written" (fix D7/E8).
6. **Strict µs time per transaction.** Reject the draft's Q1 (time per batch).
7. **From the draft, adopt:**
   - the N-shard testkit in the gate (F9);
   - scope tags in record framing, restated as engine record kinds (`Slot`, `Settle`, `Place`, `Adopted`, `VersionLease`), with prost tags reserved now;
   - L0 files tagged with their part, so a moved range's files need no filter;
   - the fully enumerated time-site inventory (draft §5), as the audit list for E5 and E7.
8. **The draft should adopt these engine fix-now formats:**
   - **F1:** `Version` and `Lsn` as separate types;
   - **F2:** the version delta in the frame header;
   - **F3:** `WireBasis` names the logical database, and a log id is distinct from the database id;
   - **F5:** the database root carries `shards: [(shard, ranges, root)]`, and the top page carries `ranges`;
   - **F7:** the decision-clock domain is the log id;
   - **F9:** each shard has its own catalog id.

   Drop draft F3 (placeholder payloads), F7 (grant-evaluated decisions) and F2's per-(table, part) watermarks in the global root, which are not needed once each shard has its own catalog.
