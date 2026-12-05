# Sharding one database: the minimal design

Designer lens: **minimality**. 2026-12-05. Input: `docs/endgame/shard/REQUIREMENTS.md` only (blind).

**Core idea.** A shard is an ordinary Logkeeper log plus a key range. Logkeeper does not change at all. The
database's one history is the transactions ordered by **system time**, which RTDB already assigns, strictly
increasing, in one place (`rtdb/rust/crates/tx/src/system_time.rs:26`). Shards are then ordered by system time,
with the shard as tie-break. Three existing RTDB mechanisms are generalised, and none is invented:

| Generalised mechanism | Existing mechanism |
|---|---|
| ownership moves between shards | a filtered **fork edge** (`Fork`/`Forked{filter}`, `rtdb/rust/crates/format/src/db_log.rs:87,98`; `ForkFilter::Range`, `types/src/lineage.rs:11`) |
| cross-shard atomicity | the **pending / settle / refuse** frames of timed transactions (`db_log.rs:67,70`; `FrameKind::Pending`, `types/src/frame_header.rs:39`) |
| strict serializability | the **witness beacon** that keeps a shard's committed time moving (`writer/src/multi/pipeline.rs:2436`) |

At N = 1 every new rule is vacuous or the identity.

---

## 1. The design in one page

### Concepts

| # | Concept | What it is | New or reused |
|---|---|---|---|
| C1 | **Shard** | One Logkeeper log (its own `DbRef`, head register, segments, `Writer`) plus the key range it owns. The **root shard**'s log id is the database id and its range always contains the lowest key. | Composite of existing parts |
| C2 | **Shard key** | `iid` of a row. For a table that declares `PARTITION BY`, the iid's first 4 bytes are `H_lineage(partition value)`. A table that declares nothing keeps today's iid and is always owned by the root shard. | Changed format (iid layout) |
| C3 | **Ownership edge** | `Handoff{range, to}`, committed in the giver's log, then `Adopt{from, through, seal}` in the taker's log. This is a fork edge with a filter that also transfers write ownership inside one database. | Generalises `Fork`/`Forked` |
| C4 | **Frontier** | `F_k` is the system time of shard *k*'s last committed record. Shard *k* is **final through τ** when `F_k ≥ τ` and no `Prepare` with time `≤ τ` is unsettled. | New name for a value the writer already knows |
| C5 | **Cross-shard commit** | Each participant appends `Prepare` (a Pending frame naming all participants) or `Refuse`. The transaction commits iff every participant prepared. It commits at time `max p_k`, and then each participant appends `Settle(t)`. | Generalises Pending/Settle/Refuse |
| (inert) | **Map hint** | The ranges and shard ids, in an immutable `map/<pool>/<db>/<epoch>` object that the root head's annex points to. It is a routing cache only; a wrong guess is answered `Moved{to}`. | Like keeper hints (SPEC §2.3) |

### Laws

| Law | Statement | At N = 1 |
|---|---|---|
| **SH1 Owner** | At every time, each key has exactly one owner shard. Ownership of a range moves only by a `Handoff{range, to}` committed in the giver's log. The giver never again writes the range after that position. The taker writes the range only after its own `Adopt` naming that Handoff. The taker's history of the range is the giver's history through the Handoff, then its own. | No Handoff ever exists. Root owns everything. |
| **SH2 Time** | The history is ordered by `(system time, shard)`. A shard writer assigns strictly increasing times. Each time is above every time the shard has folded (its own records, `Adopt`, `Settle`) and above the database maximum it registered at installation. | `max(prev+1, clock)`: exactly `automatic_time`. |
| **SH3 Frontier** | A write at time *t* is acknowledged only when every shard of the database has `F_k ≥ t`. A read answers at τ only from shards that are final through τ. | `F_root ≥ t` is reached by the commit itself, and "final through target" is SPEC §5's `commit ≥ target`. |
| **SH4 Atomic** | Each participant commits at most one of `Prepare(X)` and `Refuse(X)`. X commits iff every participant named in its Prepares committed `Prepare(X)`, at `t_X = max p_k`. From Prepare to Settle or Refuse a participant holds intents on X's keys. A conflicting intent at prepare time is refused, never waited on. A single-shard transaction waits on an intent and never aborts. | No transaction has two participants. |

Amended laws (IDEAL §1):

