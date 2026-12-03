# RTDB Multi on Logkeeper: the endgame specification

2026-12-03. This file is the single readable statement of the endgame design.

## 0. How to read this

**What it is.**
- This file restates the decided design, `README.md` revision 2 and its applied decisions in `DECISIONS.md`, in one sequence and in plain terms.
- It adds no mechanism.
- Section 16 lists proposed changes that are not decided. Nothing above section 16 depends on them.

**Precedence.**
- Until the owner adopts this file, `README.md` decides, and any disagreement here is a defect in this file.
- Once the owner adopts it, this file decides. The README and the five annexes become detail that may refine this file but not contradict it. A change to the design is then a change to this file first.

**Where the detail lives.** Each section names its annex. The annexes hold the laws (Lean), the verified functions (Verus), the gates and the implementation steps. This file holds the shape, the sequences and the reasons.

**Words.**
- *Database* (`d`): one named, ordered history of batches.
- *Incarnation*: one life of a name, from create to drop. A recreated name is a new incarnation.
- *Holder*: the one node currently allowed to append to `d`'s log.
- *Keeper*: a process that stores log records on local NVMe and votes in quorums.
- *Cell*: a failure boundary for the processes we run: nodes, workers, routers, keepers, an issuer and a placer.
- *Region*: a set of cells sharing managed services (object storage, tables, KMS).

---

## 1. The system in one page

A database is a log, and the files on object storage are a cache of that log.

```text
 client ──TLS──► router ──(preamble, then spliced bytes)──► node (holder of d) ──append──► keepers (quorum, local NVMe)
                   │                                           │
                   │ route item (hint)                         ├── flush ──► object storage (Arrow LSM files, catalog pages)
                   ▼                                           │
                 route store ◄── placer (only writer)          └── jobs ──► workers (compaction, flush from the log)

 readers on any node: catalog pages + files + a log slice ──► exact answer at a cut
```

- **Writes.** One holder per database takes a batch, assigns its time, resolves it against current state, and appends it to the database's log on the keepers. A quorum acknowledgement is the commit.
- **Storage.** The holder keeps only recent, not-yet-flushed rows in memory. A flush writes them as files to object storage. Then it appends an `Announce` record naming the new storage root, and trims the log behind it. Workers merge files.
- **Reads.** Any node can answer a read at a cut by combining the files under a root with the log after that root.
- **Authority.** Only the log decides who may write. Placement, routes, member rows and every other record are hints. A wrong hint can delay a request or make it retry. It cannot make it wrong.
- **Idle databases.** A database with no traffic parks. It then costs its bytes and nothing else: no process, no timer, no lease.
- **Scaling.** Nodes, workers, routers and keepers scale independently. Each count has exactly one decider.

**Scope.** One writer per database is a stated limit. Scaling beyond one writer is application-level sharding by default. The only data-model hook is an optional per-table locality key (section 15).

---

## 2. Principles

Every mechanism below follows from these. A proposed change that breaks one of them is a change to this section first.

1. **One write authority.** Batches of `d` commit only under the newest sealed writer tenure of `d`'s log. Keepers enforce this with epochs. Nothing else decides it. (EG1)
2. **Everything else is a hint.** Routes, member rows, deadline items, preamble verdicts and successor hints may be absent, stale, duplicated or wrong. They cost time, never correctness. (EG4, A-hint)
3. **Serving does not depend on the control plane.** No node stops, releases or refuses a holding because a control service is down, slow, or says the node is dead. A writer leaves only when it is fenced, releases, ends the stream, or detects a regression. (EG2)
4. **Bounded by configuration, never by data.** Holder memory, keeper state per stream, failover time, wake time and fork cost do not grow with database size or history length. (EG3, EG5, EG13, EG14)
5. **Storage is a fold of the log.** What a database's files mean is decided by records in its log. Workers propose; the holder accepts by appending. Every object write is create-only. (EG6)
6. **Clocks decide no safety outside named timing laws.** Section 12 lists those laws. Every other timer is liveness or policy. (EG22)
7. **Refuse before any effect.** Every overload is a typed refusal that comes before any append, charge or side effect. (EG19)
8. **No step of normal operation needs a human.** Deploys, scale-in, keeper replacement, rebalancing and recovery from a wedged node complete on their own. (EG23)

---

## 3. Components

