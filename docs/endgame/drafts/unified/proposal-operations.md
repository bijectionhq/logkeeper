# Unified design proposal: the failure and operations lens

2026-12-03. Draft for the unified design pass. Not adopted. It does not change `SPEC.md`, which governs.

**Lens.** Start from what fails and from what must run with no human: process, host, zone, cell and region-service failures, gray failures, deploys, scale-in and scale-out, overload, and a parked fleet of millions of databases. Derive the primitives these force. Reject any primitive whose failure stops serving.

**Result in one paragraph.** Six primitives survive: the log (P1), create-only objects (P2), the fold (P3), one hint table (P4), one reconciler (P5) and node identity (P6). The lens adds three changes to the coordinator's proposal, each a deletion:
1. **Nothing on the request path waits on the reconciler or on a hint-table write.** Wake and failover become one composition, `activate`, run by the ingress and the candidate node. The placer's `wake`, `failover` and `standby` queues, the `Held` report and the placer as route writer are deleted. The stated limit "parked databases stay parked while the placer is down" (`SPEC.md:466`) goes away.
2. **A parked log leaves the keepers.** Park ends the head segment with a terminal that points at a create-only slot in object storage (a "dormant tail"). Parked databases then hold no keeper state, keeper loss never touches them, and the custodian is deleted.
3. **Deploys and scale-in are the node draining itself on `SIGTERM`.** The placer's `drain` queue, the deploy-revision drain and task protection are deleted.

The encryption-key service also folds into P2 plus the managed KMS (wrapped key generations are create-only objects; erasure deletes them under a grant).

---

## 1. Failure domains and what they force

Each row is a failure the system must survive without a human. The right column names the primitive that the failure forces, or says that none is forced.

| Failure | What must hold | Forced primitive |
| --- | --- | --- |
| A node dies with acknowledged writes in flight | No acknowledged write is lost; the old node cannot write after takeover | **P1 Log**: quorum commit off the node, and an epoch that fences |
| A node is alive but partitioned or wedged (gray) | Exactly one writer; no flapping | **P1**'s keeper-local quiet guard `q_W` (`src/stream/keeper/kernel.rs:351-365`, refusal `Active` at `:554-555`) |
| A keeper host dies (instance-store NVMe lost) | No acknowledged write lost; keeper state bounded | **P1** quorum, and **P2** as the bulk store so keepers hold only a short tail (`SPEC.md:206-223`) |
| A zone is lost | Commits continue; failover continues | P1 with one voter per zone (OD-SP4); node headroom across zones. No new primitive |
| A zone plus one more keeper of a segment | Bounded, declared loss | P1 archive to P2 (`SPEC.md:225`); see the holder-local rule in §6.3 |
| Any node must take over any database of its pool | The taker rebuilds the same state | **P3 Fold**: state is a pure function of root and log suffix |
| Clients must find the holder after it moved | Cheap routing, never wrong | **P4 Hint table** (or nothing: rendezvous plus `NotHolder` replies would be correct but slow) |
| A name is dropped and recreated | Old incarnation never serves the new name | P1 `End` plus P4's one non-hint invariant (at most one live incarnation per name) |
| An obligation is due with no client demand (erasure timeliness) | It runs eventually | P4 deadline rows plus **P5 Reconciler** to act on them (`4-liveness-routing-and-reads.md:52`, SO-L1 at `:118`) |
| Keepers are replaced, retired, upgraded | Nobody runs `repairer` by hand (`design-issues-2026-12-02.md:154-160`) | **P5** (pool policy) acting through P1 extends |
| A compromised node | Blast radius is its pool | **P6 Identity** with pool scope, checked by keepers (`SPEC.md:550-556`) |
| Region managed services down (S3, DynamoDB, KMS, STS) | Serving degrades, never becomes wrong | None. These are shared fate, stated limits (`SPEC.md:673`) |
| The control plane is down or slow | Serving continues (EG2) | **Forbids** a primitive on the request path that is not P1, P2, P3, P6 or a cached P4 read |
| A million databases parked | Cost is bytes only; nothing periodic | Forces "dormant tail" (§4.3): parked state in P2 only |

**Not forced by any failure, therefore not primitives:** the placer as a service, the router as a separate service, the standby as stored state, the custodian, the issuer as a service we build, the key service task, separate route, member, deadline and name tables, separate queues per verb.

---

## 2. The primitives

### P1 Log

| | |
| --- | --- |
| **Interface** | `create(genesis)`, `append(epoch, at, batch)`, `claim(epoch, guard ∈ {None, Quiet(q_W)})`, `release(epoch)`, `extend(epoch, next_genesis)`, `park(epoch, slot)` (new terminal, §4.3), `end(epoch, at)`, `trim(epoch, through)`, `head_lin()`, `read(range)`. Archived slices in P2 are its cold tier |
| **Law** | Exactly one tenure writes. Every authority over an incarnation (who writes, what its root is, that it ended) is a record in its log |
| **Liveness** | A majority of the tail segment's ensemble is reachable, and for a guarded claim the current tenure has been quiet for `q_W` at a majority |
| **Depends on** | Keepers (local NVMe), P6 (claimer certificate in `writer_scope`), P2 for archive and for the dormant slot |
| **Failure** | One keeper of a segment: nothing visible. Two of three: that segment stops until extended; archived positions are safe. Keeper slow: hidden by the quorum until two are slow |