| Law | Amendment |
|---|---|
| L4 Fold | A cross-shard effect applies at its settle time `t_X`, which may be below later local times in log order. Keys are disjoint by intents, so per-key version order stays monotone. A flush leaves unsettled Prepares in the live index. |
| L5 Read | A read at τ is routed to the owner of each key at τ (SH1), and is gated by SH3. |
| L9 Scale | "One database" now means its set of shard logs. Erase, GC and lineage scope is the database, not the log. |

**Logkeeper's laws (T1, T2, K1–K8, S1–S3, TM1–7, A1–A3, H1–H10) are all unchanged.**

### Diagram

```text
             client ──► edge/router ──(map hint, cached; wrong ⇒ Moved{to})──┐
                                                                             ▼
  ┌──────────── one database (one lineage, one erase ledger, one history ordered by (t, shard)) ──────────┐
  │  root shard (log id = db id)        shard s                      shard s'                             │
  │  head/<pool>/<hh>/<db>  annex→map   head/<pool>/<hh>/<s>         head/<pool>/<hh>/<s'>                │
  │  Writer ─append→ 3 keepers          Writer ─append→ 3 keepers    Writer ─append→ 3 keepers           │
  │  fold(root-range)                   fold([a,h))  ──Handoff[h,b)→s'──►  Adopt(s@E_h) fold([h,b))      │
  │      ▲  frontier aggregator (soft): F_k reports in, min F out ─────────────┘                           │
  │      └── ack(t) ⇐ min_k F_k ≥ t     cross-shard X: Prepare_k ∥ … → t_X=max p_k → Settle_k             │
  └───────────────────────────────────────────────────────────────────────────────────────────────────────┘
        object storage: roots/files shared via fork edges (never copied) · key home: one lineage key
```

### Counts against today

| | Today (IDEAL + SPEC) | This design | Δ |
|---|---|---|---|
| Primitives (Log, Register, Object, Fold, Key, Identity) | 6 | 6 | 0 |
| Database-level laws (L1–L9) | 9 | 9 + 4 (SH1–SH4), of which 3 amended | +4 |
| Logkeeper laws and formats | all | all, unchanged | **0** |
| Registers per database | 1 head | N heads. At N = 1, 1 head and an empty annex. | 0 at N = 1 |
| New record kinds | – | `Handoff`, `Adopt` (= `Fork`/`Forked` + owner flag), Prepare participants on the Pending frame, `t` on `Settle` | 2 extended, 2 fields |
| New services | – | none. The frontier aggregator is soft state inside the root writer. | 0 |

---

## 2. Every mechanism for general N, and what it reduces to at N = 1

| Mechanism (general N) | At N = 1 | Equal to today? |
|---|---|---|
| The history is ordered by `(t, shard)` | Ordered by `t`. Per log, `t` is strictly increasing in log order (`system_time.rs:20-31`). | Yes: the same order as Lsn |
| History point is `t`, the feed cursor is `(t, shard)` | The point is `t`, the cursor `(t, root)`. There is a 1:1 map to Lsn over batches. Fold `Basis` is already time-cut (`fold/src/temporal/basis.rs:8`). | Yes. The token changes from `WireBasis{db, position}` (`types/src/kernel.rs:97`) to a time plus a 16-byte shard id: framing only. |
| SH2 `assign = max(prev+1, clock, observed)` | `observed` holds only the shard's own records, so the rule is `automatic_time`. | Yes |
| SH3 ack once `min F_k ≥ t` | `F_root ≥ t` as soon as the batch at *t* commits, which is today's ack (`pipeline.rs:584-694`, ack on `Appended`). | Yes: no wait, no message |
| SH3 read once final through τ | `commit ≥ target` on one segment (`src/log/reads.rs:74`, SPEC §5). | Yes |
| Frontier aggregator | Root aggregates only itself: an in-memory value, no message. | Yes |
| SH1 ownership and map | Root owns everything. No Handoff, no map object, the annex stays empty. | Yes: no object written |
| SH4 cross-shard commit | Never triggered. Timed Pending/Settle keep today's meaning. | Yes |
| Read routing by owner at τ | Always the root. | Yes |
| Erase and GC scope "database = shard logs" | One log. | Yes |
| Shard key (iid) | Undeclared tables keep today's iid. A table with `PARTITION BY` has 4 prefix bytes inside the same 16 (`types/src/id.rs:7`). | Yes for undeclared tables. Bytes are the same size. |
| Park | Merge to one shard, then today's park. With one shard there is nothing to merge. | Yes |
| Memory | The `U` budget per shard writer (`bounded-writer-design.md`, "What bounds writer memory"). | Yes |