| Component | State it owns | Scaled by | Its failure means |
| --- | --- | --- | --- |
| **Keeper** (Logkeeper) | Log segments on local NVMe; per-keeper `create_floor` | The pool manager of its journal, on keeper utilization | Segments on it run on the rest of their quorum; the custodian extends them onto other keepers |
| **Node** (RTDB) | Holdings: a live index, caches, leaves. No durable state | ECS target tracking on node utilization | Its databases fail over through the log guard (section 7) |
| **Worker** | None (one job at a time) | ECS target tracking on worker utilization | The job is lost or duplicated; a stale result is refused |
| **Router** | A bounded route cache | ECS target tracking on connections and bytes | Clients reconnect through another router |
| **Placer** (per cell, plus one per region) | Nothing beyond the route store; rate-limited queues `wake`, `failover`, `standby`, `park`, `moves`, `drain`, `marks`, `due` | Fixed count; work is bounded by queue rates | No new wakes, planned moves or standby picks. Serving continues |
| **Issuer** (per cell, plus one per region) | A short-lived in-memory intermediate certificate; a bounded view cache | ECS target tracking on issue rate | No new leaves. Existing leaves serve until they expire |
| **Binder** (per activation shard) | Holds the shard's activation stream like a database | As nodes | Create, fork and restore for that shard's names wait. Reads that need the binding wait after Λ |
| **Route store** (managed table) | One route item per database | Managed | Routers serve from cache. Issuer renewals continue for `V_view` |
| **Members and deadline tables** (managed) | Node rows; armed obligations of parked databases | Managed | Placement uses stale candidates. Deadlines fire late (`Overdue`) |
| **Object storage** | Files, catalog pages, ledgers, log archive | Managed | Flushes and cold reads stop. Commits continue until the unflushed budget `U` refuses |
| **KMS** (per scope) | The CA key of each issuer scope | Managed | Issuers cannot rotate intermediates. Existing leaves serve until they expire |

---

## 4. Authority, hints and timing

There are exactly two authorities. One isolation root decides who may try. Everything else is a hint or a timer.

| Term | Kind | What it decides | Enforced by |
| --- | --- | --- | --- |
| **Log epoch and tenure** | Authority | Who may append to, trim, extend or end a stream, across every segment of the log | Keepers (epoch floor); on an object-storage backend, the conditional commit |
| **Storage root** | Authority | What a database's files are: the newest `Announce` and the `Publish` records in the log, and the reclamation ledger fenced by the installed epoch | The fold (`admit`), the catalog's `publish`, create-only writes, signed deletion grants |
| **Isolation root** | Not an authority | Which processes may hold credentials for `(d, inc)`: the route item's `preferred`, `standby` and `servers`, through the cell's issuer | Keepers (principal), key service, object-store session policy, binder |
| **Timers** | Timing | Λ, leaf lifetime, `q_W`, `w_serve`, `V_view`, activation and exclusion windows (section 12) | Each by its own law |
| **Hints** | Neither | Route items, member rows, deadline items, per-segment hint objects, `NotHolder` successors, preamble verdicts, share key | Nothing. A wrong hint delays, refuses retryably, or ends `unknown` |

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
- `Touch`.

---

## 5. The log (Logkeeper)

*Detail: annex 2, `2-log-segments-and-keeper-pool.md`; README §B.4.*

### 5.1 A virtual log of segments

A database's log is a **virtual log**: a chain of segments.

- **A segment is an ordinary Logkeeper stream.** Its genesis fixes four things for its whole life:
  - its ensemble (which keepers);
  - its parameters (including quota and wire format);
  - its backend (keepers or object storage);
  - its writer and reader principals.
- **Records carry virtual positions.** A segment numbers its records from `base + 1`, so positions run on across segments.
- **A segment ends with at most one terminal record:**
  - `End`: the log is over;
  - `Extend{next}`: carries the full genesis of the successor segment, which continues the log.
- **The log's identity never changes.** The log id is the first segment's stream id. Extends, backend changes, journal changes and cell moves leave it alone. So positions, digests, tokens and cursors survive every move. (EG15)
- **The signed history is per segment, joined by links.** Each segment has its own Merkle tree over virtual positions, and the trees are joined by signed `Extend` links. (EG10)

### 5.2 Writing and sealing

