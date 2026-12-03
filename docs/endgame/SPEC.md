# RTDB Multi on Logkeeper: the endgame specification

2026-12-03. This file is the single readable statement of the endgame design. The owner adopted it on 2026-12-03.

## 0. How to read this

**What it is.**
- This file states the design in one sequence and in plain terms.
- It is `README.md` revision 2 and `DECISIONS.md`, changed by the four owner decisions of 2026-12-03, OD-SP1 to OD-SP4 (section 16).

**Precedence.**
- This file decides.
- The README and the five annexes are detail: laws, verified functions, gates and implementation steps. They may refine this file, never contradict it.
- Section 16.2 lists the README and annex clauses that OD-SP1 to OD-SP4 override. Until those annexes are revised, read them through that list.
- Any change to the design is made in this file first.

**Where the detail lives.** Each section names its annex.

**Words.**
- *Database* (`d`): one named, ordered history of batches.
- *Incarnation*: one life of a name, from create to drop. A recreated or restored name is a new incarnation. Incarnation ids are never reused.
- *Holder*: the one node currently allowed to append to an incarnation's log.
- *Keeper*: a process that stores log records on local NVMe and votes in quorums.
- *Pool*: a set of nodes and workers that may hold or serve a given set of databases. It is the unit of tenant isolation. Every cell has a default pool; a tenant that needs stronger isolation gets a dedicated one.
- *Cell*: a failure boundary for the processes we run: nodes, workers, routers, keepers, an issuer and a placer.
- *Region*: a set of cells sharing managed services (object storage, tables, KMS).

---

## 1. The system in one page

A database is a log, and the files on object storage are a cache of that log.

```text
 client ──TLS──► router ──(preamble, then spliced bytes)──► node (holder of d) ──append──► keepers (quorum, local NVMe)
                   │                                           │
                   │ route item, name registry (hints/lifecycle)├── flush ──► object storage (Arrow LSM files, catalog pages)
                   ▼                                           │
                 tables ◄── placer (only writer of routes)     └── jobs ──► workers (compaction, flush from the log)

 readers on any node of the pool: catalog pages + files + a log slice ──► exact answer at a cut
```

- **Writes.** One holder per incarnation takes a batch, assigns its time, resolves it against current state, and appends it to the log on the keepers. A quorum acknowledgement is the commit.
- **Storage.** The holder keeps only recent, unflushed rows in memory. A flush writes them as files to object storage, appends an `Announce` record naming the new storage root, and trims the log behind it. Workers merge files.
- **Reads.** Any node in the pool can answer a read at a cut. It combines the files under a root with the log after that root.
- **Authority.** Only the log decides who may write. The keepers record the writer's own node key in the sealed tenure, so the epoch and the writer's identity are one fact.
  - Routes, member rows and every other placement record are hints. A wrong hint can delay a request or make it retry, never make it wrong.
  - The name registry decides only which incarnation a name denotes, and only lifecycle operations change it.
- **Idle databases.** A database with no traffic parks and then costs only its bytes: no process, no timer, no lease.
- **Scaling.** Nodes, workers, routers and keepers scale independently, and each count has exactly one decider.

**What serving depends on.** Serving an awake database depends on its keepers, object storage, and the node holding a valid certificate. That certificate lasts hours and names no database. No control service is on the write or read path.

**Scope.** One writer per database is a stated limit. Beyond it, applications shard by key across databases, and the only data-model hook is an optional per-table locality key (section 15).

---

## 2. Principles

Every mechanism below follows from these. A change that breaks one of them is a change to this section first.

1. **One write authority.** Batches of an incarnation commit only under the newest sealed writer tenure of its log. The keepers enforce it by epoch and by the writer key recorded in that tenure. Nothing else decides it. (EG1)
2. **Everything else is a hint, except names.**
   - Routes, member rows, deadline items, the standby, preamble verdicts and successor hints may be absent, stale, duplicated or wrong. They cost time, never correctness. (EG4)
   - The name registry is authoritative only for which incarnation a name denotes. No write or read of an incarnation consults it.
3. **Serving does not depend on the control plane.**
   - No node stops, releases or refuses a holding because a control service is down, slow or says the node is dead.
   - A writer leaves only when fenced, on its own release, on `End`, or on a detected regression.
   - The only credential serving needs is the node's own certificate, which names no database. (EG2)
4. **Bounded by configuration, never by data.** Holder memory, keeper state per stream, failover time, wake time and fork cost do not grow with database size or history length. (EG3, EG5, EG13, EG14)
5. **Storage is a fold of the log.**
   - What an incarnation's files mean is decided by records in its log.
   - Workers propose, and the holder accepts by appending.
   - Every object write is create-only. (EG6)
6. **Identity, authority and isolation are separate.**
   - A certificate says who a node is.
   - The log's tenure says who may write now.
   - A pool says what a node may ever touch.
7. **Clocks decide no safety outside named timing laws.** Section 12 lists them. Every other timer is liveness or policy. (EG22)
8. **Refuse before any effect.** Every overload is a typed refusal that comes before any append, charge or side effect. (EG19)
9. **No step of normal operation needs a human.** Deploys, scale-in, keeper replacement, rebalancing and recovery from a wedged node complete on their own. (EG23)

---

## 3. Components