Existing code: the keeper kernel already has the guard (`src/stream/keeper/kernel.rs:351-365`) and RTDB's port already has `claim`, `claim_guarded`, `end` and `head_lin` (`rtdb/rust/crates/tenure/src/port.rs:53-74`). Live reconfiguration (`src/stream/writer/reconfigure.rs:191`, `:278`) is deleted once extend lands, as `SPEC.md:184` says.

### P2 Create-only objects

| | |
| --- | --- |
| **Interface** | `put_if_absent(key, bytes)`, `get(key)`, `list(prefix)`, `delete(key, grant)` |
| **Law** | An object is never mutated. It is deleted only under a grant signed by the writer key of the current tenure of the incarnation that owns it (`SPEC.md:350-355`) |
| **Liveness** | Object storage available; the node's storage session valid |
| **Depends on** | S3; STS session scoped to the pool prefix (`SPEC.md:534`) |
| **Failure** | Flush, archive, install, cold reads and wake stop. Commits on awake databases continue until the unflushed budget `U` refuses `Overloaded{UnannouncedBytes}` |

Holds: data files, catalog pages, archive slices, segment hint objects, dormant slots (§4.3), fork markers, and **wrapped key generations** (§5, merge M7).

### P3 Fold

| | |
| --- | --- |
| **Interface** | `install(root) -> state`, `apply(state, record) -> state`, `read(state, cut)` |
| **Law** | The same root and the same suffix give the same state on any process |
| **Liveness** | None of its own: it is code. Its cost is bounded by configuration (`U`, top page, cache share; `SPEC.md:262-272`) |
| **Depends on** | P1 records and P2 objects as inputs |
| **Failure** | A bug is deterministic, so a record that crashes the fold crashes every node that installs it (a "poison record"). See §6.4 |

### P4 Hint table

One managed key-value table with conditional writes. Item kinds by key prefix:

| Key | Content | Written by | Condition | Kind |
| --- | --- | --- | --- | --- |
| `name#<name>` | `{incarnation, state: Live\|Dropping\|Dropped, pool, cell, lineage}` | Lifecycle operations only | Lifecycle state transition | **The one non-hint**: at most one `Live` incarnation per name |
| `route#<inc>` | `{epoch, holder, zone, state: Awake\|Parked, read_fanout}` | The holder of `inc` | `epoch ≥ stored epoch` | Hint |
| `member#<node>` | `{pool, cell, zone, addr, revision, utilization}`, TTL | The node itself | `boot` | Hint |
| `due#<bucket>#<inc>` | `{obligation, due_at}` | The holder that arms it | Create; delete on clear | Hint for correctness, needs no lost writes for timeliness (EA-L2, `4-liveness-routing-and-reads.md:116`) |
| `intent#<inc>` | Operator intent | Operators | Version | Hint |

| | |
| --- | --- |
| **Interface** | `get(key)`, `put_if(key, cond, value)`, `delete_if`, `query(due#<bucket>, ≤ now)` |
| **Law** | A wrong, stale or missing hint costs time, never correctness. The name item adds one invariant: at most one `Live` incarnation per name, and an incarnation's log is `End`ed before its name leaves `Live` or `Dropping` |
| **Liveness** | DynamoDB available in the region |
| **Depends on** | DynamoDB only |
| **Failure** | Serving continues from caches. Requests for names absent from the ingress cache are refused retryably. Lifecycle operations stop. Deadlines fire late (`Overdue`) |

The route item changes from `SPEC.md:476-478`: `standby` and `servers` are deleted (derived by rendezvous, §3.2), `preferred` becomes `holder`, and the writer is the holder, not the placer. An epoch condition makes the newest tenure win, so a fenced holder's late write is refused.

### P5 Reconciler

| | |
| --- | --- |
| **Interface** | `observe() -> facts` (P4 reads, P1 `head_lin`, ASG and ECS events); `plan(facts) -> actions` (pure); `act(action)` (idempotent, rate-limited) |
| **Law** | It acts only through operations P1 guards, P4 conditional writes, or requests to a node that the node may refuse. It holds no log authority of its own. Any number of copies may run |
| **Liveness** | At least one copy runs and P4 is available |
| **Depends on** | P4, P6, the ASG and ECS APIs |
| **Failure** | Keeper replacement, rebalancing, deadline wakes and lifecycle completion wait. **Serving, failover, wake, deploys and scale-in continue** |

One binary, one prioritized queue, policies in §5.

### P6 Identity