- **Commit.** A batch commits when a quorum of the segment's ensemble has it.
- **Fencing.** A new writer takes over by sealing. It runs a promise round at a higher epoch on a quorum. That fences the old writer, and the newest committed prefix becomes its starting point.
- **Chain seal.** Sealing a virtual log means sealing its current tail segment. The sealer finds the tail by walking from a **witnessed hint**:
  - A member of a successor segment creates a create-only hint object in the archive once that segment holds a committed entry.
  - A segment whose keepers hold an accepted entry is on the chain, because records reach a successor only after its `Extend` is chosen. So the walk needs no signature checks.
  - Its cost depends only on the extends since that hint, never on history length. (EG10)

### 5.3 Seal-and-extend replaces live reconfiguration

Membership never changes inside a segment. Every change is an extend:
1. freeze writes;
2. run `Join` and `Promise` on the successor's ensemble, pipelined;
3. commit `Extend{next}` on the current segment;
4. the first accept on the successor carries the seal.

**What it is used for:**
- replacing a lost or draining keeper;
- moving off an overloaded keeper;
- moving to another journal or cell;
- parking onto the object-storage backend.

**Migration.** The existing live reconfiguration (`Reconfigure`, `StartMove`) stays wired until the custodian that drives `StartExtend` lands, then it is deleted (W6-6, then W6-9).

### 5.4 Quorum and placement

- **Default ensemble.** Five voters placed 2/2/1 across three zones. A commit needs three of them. (EG11, OD-EG2)
- **One-keeper zone lost.** Four of five remain, so one further keeper may fail.
- **Two-keeper zone lost.** Three of five remain. The majority holds, but no further keeper may fail until the zone returns or an extend restores redundancy.

### 5.5 Trim, archive and forgetting

**The order for one database.** Each step is enabled by the one before it:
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

**The invariant.** A forgotten segment lies below the older recovery root. So no install, replay or backward read ever needs it.

**Keeper state per stream is bounded.** It is the unflushed tail, at most `K·U` plus overhead, which fits the stream's quota. It never grows with history. (EG13)

**Majority loss.** Positions covered by a confirmed archive survive the loss of every keeper of their segment. Positions above the archive cut are lost only if a majority is lost. That is a bounded, declared loss. (EG13)

### 5.6 Keepers manage themselves

- **One pool manager per journal.** It replaces lost keepers and drains overloaded ones by extending segments away from them. (EG12)
- **Drain.** The keeper records `Retire`, then raises its `create_floor`, so no new segment can include it.
- **No moves on roster changes.** Segments move only off a keeper that breaches a per-keeper limit. Adding a keeper moves nothing.
- **The custodian.** It keeps parked databases' head segments sealable. It acts on events (a `Retire` or a loss), never on per-stream timers.

### 5.7 Journals and backends

- **Journals.** A journal is a keeper pool.
  - Data streams live on their own cell's journals.
  - Activation shard streams live on a region control journal.
  - A database's journal is chosen only when a segment is created. Adding journals or keepers never moves an existing segment. (J9)
- **One backend contract.** Every log backend meets it. (EG21)
  - The keeper backend is the default.
  - An object-storage backend (a loglet) is the same keeper step with one voter, guarded by object versions. It is used for parked or low-rate databases, when OD-EG7 lands.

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
| Catalog top page and page cache | The database's share of node `cache_bytes` |
| Block cache (RAM, optional NVMe tier) | Node `cache_bytes` |
| Level-0 files per table | `max_l0` |
| Batch times, receipts | None in memory: system tables |

No row depends on total data or history length. (EG5)

**Admission.** `admit_bytes` runs before time assignment, any append, any write and any charge. It refuses `Overloaded{UnannouncedBytes}` when `U` would be exceeded, and `Overloaded{CompactionBacklog}` when a touched table has too many level-0 files. After an admission, the batch's memory is reserved, so a committed batch never fails for memory.

### 6.3 Flush cut and `Announce`

A **flush cut** at position `hi` runs when policy decides (bytes, history age, park or fork):
1. freeze the live index at `hi`;
2. for each table written since its last flush, write level-0 files equal to the rows of `(flushed, hi]`. The holder writes them from the frozen live index, or a worker writes them from the log;
3. append one `Publish{tail = (flushed, hi], outputs}` per table;
4. append `Announce{through = hi, root = top catalog page digest, σ_cat, keys, t_through}`;
5. trim (section 5.5).

**Image completeness.** An `Announce` is admitted only if every table is flushed up to its last write. Recovery from `through + 1` therefore never misses rows.