| Component | State it owns | Scaled by | Its failure means |
| --- | --- | --- | --- |
| **Keeper** (Logkeeper) | Log segments on local NVMe; per-keeper `create_floor` | The pool manager of its journal, on keeper utilization | Segments on it run on the rest of their quorum, and are extended onto other keepers |
| **Node** (RTDB) | Holdings: live index, caches. No durable state | ECS target tracking on node utilization | Its databases fail over through the log guard (section 7) |
| **Worker** | None (one job at a time) | ECS target tracking on worker utilization | The job is lost or duplicated; a stale result is refused |
| **Router** | Bounded caches of route items and of each pool's members | ECS target tracking on connections and bytes | Clients reconnect through another router |
| **Placer** (per cell, plus one per region) | Nothing beyond the route store; rate-limited queues | Fixed count; work bounded by queue rates | No new wakes, planned moves or standby hints. Serving and failover continue |
| **Issuer** (per cell, plus one per region) | Nothing; signs node and worker certificates through KMS | ECS target tracking on issue rate | No new certificates. Running nodes serve until their certificate expires (hours) |
| **Name registry** (managed table, region) | Name → incarnation and lifecycle state | Managed | Create, drop, fork, restore and router misses on unknown names wait. Serving continues |
| **Route store** (managed table) | One route item per database | Managed | Routers serve from cache. Failover continues |
| **Members and deadline tables** (managed) | Node rows; armed obligations of parked databases | Managed | Placement uses stale candidates; deadlines fire late (`Overdue`) |
| **Object storage** | Files, catalog pages, ledgers, log archive | Managed | Flushes and cold reads stop. Commits continue until the unflushed budget `U` refuses |
| **KMS** (per issuer scope) | The CA key of each issuer scope | Managed | No new certificates, as for the issuer |

---

## 4. Authority, hints and timing

| Term | Kind | What it decides | Enforced by |
| --- | --- | --- | --- |
| **Log epoch and tenure** | Authority | Who may append to, trim, extend or end a stream, across every segment of the log. The sealed tenure records the epoch and the writer's node key digest | Keepers (epoch floor and writer key); on an object-storage backend, the conditional commit |
| **Storage root** | Authority | What an incarnation's files are: the newest `Announce` and the `Publish` records in its log, and the reclamation ledger fenced by the installed epoch | The fold (`admit`), the catalog's `publish`, create-only writes, deletion grants signed by the tenure's writer key |
| **Name binding** | Authority, lifecycle only | Which incarnation a name denotes for new requests | The name registry's conditional writes, plus the rule that at most one incarnation of a name has an un-`End`ed log (section 10.4) |
| **Isolation scope** (not an authority) | Who may ever try | Which nodes and workers may claim, read or touch the objects of an incarnation: those whose certificate names the incarnation's pool | Keepers (`writer_scope`, `reader_scope` in the genesis), object-store session policy by pool prefix, the key service |
| **Timers** | Timing | Λ, `δ`, `q_W`, certificate lifetime, `w_serve`, activation and exclusion windows (section 12) | Each by its own law |
| **Hints** | Neither | Route items (including `preferred` and `standby`), member rows, deadline items, per-segment hint objects, `NotHolder` successors, preamble verdicts, share key | Nothing. A wrong hint delays, refuses retryably, or ends `unknown` |

**Retired words.** These name no mechanism, and structural gates forbid them in code:
- directory epoch;
- writer lease;
- member lease;
- lease in the log;
- placement pin as fence;
- holder as authority;
- compactor epoch;
- per-epoch credential;
- cell secret;
- route receipt;
- `Touch`;
- holder leaf;
- write leaf;
- standby leaf;
- binder;
- `Bind`;
- activation shard;
- `V_view`;
- route-gated issuance.

---

## 5. The log (Logkeeper)

*Detail: annex 2, `2-log-segments-and-keeper-pool.md`; README §B.4.*

### 5.1 A virtual log of segments

An incarnation's log is a **virtual log**: a chain of segments.

- **A segment is an ordinary Logkeeper stream.** Its genesis fixes four things for its whole life:
  - its ensemble (which keepers);
  - its parameters (including quota and wire format);
  - its backend (keepers or object storage);
  - its scopes: `writer_scope` and `reader_scope`, each a `{cell, pool}` (section 10.3).
- **Records carry virtual positions.** A segment numbers its records from `base + 1`, so positions run on across segments.
- **A segment ends with at most one terminal record:**
  - `End`: the log is over;
  - `Extend{next}`: carries the full genesis of the successor segment.
- **The log's identity never changes.** The log id is the first segment's stream id. Extends, backend changes, journal changes and cell moves leave it alone, and so do positions, digests, tokens and cursors. (EG15)
- **The signed history is per segment, joined by links.** Each segment has its own Merkle tree over virtual positions, and the trees are joined by signed `Extend` links. (EG10)

### 5.2 Writing and sealing

- **Commit.** A batch commits when a quorum of the segment's ensemble has it.
- **Fencing.** A new writer takes over by sealing. It runs a promise round at a higher epoch on a quorum. That fences the old writer, and the newest committed prefix becomes its starting point.
- **Tenure.** The sealed tenure records the epoch and the claimer's node key digest. From then on, keepers accept writer requests for that epoch only on a mutually authenticated channel whose peer key has that digest (section 10.3).
- **Chain seal.** Sealing a virtual log means sealing its current tail segment. The sealer finds the tail by walking from a **witnessed hint**:
  - a member of a successor segment creates a create-only hint object in the archive once that segment holds a committed entry;
  - the walk needs no signature checks;
  - its cost depends only on the extends since that hint. (EG10)

### 5.3 Seal-and-extend replaces live reconfiguration