| | |
| --- | --- |
| **Interface** | `issue(attested process) -> cert{node, cell, pool, role, not_after}`; verification is ordinary mTLS chain checking |
| **Law** | A certificate says who a process is. It never says what may be done now, and never names a database (OD-SP1) |
| **Liveness** | The CA and its attestation path are available within `T_cert/3` of each renewal |
| **Depends on** | An off-the-shelf CA (AWS Private CA in short-lived mode behind a stateless attestation function, or SPIRE) |
| **Failure** | No new certificates. Running processes serve until `T_cert` expires, then release in order (`SPEC.md:548`). **This is the one primitive whose failure eventually stops serving.** It is kept because keepers cannot enforce `writer_scope` without it; its stop is bounded by `T_cert` (hours), alarmed at `T_cert/3` |

### Managed dependencies (not primitives)

KMS (unwraps key generations, signs certificates), STS (storage sessions), the ASG and ECS control planes, the NLB. Each is a regional shared fate, listed in §7.

---

## 3. Composition rules

| # | Rule | Why (failure lens) |
| --- | --- | --- |
| R1 | **Authority is P1 only**, plus the name item's lifecycle invariant | One place to fence; a control-plane outage cannot create or remove authority |
| R2 | **Durable bytes are in P1 or P2 only** | Every other process can be killed at any moment |
| R3 | **Coordination is P4 conditional writes only.** Messages between processes are requests the receiver may refuse | No service-to-service consensus to fail |
| R4 | **The request path uses only P1, P2, P3, P6 and cached P4 reads.** No step of serving, failover or wake waits on P5, on a P4 write or on a P4 read that missed the cache, except name resolution for an uncached name | Rejects any primitive whose failure stops serving |
| R5 | **Background work is P5, or the holder's own plan.** Every timer that triggers an action lives in a holder or in P5. The only takeover timer with a safety role is `q_W` at keepers | Timers in one place; nothing periodic per parked database |
| R6 | **Every process except keepers is stateless**, and duplicates of any stateless process are safe | Scale and restart by the platform, with no leader election |
| R7 | **Costs scale with awake databases, never with parked databases or data size** | The parked fleet |
| R8 | **Every process acts within one pool's identity**, except keepers, P5 (no data access), and ingress, which sees only ciphertext | Blast radius |

### 3.1 The one request-path composition: `activate`

Wake and failover are the same composition. The kind of claim is read from the log, not from a hint.

1. **Resolve.** Ingress maps the SNI name to `(inc, pool)` from its cache, else from `name#` (P4 read).
2. **Candidates.** `route#inc.holder` if cached or readable, then rendezvous order over the pool's members (cached `member#` rows), with the first fallback in a zone other than the hinted holder's.
3. **Try the hinted holder.** Preamble `Connect`. `Accept` → splice. `NotHolder{successor}` → try it. Unreachable, `NotHolder{None}`, `NotServing{stalled}` → step 4.
4. **Ask the next candidate** with `Activate{inc}`. It runs `admit` (awake state, wakes in flight). `Overloaded` → next candidate, at most `k` (configuration), then a retryable `Overloaded` to the client.
5. **Decide the claim from the log.** The candidate reads `head_lin` (P1).
   - `Ended` → answer `Gone`; ingress re-resolves the name.
   - Released, parked or dormant (§4.3) → **unguarded claim**.
   - A writer tenure → check its own path to the holder (two-path evidence), then **guarded claim** `Quiet{q_W}`.
6. **Keepers decide.** `Active` → `HolderActive`, ingress backs off with jitter. Grant → step 7.
7. **Install.** Newest `Announce` (P1) → top catalog page (P2) → unwrap the key generation (KMS, cached per holding) → fold the tail (P3) → `Writable`.
8. **Advertise.** Best-effort `put_if(route#inc, epoch ≥ stored)` (P4). Failure is ignored and retried in the background.

Dependencies: keepers, S3, KMS, the candidate's certificate. Not the reconciler, not the CA, not a P4 write.

**This replaces** `SPEC.md:416-426` (failover), `SPEC.md:457-466` (wake), the `Held` report, the placer's route writes, and `retry_activation`'s fixed 25/100 ms retries with up to 35 s of directory reads (`rtdb/rust/crates/multi/src/control.rs:31-43`; `design-issues-2026-12-02.md:111-113`).

### 3.2 What the standby becomes

OD-SP2 says the standby is a hint with no rights. This proposal goes one step further: **the standby is not stored**. It is the first rendezvous candidate in another zone, which every ingress computes the same way from the member list. A node may keep warm caches for databases it is first fallback for; that is policy and costs only memory.

---

## 4. Lifecycle sequences as compositions

Notation: `P1.claim(u)` is an unguarded claim; `P1.claim(g)` is guarded.

### 4.1 Failover

`activate` (§3.1), with step 5 choosing `claim(g)`. Bound unchanged from `SPEC.md:428`: `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup`.

**Mass failover after a zone loss.** Nothing marks nodes dead in bulk (`4-liveness-routing-and-reads.md:287`). Each database fails over when it has demand, through `activate`. Load is bounded by node admission and by keeper fair queues. Node target tracking keeps headroom for one zone's holdings (`SPEC.md:644`).

### 4.2 Gray failure