**No whole-database image exists.** A flush writes only what was absorbed since the last one. An `Announce` rewrites only the changed catalog pages.

### 6.4 Files, catalog and lookups

- **Files.**
  - Arrow files on object storage, partitioned by entity-id prefix.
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
2. A worker reads the files under the root at the job's base and merges them.
3. The worker writes create-only outputs and submits a `Publish`.
4. The holder checks the publication against the current catalog, then appends it, or refuses it.

A stale or duplicated worker only wastes work. A fenced holder's outputs never become reachable. (EG6)

### 6.6 Reads

- **At the head:** the live index plus the current catalog.
- **At an old cut `c`, on any node:**
  - resolve the time of `c` from the batch-times table;
  - scan catalog pages under a root at or below `c`;
  - add the log slice `(root.through, c]` from any segment member or the archive.

  No per-cut snapshot is built.
- **Fresh reads.** A fresh read's cut is the linearizable head, read after admission, on any node. (EG8)
- **Λ-dependent reads.** A read that depends on the node's current view is answered only within Λ (section 12).
- **Query memory.** It reserves from the node budget. Sorts, groupings and joins spill to local disk or refuse `Overloaded`.

### 6.7 Forks

A fork at cut `s` of parent `P`:
1. ensures an `Announce` with `through = s`, flushing or waking `P` if needed;
2. appends `Fork{child, s}` to `P`'s log;
3. gives the child a genesis whose image is `P`'s top-page digest.

No object is copied, so a fork costs the same for every parent. (EG7)

**Releasing the parent's files.** Release is by pull. The child records in its own ledger which of its ancestors' names it still reaches. `P`'s collector reads that, and ends the fork root when the set is empty. The child never writes `P`'s ledger.

### 6.8 Garbage collection

The collector runs inside the current holder. It deletes an object only when all three hold: (EG6, J23)
1. the deletion grant names the holder's own installed epoch;
2. the grant is signed by the leaf that installed that epoch;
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

*Detail: annex 4, `4-liveness-routing-and-reads.md`; README §B.3.*

### 7.1 Claiming

A node becomes holder by a **claim**: a sealing round on the keepers at a higher epoch. There are two kinds:

- **Unguarded claim**, `Claim{None, expect: p}`. Used after a release or a park, when the previous holder `p` left on purpose. It succeeds at once.
- **Guarded claim**, `Claim{Quiet{q_W}}`. Used when the holder may still be alive.
  - Each keeper grants it only if it has seen no activity from the current holder for `q_W`, and it decides that atomically with the promise.
  - Otherwise it refuses `Active{quiet_ms}`.
  - Guarded takeovers of one stream are at least `q_W` apart at every keeper, so one database cannot flap between nodes.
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

A control service error, a credential error or a missing route never makes it leave. (EG2, S-AUTH)

**Gray failure.** The serving pipeline is wedged while maintenance still runs. Recovery takes two steps (J22):
1. **The holder releases.** If admitted work for `d` makes no progress for `w_serve`, the holder releases `d`. Its keeper activity stopped with the pipeline, so the guard opens after `q_W` anyway.
2. **The node exits.** A node whose watchdog fired for every holding, and that still cannot serve, exits non-zero.

### 7.3 Unplanned failover

Each database has a `preferred` holder and one `standby` in another zone. Both already hold write leaves.

1. **The trigger.** Any of these starts it:
   - the router cannot reach `preferred`;
   - `preferred` answers `NotHolder{None}`;
   - a reader answers `NotServing{stalled}`.
2. **The router sends `Activate{d}` to the standby.**
3. **The standby checks before it claims.** It checks its own path to `preferred` (two-path evidence), admits the wake, reads the binding through the binder, and makes a guarded claim.
4. **The keepers decide.** They grant it, or refuse `Active`, which means the holder was not dead. The router then backs off, and the tenant sees nothing.
5. **On a grant, the standby catches up.** It installs from the newest `Announce`, catches up through the log tail, becomes `Writable`, and serves.
6. **The placer records it.** The standby reports `Held` to the placer. The placer records `preferred := standby` and picks a new standby, never the displaced node within the exclusion window.

**Fallback.** With no standby, or an overloaded one, the router queues `failover(d)` at the placer, which picks a candidate. This path needs the placer and the route store.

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
4. **Release.** The placer marks the route item `parked`. `preferred` stays as an affinity hint, and the standby is cleared.
5. **Drop node resources.** Leaves, storage sessions, caches and key handles are dropped.