Membership never changes inside a segment. Every change is an extend:
1. freeze writes;
2. run `Join` and `Promise` on the successor's ensemble, pipelined;
3. commit `Extend{next}` on the current segment;
4. the first accept on the successor carries the seal.

`Extend` preserves `writer_scope` and `reader_scope`, except on a pool move, which is an extend that names the new pool.

**Uses:**
- replacing a lost or draining keeper;
- moving off an overloaded keeper;
- moving to another journal, cell or pool;
- parking onto the object-storage backend.

**Migration.** The existing live reconfiguration (`Reconfigure`, `StartMove`) stays wired until the custodian that drives `StartExtend` lands, then it is deleted (W6-6, then W6-9).

### 5.4 Quorum and placement

| Journal | Voters | Commit | Why |
| --- | --- | --- | --- |
| Data journals (per cell) | **3, one per zone** | 2 of 3 | The log holds only a short tail. Object storage holds everything else within seconds |
| Region anchor journal (signed time) | **5, as 2/2/1** | 3 of 5 | Every cell depends on it. It is small, so five copies cost almost nothing |

**Restoring redundancy.** The pool manager and custodian react to a keeper loss immediately. They extend every affected segment onto a healthy keeper, which takes one seal round per segment, off the serving path.

**The risk accepted.** Data acknowledged on a three-voter segment is lost only if all of these happen:
- one zone is lost;
- one more of the segment's keepers fails;
- both happen before the slice is archived or the extend completes.

Both of those windows are seconds.

**Per-database durability option.** A database may set `ack_after_archive`. A batch is then acknowledged only after the archive confirms its slice on object storage. This costs commit latency, not keepers.

**Five voters for data** is a per-journal option, to be adopted only for a measured durability target. (OD-SP4)

### 5.5 Trim, archive and forgetting

**The order for one incarnation.** Each step is enabled by the one before it:
1. **Flush cut** at position `hi` (section 6.3).
2. **`Announce{through = hi, root}`** names the new storage root.
3. **Trim** the log at the trim bound, which is the older of the two newest `Announce`s (K = 2).
4. **Per-segment trim.** A segment wholly at or below the bound is trimmed entirely.
5. **Archive.** Any member uploads committed, certified slices to object storage under create-only, content-named keys.
6. **Forget.** A keeper forgets a segment only if all of these hold:
   - it has ended;
   - it is fully trimmed;
   - its archive is confirmed;
   - its successor is on the chain;
   - a witnessed hint names a later segment.

**The invariant.** A forgotten segment lies below the older recovery root, so no install, replay or backward read needs it.

**Bounded keeper state.** Keeper state per stream is the unflushed tail, at most `K·U` plus overhead, which fits the stream's quota. It never grows with history. (EG13)

**Majority loss.** Positions covered by a confirmed archive survive the loss of every keeper of their segment. Positions above the archive cut are lost only if a majority is lost. That loss is bounded and declared. (EG13)

### 5.6 Keepers manage themselves

- **One pool manager per journal.** It replaces lost keepers and drains overloaded ones by extending segments away from them. (EG12)
- **Drain.** The keeper records `Retire`, then raises its `create_floor`, so no new segment can include it.
- **No moves on roster changes.** Segments move only off a keeper that breaches a per-keeper limit, or that was lost. Adding a keeper moves nothing.
- **The custodian.** It keeps parked incarnations' head segments sealable. It acts on events (a `Retire` or a loss), never on per-stream timers.

### 5.7 Journals and backends

- **Data journals are cell-scoped.** An incarnation's journal is chosen only when a segment is created. Adding journals or keepers never moves an existing segment.
- **The region anchor journal** provides signed time (section 12). No database's write path depends on it.
- **One backend contract.** Every log backend meets it. (EG21)
  - The keeper backend is the default.
  - The object-storage backend (a loglet) is the same keeper step with one voter, guarded by object versions. It is used for parked or low-rate incarnations, when OD-EG7 lands.

---

## 6. The database on the log (storage engine)

*Detail: annex 3, `3-storage-engine.md`.*

### 6.1 The holder does only serial work

The holder does only this:
- admission;
- time assignment;
- resolving a batch against current state;
- appending;
- judging publications;
- planning.

Every other step is a job whose result enters the log only through a record the holder appends.

### 6.2 Memory is bounded by configuration

| Holder state | Bound |
| --- | --- |
| Live index (unflushed rows) and replay tail | `U` unflushed bytes |
| Rows held by local readers | Counted in `U` until released |
| In-flight pipeline | Batch size × pipeline depth |
| Catalog top page and page cache | The incarnation's share of node `cache_bytes` |
| Block cache (RAM, optional NVMe tier) | Node `cache_bytes` |
| Level-0 files per table | `max_l0` |
| Batch times, receipts | None in memory: system tables |

No row depends on total data or history length. (EG5)

**Admission.** `admit_bytes` runs before time assignment, any append, any write and any charge.
- It refuses `Overloaded{UnannouncedBytes}` when `U` would be exceeded.
- It refuses `Overloaded{CompactionBacklog}` when a touched table has too many level-0 files.
- After an admission, the batch's memory is reserved, so a committed batch never fails for memory.

### 6.3 Flush cut and `Announce`