**Requirement 3 holds literally.** At N = 1 there is no extra hop, no extra keeper round, no extra object and no
extra memory. The only format deltas are the reserved record tags and fields, and the basis token.

---

## 3. Answers to the requirements, with cost

| # | Answer | Cost |
|---|---|---|
| 1 | **One history** ordered by `(t, shard)`. **Fresh reads:** SH3 on the shards read. **Past reads at τ:** route each key to its owner at τ (handoffs are logged and time-ordered, so the owner at τ is derivable). Data files are shared through fork edges, so any pool node reads them as today. **Feeds:** N-way merge by `(t, shard)` of the per-shard `rtdb$batches` plus the log tails, emitted only through the frontier. **Forks:** the child is born N = 1 and copies nothing. Its Logkeeper basis is the root shard's checkpoint (today's `RootBasis::Fork`), plus one `Adopt` seed per other shard's root at τ, with cap τ. **Restore in place:** an all-shard transaction (SH4) appends today's `Restored{cap}` (`db_log.rs:126`) on every shard at one `t`. **Erasure:** the ledger, lineage key and keyrings are already per lineage, and their scope widens to the database's shard logs. **Scale to zero, isolation and serving** are unchanged (all shards live in the db's pool; there is no control plane). **No safety clock:** clocks only move the frontier forward, so they affect liveness only. | Multi-shard reads take 1 parallel keeper round plus up to one frontier tick. A feed holds N cursors. |
| 2 | **Strict serializability.** SH3 acks *t* only when every shard has committed past *t*. With SH2, any transaction that starts later gets `t' > F_k ≥ t` on whichever shard runs it. A successor writer registers and gets the database maximum before it assigns any time. | At N > 1 an ack waits for the slowest shard's next commit. With hybrid-logical-clock stepping that is about one gossip hop plus one batch interval (≈1–3 ms). Idle shards beacon reactively. |
| 3 | See §2. | None |
| 4 | **Single-shard transactions** resolve exactly as today on their shard: admit, time, `resolve_rounds`, append (`pipeline.rs:1346-1386`). They never abort, and wait only on a cross-shard intent. Throughput is N × today's per-database rate. The target 10^5–10^6/s means N ≈ 10–100. | Ack latency at N > 1 is as for req 2. Frontier reports cost 2N small messages per tick at the root writer. |
| 5 | **Cross-shard transactions** use optimistic reads (remote reads from participant writers, returning value and version time). Prepare validates those versions and takes intents (SH4). There is no coordinator record: the decision is the conjunction of the participants' logs, so any participant can resolve a pending X by asking the others. **Aborts:** read-version conflict, an intent conflict at prepare, or a participant that refuses or is overloaded. They abort because the alternative, waiting, risks deadlock, and because single-shard work must never abort. | +1 writer RPC round (remote reads), +1 keeper round (parallel prepares), +1 hop (decision). Settles take +1 keeper round before readers see X. Local transactions on X's keys stall for about 2 rounds. |
| 6 | **Split** is one Handoff record. **Merge** is one Handoff record plus the giver's `End(Split{successors:[taker]})`, which HEADS-v1 already provides (`contract/src/head.rs:77-96`). No data is copied: the taker reads the giver's roots and log slice through the fork edge, as fork children do today. The Handoff is the decision, so a crash at any step resolves from the logs (§4). | The pause for the moved range is 2 keeper rounds (Handoff, then Adopt) plus the prewarm catch-up, well under one storage round trip. The map hint is updated after the pause. |
| 7 | **One shard fails.** Its in-flight appends are `Unknown` and resolved by reseal, as today (SPEC A3). Cross-shard X with it as participant block until its successor (≤ `q`), which finds or refuses its Prepare. **The rest of the database keeps committing and serving single-shard fresh reads, but its acks wait ≤ `q` + seal (SH3), and multi-shard reads that touch the failed shard wait too.** Whole-database failover is N parallel today-failovers. | **This is a real cost, forced by req 2 plus no clocks plus an unchanged Logkeeper.** The only escape is a keeper-enforced time floor (§6). |
| 8 | **Park merges to one shard, then runs today's park.** A parked database is exactly today's: one Cold head, an empty annex, no map. Wake is today's wake, and it splits again under load. | Park also does N−1 merges. Each is 2 keeper rounds after the flush that park already does. |
| 9 | Each shard writer has today's `U` bounds. Intents are capped by `max_intents` per shard, beyond which new cross-shard work is refused `Overloaded`. Aggregator state is O(N). Prewarm and remote reads reserve from `U`. | None new. A node hosting k shard writers has k budgets, as with k databases today. |
| 10 | Two rules: **keyed global state is a row** (it lives on its key's shard and costs a cross-shard transaction when needed), and **definitions are replicated** (an all-shard transaction writes them on every shard at one `t`). See the table below. | DDL and custody revocation cost an all-shard 2PC (rare). A global unique index makes inserts cross-shard. |
| 11 | **Keys:** shard key = iid. With `PARTITION BY p` (immutable, declared at `CREATE TABLE`), the iid is `H(p)[0..4] ‖ H(table,id)[0..12]`, so tables with equal *p* co-locate. Shards own iid-prefix ranges, which are trie subtrees of the existing iid trie files, so splits filter whole subtrees. **Undeclared tables** keep today's iid and live on the root forever: correct, never cross-shard among themselves, never scaled. | A single partition value is bounded by one shard. Queries that don't fix *p* scatter to N shards. |
| 12 | **System time** is assigned by the owning shard's writer at resolution (SH2). A cross-shard transaction takes `t_X = max p_k`, carried in `Settle`. Positions are per-shard Lsns assigned by each writer; the global point is `t`. **Time-dependent decisions** are pure functions of logged times. "Valid from now" uses `t` or `t_X`. Expiry and timers are per shard, from folded times. A before-T decision uses the keeper-witnessed `[lo, hi]` (IDEAL §3): today's rule for one shard. Across shards, after-T needs `max lo_k ≥ T` and before-T needs `max hi_k ≤ T`, so it is deterministic on replay. | None at N = 1. |
| 13 | New laws: SH1–SH4. Changed: `automatic_time` gains an `observed` input, plus amended L4/L5/L9. Logkeeper: nothing. N = 1 equivalence: a refinement proof plus a differential test (§5). | One TLA+ model (shards, aggregator, failover, split and merge, 2PC) and 4 pure Verus functions. |

### Requirement 10: where global state lives

| State | Lives | Correct for every N because |
|---|---|---|
| Schema and definitions | Replicated in every shard's fold, versioned by `t` (IDEAL §3) | DDL is an all-shard SH4 transaction, so every shard switches at the same `t_X`. |
| Custody groups | Definitions replicated; group keys in the key home under the shared lineage | Revocation is an all-shard transaction. The root writer tombstones the key after commit, as the origin writer does today (`ideal-cutover.md` Step 1b). |
| Erase requests | One erase ledger per database (create-only entries, `fold/src/ledger/erase_ledger.rs`, `writer/src/multi/erase_ledger.rs`). The erase runs on the entity's owner. | Readers of every shard read the database's ledger chain. The erase job walks all shard logs' roots and descendants. Keys are per lineage. |
| Idempotency receipts | A row keyed by `(home partition, retry key)` on the home shard (the shard of the request's first declared key; root if undeclared) | A retry routes to the same home. Splits carry receipts with their range. |
| Write-batch history (`rtdb$batches`) | Shard-local system table. The giver keeps it on split; the taker adopts it unfiltered on merge. | The feed merges by `(t, shard)`. A cross-shard X appears once, keyed `(t_X, home)`. |
| Stores and their writer fences | A row keyed by the store id (root if undeclared). Stores consume the merged feed. | Fence updates are ordinary transactions on one shard. |
| Unique constraints | Local if the unique columns include *p* or the table is undeclared. Otherwise an internal index table partitioned by `H(value)`. | An insert is cross-shard when the two shards differ (SH4). |
| Secondary indexes | Local to the base row's shard | Lookups without *p* scatter-gather at a single τ (SH3). |

---

## 4. Lives

**Single-shard write (shard s, N > 1).**
1. The router picks s from the cached map hint. If the guess is wrong, s answers `Moved{to}` from its fold.
2. s's writer admits the write (`U`), assigns *t* (SH2), resolves against its own state, and appends (1 keeper round). These steps are unchanged.
3. On commit, `F_s` advances. The report is piggybacked to the root writer.
4. The ack goes out once `min F ≥ t`, usually already true or true within one tick.
5. Cost against today: +≈1 hop of latency, 0 keeper rounds, 0 objects.

**Cross-shard write X (home h, participant j).**
1. h resolves X. `NeedReads` for keys on j becomes an RPC to j's writer, which returns each value with its version time.
2. On `Decided`, h sends each participant its writes, read versions and the participant list.
3. Each participant k validates its versions and intents, assigns `p_k`, and appends a Pending frame (`Prepare`), or else `Refuse`. These appends run in parallel, in 1 keeper round.
4. When all are prepared, `t_X = max p_k`. h sends `Settle(t_X)`. Each participant appends it, steps its time past `t_X`, applies X at `t_X`, and releases its intents.
5. h acks the client once all Prepares are committed and `min F ≥ t_X`.
6. If h dies, any participant asks the others: each answers "prepared" or appends `Refuse`.

**Fresh read.**
- **One shard s:** today's rule on s's segment (query, apply to commit, serve at `t(commit)`).
- **Several shards:** query each in parallel and take τ = the maximum of their commit times. Wait until each is final through τ, then serve every key at τ.

**Split of s's range `[a,b)` at h.**
1. s's writer starts s' as a normal Logkeeper database, with `create` (Empty basis) then `seal(Next::Hot)`. s' registers with the aggregator and records "giver s" in its annex.
2. s' prewarms by tailing s's log (same lineage, same pool, so it can read s's `K_S`).
3. s stops admitting `[h,b)` and appends `Handoff{[h,b) → s'}` at `E_h`. **This is the decision.**
4. s' appends `Adopt{from s, through E_h, s's genesis header + committed seal}` (SPEC §3.3 `committed_seal`) and starts serving `[h,b)`.
5. s pins its roots and log slice for s' until s' has its own root, as `Fork`/`ForkReleased` do today.
6. The root's annex and map hint are updated by CAS.

Crashes:
- **Before step 3:** s' ends itself once s's recovered end shows no Handoff. That is a definite fact from the fence, so no listing is needed.
- **Between steps 3 and 4:** s's successor replays the Handoff and refuses the range. s' (or its successor) appends the Adopt.
- **After step 4:** only the hint is stale.

**Merge of s' into s.**
1. s prewarms by tailing s'.
2. s' stops admitting and appends `Handoff{[h,b) → s}` at `E'`.
3. s appends `Adopt{from s', through E'}`.
4. s' seals `End(Split{successors:[(s, digest([h,b)))]})`.
5. s' segments are dropped once s's root covers them (SPEC §1, guarded drop).

**Park and wake.**
- **Park:** all shards flush (as park does today), merge into the root (rounds of 2 keeper rounds), then the root runs today's park, exactly.
- **Wake:** today's wake. The planner re-splits when load exceeds a shard.

**Failover of shard k.**
1. Silence `q` (K2), then fence and recover E. The new writer is installed by CAS (today's seal).
2. The new writer registers with the aggregator, takes the database maximum M, and steps its time above M.
3. It resolves its pending Prepares by asking the participants.
4. Meanwhile the other shards commit, their single-shard fresh reads proceed, and their acks wait (SH3).
- **Root failover** also restarts the aggregator. The new root rebuilds it from the shards' reports, using the shard list in its fold and the Handoff and Adopt records. Until then all acks wait, which is the same stall as above.

---

## 5. Fix now, build later; reuse, change, delete

### Must be fixed now (formats, laws, interfaces)

| Item | Why it can't wait |
|---|---|
| **iid layout for `PARTITION BY` tables** (`H(p)[0..4] ‖ H(table,id)[0..12]`, keyed by the lineage secret, `keys/src/storage/crypt/lineage_secrets.rs`) and the DDL clause | Changing iids later means rewriting all data. Undeclared tables keep today's iid. |
| **History point = system time; basis and cursor token = `(t, shard id)`** | A client-visible format |
| **SH2 time rule with an `observed` input** in `tx/src/system_time.rs` (Verus spec, lines 20-80) | Replay determinism. At N = 1 `observed` is empty. |
| **Ack gate as a port** (`Frontier::reached(t)`), whose N = 1 implementation is "committed" | The interface the ack path calls |
| **Record tags:** `Handoff`, `Adopt` (the `Fork`/`Forked` owner flag), a participants list on the Pending `Tx`, a time on `Settle` | Log format (L8) |
| **Fold rule:** effects apply at settle time; a flush excludes unsettled Prepares | Fold and flush invariants |
| **Erase, GC and lineage scope = the database's shard-log set** | The erasure and GC interfaces |
| **Root head annex layout:** `map_epoch u64 ‖ map_digest 32` (empty = one shard) | Register format. 40 bytes fit `MAX_HEAD_ANNEX = 256` (`contract/src/head.rs:22`). |

**Built later, when a tenant needs N > 1:** the frontier aggregator, remote reads and the cross-shard coordinator,
intents, split and merge planning (load sketches by iid prefix), the map object, global unique index tables,
scatter-gather query planning, and merge-before-park.

### Logkeeper

| | What |
|---|---|
| **Reused unchanged** | Everything: head register and `law::transition` (`law/src/head.rs:371`), the Writer capability, seals and the hash chain, the reader rule (`src/log/reads.rs:27,74`), Checkpoint, `committed_seal`, the `Split` ending (merge end), the annex (map pointer), `K_S` erasure, keeper laws |
| **Changed** | Nothing |
| **Deleted** | Nothing |

### RTDB

| | What |
|---|---|
| **Reused** | `Fork`/`Forked{filter}` and pins become ownership edges. Pending/Settle/Refuse frames become cross-shard commit. The witness beacon keeps the frontier live. `automatic_time` is kept. `Restored` serves in-place restore. The erase ledger, lineage keys and keyrings are kept. The bounded writer and `U` are kept. |
| **Changed** | iid derivation; `WireBasis`; the resolver gains remote reads and prepare; the fold applies at settle time; reads route to the owner at τ; feeds do an N-way merge; the erase job and GC have database scope |
| **Deleted** | IDEAL §14.5's limit ("write rate per database is one node's throughput … outside this design") |

### N = 1 equivalence proof (requirement 13)

1. **Refinement.** Map every action of `Sharded(N=1)` to exactly one action of today's system, with identity on state. The lemmas:
   - with no Handoff, root owns everything;
   - `observed ⊆ own records`, so `assign = automatic_time`;
   - with one shard, `F = commit`, so the ack gate and SH3 read gate are SPEC §5;
   - no transaction has two participants, so SH4 is vacuous.

   The proof is mechanised in the existing Verus specs (`system_time.rs`) and in TLA+.
2. **Differential test.** The same request trace runs through the sharded build at N = 1 and through today's build. Logs, objects and registers must be byte-identical modulo version tags.

---

## 6. Relaxations, open questions, weak points

### Which relaxation removes the most

| Relax | What is deleted |
|---|---|
| **Req 2, from strict serializability to serializable with session causality** | All of SH3's ack clause, the aggregator, the ack stall on shard failure, and registration at installation. The single largest cut, and req 7 isolation becomes exact. |
| **Req 5, cross-shard *writes*** (keep cross-shard reads at τ) | SH4, intents, remote reads, settle-time application in the fold, and global unique index tables. DDL would then need another atomic all-shard act, which is the one thing SH4 still buys. |
| **Req 7 read strictly** ("other shards unaffected") | The opposite direction: it *adds* a Logkeeper change. Keepers would need a plain time in `BatchSeal` and a monotone time floor in K1, so that a dead shard's keepers, not its writer, guarantee `t' > t`. That reopens K1 and the 184-byte seal. I recommend not doing it. |
| **Req 8 at N > 1** (allow N Cold heads when parked) | Merge-before-park. It requires frontier semantics for Cold shards, which is a new hazard, so merging is the simpler choice. |
| **Req 11 default** (undeclared tables split by plain iid) | Nothing. It would only add cross-shard traffic. |

### Open questions

1. Placement of the aggregator: in the root writer (as chosen), or a tree when N is about 100 or more.
2. Whether cross-shard transactions may carry before-T conditions (the rule in req 12 allows it; forbidding it is simpler).
3. Split policy: who decides, and on what load signal. It must not depend on a control plane.
4. The exact feed identity of a cross-shard batch (`(t_X, home)`) and how it dedups across participants.
5. Whether a keeper time floor (§6 row 3) is ever wanted. If it is, the `BatchSeal` time field should be reserved now.

### Weakest points of this design

1. **The failure of one shard stalls acknowledgements database-wide for ≤ `q`.** Requirements 2, 7 and "no clock" force either this or a Logkeeper change.
2. **Ack latency at N > 1 depends on clock sync and the aggregator hop.** This affects liveness only, but tail latency follows the slowest shard.
3. **Applying cross-shard effects out of log order (`t_X` above later local times) is the riskiest RTDB change.** It touches the live index, flush cuts, `rtdb$batches` and the feed.
4. **History proofs across an `Adopt` edge are composed by RTDB** (from header + seal + Logkeeper inclusion proof), not by Logkeeper's own fork rule. That is a new trusted composition.
5. **Owner-at-τ routing through repeated splits and merges** is bounded by the window, but it complicates past reads and feeds.
6. **Partition-prefixed iids leave 96 bits of in-partition hash, and hot single partitions can't be split.**