**While parked.**
- **Nothing acts periodically for `d`.** (EG14)
- **Keeper state.** Its only keeper state is the head segment: its seal state, frontier and links.
- **Keeper loss.** The custodian extends the head segment away from a lost or draining keeper, so it always stays sealable.
- **Obligations without demand.** Things like a scheduled expiry are deadline items.

**Wake.** A router miss, a request to a parked item, or a due deadline item queues `wake(d)`.
1. **Pick a node.** The placer picks one by measured headroom. The node admits the wake.
2. **Record the route.** The placer records `{preferred, standby, placed}`.
3. **Credentials.** The node obtains a write leaf and a storage session.
4. **Claim.** It makes an unguarded claim. The chain seal walks only the extends since the park.
5. **Install and catch up.** It installs from the top catalog page only, and catches up over the two-record tail.
6. **Serve.**

Wake time does not depend on data size. Wakes are admitted and rate-limited by the placer's `wake` queue.

**Stated limit.** Wake depends on these services, and parked databases stay parked while any of them is down:
- the cell placer;
- the route store;
- the issuer;
- KMS;
- STS;
- the binder of the database's shard.

---

## 9. Routing and serving reads

*Detail: annex 4; README §B.2, J3, J4.*

### 9.1 The route item

```text
Route := { name, incarnation_hint, cell, state: Placed | Parked,
           preferred, standby, servers, share, intent, version, updated_at }
```

**Who writes it.**
- The placer writes every attribute except `intent`, conditionally on `version`.
- Operators write only `intent`.
- Nodes, routers, issuers and keepers write nothing.

**It never holds the binding.**

**Who reads it.** Each reads one item at a time. Nothing scans the table, and there is no change feed. (EG4, J3)
- **Routers:** a bounded lazy cache, read on a miss or a non-`Accept` verdict.
- **The issuer:** one consistent read per issue or renewal. On a store error it may reuse its last view for up to `V_view`.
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
   - `NotServing`.
4. **It splices the bytes** after `Accept`.

**The node keeps the security.** The preamble is a hint: a forged one only misroutes, because the node still terminates TLS with `d`'s leaf, or refuses.

### 9.3 Readers

- **Who serves reads.** Reads are served by the holder or by any node in `servers`. Read capacity grows with `servers`. (EG8)
- **Exact reads are exact everywhere.** Any routed reader answers exactly the state at the cut, or refuses.
- **Tokens and fresh reads.** A token is a floor. A fresh read takes the linearizable head after admission.

---

## 10. Identity and security

*Detail: annex 5, `5-security-tenancy-and-elastic-cells.md`; README J10, J19, J20, J23.*

### 10.1 One root, no shared secret

- **mTLS everywhere**, under one regional root. (EG17)
- **Holder leaves** certify the node's own key and name `(d, inc, mode)`, where `mode` is write, read or work.
  - Leaves are issued only to the nodes the route item names: `preferred` and `standby` for write; those plus `servers` for read.
  - A work leaf needs a job grant signed under a write leaf.
- **Per-incarnation storage sessions** limit object-storage access to that incarnation's prefixes.
- **The limit of a compromise.** A compromised node reaches only the databases routed to it.

### 10.2 The issuer

- **One issuer service per cell,** plus one in region scope for binder and region-placer leaves.
- **Each scope has its own KMS-held subordinate CA.**
- **Leaves are signed locally.** An issuer task signs leaves with a short-lived in-memory intermediate. So KMS is called once per rotation, not once per leaf.
- **A credential error never ends a tenure.** A holder whose renewal fails keeps serving until its leaf expires.

### 10.3 Per-stream authority at keepers

- **Writes.** A keeper admits writer requests only when the presented principal equals the segment genesis's `writer`: the holder write principal of `(d, inc)`.
- **Reads.** It serves reads only to `writer`, `reader` or the repairer.
- **Process identity.** `ctx.identity` stays the process identity.
- **Extends.** `Extend` preserves both principals. (EG16)

### 10.4 The binder (activation binding)

**What it is.** The **activation binding** says which incarnation a name currently denotes. It changes only on create, fork, restore, drop and cross-cell moves.

**Where it lives.** The binding is kept in sharded activation streams on the region control journal.