A **flush cut** at position `hi` runs when policy decides (bytes, history age, park or fork):
1. freeze the live index at `hi`;
2. for each table written since its last flush, write level-0 files equal to the rows of `(flushed, hi]`. The holder writes them from the frozen live index, or a worker writes them from the log;
3. append one `Publish{tail = (flushed, hi], outputs}` per table;
4. append `Announce{through = hi, root = top catalog page digest, σ_cat, keys, t_through}`;
5. trim (section 5.5).

**Image completeness.** An `Announce` is admitted only if every table is flushed up to its last write. So recovery from `through + 1` never misses rows.

**No whole-database image exists.** A flush writes only what was absorbed since the last one, and an `Announce` rewrites only the changed catalog pages.

### 6.4 Files, catalog and lookups

- **Files.**
  - Arrow files on object storage, under the pool's prefix, partitioned by entity-id prefix.
  - Split into Current and Historical from level 1.
  - Pages carry summaries and an entity-id Bloom filter.
- **The catalog.**
  - A paged Merkle tree whose top-page digest is the storage root.
  - Its size is bounded by live names, live roots and names retired but not yet granted for deletion. (EG5.6)
- **Point lookups at write time** take one path:
  - the live index;
  - then level-0 files;
  - then at most one Current file per level, chosen by partition and filter;
  - targeted catalog pages.

  Constraints, upserts, bitemporal splits and retry-key checks all use it.

### 6.5 Compaction on workers

1. The holder plans a job.
2. A worker in the same pool reads the files under the root at the job's base and merges them.
3. The worker writes create-only outputs and submits a `Publish`.
4. The holder checks the publication against the current catalog, then appends it or refuses it.

A stale or duplicated worker only wastes work. A fenced holder's outputs never become reachable. (EG6)

### 6.6 Reads

- **At the head:** the live index plus the current catalog.
- **At an old cut `c`, on any node of the pool:**
  - resolve the time of `c` from the batch-times table;
  - scan catalog pages under a root at or below `c`;
  - add the log slice `(root.through, c]` from any segment member or the archive.

  No per-cut snapshot is built.
- **Fresh reads.** A fresh read's cut is the linearizable head, read from the keepers after admission. It therefore sees an `End`, so a reader never serves a dropped incarnation as current. (EG8)
- **Λ-dependent reads.** A read that depends on the node's current view is answered only within Λ (section 12).
- **Query memory.** It reserves from the node budget. Sorts, groupings and joins spill to local disk or refuse `Overloaded`.

### 6.7 Forks

A fork at cut `s` of parent `P` creates a new incarnation:
1. ensure an `Announce` with `through = s`, flushing or waking `P` if needed;
2. append `Fork{child, s}` to `P`'s log;
3. give the child a genesis whose image is `P`'s top-page digest;
4. register the child's name in the name registry (section 10.4).

No object is copied, so a fork costs the same for every parent. (EG7)

**Releasing the parent's files.** Release is by pull.
- The child records in its own ledger which ancestor names it still reaches.
- `P`'s collector reads that, and ends the fork root when the set is empty.
- The child never writes `P`'s ledger.

A fork across pools is a fork followed by a pool move.

### 6.8 Garbage collection

The collector runs inside the current holder. It deletes an object only when all three hold: (EG6)
1. the deletion grant names the holder's own installed epoch;
2. the grant is signed by the writer key recorded in that epoch's tenure;
3. the holder's own plan marks every named object unreachable.

Grants from older epochs are re-planned and re-signed, never executed as found. Any ledger content an attacker writes is therefore inert.

### 6.9 Erasure

- **Meaning.** `ERASE` keeps its existing meaning.
- **Method.** Bytes leave every copy by crypto-shredding: destroy the key generation.
- **The inventory covers:**
  - log segments and archive;
  - files and noncurrent object versions;
  - caches;
  - the vault's storage medium, snapshots and backups;
  - a replica vault, which applies `destroy` before the receipt is issued. (EG18)

---

## 7. Tenure and failover

*Detail: annex 4, `4-liveness-routing-and-reads.md`; README §B.3, as overridden in section 16.2.*

### 7.1 Claiming

A node becomes holder by a **claim**: a sealing round on the keepers at a higher epoch, over the node's certificate. A keeper admits a claim only if:
- the certificate chains to the region root and is within its lifetime;
- its pool and cell match the genesis's `writer_scope`.

The keepers then record the node's key digest in the tenure.

**Two kinds of claim:**
- **Unguarded claim**, `Claim{None, expect: p}`. Used after a release or a park, when the previous holder `p` left on purpose. It succeeds at once.
- **Guarded claim**, `Claim{Quiet{q_W}}`. Used when the holder may still be alive.
  - Each keeper grants it only if it has seen no activity from the current tenure for `q_W`, decided atomically with the promise. Otherwise it refuses `Active{quiet_ms}`.
  - Guarded takeovers of one stream are at least `q_W` apart at every keeper, so a database cannot flap between nodes.
  - No other component decides that a holder is dead. (EG3)

**Holder activity.** All of these are activity, and all go through the serving pipeline:
- data appends;
- flush cuts;
- `Announce`;
- accepting worker roots;
- trims.

A holder that is serving keeps the guard closed with no extra appends. A holder idle for `q_W` may be displaced, which is safe: its next client sees one retry-safe `Fenced`.

### 7.2 Leaving

A holder leaves only for these reasons:
- **Fenced:** a newer epoch exists;
- its own **Release**: a planned move, drain or park;
- **End** of the stream;
- **Regressed:** its view went backwards.

A control service error, a certificate renewal error or a missing route never makes it leave. If its certificate expires, keepers refuse its new connections, and it is then displaced by an ordinary guarded claim. (EG2)