| Gray failure | Detection | Composition | Cost |
| --- | --- | --- | --- |
| Holder pipeline wedged, process alive | Holder watchdog: admitted work makes no progress for `w_serve` | Holder `P1.release`; next request `activate` with `claim(u)` | One retry |
| Holder wedged and watchdog wedged | Keeper guard: no activity for `q_W` | `activate` with `claim(g)` | `q_W` |
| Holder reachable from keepers, not from one ingress zone | Candidate's two-path check, then keeper `Active` | Nothing moves; clients in the cut zone retry | Availability for those clients only; no flapping |
| Node accepts the preamble then stalls reads | Reader answers `NotServing{stalled}`, or ingress timeout | `activate` on next candidate | One retry |
| Slow keeper | Quorum hides one; P5 keeper policy sees per-keeper latency breach | P5 `Retire` → holders extend away | None until two are slow |
| Slow DynamoDB | Cached reads; writes are best effort | Nothing | Time on uncached names only |
| Node watchdog fired for every holding and still cannot serve | Node self-check | Process exits non-zero; ECS restarts it (`SPEC.md:410`) | Its holdings fail over |

### 4.3 Park, and the dormant tail

**Park** (holder, on idle policy):
1. Flush cut at the head, `Announce` A₁, `Announce` A₂ covering A₁ (P2 puts, P1 appends; `SPEC.md:445`).
2. `P1.trim` to A₁.
3. **`P1.park(slot)`**: commit a terminal record on the head segment naming a slot key `log/<log_id>/next@<pos>` in P2. The slot does not exist yet.
4. Archive confirms the segment's last slice (P1 archive into P2). Keepers may then forget the segment under the forget rule (`SPEC.md:214-219`), with "its successor is on the chain" read as "its terminal names a slot".
5. Best-effort `put_if(route#inc, state = Parked)`.
6. Drop node resources.

**While parked.** The database is only objects: files, catalog pages, archive, the parked terminal. No keeper state, no process, no timer. Armed obligations are `due#` rows written before the record that arms them (SO-L1).