**How the shards are held.** Each shard is held exactly like a database:
- a route item `~activation/<shard>`;
- a preferred and a standby **binder**;
- the same claim and tenure laws.

**What it answers.** A binder answers `Bind{d}` only for the database named by the caller's leaf. It reads at a linearizable cut taken after the request arrived. Lease renewal reads the binding this way.

**Stated limit.** Create, fork, restore and binding renewal for a shard's names wait while that shard has no holder.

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

**What the law buys.** A keeper backstop fires only on misconfiguration. Every refusal a tenant sees is RTDB-typed and precedes any effect. (EG19)

### 11.2 One fair-share key

Deficit round-robin runs over the share key, then over the database, at three places:
- the node I/O lane;
- query admission;
- keeper rounds.

Within its share, a tenant is delayed only by its own load.

### 11.3 One decider per count

Every tier publishes `utilization = max over its dimensions of use ÷ limit` and scales by target tracking on that value.

| Tier | Decider | Scale-in guard |
| --- | --- | --- |
| Nodes | ECS target tracking. The placer drains only when desired < running | Task protection while holding |
| Workers | ECS target tracking | Stop only between jobs; cooldown |
| Keepers | Pool manager per journal, with hysteresis | Protection until drained |
| Routers, issuers | ECS target tracking | None needed |
| Binders | As nodes | Task protection while holding |
| Placers | Fixed count | — |

**Deploys.** Nodes record their task-definition revision. The placer's `drain` queue drains nodes on an old revision, at the `moves` rate. (EG23, J21)

**Zone headroom.** The node target leaves enough headroom that the nodes in two zones absorb the third zone's holdings.

---

## 12. Time

**System time strictly increases per database.**
- Each batch's time is assigned from the previous batch's time, with a 1 µs tick and a bounded lead.
- `t_through` is certified in the root. (EG9)

**Signed time does not depend on a database's backend.** A verifier accepts `f + 1` members of any verified ensemble in the region's anchor set. (EG20)

**The only timing laws.**

| Law | What it bounds | Kind |
| --- | --- | --- |
| Λ (serving lease) | How long a node may answer reads that depend on its current view, and closure beyond the model | Safety, by `lease::valid` |
| `δ` | Erasure visibility: views admitted before an erasure answer until `δ_e`, then refuse | Safety |
| `stamp` | Signed time from keeper ensembles | Safety |
| `q_W` (keeper-local guard) | Minimum quiet before a guarded takeover; minimum spacing of takeovers | Safety, local to each keeper |
| Leaf lifetime, `V_view + T_leaf` | How long a displaced node keeps credentials | Exposure only; the epoch still fences it |
| Intermediate lifetime | How long a stolen issuer intermediate is usable | Exposure only |
| Object-loglet version guard | Quiet before claiming an object-storage segment | Safety, claimer-local |

Everything else is liveness or policy and decides nothing: deadline `due`, member `expire_at`, activation and exclusion windows, `w_serve` and `V_view`. (EG22)

---

## 13. Cells and regions

- **A cell bounds the failures of the processes we run.** It does not bound failures of the regional managed services: object storage, the route, member and deadline tables, KMS and STS. Their outage is a stated region-wide limit, never a safety premise. (EA16)
- **Data journals are cell-scoped. Activation shards are region-scoped** (section 5.7).
- **A cross-cell move:**
  1. release in the source cell;
  2. claim in the target cell, with a leaf from the target cell's issuer;
  3. extend onto the target cell's journal.

  Identity, positions and tokens do not change. (EG15)
- **Creating a cell is an owner step** until W12-2. (OD-OPS1)

---

## 14. What stops when something is down

This is the dependency table the design commits to.

| Down | Commits on awake databases | Reads | Failover | Wake, create, fork, planned move |
| --- | --- | --- | --- | --- |
| A keeper (minority) | Continue | Continue | Continue | Continue |
| A keeper majority of a segment | Stop for that segment's databases | Files and archive continue; the tail is unavailable | Stops for them | Stops for them |
| Object storage | Continue until `U` refuses (`Overloaded`) | Cold reads stop | Install stops | Stop |
| Route store | Continue | Continue from router caches | Standby path continues; fallback stops | Stop |
| Placer | Continue | Continue | Standby path continues; fallback stops | Stop |
| Issuer or KMS of the cell | Continue until leaves expire | Continue until leaves expire | Continues while the standby's leaf is valid | Stop |
| Binder of `d`'s shard | Continue | Λ-dependent reads stop after Λ | Stops (the standby reads the binding) | Create, fork, restore stop for that shard |
| A node | Its databases fail over (section 7.3) | Other `servers` continue | — | Continue |
| A zone | Keepers keep a majority (5 as 2/2/1); standbys in other zones take over | Continue | Continue | Continue, within headroom |