**Gray failure.** The serving pipeline is wedged while maintenance still runs.
1. **The holder releases.** If admitted work for `d` makes no progress for `w_serve`, the holder releases `d`. Its keeper activity stopped with the pipeline, so the guard opens after `q_W` anyway.
2. **The node exits.** A node whose watchdog fired for every holding, and that still cannot serve, exits non-zero.

### 7.3 Unplanned failover

The route item names a `preferred` holder and a `standby` in another zone. The standby is a **hint**: it holds no special right, and it may keep the database's catalog pages and caches warm.

1. **The trigger.** Any of these starts it:
   - the router cannot reach `preferred`;
   - `preferred` answers `NotHolder{None}`;
   - a reader answers `NotServing{stalled}`.
2. **The router picks a candidate.** It sends `Activate{d}` to the standby. If the standby is unreachable or overloaded, it sends it to the next node of the pool in rendezvous order, from its cached member list.
3. **The candidate checks before it claims.** It checks its own path to `preferred` (two-path evidence), admits the wake, and makes a guarded claim.
4. **The keepers decide.** They grant it, or refuse `Active`, which means the holder was not dead. The router then backs off, and the tenant sees nothing.
5. **On a grant, the candidate catches up.** It installs from the newest `Announce`, catches up through the log tail, becomes `Writable`, and serves.
6. **The placer records it.** The new holder reports `Held` to the placer, retried in the background. The placer records `preferred := new holder` and picks a new standby hint, never the displaced node within the exclusion window.

Failover needs no placer, no route-store write, no issuer and no name registry. Its only dependencies are keepers, object storage and the candidate's own certificate.

**The bound** (EG3, FO1): `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup`. No term depends on data size or history length.

### 7.4 Planned moves and drains

1. The placer records the new `preferred` (and `standby`).
2. It sends `Unprefer{d, successor}` to the holder, and the holder releases.
3. The successor makes an unguarded claim.

If the holder is unreachable, the move stops. It never turns into an unplanned takeover.

---

## 8. Park and wake

*Detail: README §B.5; annex 3 §2.14; annex 5 §2.10.*

**Park.** Triggered by node idle policy, a drain or a move.
1. **Flush and announce twice.** A flush cut at the head, then `Announce` A₁, then a second `Announce` A₂ that covers A₁.
2. **Trim to A₁.** The parked log tail is two `Announce` records, whatever the history.
3. **Optionally, extend onto the object-storage backend** (when OD-EG7 lands). The parking holder does this before releasing.
4. **Release.** The placer marks the route item `parked`. `preferred` stays as an affinity hint, and the standby hint is cleared.
5. **Drop node resources.** Storage sessions, caches and key handles are dropped.

**While parked.**
- **Nothing acts periodically for `d`.** (EG14)
- **Keeper state.** Its only keeper state is the head segment.
- **Keeper loss.** The custodian extends the head segment away from a lost or draining keeper, so it always stays sealable.
- **Obligations without demand.** Things like a scheduled expiry are deadline items.

**Wake.** A router miss, a request to a parked item, or a due deadline item queues `wake(d)`.
1. **Pick a node.** The placer picks a node of the pool by measured headroom. The node admits the wake.
2. **Record the route.** The placer records `{preferred, standby, placed}`.
3. **Claim.** The node makes an unguarded claim. The chain seal walks only the extends since the park.
4. **Install and catch up.** It installs from the top catalog page only, and catches up over the two-record tail.
5. **Serve.**

Wake time does not depend on data size. Wakes are admitted and rate-limited by the placer's `wake` queue.

**Stated limit.** Wake depends on the cell placer and the route store, and parked databases stay parked while either is down. A request for a parked database while the placer is down is refused retryably.

---

## 9. Routing and serving reads

*Detail: annex 4; README §B.2, J4.*

### 9.1 The route item

```text
Route := { name, incarnation_hint, cell, pool, state: Placed | Parked,
           preferred, standby, servers, share, intent, version, updated_at }
```

**Who writes it.**
- The placer writes every attribute except `intent`, conditionally on `version`.
- Operators write only `intent`.
- Nodes, routers, issuers and keepers write nothing.

**What it is.** Every attribute is a hint. The item never decides authority or the name binding.

**Who reads it.** Each reads one item at a time. Nothing scans the table, and there is no change feed. (EG4)
- **Routers:** a bounded lazy cache, read on a miss or a non-`Accept` verdict.
- **The placer.**

### 9.2 The router

The router is a layer-4 router that holds no key and sees no plaintext.

1. **It picks the database by SNI.** The client connects with `d` as the TLS server name.
2. **It sends a preamble.** Before splicing, it sends the node a PROXY-protocol header naming `{d, mode, Connect | Activate}`.
3. **The node answers with one verdict:**
   - `Accept`;
   - `NotHolder{successor?}`;
   - `HolderActive`;
   - `Overloaded{dimension}`;
   - `NotServing`;
   - `Gone` (the incarnation has ended; the router re-resolves the name).
4. **It splices the bytes** after `Accept`.

**The node keeps the security.** The preamble is a hint: a forged one only misroutes, because the node still terminates TLS and checks the client.

**Member lists.** Routers keep a bounded, lazily refreshed member list per pool, read from the members table. A stale list only costs a retry.

### 9.3 Readers

