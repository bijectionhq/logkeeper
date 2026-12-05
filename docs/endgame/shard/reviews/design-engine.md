# Sharding one database: the engine, storage and time design

2026-12-05. Blind design pass, engine lens: how RTDB resolves, positions, stamps time, folds, flushes and reads when
one database's writes are spread over N shards. Input: `REQUIREMENTS.md` (shard) and the baseline it lists.
RTDB paths are relative to `rtdb/rust/crates/` unless stated; Logkeeper paths to the shard-v1-design worktree.

---

## 1. The design in one page

**Thesis.** *One version line, many logs. A version is a transaction; a place has one owner; time is stamped where
versions are issued.* Ordering is cheap and stays in one process (the home writer's sequencer). Durability, execution,
storage and catalogs scale per shard. Every shard is an ordinary Logkeeper database, so Logkeeper is not reopened.

### Concepts

| Concept | Definition | At N = 1 |
| --- | --- | --- |
| **Version** `v` | The database's one total order. `tx_id = v`, `WireBasis.position = v`, change-feed cursor = `v`. Unique per database; strictly increasing along every log | `v = Lsn` (the "dense" case) |
| **Sequencer** | In the home writer. `grant(arrived) → [(v, t)]`: issues versions *only for work that has already arrived* and stamps each transaction version with system time `t` | In-process: next `Lsn` and `PredecessorHead::smooth` (today) |
| **Shard** | One Logkeeper database (own head register, segments, `K_S`), one serial shard writer, one catalog. Owns a set of place ranges | The database |
| **Home** | The shard whose head is the database's identity. Hosts the sequencer, owns home-placed tables, coordinates global writes | The database |
| **Place** | Unit of ownership: the 32-bit iid prefix of a placed table, or `HOME` for a home-placed table | Everything is `HOME` |
| **Placement** | Versioned map `place range → shard`, global state | Absent field (= all home) |
| **Slot / Settle** | The two records of a cross-shard transaction on each participant; the coordinator's `Settle` is the commit point | Never written |
| **Global write** | A cross-shard transaction coordinated by home whose participants are all shards; it updates the *global replica* (schema, custody, placement, window…) each shard folds | An ordinary transaction |
| **Completeness** | Shard `s` is complete through `v` when every version ≤ `v` granted to `s` is durable, settled or closed | Trivially `commit` |

### Laws

| # | Law | New / changed |
| --- | --- | --- |
| **O1 One line** | Versions are unique per database and strictly increase along every log. `tx_id = v`. On a dense log `v = Lsn` | Changes bounded-writer §7 "one position space" (`tx_id = Pos`) into *version* (logical) vs *Lsn* (physical), equal when dense |
| **O2 Arrival** | A version is granted only to work that has arrived. Transaction versions carry `t`, strictly increasing in `v` database-wide | New (O2 is what makes strict serializability clock-free) |
| **O3 One owner** | At every version each place has exactly one owning shard. A shard executes what it owns serially, in version order, against the exact state at `v − 1` | New |
| **O4 One commit point** | A transaction commits iff its coordinator's log holds its record (single-shard: the record itself; cross-shard: `Settle`) | New, degenerates to today |
| **O5 Read** | A read at `v` on shard `s` answers only once `s` is complete through `v`; a fresh read applies the Logkeeper one-reader rule on every shard it touches | Generalizes SPEC §5 |
| **O6 Global replica** | Every shard's global state at `v` equals home's at `v` (global writes settle on all shards at the same version) | New |

### Diagram

```text
 clients ──► router (place → shard, from placement; stale route ⇒ typed "moved", retry)
               │
   ┌───────────┴───────────────────────────────────────────────────────────────┐
   │ HOME shard writer                         SHARD k writer (k = 1..N-1)      │
   │  ┌──────────────┐ grant(arrived)→(v,t)    ┌───────────────────────────┐   │
   │  │  SEQUENCER   │◄───────────────────────►│ admit → [await grant] →   │   │
   │  │ last v, last t│  one FIFO stream/shard │ prefetch → resolve(v,t) → │   │
   │  │ lease ≤ home │  (grants, pushed slots, │ append → ack              │   │
   │  └──────┬───────┘   completeness pings)   └────────────┬──────────────┘   │
   │  home tables, global writes (coordinator)              │                  │
   └─────────┼──────────────────────────────────────────────┼──────────────────┘
             ▼                                              ▼
   Logkeeper db "home" (= database id)            Logkeeper db "shard k"
   entries: {epoch, witness, v-delta, record}     entries: same frame, v > Lsn
   VersionLease, Place, global Settles            Slot / Settle / Adopted, data
             │ flush                                         │ flush
             ▼                                              ▼
   catalog root (home DatabaseId)                  catalog root (shard DatabaseId)
   top page: fold, FoldMeta(global replica +       top page: fold, ranges, FoldMeta
   placement), ranges, shard refs                  (global replica + placed meta)
             └──────────── shared lineage key, keyrings, files ─────────────┘
   Readers (any node): version v → per shard (root through ≤ v + log suffix), merge by v
```

---

## 2. Every mechanism for general N, and what it is at N = 1

| Mechanism | General N | N = 1 | Today's code it is |
| --- | --- | --- | --- |
| Version issue | `next = max(last + 1, next home Lsn)`; durable bound = home `Lsn` or the last `VersionLease{through}` on home | `next = next Lsn`; no lease is ever needed because versions never run ahead of the log | `Authority.next: Lsn` (`writer/src/multi/pipeline.rs:563`); bounded-writer-cutover §7.1 `Sequencer::reserve` |
| System time | Sequencer stamps `t = smooth(home clock)` per transaction version, strictly increasing; explicit/hinted times go through `assign` against the database-wide predecessor | Same function, same predecessor | `tx/src/system_time.rs:108-138` `assign`, `tx/src/resolve.rs:50-54` `smooth`, `resolve/src/resolver.rs:220-224` |
| Resolve | Shard resolves at `(v, t)` with predecessor = its own last resolved key | Unchanged | `ResolveRequest { at, predecessor, read, input }` (`tx/src/resolve.rs:25-32`); `tx_id(at)` (`:89`) becomes `tx_id(v)` |
| Append | Shard appends to its own log; frame header gains `v − Lsn` | Delta 0 (≤ 1 byte, or a flag bit) | `encode_entry` (`log/src/db_log.rs:683-690`) |
| Business time | Keeper witnesses of the log that holds the commit point | The one log | `witnessed_lower` (`writer/src/multi/pipeline.rs:578-580`), `WitnessDecisionClock` (`tx/src/decision_clock.rs:68-104`) |
| Cross-shard txn | Slot on participants, exact remote reads at `v − 1`, coordinator `Settle` | Never: \|participants\| = 1 collapses to one record | Timed-write reservation and terminal (`tx/src/transact/pipeline.rs:18-32`) |
| Global write | Coordinated by home, participants = all shards, settles into every global replica | Ordinary transaction on the one shard | `FoldMeta` in the top page (bounded-writer-cutover §8) |
| Fresh read | One-reader rule on each touched shard; max of their versions; completeness ping to idle shards | One-reader rule on the one log | SPEC §5 `Log::fresh` / `Query::answerable` |
| Catalog | One root per shard, pages named under the shard's `DatabaseId`; top page carries `ranges` | One root, `ranges` absent | `fold/src/pages/pages.rs:62-96`, `root.rs:47-56` |
| Database root | Home root + `shards: [(shard, ranges, root ref)]` | Empty list (absent field) | `RootImage` |
| Feed | k-way merge of shards' `rtdb$batches` + logs by version, dedup by version | One source | `fold/src/temporal/time_map.rs:1-55` |
| Park | Merge all shards into home, then park home | Park | `seal(Next::Park)` |

Nothing at N = 1 makes a network hop, a keeper round or an object that today's system does not; the only bytes are the
version delta in each frame and absent optional fields in the root and definitions.

---

## 3. Answers to the requirements

| # | Answer | Cost |
| --- | --- | --- |
| **1 One history** | The version line *is* the history: every log is a version-sorted subsequence, a cross-shard transaction appears once per participant under one version. Fresh reads (O5), exact past reads (root + log suffix per shard, merged by `v`), feeds (cursor = `v`), forks and restore (by time `c`, which maps to one version prefix because `t` rises with `v`), erasure (§4.5), scale to zero (merge-on-park), pool/domain isolation (all shards in the database's pool), no control plane (split/merge are decided and executed by the home writer), no clock in safety (versions and authority are clock-free; `t` is a label) | See rows below |
| **2 Strict serializability** | T1 acked ⇒ T1's version was granted before the ack. T2 starts later ⇒ its grant request is sent later (O2) ⇒ `v2 > v1`. Each shard executes in version order on the exact state at `v − 1` (O3), cross-shard transactions read remote state at exactly `v − 1` and hold conflicting later work, so execution equals serial execution in version order. Single-shard fresh reads are today's rule; multi-shard reads take a common version and wait for completeness | 1 sequencer RTT per *batch* at N > 1 |
| **3 N = 1 free** | §2: same functions, same records, same objects; versions dense; no lease, slot, settle, placement or shard ref is written | ≤ 1 byte per log entry; a few absent-field bytes per root |
| **4 Throughput** | Single-shard transactions never abort for concurrency (serial owner). Per shard the path is today's plus one pipelined grant RTT per batch. The sequencer does O(1) work per batch (≈10⁴ grants/s for 10⁶ txn/s), versions are an in-memory counter, leases cost one home append per 2³² versions | Latency +0.1–0.5 ms (same AZ); ceiling: µs system time (see §6) |
| **5 Cross-shard** | Deterministic execution at an exact version, commit point = coordinator's `Settle` (§4.2). Aborts only if a *dependent* transaction's footprint changed between reconnaissance and `v`, or the coordinator died before `Settle` | + 1 RTT (remote reads) + recon RTT if dependent; same single keeper round on the ack path (participants' `Slot`s are appended in parallel); participants' later appends wait ≈ 1 RTT + 1 keeper round (hole-blocking, as timed writes today) |
| **6 Switching N** | Split/merge = one global write `Place{range → shard}` plus a tail handoff: the receiving shard was pre-created as a filtered fork of the giver's latest checkpoint and tails its log; at the place version it re-logs only the moved range's unflushed tail (`Adopted`). No file is copied; catalogs are shared by reference with an iid-range filter. Crash before the home `Settle` ⇒ nothing happened (orphan shard head is disposed); after ⇒ roll forward | Pause for the moved range only: ≈ 1 keeper round + 2 RTT (ms). Bytes re-logged ≤ `U` × range share (usually ms of traffic) |
| **7 Failures** | Shard process dies: its places stall for one detection interval (Logkeeper failover of that shard), others continue. Its in-flight work is `Unknown` as today, resolved by reseal recovery; its granted-but-unlogged versions become holes (versions need no gap fill, unlike Lsns). A cross-shard participant waiting on a dead coordinator fences the coordinator's segment itself after writer silence `q` (in-scope fence, SPEC K2) and reads `E`: no `Settle` ⇒ abort. Home dies: every shard's writes stall for one detection interval (no versions); single-shard fresh reads and past reads continue. Whole-database failover = home failover = today | Home is a write-availability single point (§6) |
| **8 Scale to zero** | Park = merge every shard into home (catalog-only), end the shard heads, park home. A parked database is one head + one root whatever N was; it wakes at N = 1 and re-splits online | N metadata merges at park; ended shard registers until disposal |
| **9 Memory** | Shard writer: today's `U` bound. Sequencer: per-shard last grant + in-flight cross-shard reservations (bounded by admission). Tail handoff: reserved from the receiver's `U`. Readers: per touched shard, bounded caches; no process holds all shards' tails | Config per process |
| **10 Global state** | Table in §3.1 | |
| **11 Data model** | §3.2 | |
| **12 Time** | §3.3 | |
| **13 Verification** | §3.4 | |

### 3.1 Global state (requirement 10)

| State | Where it lives | Why it is correct for every N |
| --- | --- | --- |
| Schema and definitions | Authored by home global writes; folded into every shard's `FoldMeta` (global replica) | O6: the global write settles at one version on every shard; a shard's transactions after it are held until it settles |
| Custody groups (and revocations) | Global replica; key home unchanged (keys stay in the lineage key home) | Same as schema |
| Placement map, history window, format floor, pins | Global replica (home is author) | Same |
| Erase ledger | **Placed**: on the shard owning the erased entity's place (masking there). Predicate erasure is a cross-shard transaction over the owners | Only the owner ever serves the entity; descendants read every shard's ledger by reference (lineage erasures) |
| Idempotency receipts | **Placed** with the transaction's anchor place: `iid = place ‖ HMAC(ns, key)[..12]`; home-anchored keep today's id (`time_map.rs:47-67`) | A retry routes to the same anchor; receipts move with the place on split/merge |
| Write-batch history `rtdb$batches` | Per shard log, rows keyed by version (`batch_iid(v)`, `time_map.rs:37-47`) | Versions are unique; feeds merge by version; a cross-shard version appears on several shards and is deduplicated |
| Stores and their writer fences | The shard owning the store's place; fence in that shard's `FoldMeta`; store clock floor (`pipeline.rs:2050-2061`) travels with it | One serial owner per place per version (O3) |
| Unique constraints | Local if the key includes the partition key (single-shard). Otherwise a global index table placed by `HMAC(value)` ⇒ writes are cross-shard | Owner of the value's place serializes uniqueness |
| Secondary indexes | Local per shard (scatter reads). Optional global index as above | Local index sees exactly its shard's rows |
| Version lease | Home log (`VersionLease{through}`) | New sequencer starts above the last lease (TSO rule), so no shard round is needed on failover |

### 3.2 Data model (requirement 11)

| Declaration | iid | Place | Behaviour as N grows |
| --- | --- | --- | --- |
| *nothing* (default) `PLACE AT HOME` | today's `HMAC(table, id)[..16]` (`types/src/id.rs:240-276`) | `HOME` | Stays on home: never slower, never newly cross-shard, never scales |
| `PLACE BY (cols)`, `cols ⊆ primary key` | `HMAC(place key, cols)[..4] ‖ HMAC(table, id)[..12]` | first 4 bytes | Moves with its range; rows of every table sharing `cols` values (a tenant) co-locate |
| `PLACE BY ROW` | today's derivation | first 4 bytes | Spread; only single-row transactions stay single-shard |

The placement class is part of the table definition and immutable (it fixes the iid); changing it is a new table plus a
backfill. The router derives the place from the statement (equality on placement columns), a session setting, or sends
the request to home for reconnaissance. Because placed iids put the place first, the per-table trie and the catalog's
"leaf pages by iid prefix" (`fold/src/pages/pages.rs:1-5`) already partition storage by place: a shard's range is a set of
trie subtrees, so a shared file is read with an iid-range filter at no cost. Today's filtered fork must copy rows
(`writer/src/multi/fork.rs:84-128`) only because its filter is on `_id` bytes, which are not iid-ordered.

### 3.3 Time (requirement 12)

| Question | Answer |
| --- | --- |
| Who assigns positions? | The sequencer assigns versions; each shard's Logkeeper writer assigns its own Lsns. O1 ties them: versions increase with Lsn, and are equal on a dense log |
| Who assigns system time? | The sequencer, at grant, with today's `assign` (`tx/src/system_time.rs:108-138`): strictly after the database-wide predecessor, hint/explicit within `lead`. Control records take versions but no system time |
| When? | After arrival (O2), before resolution, so resolution runs exactly as today with `TransactionKey { tx_id: v, system_time: t }` (`resolve/src/resolver.rs:252-255`) |
| What does a time-dependent decision read? | `now` = `t` (terms time) or the decision clock, as today (`resolver.rs:588-594`). Business time ("before T", expiry with external meaning, due timers) = keeper witnesses of the **log that holds the commit point** (`pipeline.rs:578-580`; IDEAL §3 before-T writes). Valid-time defaults "from now" = `t` |
| Why deterministic for every N? | Every input — `v`, `t`, witness intervals, decision observations — is in the entry that commits the transaction; replay on any node reads them back. No decision reads a node clock |
| Why correct across shards? | `t` is one database-wide line strictly increasing with `v`, so "as of time `c`" is one version prefix on every shard: fork caps, restore caps, history floors and feed positions by time mean the same thing on every shard |
| History floor | Each shard folds its own `read_floor` from its `RootPublish`es (`fold/src/pages/pages.rs:221-236`); a read or fork at `c` needs `c ≥` the floor of every shard it touches |
| Clock skew between home and shards | Irrelevant: `t` is a label stamped in one place; authority and ordering are by version |

### 3.4 Verification (requirement 13)

| Kind | Items |
| --- | --- |
| New laws | O1–O6 above, plus: **Lease** (no version ≤ the durable bound is issued twice across sequencer epochs); **Handoff** (receiver's state for the range at the place version equals the giver's, filtered); **Hold** (a shard never appends past a pending slot before its settle); **Scope** (an erased page is punctured once every shard catalog referencing it has a successor *or excludes the iid by range*) |
| Changed laws | bounded-writer §7 `tx_id = Pos` → `tx_id = Version`; `check_record`'s strict time step (`tx/src/transact/state.rs:355-359`) holds per log *and* database-wide by O2; `exact` cut lookup by `rtdb$batches` (`state.rs:118-137`) is by version; IDEAL §6.2 erasure scope widens from "issuer + descendants" to "issuer's shard family + descendants" |
| Unchanged | All of Logkeeper (SPEC, HEADS-v1, API-v1): each shard is an ordinary database; split/merge use `adopt`, `seal`, in-scope `Fence` and `Terminal`. The `Split` ending (HEADS-v1:410-449) is not needed |
| N = 1 ≡ today | (1) Verus: `grant` on a dense log returns `(next_lsn, smooth(clock))` — the identity on today's reservation (`grant_dense_is_reserve`). (2) Verus: with one participant, the transaction protocol emits exactly the one record today emits (no `Slot`, `Settle`, `Place`, `VersionLease`). (3) Differential: replay the conformance history through old and new builds at N = 1; logs equal except the frame's version flag, roots byte-identical with empty optional fields elided. (4) TLA+: extend `rtdb/verification/future/ShardedOrder.tla` (one ordering tier, place handoff, `stale_shard` control) with Slot/Settle and lease epochs; its N = 1 instance refines the kernel's one-order spec |

---

## 4. Lives

### 4.1 Single-shard write (shard `s`, N > 1)

| Step | Who | What | Cost |
| --- | --- | --- | --- |
| 1 | router | place → `s` from cached placement | local |
| 2 | `s` | `admit_bytes` (unchanged) | local |
| 3 | `s` → sequencer | grant request for everything that arrived since the last request | 1 RTT, pipelined |
| 4 | sequencer | `(v_i, t_i)` contiguous; pushes them on `s`'s FIFO stream after any earlier pushed slot | O(1) |
| 5 | `s` | prefetch, resolve at `(v_i, t_i)` against speculative head — exactly `resolve_at_next` (`pipeline.rs:1371-1388`) | today |
| 6 | `s` | append group (frames carry `v − Lsn`) | 1 keeper round |
| 7 | `s` | ack | — |

At N = 1, step 3–4 is the in-process `Frame` reservation of today and step 1 is a no-op.

### 4.2 Cross-shard write (participants P, coordinator C ∈ P)

1. **Footprint.** C fixes P and each participant's footprint `K_p` from the statement, or by a reconnaissance read at a
   recent version (dependent transactions only).
2. **Sequence.** C asks for a *framed* grant `(v, v+1, t)` naming P and `K_p`; the sequencer pushes a slot reservation
   into each participant's stream in version order.
3. **Slot.** Each participant, reaching `v`, appends `Slot{v, K_p}` (durable "pending here"), holds local work touching
   `K_p`, and serves C an exact read of `K_p` at `v − 1`. Its later appends wait (today's timed-write rule).
4. **Settle (commit point).** C executes the transaction at `(v, t)` on exact inputs and appends
   `Settle{v+1, outcome, shares}`. If the executed footprint exceeds `K` it settles *aborted* (deterministic).
5. **Ack** once C's `Settle` and every `Slot` are durable (in parallel ⇒ one keeper round after the reads).
6. **Share.** Each participant appends its own `Settle{v+1, share}` (copy of its writes), releases holds; readers at
   `≥ v + 1` on it wait for it or read C's `Settle`.

Failures: C silent past `q` ⇒ participants fence C's segment (K2), read `E`: no `Settle` ⇒ aborted. A participant's
successor finds its `Slot` on recovery and re-reads C's log. Reads at `v − 1` are reproducible at any time inside the
window, so nothing depends on in-memory exchange.

### 4.3 A time-dependent decision

`UPDATE coupons SET used = true WHERE code = $1 AND expires_at > now()` plus a funded "before T" deadline.
1. Grant gives `(v, t)`; `now()` = `t` (or the decision clock's witnessed observation where today uses it).
2. Resolve compares `expires_at > t`; result and `t` are in the record.
3. The before-T effect applies iff the commit-point append's folded witness shows `hi ≤ T` (`writer/src/multi/pipeline.rs:665-666`);
   otherwise void — replay derives the same verdict.
4. Cross-shard: C's `Settle` append is the only witness that counts. At N = 1: identical to today.

### 4.4 DDL

`ALTER TABLE orders ADD COLUMN x INT DEFAULT 0` is a global write: home coordinates, participants = all shards, footprint
= table `orders`. Each shard's `Slot` holds `orders` work; `Settle{v+1}` folds the new definition into every replica at
one version. A DDL that must validate data (`ADD CONSTRAINT`) reads each shard's state at `v − 1` like any cross-shard
read; large validations run online in phases (enforce-unvalidated global write → background scan at a fixed version →
`validated`/`dropped` global write). At N = 1 it is one transaction on the one shard, as today.

### 4.5 Erase

`erase(users, 'alice@x')`: iid → place → owner `O`. A single-shard masking transaction on `O` records the ledger entry;
the filter hides the entity at every cut at once. Footprint, successors and punctures run on `O`'s catalog, on shared
pre-split files referenced by other shards (Scope law: a shard whose ranges exclude the iid needs no successor) and
on descendants as today. Home-placed entities are erased on home. A predicate erase resolves at a fresh multi-shard
cut, then commits as a cross-shard transaction over the owners. Deadline accounting is unchanged (`erase_by` from the
ledger record's `t`).

### 4.6 Fork and restore

**Fork at `c`:** (1) edge in the lineage manifest (shards share the lineage); (2) every shard ensures a root with
`through ≥` its last version at `t ≤ c` (parallel flushes, only if needed); (3) home writes the child's birth root: a
merged catalog — top and table pages naming each shard's leaf pages with their range filters — with fork cap `c`;
(4) create the child head `Cold{ForkRoot}`; bind the name. Nothing copied; the child is N = 1.
**Restore to `c` (hot):** a global write `Restored{cap c}`; each shard's `Slot` flushes to a flushed point (today's
precondition) and its `Settle` applies `FoldMeta::restored` and the `ForkCap`. All shards pause for one flush + 1 RTT
+ 1 keeper round. **Cold:** a parked database is N = 1 ⇒ today's one CAS.

### 4.7 Change-feed read

Cursor = `v` (a `WireBasis`). Placement at `v` names the shards; for each, `rtdb$batches` below its trim floor and its
log above; k-way merge by version, one group per version (cross-shard and global versions deduplicated). Progress =
min completeness of the merged shards. `Restored` is a typed discontinuity (one per version). `Adopted` re-logged
entries are skipped (their versions were already emitted by the giver). Resume across splits and merges needs nothing.

### 4.8 Split 1 → 2 and merge 2 → 1

**Split** (home `H` gives range `R` to new shard `B`):
1. *Prepare, no pause:* `adopt` B's head `Cold{Fork{H's latest checkpoint}}`, `seal(Next::Hot)`; B's catalog = H's
   pages for `R` + range filter on shared files; B tails H's log folding `R`. The first split also appends the first
   `VersionLease` and starts the sequencer stream.
2. *Commit:* global write `Place{R → B}` at `(v, v+1)`, participants `{H, B}`. H's `Slot` stops `R` at `v`; B, caught up
   through `v`, appends `Adopted{from H, R's entries since the fork checkpoint}`; home's `Settle` commits.
3. *After:* routers learn the placement (stale ⇒ typed `moved`). H's catalog drops `R` subtrees at its next root;
   compaction drops `R` rows from H's post-fork files.

**Merge** (B returns `R` to A): A pre-tails B from B's latest checkpoint; global write `Place{R → A}`; A appends
`Adopted{from B, B's root (catalog merge), B's tail}`; B parks at `E` and seals `End(Terminal{memo})`; B's segments are
dropped under its own covering checkpoint. Crash anywhere before the home `Settle`: nothing changed; after: roll forward.

---

## 5. Formats: fix now versus build later

### Fix now (expensive once data exists)

| # | Decision | Current code it changes |
| --- | --- | --- |
| F1 | **`Version` ≠ `Lsn` as types.** Every "position" is classified: logical (tx_id, basis, batches, feed, `last_write`, freeze/absorb keys) is `Version`; physical (`through`, flush tail, checkpoint, trim) is `Lsn`. A dense-log assertion `version == lsn` guards N = 1 | `tx_id(at: Pos)` `tx/src/resolve.rs:89`; bounded-writer-cutover §7 (`dev/doc/bounded-writer-cutover.md:313-336`); `Frame{position}` `tx/src/transact/pipeline.rs:58-71`; `acknowledged::admits_entry` `writer/src/multi/pipeline.rs:595` |
| F2 | **Entry frame carries the version** (delta from Lsn, flag-encoded when 0) | `encode_entry` `log/src/db_log.rs:683-690`; `Entry` `:231-238` |
| F3 | **Basis names the logical database**, never a shard log: `WireBasis{database_id, position = version}`; a log id is a separate field of `DbLog` | `types/src/kernel.rs:94-100`; `check_record` database-id test `tx/src/transact/state.rs:355`; `DbLog::new(database)` `log/src/db_log.rs:258` |
| F4 | **iid layout and placement class**: `place(4) ‖ entity(12)` for placed tables, today's derivation for home/row; place key `HKDF(lineage, "rtdb/place/v1")`; class stored in the definition, immutable | `TableIids::of_handle` `types/src/id.rs:262-276`; `LineageKeys::derive` `:104-118`; `SchemaTable` `fold/src/pages/pages/root.rs:96-104` |
| F5 | **Catalog root shape**: top page gains `ranges` (place filter, absent = all) and the database root gains `shards: [(shard, ranges, root ref)]`; `FoldImage` gains the version through (`t_through` already exists) | `RootImage` `fold/src/pages/pages/root.rs:47-56`; `FoldImage` `fold/src/pages/pages.rs:204-236`; `PAGE_FORMAT` `:64` |
| F6 | **Receipt id carries the anchor place** for placed anchors | `receipt_id` `fold/src/temporal/time_map.rs:55-67` |
| F7 | **Decision-clock domain = log id** (equal to the database id at N = 1) | `WitnessDecisionClock.domain` `tx/src/decision_clock.rs:68-104` |
| F8 | **System-time resolution and strictness.** µs + strict increase per transaction version caps one database at 10⁶ txn/s before `t` leads real time. Decide now: keep (recommended; `lead` bounds the drift and refuses beyond) or make `t` non-decreasing with ties broken by version, which changes temporal resolution | `automatic_time` `tx/src/system_time.rs:26-31`; `state.rs:358-359`; `batch_at` bisection `fold/src/persisted/batch_times.rs:62-77` |
| F9 | **Per-shard catalog ids**: each shard names pages and roots under its own `DatabaseId` (no format change; a rule) | `page_key`, `root_name`, `database_id` `fold/src/pages/pages.rs:68-96` |

### Build later (additive)

Sequencer RPC and lease records; record kinds `VersionLease`, `Place`, `Slot`, `Settle`, `Adopted` (new prost tags in
`format/src/db_log/wire.rs:14`); router and placement cache; cross-shard execution; multi-shard fresh reads and
scatter-gather queries; feed merge; global index tables; online phased DDL; merge-on-park; erasure scope extension.

---

## 6. Open questions and weakest points

| # | Weakness | Honest assessment |
| --- | --- | --- |
| W1 | **Home is a write single point.** Home failure stalls every shard's writes for one detection interval | Inherent to a clock-free sequencer; a standby cuts restart time, not detection. Reads continue |
| W2 | Grant RTT on every batch at N > 1 | Sub-ms in one AZ; cross-AZ home costs ~1 ms. Placement policy should colocate writers by AZ |
| W3 | Bystander stall: participants' later appends wait for the coordinator's `Settle` | Reuses the proven timed-write rule; an out-of-order settle (append past a pending slot, flush never past it) would remove the stall at the price of new fold laws |
| W4 | Global writes stall all shards ≈ 1 RTT + 1 keeper round | Acceptable for DDL, custody, placement, restore; not for a write-hot "global" table, which must be declared placed |
| W5 | 10⁶ txn/s is exactly the µs line (F8) | Decide before data exists |
| W6 | Undeclared tables never scale; placement class is immutable | Deliberate: N changes never degrade undeclared workloads. Re-placing is a rewrite |
| W7 | Split re-logs ≤ `U` × range share of log bytes | Not a file copy; bounded; usually milliseconds of traffic |
| W8 | 96-bit entity hash in placed tables | Birthday bound ≈ 2⁴⁸ entities per place; widening iid later would be the most expensive change of all |
| W9 | Multi-shard fresh reads may need a completeness ping through the sequencer | Single-shard fresh reads need nothing new |
| W10 | Erasure scope across a shard family with shared pre-split files is a new rule (Scope) | Needs its own proof; the audit job covers it |
| Q1 | Decision-clock observations taken on one shard and judged after the place moves | Accept ancestor-domain observations along the placement history, or refuse and re-observe |
| Q2 | Explicit system times are now checked against the *database-wide* predecessor | Same semantics as today; more refusals under load |
| Q3 | Distributed query execution over shards (memory per reader, scatter-gather planner) | Out of this lens; storage supports it (reads at one version per shard) |
| Q4 | Use Logkeeper's `Split` ending to retire a shard into two fresh ones | Not needed; kept as an option |