---

## 15. Stated limits and what is not in this design

- **One writer per database.** One database's write rate is bounded by one holder and one quorum log. Beyond that, applications shard by key across databases. The only hook is an **optional per-table locality key**. It changes only how entity ids are built (`prefix ‖ hash`), and it is used only by a later step (D11 step 2). Partitioned ordering inside one database is not in this design.
- **The quorum log on local NVMe is the cost floor.** The object-storage backend lowers it for parked and low-rate databases. It does not replace keepers for hot ones.
- **Regional managed services are shared fate** (section 13).
- **Two nodes per database hold write rights** (`preferred` and `standby`). This is the cost of failover that survives a control-plane outage.
- **Counts, budgets and latencies are not gates.** Structural properties are gates: no cost grows with data size, and the simulation passes every fault class with no failing seed. Numbers are measured only.

---

## 16. Open proposals (not decided)

These come from the design review of 2026-12-03. Each would change the sections named. None is applied above.

1. **Put write authorization in the log, not in the issuer.**
   - *How:* a claimer presents its long-lived node key. The keepers record its digest in the sealed tenure. Later appends must come from that key. The issuer then certifies node identities only, and is off the request path.
   - *What it removes:*
     - the issuer, KMS and route-store rows of section 14's write path;
     - route-gated issuance (10.1);
     - `V_view` (12).
   - *Sections affected:* 3, 10, 12, 14.
2. **Drop the standby's pre-issued write leaf.**
   - *Why:* it exists only because issuance is route-gated. With proposal 1, any candidate can make a guarded claim, and the keepers arbitrate. The router keeps a designated standby as a hint only.
   - *What it removes:* the "two writers' credentials per database" limit in section 15.
   - *Sections affected:* 7.3, 15.
3. **Take the binder out of renewal and failover.**
   - *How:* fence binding changes through the data stream. Dropping or replacing an incarnation `End`s its stream, so a holder of a dead incarnation is fenced by the keepers. Renewal and failover then never read the binding. A region name registry remains for create, drop, fork and restore only.
   - *Sections affected:* 7.3, 8, 10.4, 14.
4. **Use three voters by default instead of five (2/2/1).**
   - *Why:* losing a two-keeper zone leaves no further tolerance, as with three voters. Five costs about 1.67 times the keeper floor.
   - *How:* three voters, one per zone, plus an immediate extend after a loss, given a short tail and fast seal-and-extend. Five stays available per journal, for a measured durability target.
   - *Sections affected:* 5.4, 14.
5. **Merge placer queues.**
   - *How:* keep `wake`, `failover` and `moves`. Fold `park`, `drain`, `marks`, `due` and `standby` into them as priorities.
   - *Sections affected:* 3, 7, 8.

---

## 17. Map to the detail

| Topic | Guarantees | Annex | README |
| --- | --- | --- | --- |
| Principles, assumptions | EG1–EG23 | `00-guarantees.md` | §A |
| Readiness and whole-cell simulation | — | `1-readiness-and-simulation.md` | §D.5, EG-W1, EG-W2 |
| Segments, archive, keeper pool, backends | EG10–EG13, EG20, EG21 | `2-log-segments-and-keeper-pool.md` | §B.4, J5, J9, J11, J24 |
| Storage engine, forks, GC, erasure | EG5–EG7, EG9, EG18 | `3-storage-engine.md` | §B.4, J6, J14 |
| Tenure, failover, routing, reads | EG2–EG4, EG8 | `4-liveness-routing-and-reads.md` | §B.2, §B.3, J2–J4, J12, J22 |
| Security, tenancy, cells, park and wake | EG14–EG17, EG19, EG23 | `5-security-tenancy-and-elastic-cells.md` | §B.5, §B.6, J7, J8, J10, J19–J21, J23 |
| Lean, Verus, gates, controls | — | each annex §3–4 | §C, §D |
| Implementation order | — | each annex §7 | §H |
| Owner decisions and steps | — | each annex §8 | §F, §G; `DECISIONS.md` |