- **Who serves reads.** The holder and any node in `servers`, all in the incarnation's pool. Read capacity grows with `servers`. (EG8)
- **Exact reads.** Any routed reader answers exactly the state at the cut, or refuses.
- **Tokens and fresh reads.** A token names the incarnation and is a floor. A fresh read takes the linearizable head after admission.

---

## 10. Identity, isolation and names

*Detail: annex 5, `5-security-tenancy-and-elastic-cells.md`, as overridden in section 16.2.*

### 10.1 One root, node certificates, no shared secret

- **mTLS everywhere**, under one regional root. (EG17)
- **Node and worker certificates.**
  - Each node and worker gets a certificate over its own key, naming `{node, cell, pool, role}`.
  - It is issued by its cell's issuer, for a configured lifetime `T_cert` (hours), and renewed at a third of that lifetime.
  - **It never names a database.** Issuance depends on the node's membership of its pool, never on routes or placement.
- **The issuer.**
  - **Scope:** one per cell, plus one in region scope for region services.
  - **CA:** each scope has a KMS-held CA key, and the issuer calls KMS `Sign` once per certificate. The rate is nodes × renewals, which does not depend on the number of databases.
  - **Off the request path:** the issuer is not on the request, failover or wake path.
- **Storage sessions.** STS sessions are scoped to the pool's object prefix and obtained by the node with its certificate.
- **Encryption keys.** The key service authorizes by pool.
- **Blast radius.** A compromised node or worker can reach the databases of its own pool and no other.
  - Every claim it makes is a visible, audited log event.
  - Takeovers are spaced by `q_W`.
  - A claim against an active holder is refused.
  - Tenants that need stronger isolation get dedicated pools.

### 10.2 Certificate lifetime

`T_cert` trades two things:
- **Exposure.** A node removed from its pool keeps its certificate until expiry. The epoch still fences any tenure it held, but it could make new claims in its old pool.
- **Outage tolerance.** Nodes keep serving through an issuer or KMS outage for up to the remaining lifetime.

Default: hours. A node whose certificate is about to expire with no renewal releases its holdings in order, before keepers start refusing it.

### 10.3 Authority at keepers

- **Genesis scopes.** Each genesis carries `writer_scope = {cell, pool}` and `reader_scope = {cell, pool}`. `Extend` preserves them, except on an explicit pool move.
- **Claims.** A keeper grants a claim only to a certificate inside `writer_scope`, and records its key digest in the tenure.
- **Writer requests.** These are appends, trims, extends and `End`. A keeper accepts them only on a channel whose peer key matches the digest in the newest tenure it has promised. TLS proves possession, so appends carry no extra signature.
- **Reads from keepers.** These need a certificate in `reader_scope`, or the repairer role.
- **Process identity.** `ctx.identity` stays the process identity. (EG16)

### 10.4 Names and incarnations

**The rule.** Streams, files, tokens and cursors are keyed by incarnation, never by name. Incarnation ids are never reused.

**The name registry.** A regional managed table:
- `name → {incarnation, state: Live | Dropping | Dropped, lineage}`;
- written only with conditional writes;
- written only by lifecycle operations;
- read by those operations and by routers on a miss for an unknown name.

**The invariant.** At most one incarnation of a name has a log without `End`.

**Lifecycle operations:**
- **Create:**
  1. conditional write `name: absent or Dropped → Live(inc)`;
  2. genesis of `inc`'s first segment.
- **Drop:**
  1. `Live(inc) → Dropping(inc)`;
  2. a holder of `inc` (claiming if needed) appends `End`, which fences every holder and reader of `inc`;
  3. `Dropping(inc) → Dropped`.
- **Restore** (point-in-time):
  1. fork a new incarnation `inc'` from `inc` at the cut;
  2. `End` `inc`;
  3. `Live(inc) → Live(inc')`.

  Between steps 2 and 3, requests by name are refused retryably.
- **Fork to a new name:** a create whose genesis is the fork (section 6.7).
- **Cross-cell and pool moves** change no binding. The incarnation stays the same; only routes and segments move.

**What follows.**
- Renewal, failover, wake and serving never read the registry.
- A node still serving a dropped incarnation is fenced by `End` at the keepers. A fresh read sees `End` through the linearizable head. A Λ-dependent read stops within Λ.
- Fork lineage is durable in the parent's log (`Fork` record), not only in the registry.

---

## 11. Admission, fairness and scaling

*Detail: README §B.6.*

### 11.1 One refusal vocabulary

The tenant sees exactly one overload class: `rtdb/overloaded{dimension}`. It is raised before any effect, with no charge. The dimensions are:
- awake state;
- wakes in flight;
- forks and fork scope;
- connections;
- issue rate;
- share streams and share bytes;
- unflushed bytes;
- compaction backlog;
- I/O lane.

`HolderActive` and a pending causal read are retryable. Keeper `Busy` and `Full` are backstops only.

**The nesting law.** `limits_nested(cfg)` is checked when configuration loads. It requires:
- `K·U + overhead ≤ the stream quota`;
- RTDB's share limits at or below the keepers';
- node awake-state accounting that includes `U`, the cache share and the top page;
- a positive reserved replay lane.

**What the law buys.** A keeper backstop fires only on misconfiguration. Every refusal a tenant sees is RTDB-typed and comes before any effect. (EG19)

### 11.2 One fair-share key

Deficit round-robin runs over the share key, then over the database, at three places:
- the node I/O lane;
- query admission;
- keeper rounds.

Keepers read the share key from the request. Within its share, a tenant is delayed only by its own load.

### 11.3 One decider per count