**Wake** (= `activate` with a parked log):
1. The candidate reads the chain tip from the newest segment hint object, and finds the parked terminal.
2. It picks an ensemble with `place` over the cell's healthy keepers (`src/stream/placement.rs:16`) and writes the successor genesis with `put_if_absent(slot)`. `writer_scope` and `reader_scope` are copied from the parked segment.
3. If the put fails, another waker won: read the winner's genesis.
4. `P1.claim` on the successor (unguarded if the winner's tenure is released or absent, guarded otherwise). Keepers arbitrate between concurrent wakers as for any claim.
5. Install from A₂'s root, fold the two-record tail, serve.

**Why the slot is safe.** S3 `If-None-Match` creates are linearizable per key, so at most one successor exists. Every later operation on the log runs through that successor's keepers. A drop of a parked database writes the slot with an `End` genesis, so a wake and a drop race on one create and exactly one wins.

**What it deletes.** The custodian (`2-log-segments-and-keeper-pool.md:70`, `src/stream/repair/custodian.rs`), the "head segment stays sealable" obligation (`SPEC.md:453-454`), and all keeper work proportional to the parked count. It is a strict subset of the deferred object-storage loglet (`SPEC.md:240`): one create-only object, no appends.

**What it costs.** A new terminal kind in the segment kernel, with its proof obligations (`valid_next`, forget, chain walk). One conditional put on the wake path (tens of ms), on a dependency wake already has (install reads P2). See open question Q2.

**Without the dormant tail** (if Q2 is refused), the custodian stays, as a P5 policy that asks a pool node to `claim(u)`, `extend`, `release` the parked log. P5 still holds no log authority (R8).

### 4.4 Planned move and rebalance

1. P5 rebalance policy asks the holder `Release{inc}`. The holder may refuse (busy, mid-flush).
2. Holder `P1.release`.
3. P5 sends `Activate{inc}` to the target (or the next request does it). The target `claim(u)`s.

If the holder is unreachable, nothing happens. A move never turns into a takeover (`SPEC.md:436`). The `Unprefer{d, successor}` message (`SPEC.md:434`) becomes plain `Release`; the successor is whoever activates next.

### 4.5 Deploys and scale-in

**Nodes.** ECS rolling deploys and target-tracking scale-in both send `SIGTERM`.
1. The node stops admitting wakes and new holdings, and writes its `member#` row as draining.
2. It releases its holdings in order of activity, at a local rate. Release needs no flush: the log holds the tail, and the next holder installs from the newest `Announce` plus at most `K·U` of tail.
3. Each next request runs `activate` with `claim(u)`.
4. Holdings not released before the stop timeout fail over through the guard (`q_W`). Safe, slower.

Rate across the fleet is ECS's `minimumHealthyPercent` and `maximumPercent`. **Deleted:** the placer's `drain` queue (`5-security-tenancy-and-elastic-cells.md:388`), deploy-revision drains (`SPEC.md:642`), task protection while holding (`SPEC.md:636`).

**Keepers.**
- *Binary upgrade:* restart the keeper process in place, one zone at a time, gated on the restarted zone's keepers catching up. Instance-store data survives a process restart. No extends.
- *Instance replacement or scale-in:* the P5 keeper policy appends `Retire` to the journal roster, the keeper raises `create_floor`, holders see `due` and extend away, P5 completes the ASG lifecycle hook once `drained` (`2-log-segments-and-keeper-pool.md:299`). Parked logs are not on keepers, so drain time is bounded by awake segments only.

**Workers.** Stop between jobs. A lost job is re-planned by the holder.

### 4.6 Scale-out

Nodes: new members appear in `member#`; rendezvous now sends some future wakes to them. Awake databases do not move. Keepers: added to the roster; nothing moves (`SPEC.md:231`). Workers: pick up jobs.

### 4.7 Fork

1. Lifecycle op: `put_if(name#child, absent|Dropped → Live(child_inc))` (P4).
2. `activate` the parent if parked (bounded wake).
3. Parent holder ensures an `Announce` with `through = s` (flush if needed), appends `Fork{child_inc, s}` (P1).
4. Create the child's first segment with genesis image = the parent's top-page digest (P1 create). No object copied (`SPEC.md:339`).
5. P5 lifecycle policy completes steps 3 and 4 idempotently if the operation died between them; the genesis is a deterministic function of the `Fork` record.

Parent file release stays by pull (`SPEC.md:341-345`).

### 4.8 Erasure

1. The holder appends `Erase` (P1). The fold excludes the rows (P3).
2. Compaction jobs rewrite affected files without them; the holder accepts outputs by `Publish` (P1).
3. The holder deletes the old key-generation object with a grant (P2 delete), which crypto-shreds every remaining copy, including log archive and noncurrent versions.
4. Readers holding views admitted before the erasure refuse after `δ_e` (`SPEC.md:661`).
5. If the database is parked when an obligation comes due, the `due#` row makes P5 send `Activate`.

### 4.9 Drop

1. `put_if(name#n, Live(inc) → Dropping(inc))` (P4).
2. `activate(inc)`; the holder appends `End` (P1). For a parked log, the dropper writes the slot with an `End` genesis instead.
3. `put_if(name#n, Dropping(inc) → Dropped)`.
4. Disposal: P5 deletes `inc`'s objects not reached by any live descendant's ledger, under the `End` record's grant, and deletes its key generations (`3-storage-engine.md`, disposal after `End`).

P5 completes any step left by a crash. A node still serving `inc` is fenced by `End` at the keepers; a fresh read sees `End` through the linearizable head (`SPEC.md:589`).

### 4.10 Restore

Fork `inc'` from `inc` at the cut (§4.7), `End` `inc`, then `put_if(name#n, Live(inc) → Live(inc'))`. Requests by name between `End` and the rebind are refused retryably (`SPEC.md:583`).

---

## 5. Every current mechanism, mapped

| Current mechanism (where) | Fate | Composition or reason |
| --- | --- | --- |
| Keepers, segments, extend, archive, forget (`SPEC.md:142-225`) | Kept | P1 |
| Live reconfiguration (`src/stream/writer/reconfigure.rs:191`) | Deleted (already planned) | P1 `extend` |
| Files, catalog, `Announce`, `Publish`, compaction (`SPEC.md:279-316`) | Kept | P2 + P1 records + P3 |
| Placer (`SPEC.md:94`; `5-security-tenancy-and-elastic-cells.md:370`) | **Merged into P5**, and taken off wake and failover | P5 policies |
| Placer `wake` queue | **Deleted** | `activate` (§3.1) with node admission |
| Placer `failover` queue | **Deleted** | `activate`; rendezvous fallback is computed by ingress |
| Placer `standby` queue, `standby` attribute (`SPEC.md:414`) | **Deleted** | Derived by rendezvous (§3.2) |
| Placer `park` queue | **Deleted** | Holder's own idle policy |
| Placer `drain` queue, deploy-revision drain (`SPEC.md:642`) | **Deleted** | Node self-drain on `SIGTERM` (§4.5) |
| Placer `moves` queue | Kept as a P5 priority | §4.4 |
| Placer `marks`, `due` | Merged into one P5 queue | P5 deadline and lifecycle policies |
| `Held` report to the placer (`SPEC.md:424`) | **Deleted** | Holder writes `route#` with an epoch condition |
| `Unprefer{d, successor}` (`SPEC.md:434`) | Simplified | `Release{inc}` request |
| Task protection while holding (`SPEC.md:636`) | **Deleted** | Self-drain; stragglers fail over by guard |
| Keeper pool manager per journal (`2-log-segments-and-keeper-pool.md:297`, `:513`) | **Merged into P5** (keeper policy) | P1 roster records + ASG hooks |
| Custodian (`src/stream/repair/custodian.rs`; `SPEC.md:232`) | **Deleted** with the dormant tail; else a P5 policy using a pool node | §4.3 |
| Repairer (`src/stream/repair.rs`; `design-issues-2026-12-02.md:114-121`) | Deleted | P5 keeper policy + holder extends |
| Issuer per cell plus region (`SPEC.md:95`, `:529-533`) | **Replaced** by an off-the-shelf CA and a stateless attestation function | P6 |
| Key service task and vault (`5-security-tenancy-and-elastic-cells.md:328`, OS-SC4 at `:629`) | **Merged** | Wrapped key generations as P2 objects; KMS `Decrypt` with the pool in the encryption context; destroy = P2 delete under grant |
| Router service (`SPEC.md:93`, `:492-509`) | **Merged into the node binary as ingress mode** | See §8 trade-off T6 |
| Worker service | Kept as a mode of the node binary, its own ECS service | Isolation of compaction CPU from serving |
| Route store, members table, deadline table, name registry (`SPEC.md:96-98`) | **Merged into one table** (P4), item kinds by key prefix | §2 P4 |
| Separate deadline table for its stronger assumption (`4-liveness-routing-and-reads.md:88`) | Merged; the table meets the stronger assumption for every item | DynamoDB is linearizable per key and loses no acknowledged write |
| Members' TTL, `expire_at` | Kept | DynamoDB TTL; no reconciler |
| Name lifecycle (`SPEC.md:558-590`) | Kept | P4 `name#` + P1 `End` |
| Standby warm refresh every 250 ms (`rtdb/rust/crates/multi/src/agent/warm.rs:17`) | Deleted (already, F5) | Optional cache policy |
| Gateway `Touch` every 10 s (`rtdb/rust/crates/multi/src/gateway.rs:67,78,362-365`) | Deleted (already) | — |
| Member lease and suspicion prober (`design-issues-2026-12-02.md:28-41`) | Deleted (already) | Keeper guard |
| `DeploymentRecord.{epoch, holder, resident_idle, placement_move, writer_handoff_pin}` (`rtdb/rust/crates/directory/src/lib.rs:200-210`) | Deleted | `route#` hint and P1 epoch |
| Checkpoint probes and retirement queues (`rtdb/rust/crates/directory/src/lib.rs:436-452`) | Deleted | Holder flush policy; P5 lifecycle; `due#` |
| `retry_activation` (`rtdb/rust/crates/multi/src/control.rs:31-43`) | Replaced | `activate` with jittered backoff and at most `k` candidates |
| Serving watchdog `w_serve` (`SPEC.md:409`) | Kept | Holder local; release only |
| `ack_after_archive` (`SPEC.md:202`) | Kept, plus a holder-local degraded rule (§6.3) | P1 archive |
| Object-storage loglet (OD-EG7) | **Deferred** | Dormant tail covers parked databases |
| Many cells, cross-cell moves (EG-W12) | **Deferred** | One cell per region first |
| Activation shards, binder (`SPEC.md:721`) | Deleted (already, OD-SP3) | — |
| Admission, refusal vocabulary, nesting law (`SPEC.md:598-619`) | Kept | Node-local; P1 keeper `Busy` as backstop |

### 5.1 P5 policies, one queue

Priorities, highest first. Each is rate-limited separately within the one queue, so one cannot starve another (the isolation Neon needed, `5-security-tenancy-and-elastic-cells.md:76`, is preserved because wake is not in this queue at all).

| Priority | Policy | Trigger | Acts through |
| --- | --- | --- | --- |
| 1 | Keeper roster: enroll, retire, replace | ASG lifecycle hooks; per-keeper limit breach; keeper lost | P1 journal roster (`Retire`), ASG API |
| 2 | Deadlines | `due#` rows at or past `due_at` | `Activate{inc}` to a pool node |
| 3 | Lifecycle completion | `name#` in `Dropping`; fork with no child genesis; restore half done | P4 transitions, P1 `End`, P2 disposal under grant |
| 4 | Rebalance hot nodes | `member#` utilization spread | `Release` + `Activate` at the moves rate |

P5 runs per cell for 1, 2 and 4, and per region for 3. Two copies of each run; duplicates are safe by R3.

---

## 6. Failure catalogue

### 6.1 What stops when each primitive or dependency fails

Columns: **C** commits on awake databases, **R** reads, **F** failover, **W** wake, **D** deploys and scale-in of nodes, **K** keeper replacement, **L** create, drop, fork, restore, **E** erasure timeliness for parked databases.

| Down | C | R | F | W | D | K | L | E |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| One keeper of a segment | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Two keepers of a segment | ✗ for that segment until extended | Files and archive ✓; tail ✗ | ✗ for it | ✓ (parked are not on keepers) | ✓ | ✓ | ✓ others | ✓ |
| One zone | ✓ (2 of 3) | ✓ | ✓ within headroom | ✓ | ✓ | ✓ | ✓ | ✓ |
| P2 / S3 | ✓ until `U` refuses | Cold ✗ | ✗ (install) | ✗ | ✓ (release needs no S3) | ✓ | ✗ | ✗ |
| P3 bug on one record | ✓ others | ✓ others | ✗ for that database | ✗ for it | ✓ | ✓ | ✓ | ✗ for it |
| P4 / DynamoDB | ✓ | ✓ | ✓ (cached names) | ✓ cached names; ✗ uncached | ✓ | ✓ (ASG hooks) | ✗ | ✗ (late) |
| P5 reconciler | ✓ | ✓ | ✓ | ✓ | ✓ | ✗ | Started ones finish late | ✗ (late) |
| P6 CA | ✓ until `T_cert` | Same | Same | Same | New nodes ✗ | New keepers ✗ | Same | Same |
| KMS | ✓ (cached keys) | ✓ awake | ✗ unless key cached on the candidate | ✗ | ✓ | ✓ | ✗ | ✗ |
| STS | ✓ until sessions expire, then as S3 | | | | | | | |
| A node | Its holdings fail over | Other nodes ✓ | — | ✓ | ✓ | ✓ | ✓ | ✓ |
| All ingress on one node | Its forwarded connections drop; clients reconnect to another | | | | | | | |

**Rejection test.** No column-C or column-R cell is ✗ for a primitive we build, except P3 for the one poisoned database and P6 after `T_cert`. P5 and P4 never stop serving. That is the property the lens requires. The current spec fails it for wake (`SPEC.md:466`: placer and route store) and for failover without a reachable standby (`README.md:302`).

### 6.2 Region-service outages

All regional managed services are shared fate (`SPEC.md:673`). This design does not hide that. It only ensures that our own processes add no further region-wide failure mode, and that the managed outages degrade serving in the order: lifecycle first, then wake of uncached names, then wake, then cold reads, then commits after `U`, then everything after `T_cert`.

### 6.3 Zone plus one: a holder-local rule

With 1/1/1 voters (OD-SP4), the accepted risk is a zone loss plus one more keeper of a segment before archive or extend (`SPEC.md:195-200`).

**Rule.** A holder whose segment has an unresponsive member:
1. extends immediately onto a healthy keeper (a per-zone cap of 2 is allowed while a zone is out);
2. until the extend commits, acknowledges batches only after the archive confirms their slice (`ack_after_archive` for that segment only).

It needs no control plane and no hint. It turns the window into a latency spike for seconds. Because parked logs are not on keepers (§4.3), a zone loss creates extend work only for awake segments, which each holder does for itself in parallel.

### 6.4 Poison records

A deterministic fold means one bad record (a bug, or a new binary that cannot read an old record) crashes every node that installs it. Without a guard, `activate` would walk the pool crashing nodes, one per `q_W`.

**Rule.** A node whose install of `inc` fails twice records `route#inc.state = Quarantined{reason}` (a hint) and refuses `Activate{inc}` with a typed error. Other nodes read the hint and refuse too. A wrong `Quarantined` hint costs availability of one database, never correctness. Lifting it needs a fix: this is the one step that needs a human, and it is a bug, not normal operation.

Prevention: the fold version is a genesis parameter carried by `extend`; deploys roll forward; a new binary must read every record kind the previous one wrote (tested by replaying archived slices in CI).

### 6.5 Overload

| Overload | Bound |
| --- | --- |
| Wake storm (cron at midnight across many parked databases) | Node `admit` refuses before any effect; ingress tries `k` candidates, then the client gets retryable `Overloaded`; node target tracking scales out |
| Failover storm after a zone loss | Same, plus keeper fair queues for seal rounds |
| Hot database | One writer is the stated limit; read fan-out by `read_fanout` in the route hint |
| Noisy tenant | Deficit round-robin on the share key at node I/O lane, query admission and keeper rounds (`SPEC.md:623-628`) |
| P5 backlog | Per-policy rate limits; nothing on the request path waits on it |
| Keeper full | `Busy` and `Full` only on misconfiguration (nesting law) |

### 6.6 The parked fleet of a million databases

| Cost per parked database | This proposal | Current spec |
| --- | --- | --- |
| Keeper state | **None** | One head segment on three keepers |
| Keeper work on a keeper loss | **None** | One custodian extend per parked head on that keeper |
| Periodic work | None | None |
| P4 items | `name#`; `route#` (optional, may expire by TTL); `due#` only if armed | Route item, name, deadline if armed |
| P2 objects | Files, catalog, archive, parked terminal | Same, minus the terminal |
| Wake dependencies | Keepers (any healthy), S3, KMS, own certificate, cached name | Placer, route store, keepers, S3, KMS, certificate |

---

## 7. Dependency table

| Process or primitive | Depends on at runtime | Must not depend on |
| --- | --- | --- |
| Keeper | Local NVMe; P6 (peer certs); P2 (archive upload) | P4, P5 |
| Node (holder, reader, ingress) | P1, P2, P3, P6, KMS, STS; cached P4 reads | P5; P4 writes; the CA except for renewal |
| Worker | P2, P6, STS; job requests from the holder | P4, P5 |
| P5 reconciler | P4, P6, ASG and ECS APIs; P1 `head_lin`; node requests | Being unique; being up for serving |
| Lifecycle API handler | P4 `name#`, P1, P2 | P5 (only to finish crashed operations) |
| P6 issuance | CA, KMS, attestation (IAM or SPIRE) | P4, P5, routes |

---

## 8. Trade-offs

| # | Simplification | What it gives up |
| --- | --- | --- |
| T1 | **Wake without the placer** (`activate` everywhere) | Cell-wide wake ordering and placement by measured headroom. Replaced by rendezvous plus node admission refusal ("try `k`"). Rendezvous collisions can make one node refuse more; admission bounds it, the autoscaler fixes it. A cell-wide wake rate cap no longer exists; the real resources (node memory, keeper seal rounds) are each capped where they live |
| T2 | **Holder writes its own route hint** | The route item has more than one writer. Order is by epoch, so the newest tenure wins; a fenced holder's write is refused. Loses the "only the placer writes routes" rule (`SPEC.md:482-484`) |
| T3 | **Standby derived, not stored** | No explicit standby choice; warm caches are a best-effort guess by the first fallback. Failover install may be colder. The bound stays configuration-sized (top page, `K·U`) |
| T4 | **Self-drain on `SIGTERM`** | Drain time is capped by the ECS stop timeout. Holdings left over pay `q_W`. Fleet-wide pacing is ECS deployment settings, not a placer rate |
| T5 | **Dormant tail** | A new terminal kind in the segment kernel and its proofs. One conditional put on wake. The tail of a parked log has one copy in S3, not three keepers; S3's durability replaces quorum durability for the two `Announce` records, which are already archived |
| T6 | **Ingress as a node mode, no router service** | A node failure also drops connections it was forwarding. Nodes carry more connections. Dedicated-pool tenants either get their own endpoint, or default-pool nodes forward their ciphertext. A router fleet gave independence from node deploys, but a broken node binary breaks serving anyway, so that independence bought little |
| T7 | **Off-the-shelf CA** | Less control over certificate encodings and attestation; PCA per-CA cost and quotas; a region-scoped CA instead of per-cell issuers. Gains: no issuer to build, prove or run |
| T8 | **Key generations as P2 objects with KMS** | The key service as an enforcement point; pool authorization moves to KMS encryption context and IAM. Erasure then depends on S3 deleting every version of a key object, and the inventory must cover bucket replication and backups of the key prefix |
| T9 | **One hint table** | The table must meet the strongest assumption any item needs (deadline timeliness, name linearizability); DynamoDB does. One table outage hits routes, members, names and deadlines together; they were the same region service anyway |
| T10 | **Defer the object-storage loglet and many cells** | No cheap log for low-rate awake databases; one cell per region bounds the blast radius of our processes at the region |
| T11 | **Holder-local degraded ack** (§6.3) | Commit latency rises for seconds on every database with a voter in a lost zone |
| T12 | **Quarantine hint for poison records** | One database is unavailable until a human ships a fix. Without it, one bug walks the pool |

---

## 9. What this proposal does not change

One writer per database; quorum log on local NVMe; OD-SP1 to OD-SP4; the keeper guard and `q_W`; `Announce`, trim and archive order; flush, compaction, catalog, forks by root reference; Λ, `δ`, `stamp`; the refusal vocabulary and the nesting law; fair share by share key; three data voters and five anchor voters.

---

## 10. Open questions

| # | Question | Why it matters |
| --- | --- | --- |
| Q1 | Can a claimant tell "released" from "writer tenure" from `head_lin` alone? `TenureKind` is `Writer \| Custody` (`rtdb/rust/crates/types/src/kernel.rs:258-261`) and `Head` carries it (`tenure/src/port.rs:36-42`). Is a release recorded so that §3.1 step 5 can choose `claim(u)` from the log, not from the route hint? | `activate` reads the claim kind from authority |
| Q2 | Is the dormant tail (§4.3) accepted as a segment terminal, and are its forget rule, chain walk and the wake-versus-drop race provable in the segment kernel? | Deletes the custodian and all keeper cost for parked databases |
| Q3 | Is the ECS stop timeout long enough to release a node's holdings? If not, is a node-local "release then exit" with a longer EC2 stop window acceptable? | Self-drain replaces the drain queue |
| Q4 | Ingress per pool endpoint, or default-pool nodes forwarding dedicated-pool ciphertext? | Isolation promise to dedicated tenants |
| Q5 | Without a cell-wide wake limiter, does FC-LOAD (wake storm with failover storm) pass on node admission and keeper fair queues alone? | T1 |
| Q6 | AWS Private CA short-lived mode or SPIRE? Which attestation binds a task to `{cell, pool, role}` without a stateful service of ours? | P6 |
| Q7 | Do key generations as S3 objects satisfy the erasure inventory (`SPEC.md:361-366`), including noncurrent versions and any cross-region replica? | T8 |
| Q8 | Value of `T_cert` against the longest credible CA or KMS outage, given that it is the one primitive whose failure stops serving | P6 |
| Q9 | Should fork of a parked parent avoid waking it, by recording the fork as a create-only marker that the parent's collector must read before planning deletions? The race with an in-progress collection makes this unsafe as stated, so the proposal keeps the `Fork` record | Fork cost of parked parents |
| Q10 | Does the poison-record quarantine (§6.4) count as a hint under EG4, given that it makes nodes refuse? It refuses only availability, never answers wrongly | Principle 2 wording |