Every tier publishes `utilization = max over its dimensions of use ÷ limit` and scales by target tracking on it.

| Tier | Decider | Scale-in guard |
| --- | --- | --- |
| Nodes (per pool) | ECS target tracking. The placer drains only when desired < running | Task protection while holding |
| Workers (per pool) | ECS target tracking | Stop only between jobs; cooldown |
| Keepers | Pool manager per journal, with hysteresis | Protection until drained |
| Routers, issuers | ECS target tracking | None needed |
| Placers | Fixed count | — |

**Deploys.** Nodes record their task-definition revision. The placer drains nodes on an old revision, at the `moves` rate. (EG23)

**Zone headroom.** The node target leaves enough headroom that the nodes in two zones can absorb the third zone's holdings.

---

## 12. Time

**System time strictly increases per database.**
- Each batch's time is assigned from the previous batch's time, with a 1 µs tick and a bounded lead.
- `t_through` is certified in the root. (EG9)

**Signed time.** It comes from the region anchor journal and any verified data-journal ensemble in the region's anchor set. A verifier accepts `f + 1` members of any of them. (EG20)

**The only timing laws.**

| Law | What it bounds | Kind |
| --- | --- | --- |
| Λ (serving lease) | How long a node may answer reads that depend on its current view, and closure beyond the model | Safety, by `lease::valid` |
| `δ` | Erasure visibility: views admitted before an erasure answer until `δ_e`, then refuse | Safety |
| `stamp` | Signed time from keeper ensembles | Safety |
| `q_W` (keeper-local guard) | Minimum quiet before a guarded takeover; minimum spacing of takeovers | Safety, local to each keeper |
| `T_cert` | How long a removed node can still claim in its old pool; how long nodes serve through an issuer outage | Exposure and liveness; the epoch still fences |
| Object-loglet version guard | Quiet before claiming an object-storage segment | Safety, claimer-local |

Everything else is liveness or policy and decides nothing: deadline `due`, member `expire_at`, activation and exclusion windows, `w_serve`. (EG22)

---

## 13. Cells and regions

- **A cell bounds the failures of the processes we run.** It does not bound failures of the regional managed services: object storage, the route, member, deadline and name tables, KMS and STS. Their outage is a stated region-wide limit, never a safety premise. (EA16)
- **Data journals are cell-scoped.** The anchor journal and the name registry are region-scoped, and neither is on the write path.
- **A cross-cell move:**
  1. release in the source cell;
  2. claim in the target cell, by a node whose certificate is inside a `writer_scope` covering it. The move first extends the segment with the target cell's scope;
  3. extend onto the target cell's journal.

  Identity, positions and tokens do not change. (EG15)
- **Creating a cell is an owner step** until W12-2. (OD-OPS1)

---

## 14. What stops when something is down

| Down | Commits on awake databases | Reads | Failover | Wake, planned move | Create, drop, fork, restore |
| --- | --- | --- | --- | --- | --- |
| One keeper of a segment | Continue | Continue | Continue | Continue | Continue |
| Two keepers of a three-voter segment | Stop for that segment's databases until an extend restores a majority. Archived positions are safe | Files and archive continue; the tail is unavailable | Stops for them | Stops for them | Continue for others |
| Object storage | Continue until `U` refuses (`Overloaded`) | Cold reads stop | Install stops | Stop | Stop |
| Route store or placer | Continue | Continue from router caches | Continues | Stop | Stop |
| Issuer or KMS of the cell | Continue until certificates expire (hours) | Same | Same | Same | Same |
| Name registry | Continue | Continue | Continue | Continue for known names | Stop |
| A node | Its databases fail over (section 7.3) | Other `servers` continue | — | Continue | Continue |
| A zone | Data segments keep 2 of 3 and are extended back to 3 | Continue | Continue | Continue, within headroom | Continue |

---

## 15. Stated limits and what is not in this design

- **One writer per database.** One database's write rate is bounded by one holder and one quorum log. Beyond that, applications shard by key across databases.
  - The only hook is an **optional per-table locality key**. It changes only how entity ids are built (`prefix ‖ hash`), and it is used only by a later step (D11 step 2).
  - Partitioned ordering inside one database is not in this design.
- **The quorum log on local NVMe is the cost floor.** Three voters per data segment, with object-storage logs for parked and low-rate databases.
- **Isolation is per pool, not per database.** A compromised node reaches its pool's databases. Dedicated pools are the remedy for tenants that need more.
- **Three voters accept a narrow window.** Acknowledged but unarchived data can be lost if a zone is lost and one more keeper fails within seconds. `ack_after_archive` closes it per database.
- **Regional managed services are shared fate** (section 13).
- **Counts, budgets and latencies are not gates.** Structural properties are gates: no cost grows with data size, and the simulation passes every fault class with no failing seed. Numbers are measured only.

---

## 16. Decisions and open proposals

### 16.1 Owner decisions of 2026-12-03

| Id | Decision | Replaces |
| --- | --- | --- |
| **OD-SP1** | **Write authorization is a fact in the log.** Node certificates name node, cell, pool and role, never a database. A genesis carries `writer_scope` and `reader_scope`. The keepers record the claimer's key digest in the tenure and accept writer requests only from that key. The issuer is off the request path | Route-gated holder leaves; `Genesis.{writer, reader}` principals; issuer reads of the route store; `V_view`; the in-memory intermediate |
| **OD-SP2** | **The standby is a warm hint with no rights.** Any node in `writer_scope` may make a guarded claim, and the keepers decide. Routers fall back to rendezvous order over the pool's members | The standby write leaf (OD-U1, J2) |
| **OD-SP3** | **No binder. Names are a lifecycle registry; incarnations are fenced by `End`.** At most one incarnation of a name has an un-`End`ed log. Renewal, failover, wake and serving never read the binding | The binder, activation shard streams, `Bind`, the region control journal for activation (J19, OD-U3, OD-EG6/U2) |
| **OD-SP4** | **Three voters (1/1/1) for data journals; five (2/2/1) for the region anchor journal.** Immediate extend after a keeper loss. Per-database `ack_after_archive`. Five for data only for a measured target | OD-EG2 (five voters for data) |

**Basis.** These follow how established systems separate identity, authority and isolation:
- **Authority is the log's own term or epoch, never a credential:** Neon safekeeper terms, FoundationDB generations, Aurora volume epochs.
- **Identity is a per-node certificate independent of workload:** CockroachDB node and per-tenant certificates, checked at storage.
- **Ids are never reused, and name maps are touched only by lifecycle operations:** CockroachDB descriptor ids, Neon tenant and timeline ids.
- **Replication is three copies for data and five for what everything depends on:** CockroachDB defaults and system ranges, Neon safekeepers, Kafka.

Sources: `docs/research/`.

### 16.2 Clauses overridden by OD-SP1 to OD-SP4

These override the README and annexes until those files are revised:
- **README §0.1:**
  - J2 (standby write leaf);
  - J3 (issuer `GetItem` per issue, `V_view`);
  - J10 (`Genesis.{writer, reader}` holder principals → scopes);
  - J18's principal set (`Ctx.principal = genesis.writer` → tenure key and scope);
  - J19 (binder);
  - J20 (intermediates; leaves per database);
  - J23 (grant signed by the installing leaf → by the tenure's writer key).
- **README §0.3:** isolation root, which is now the pool scope; the name binding is added as an authority over lifecycle only.
- **README §A.2:**
  - EG1's activation-append clause → section 10.4;
  - EG2's data-plane dependencies → section 2.3 and section 14;
  - EG3's standby clause → section 7.3;
  - EG11 → section 5.4;
  - EG16 → section 10.3;
  - EG17 → section 10.1;
  - EG14's wake dependencies → section 8.
- **README §B:**
  - §B.1's Access and Activation kernels: `issue` names nodes, not databases, and `bind_scope` is deleted;
  - §B.2's `standby` as a leaf holder and the issuer as a reader;
  - §B.3's `Bind` step and standby rights;
  - §B.5's wake steps for leaves, storage sessions and the binder;
  - §B.6's binder and issuer-per-leaf rows.
- **README §F:** OD-EG2, OD-U1, OD-LR1 as amended by J2, OD-U3, OD-EG6/U2, OD-SC2 as amended.
- **README §H:** re-planned on 2026-12-03. EG-W5 (W5-2, W5-4, W5-8), EG-W7, EG-W8, EG-W9 (W9-3), EG-W11 (W11-2) and EG-W12 (W12-1) now implement OD-SP1 to OD-SP4, with new gates G-SP1 to G-SP4 (README §D.3), controls NC-SP* (§D.4) and fault classes FC-REGISTRY and FC-ZONE+1 (§D.5).
- **Annex 4** (`4-liveness-routing-and-reads.md`): B4's original "any deterministic candidate claims" (OD-LR1) is restored, with the standby as the first candidate.
- **Annex 5** (`5-security-tenancy-and-elastic-cells.md`): IS1–IS4, leaves per `(d, inc, mode)`, `Bind`, the issuer's activation-stream role, per-incarnation storage sessions → pool sessions.
- **Annex 2** (`2-log-segments-and-keeper-pool.md`): `Genesis.{writer, readers}` → scopes; OS-L1 placement 2/2/1 → 1/1/1 for data journals.

### 16.3 Open proposals (not decided)

1. **Merge placer queues.** Keep `wake`, `failover` (now only for the rendezvous fallback) and `moves`. Fold `park`, `drain`, `marks`, `due` and `standby` into them as priorities. This affects sections 3, 7 and 8.

---

## 17. Map to the detail

| Topic | Guarantees | Annex | README |
| --- | --- | --- | --- |
| Principles, assumptions | EG1–EG23 | `00-guarantees.md` | §A |
| Readiness and whole-cell simulation | — | `1-readiness-and-simulation.md` | §D.5, EG-W1, EG-W2 |
| Segments, archive, keeper pool, backends | EG10–EG13, EG20, EG21 | `2-log-segments-and-keeper-pool.md` | §B.4, J5, J9, J11, J24 |
| Storage engine, forks, GC, erasure | EG5–EG7, EG9, EG18 | `3-storage-engine.md` | §B.4, J6, J14 |
| Tenure, failover, routing, reads | EG2–EG4, EG8 | `4-liveness-routing-and-reads.md` | §B.2, §B.3, J4, J12, J22 |
| Security, tenancy, cells, park and wake | EG14–EG17, EG19, EG23 | `5-security-tenancy-and-elastic-cells.md` | §B.5, §B.6, J7, J8, J21 |
| Lean, Verus, gates, controls | — | each annex §3–4 | §C, §D |
| Implementation order | — | each annex §7 | §H (re-planned for OD-SP1 to OD-SP4) |
| Owner decisions and steps | — | each annex §8 | §F, §G; `DECISIONS.md` |
