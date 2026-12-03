# Unified design proposal: the minimality lens

2026-12-03. Design-pass draft. Not adopted. `SPEC.md` governs until the owner decides otherwise.

**Lens.** Find the smallest set of primitives that expresses the whole system. Try to delete or merge every service, table, queue, protocol and backend. For each deletion, say what replaces it and what is lost.

**Paths.** `SPEC` is `docs/endgame/SPEC.md`. `README` is `docs/endgame/README.md`. `A2` to `A5` are the annexes `docs/endgame/{2,3,4,5}-*.md`. `LK` is this repository. `RT` is `/Users/sachaichbiah/code/rtdb`.

---

## 0. Result in one page

**Five primitives:**

| # | Primitive | One law |
| --- | --- | --- |
| **P1** | **Log**: a virtual log of sealed segments on keepers | Only the newest sealed tenure appends, and the tenure is a record in the log |
| **P2** | **Objects**: create-only puts on object storage, with LIST | A name is written at most once, and its bytes never change |
| **P3** | **Fold**: pure functions over a root and a log suffix | The same inputs give the same answer on every process |
| **P4** | **Key**: destroyable data keys, wrapped by a pool key | After `destroy`, no copy of the key exists anywhere |
| **P5** | **Identity**: a certificate whose issuing CA names `{cell, pool, role}` | It says who may try. It never says what may be done now |

**What changes from the coordinator's hypothesis:**
- **The hint table is not a primitive.** Names, members and deadlines become create-only object chains in P2 (§1.2). DynamoDB leaves the design.
- **The reconciler is not a primitive.** It has no safety law of its own. It is a composition rule: observe, pure plan, act only through P1 or P2 (rule C5).
- **Key is a primitive.** Erasure by key destruction cannot be built from create-only objects, a fold or a log. It needs something that can be destroyed (`EA17`, `README:176`).

**The biggest deletion: the placer and the route store.** The log already records who holds a database: the sealed tenure carries the holder's key digest (`SPEC:163`, OD-SP1). The pool's member list is a hint. So "where is `d`?" is the fold of two things we already have:
- a pure ranking, `rank(d, members)`. It exists today as `rtdb_affinity::rank` (RT `rust/crates/affinity/src/lib.rs:75`);
- the log's tenure, read by `observe`.

Wake, failover, planned moves, drains and deploys then become one path: **the router asks the next node in rank order to `Activate`, and the keepers decide**. That path has no placer, no route item, no `Held` report and no queue.

**Counts.**

| | Today's endgame (`SPEC §3`, `§5.6`) | This proposal |
| --- | --- | --- |
| Primitives (B.1 kernel areas, `README:231-246`) | 14 kernel areas | 5 primitives, plus pure policy functions |
| Processes we deploy | 8 kinds: keeper, node, worker, router, placer (cell and region), issuer (cell and region), pool manager, custodian | **2 binaries, 4 services:** `logkeeper` (keeper); `rtdb` in modes `serve` (routing included), `work` and `reconcile` |
| Managed services | 7: object storage, KMS, STS, and 4 tables (names, routes, members, deadlines) | **3:** object storage, KMS, a private CA |
| Placer queues | 8: `wake`, `failover`, `park`, `moves`, `drain`, `marks`, `due`, `standby` (`SPEC:766`) | **0.** The reconciler has one queue with per-policy token buckets |
| Wire verbs outside the log and the data protocol | `Prefer`, `Unprefer`, `Held`, `Activate`, issue and renew, STS session, route `GetItem`, member writes, deadline writes, name CAS | `Activate`, `Yield`, plus object puts and LISTs |
| Scaling deciders | ECS for nodes, workers, routers and issuers; pool manager for keepers; fixed placers | **Cloud target tracking for every tier.** Nodes and workers on ECS, keepers on ASG with a termination hook, reconciler fixed |

---

## 1. The primitives

### 1.1 P1 Log

A virtual log of segments, as in `SPEC §5`. The archive is its cold tier and the region anchor journal is one of its configurations (OD-SP4: five voters). Membership changes only by extend.

| Aspect | Statement |
| --- | --- |
| **Interface** | `create(genesis)`; `append(records)`; `claim(guard: None \| Quiet{q_W}, mode: Write \| Steward)`; `extend(next_genesis)`; `trim(pos)`; `end()`; `read(from, to)` (keepers, then archive); `observe() → {head, epoch, tenure_key, ended, yielded}` |
| **Law (safety)** | A record commits only under the newest sealed tenure. That tenure records the claimer's key, and keepers accept writer requests only from that key (`SPEC:163`, OD-SP1). `Steward` tenures may only seal, extend and release, never append data (LK G14, `README:410`) |
| **Liveness** | A request completes if a majority of the tail segment's ensemble is reachable, and, for a guarded claim, if the current tenure has been quiet for `q_W` at each of them. Keeper code: `spec_guard_admits`, LK `src/stream/keeper/kernel.rs:351-355` |
| **Depends on** | Keepers on local NVMe; P5 (scope check on claims); P2 (archive slices, per-segment hint objects for the chain walk, `README:51`) |
| **Failure** | Minority loss: nothing visible, then extend restores three voters. Majority loss on a segment: that log stops. Positions under the confirmed archive cut survive (`SPEC:225`) |

**One new record, not a new primitive: `Yield{cover}`.** A leaving holder appends it as its last record: on park, drain, planned move, watchdog release or certificate expiry. A claimer that `observe`s `yielded` at the head claims with `guard: None` and `expect = cover`. Otherwise it claims `Quiet{q_W}`.
- `Yield` decides nothing. A claim after it is still fenced by epoch. If a holder ever appended after its own `Yield`, the next claimer would fence it, and its client would see one retry-safe `Fenced`.
- **Why it exists.** It replaces the placer's knowledge that "`p` left on purpose" (`SPEC:383`), which is what made the unguarded claim need a placer-written route. The guard choice is already a claimer parameter today: RT `tenure/src/port.rs:6-9`, RT `tenure/src/policy_rules.rs:60-76`.

**`observe` returns the tenure key.** Any node in `reader_scope` can then answer "who holds `d`?" from the log. Today `observe` returns head and publication state (LK `src/stream/proposer/observe.rs:1-20`). The tenure digest is already a keeper fact under OD-SP1, so this only widens a reply. It adds no state.

### 1.2 P2 Objects

Create-only objects on one regional object store, read by GET and LIST. LIST is strongly consistent. Create-only uses `If-None-Match: *`.

| Aspect | Statement |
| --- | --- |
| **Interface** | `create(name, bytes)` (fails if present); `get(name)`; `list(prefix, start_after)`; `delete(name)` under the rule for its class (below) |
| **Law (safety)** | A name is created at most once, and its bytes never change (`EA6`, `README:165`). So any conditional state transition can be written as "create `prefix/<seq+1>`": at most one creator wins |
| **Liveness** | Object storage available (`EA16`) |
| **Depends on** | The managed object store. The rule for deleting `data/` objects reads P1 (the tenure key) |
| **Failure** | Flushes, cold reads, installs and lifecycle operations stop. Commits on awake databases continue until `U` refuses (`SPEC:691`) |

**Four object classes, by prefix:**

| Prefix | Contents | Who creates | Who may delete |
| --- | --- | --- | --- |
| `data/<pool>/<inc>/…` | Files, catalog pages, ledgers | The holder or a worker of the pool | Only under a grant signed by the current tenure's key, with the holder's own `plan` (`SPEC:350-355`). For an ended log, the final tenure is permanently current |
| `log/<home>/…` | Archive slices, per-segment hint objects | Keepers | Under archive retention (EG13, `README:198`) |
| `names/<name>/<seq:020>` | The name registry as a chain. Each object holds the full state `{inc, state, cell, pool, lineage, genesis}` | Lifecycle operations | Never, except entries below the newest two |
| `hints/<cell>/{members,due}/…` | Member rows and deadline items | Their own subject (node, holder); the reconciler for cleanup | Anyone with the role. Hints cost time, never correctness |

**The name registry becomes a P2 chain (OD-SP3 kept, implementation changed).**
- Read: `list(names/<name>/)`, then take the highest `seq`. A cached `seq` is passed as `start_after`.
- Transition: `create(names/<name>/<seq+1>)`. A lost race means re-read and re-decide.
- The invariant "at most one incarnation of a name has a log without `End`" (`SPEC:568`) follows. `Live(inc')` is created only after `inc`'s `End` is committed (restore), or after `Dropped` (create). Each is a create on top of one observed `seq`.

**Members** are `hints/<cell>/members/<pool>/<key-digest>`, holding `{zone, addresses, revision}`. A node creates its row at boot and deletes it at the start of a drain. **Deadlines** are `hints/<cell>/due/<minute>/<inc>-<kind>`. A LIST with a `/` delimiter returns the oldest minute first, so the reconciler needs no cursor.

**This deletes DynamoDB.** Today it holds the directory tables, and its Streams are already scheduled for removal (RT `rust/crates/directory/src/dynamo.rs:166`; `README:672`). Annex 4 kept deadlines in their own table because the route table was modelled as allowed to lose writes (`A4:88` C13). Object storage loses no acknowledged create (A-obj), so that reason no longer applies.

### 1.3 P3 Fold

| Aspect | Statement |
| --- | --- |
| **Interface** | `admit` (`image_complete`), `catalog::publish`, `install(root, suffix)`, `read_cut(basis, observation)`, `merge_step`, `plan` (tenure), `plan` (collector), `rank(key, members)`, `admit`, `limits_nested` |
| **Law (safety)** | Pure and deterministic. For any process, `state = fold(root, log suffix)` is equal |
| **Liveness** | None: it terminates on bounded inputs (EG5) |
| **Depends on** | Nothing |
| **Failure** | None of its own. A bug gives the same wrong answer everywhere, which the Lean and Verus links target |

Policy functions (`rank`, `admit`, `plan`, compaction policy) live here because they are pure. They are **not** safety primitives (RT S0, `README:254-261`).

### 1.4 P4 Key

| Aspect | Statement |
| --- | --- |
| **Interface** | `generate(inc, unit) → generation`; `unwrap(generation)` (by pool); `destroy(generation)` |
| **Law (safety)** | After `destroy` returns, no stored copy of that key generation exists. That covers versions, snapshots, backups and replicas (`EA17`) |
| **Liveness** | KMS reachable for `unwrap` and `destroy` |
| **Depends on** | KMS (one pool key, which wraps); a dedicated unversioned, unreplicated prefix with no backup, which holds the wrapped generations; P5 (pool) |
| **Failure** | No new `unwrap`: wake, failover and fork installs stop. Holders keep the key handles they already have |

**Why P4 is a primitive.** Every other durable byte is create-only or is a log record that is trimmed and archived. Erasure needs a byte whose destruction is the point, so P2's law forbids it and P1's archive keeps it. RTDB's key service becomes a thin library over KMS and this prefix, not a process. The node's pool task role holds `kms:Decrypt` on its pool key.

### 1.5 P5 Identity

| Aspect | Statement |
| --- | --- |
| **Interface** | `obtain_cert(key) → cert` (short-lived); `verify(chain) → {cell, pool, role}` |
| **Law (safety)** | The `{cell, pool, role}` a verifier derives comes from the issuing CA, never from fields the requester chose. The node name in the certificate is informational: the key is the identity, and P1 binds it into the tenure |
| **Liveness** | The CA is reachable before `T_cert` runs out (`SPEC:544-548`) |
| **Depends on** | A managed private CA, one subordinate CA per `{cell, pool, role-class}`, and the scheduler's task role, which may call only its own subordinate CA |
| **Failure** | No new certificates. Running processes serve until expiry and then `Yield` in order (`SPEC:548`) |

**Why the issuer can go.** OD-SP1 removed every database-dependent input from issuance (`SPEC:719`). What remains is "a process of pool `p` gets a certificate for pool `p`". If the CA itself encodes the pool, an IAM permission per pool CA enforces this, and no code of ours decides it. The cost is one CA per `{cell, pool, role-class}`: role classes are `node`, `worker`, `steward` and `keeper`. That count grows with pools, never with databases. See open question Q2.

---

## 2. Composition rules

| # | Rule | What it forbids |
| --- | --- | --- |
| **C1** | **Authority only in P1.** Who may write is the newest tenure. Lifecycle state is the head of a name chain in P2, and it is the only other authoritative fact | A table, cache or certificate deciding a write |
| **C2** | **Durable bytes only in P1, P2 and P4.** Every process except keepers is stateless | Local durable state on nodes, workers, routers or reconcilers |
| **C3** | **Every coordination is a claim (P1) or a create-only put (P2).** No other conditional write exists | Leases, locks, CAS on mutable items, leader election |
| **C4** | **Location is computed, not stored.** Candidate = `rank(d, members of d's pool)`. Holder = `observe(d).tenure_key`, mapped to an address through members | Route items, placement records, recorded standbys |
| **C5** | **Background work is observe → pure plan → act.** Reads come from P1 `observe`, P2 `list` and the cloud's own APIs. Acts are only P1 operations or P2 creates and deletes. Every act is idempotent and rate-limited. Replicas split work by `rank` over reconciler members (`A4:293`) | A background actor whose mistake is a safety bug |
| **C6** | **Every hint failure ends in retry or the next candidate, never in a different answer.** A preamble verdict, a stale member row or a missing deadline costs time | A hint read on the commit or read path |
| **C7** | **Every leaving holder appends `Yield`.** Every claimer `observe`s before choosing its guard | Waiting `q_W` after a planned departure; a placer recording a departure |

---

## 3. Every current mechanism, mapped

Verdicts: **Kept** (as the composition shown), **Merged**, **Deleted**, **Deferred**.

### 3.1 Log tier

| Mechanism (where) | Verdict | As a composition, or what replaces it | What is lost |
| --- | --- | --- | --- |
| Segments, `Extend`, chain seal from witnessed hints (`SPEC §5.1-5.3`) | Kept | P1, plus P2 `log/` hint objects | — |
| Live reconfiguration family (`README:681`) | Deleted at W6-9, as planned | P1 `extend` | — |
| Trim, archive, forget, `create_floor` (`SPEC §5.5`) | Kept | P1 internals, plus P2 `log/` | — |
| Three data voters; anchor journal with five (OD-SP4) | Kept | P1 configuration. LK `src/stream/placement.rs:15-56` still hard-codes three members, which is right for data; `n` is needed only for the anchor | — |
| `ack_after_archive` (`SPEC:202`) | Kept | P1 append option: acknowledge at the archive cut | — |
| **Pool manager per journal** (`SPEC:229`; `A2:73`) | **Merged** into the reconciler, `keepers` policy | ASG target tracking decides the count. The reconciler observes ASG lifecycle hooks and appends `Enroll` and `Retire` to the roster journal. The roster is itself a log (LK `src/stream/journal.rs:142`, `:213`). It holds the termination hook until drained | Hysteresis tuned by us. ASG chooses which keeper to stop |
| **Custodian** (`SPEC:232`; LK `src/stream/repair/custodian.rs:1-22`) | **Merged** into the reconciler, `custody` policy | On `Retire` or keeper loss: `claim(Quiet, Steward)` on each parked head, then `extend` off the keeper, then `Yield`. Custody is already a tenure kind (RT `rust/crates/types/src/kernel.rs:258-261`) | — |
| Object-storage loglet (`SPEC:240`; EG-W10) | **Deferred** | Parked heads stay on keepers under `custody` | Parked databases keep a few hundred bytes of keeper state each |
| Five voters for data | Not adopted (OD-SP4) | — | — |

### 3.2 Storage engine

| Mechanism | Verdict | Composition |
| --- | --- | --- |
| Flush cut, `Publish`, `Announce`, K = 2 trim (`SPEC §6.3`) | Kept | Holder: P3 `absorb`, then P2 `create` files and pages, then P1 `append(Publish, Announce)`, then P1 `trim` |
| Compaction on workers (`SPEC §6.5`) | Kept | Worker: P2 `get`, then P3 `merge_step`, then P2 `create`, then submit `Publish`. Holder: P3 `publish` check, then P1 `append`. Jobs go to `rank(job, worker members)`, and a busy worker refuses |
| Reads at a cut on any node (`SPEC §6.6`) | Kept | P2 catalog pages and files, plus P1 `read(root.through, c]`, through P3 `read_cut` |
| Fresh reads | Kept | P1 `observe` (linearizable head) after admission |
| Forks with pull release (`SPEC §6.7`) | Kept | §4.7 |
| GC by current-tenure grant (`SPEC §6.8`) | Kept | P3 collector `plan`, then P2 `delete` of `data/`, under P1's tenure key |
| Erasure by crypto-shredding (`SPEC §6.9`) | Kept | §4.8. Its storage is now P4 |
| Batch times, receipts as system tables | Kept | P3 over P2 |

### 3.3 Placement, routing and control

| Mechanism | Verdict | Replacement composition | What is lost |
| --- | --- | --- | --- |
| **Placer, cell and region** (`SPEC:94`; `README:59` J13) | **Deleted** | C4 plus node admission. Wake and failover are `Activate` to `rank` order (§4.2, §4.3). Drains and deploys are node-local `Yield` on `SIGTERM` (§4.4) | Load-aware first placement; one cell-wide view; a place for operator pins. See T1-T3 |
| **Route store and route item** (`SPEC §9.1`) | **Deleted** | Holder from `observe`, candidate from `rank`. Routers keep a bounded cache `d → holder` | One store read for a cold router cache; it becomes one `NotHolder{holder}` redirect |
| `preferred`, `standby`, `servers`, `state`, `intent`, `share` attributes | **Deleted** or moved | `preferred` is `observe`. `standby` is `rank` restricted to another zone. `servers` is the top `k` of `rank` (per-pool configuration). `state` is `yielded` in `observe`. `share` moves into the name chain entry. `intent` is replaced by the admin verbs `Yield{d}` and `Drain{node}` | Per-database tuning of read fan-out (Q5). Pins |
| **Eight placer queues** (`SPEC:766`) | **Deleted** | `wake`, `failover`, `moves`, `drain`, `park` and `standby` disappear (above). `due` becomes the reconciler's `deadline` policy. `marks` (member marks) becomes the reconciler's `hygiene` policy | Separate rate limits per class at the cell level. See T2 |
| `Prefer`, `Unprefer`, `Held` verbs (`A4:301`, `A4:490`) | **Deleted** | `Yield` and `Activate` | — |
| Exclusion window for displaced holders | **Deleted** | A router skips nodes it could not reach. The keeper guard `q_W` already spaces takeovers (`SPEC:386`) | — |
| **Router as a tier** (`SPEC:93`) | **Merged** into `rtdb serve` | Every serving node accepts on the cell's load balancer and forwards to the holder: SNI, then preamble, then splice (`SPEC §9.2`). A separate router service stays possible as the same binary in `route` mode | See T5 |
| Preamble verdicts, 6 (`SPEC:498-504`) | **Merged** to 4 | `Accept`; `Redirect{holder?}` (replaces `NotHolder`, `NotServing`); `Retry{dimension}` (replaces `HolderActive`, `Overloaded`); `Gone{rescope?}` (incarnation ended, or pool moved) | — |
| Members table (`A4:599` OS-L2) | **Merged** into P2 `hints/` | §1.2 | — |
| Deadline table (`A4:88` C13) | **Merged** into P2 `hints/` | §1.2 | — |
| Name registry table (`SPEC §10.4`) | **Merged** into P2 `names/` | §1.2 | Single-digit-millisecond lookups. A cold-cache name lookup is now a LIST plus a GET |
| DynamoDB Streams and feed (`README:672`) | Deleted, as planned | — | — |
| Prober, reaper, `retry_activation` (RT `rust/crates/multi/src/control.rs:31`), gateway `Touch` (RT `rust/crates/multi/src/gateway.rs:67,78`) | Deleted, as planned | — | — |

### 3.4 Identity and security

| Mechanism | Verdict | Replacement | What is lost |
| --- | --- | --- | --- |
| **Issuer, cell and region** (`SPEC:95`, `§10.1`) | **Deleted** | P5 on a managed private CA. Each pool's task role may issue only from its own subordinate CA | Our own issuance policy code. The `IssueRate` admission dimension. Any future database-aware issuance (forbidden by OD-SP1 anyway) |
| KMS-held CA key per scope | Merged into the managed CA | — | — |
| **STS storage sessions** (`SPEC:534`) | **Deleted** | The ECS task role of the pool's service, scoped to `data/<pool>/` | Session tags per producer (`A3:735`). Workers and nodes of a pool share one prefix policy, which was already the case under OD-SP1 |
| **Key service** (`SPEC:535`) | **Replaced** by P4 | A library over KMS and the key prefix | One audit point of ours. CloudTrail remains |
| Genesis scopes, tenure key (`SPEC §10.3`) | Kept | P1 plus P5 | — |
| Steward scope | New, named | The certificate role `steward` in the cell may make `Steward` claims. Such a claim cannot append data | See T7 |

### 3.5 Admission, scaling, time

| Mechanism | Verdict | Composition |
| --- | --- | --- |
| One refusal vocabulary, `limits_nested` (`SPEC §11.1`) | Kept, with fewer dimensions | P3 `admit` at node and router. `IssueRate` is removed. `WakesInFlight` is per node only |
| DRR over share key (`SPEC §11.2`) | Kept | The share key is read from the name chain entry when the holder installs. It is fixed for the incarnation unless a lifecycle record changes it |
| One decider per count (`SPEC §11.3`) | Kept and made uniform | Cloud target tracking for every tier, ASG included. Nodes have no task protection: `SIGTERM` starts a drain (§4.4) |
| Deploy drains by the placer (`SPEC:642`) | **Deleted** | ECS rolling deploy sends `SIGTERM`, and the node drains (§4.4) |
| Timing laws (`SPEC §12`) | Kept | The object-loglet guard is deferred with the loglet |
| Gray-failure watchdog (`SPEC:408-410`) | Kept | The watchdog fires, the node appends `Yield` where it still can, and exits |

### 3.6 Cells

| Mechanism | Verdict | Note |
| --- | --- | --- |
| Many cells, region placer and issuer, cross-cell moves (EG-W12) | **Deferred** | One cell per region. The anchor journal stays region-scoped (OD-SP4) |

---

## 4. Sequences as compositions

Notation: `→` means "then". Each step names its primitive.

### 4.1 Write

Client, then router (`rank` or cache), then holder: P3 `admit` → time → resolve → P1 `append` → quorum acknowledgement. Unchanged from `SPEC:44`.

### 4.2 Unplanned failover

1. **Trigger.** The router cannot reach its cached holder `h`, or `h` answers `Redirect{None}`.
2. **Candidate.** The router takes `c = rank(d, members of pool)`, skipping `h` and preferring a zone other than `h`'s, and sends `Activate{d}`.
3. **Check.** `c` runs P3 `admit(Activate)`, checks its own path to `h` (two-path evidence, `README:300`), then runs P1 `observe`.
4. **Claim.** If `observe.yielded`: `claim(None, Write)`. Otherwise: `claim(Quiet{q_W}, Write)`. The keepers grant, or refuse `Active`, which the router sees as `Retry{HolderActive}`.
5. **Serve.** P4 `unwrap` → P2 top page → P3 `install` → P1 `read` of the tail → `Writable`.
6. **Record.** None. The router caches `d → c`. Other routers learn it through `Redirect{holder: c}`, which any pool node computes from `observe(d).tenure_key` and the member rows.

**Dependencies:** keepers, object storage, KMS, `c`'s certificate. The bound is `SPEC:428`'s, with the placer step gone.

### 4.3 Park and wake

**Park** (node idle policy):
1. P3 flush cut → P2 `create` → P1 `append(Publish…, Announce A₁, Announce A₂)` → P1 `trim(A₁)`.
2. P1 `append(Yield{cover = A₂})`.
3. Drop caches and key handles.

There is no route write and no queue. **While parked:** no actor runs for `d`. Keeper loss is handled by the reconciler's `custody` policy, and obligations are `due` objects.

**Wake** (a request for `d`, or a due deadline):
1. The router has no cached holder. It reads the name chain on a name miss.
2. `Activate{d}` goes to `rank(d)`.
3. `observe.yielded`, so `claim(None, Write)` with `expect = cover`.
4. Install from the top page, and catch up over the two-`Announce` tail.

This is the same path as failover from step 2. Wake no longer depends on a placer or a route store. **The stated limit at `SPEC:466` is deleted.**

### 4.4 Planned moves, drains, deploys, scale-in

- **Drain a node** (on `SIGTERM` from ECS, or the admin verb `Drain`):
  1. P2 `delete` own member row, so routers stop choosing it;
  2. for each holding, at a configured rate: P1 `append(Yield)`, then answer `Redirect{None}`;
  3. exit.
  The next request for each database follows §4.3's wake path to the next `rank` candidate.
- **Move one database** (admin verb `Yield{d}`, or a hot-node shed policy): step 2 for `d` only. Until its load falls, the node answers `Retry{Overloaded}` to `Activate{d}`, so the router moves on in rank order.
- **Keeper move:** P1 `extend`, by the holder for live segments (LK `due` causes, `A2:290`), or by the reconciler's `custody` policy for parked heads.
- **Pool move:** the holder runs P1 `extend` with the new `writer_scope` → P2 `create names/<name>/<seq+1>` with the new pool → P1 `append(Yield)`. Old-pool nodes now fail the scope check (`Unauthorized`, which must be definite: J16, LK `src/stream/proposer/mod.rs:260-263`). They answer `Gone{rescope}`, and the router re-reads the name chain.

### 4.5 Create

1. P2 `create names/<name>/<seq+1> = Live{inc, pool, genesis}`, conditional on the chain head being absent or `Dropped`.
2. P1 `create(genesis)`.
3. The first `Activate` claims.

If step 2 never ran, the first activator sees `NotFound` and runs it. The genesis is fully specified in the name entry, so the create is idempotent (Q6).

### 4.6 Drop

1. P2 `create … Dropping{inc}`.
2. `Activate{d}`. The holder writes its disposal grant (P2), then P1 `end()`. `End` fences every holder and reader (`SPEC:576`).
3. P2 `create … Dropped{inc}` and P2 `create hints/…/due/<now>/<inc>-dispose`.
4. The reconciler's `deadline` policy: P4 `destroy` every generation of `inc` → P2 `delete data/<pool>/<inc>/…` under the grant signed by the final tenure.

### 4.7 Fork and restore

- **Fork at `s` of `P` to a new name:**
  1. `Activate{P}`;
  2. the holder ensures an `Announce` at `s` (P3, P2, P1);
  3. P1 `append(Fork{child, s})`;
  4. P2 `create names/<child>/0 = Live{inc', genesis(image = P's top digest)}`;
  5. P1 `create`.

  Zero objects are copied. Release is by pull, unchanged.
- **Restore `name` to cut `s`:**
  1. fork `inc → inc'` (steps 1-3 and 5 above);
  2. P1 `end()` on `inc`;
  3. P2 `create names/<name>/<seq+1> = Live{inc'}`.

  Between steps 2 and 3, requests are refused `Gone`, and retries re-read.

### 4.8 Erasure

1. `ERASE` is a P1 record, with its existing meaning.
2. Views admitted before it answer until `δ_e`, then refuse.
3. The holder's collector runs P4 `destroy(generation)`.
4. Compaction later drops the bytes from P2 under grants.

Inventory, as in `SPEC:361-366`: the log and archive are encrypted under the generation, and P4 storage has no backups by construction. A parked database with a pending erasure has a `due` object (SO-L1, `A4:118`).

### 4.9 Deadlines

- **Arm:** the holder runs P2 `create hints/<cell>/due/<minute>/<inc>-<kind>` before it appends the arming record.
- **Fire:** the reconciler's `deadline` policy LISTs the oldest minutes up to now and sends `Activate{d}` through the router path.
- **Clear:** the holder deletes the item when the obligation completes.

A lost item can only make the obligation late (`Overdue`), never wrong (EA15).

### 4.10 The reconciler, in full

One binary mode, a fixed small count per cell. Replicas split work by `rank` over reconciler member rows. It has one queue with a token bucket per policy, so a burst in one policy cannot starve another (NC-QUEUE's concern, `A5:600`).

| Policy | Observes | Acts through |
| --- | --- | --- |
| `keepers` | ASG lifecycle hooks, keeper utilization | P1 roster journal `Enroll`/`Retire`; hook heartbeat until drained |
| `custody` | P1 roster (`Retire`, loss); P2 `log/` hints for the parked heads on that keeper | P1 `claim(Quiet, Steward)` → `extend` → `Yield` |
| `deadline` | P2 `list hints/<cell>/due/` | `Activate` to `rank(d)`; P4 `destroy` and P2 `delete` for disposal items |
| `hygiene` | ECS stopped tasks; P2 member rows | P2 `delete` of rows for stopped tasks |

**How the parked heads on a keeper are found** (Q4). Either a P2 index object per `(keeper, segment)` is created when a segment is created, or the keeper lists its own streams. The second is local to the keeper and needs no index.

---

## 5. Dependency table

Who needs what. A dot means it is needed.

| Operation | Keepers | Object store | KMS | Private CA | Name chain | Members | Reconciler |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Commit (awake) | ● | until `U` | | until `T_cert` | | | |
| Read at head or cut | ● (tail) | ● (cold) | handle cached | until `T_cert` | | | |
| Failover | ● | ● | ● | until `T_cert` | | ● (candidates; a cached list suffices) | |
| Wake | ● | ● | ● | until `T_cert` | on a cold name miss | ● | |
| Planned move or drain | ● | | | | | ● (delete own row) | |
| Create, drop, fork, restore | ● | ● | ● | | ● | ● | drop disposal |
| Deadline firing | ● | ● | ● | | | ● | ● |
| Keeper replacement | ● | ● (archive) | | ● | | | ● |
| Erasure | ● | ● | ● | | | | |

**Down-table, changed rows only (compare `SPEC §14`):**

| Down | Effect |
| --- | --- |
| Placer or route store | No such component exists |
| Reconciler | Keeper count and replacement stall, so parked heads on a lost keeper wait. Deadlines fire late. Serving, failover and wake continue |
| Private CA | As for the issuer today: serve until certificates expire |
| Object store | Wake, failover and lifecycle stop. That is the same as today, because the name registry, members and deadlines now share this dependency instead of DynamoDB's |

---

## 6. Trade-offs, named

| # | Simplification | What it gives up | Why I accept it, or the mitigation |
| --- | --- | --- | --- |
| **T1** | No placer: first placement is `rank` plus node admission | Load-aware placement at wake. A large database may land on a busy node. There is no cell-wide view | Admission refuses before any effect, and the router moves on in rank order. Hot-node shedding is a node-local `Yield`. This matches the research lesson that wakes should be triggered by the proxy, not by a reconcile loop (`docs/research/serverless-database-design-inspirations.md:150-158`) |
| **T2** | No `wake` and `failover` queues | Cell-wide rate limits per class, and separate starvation protection (Neon's lesson, `A5:76`, `A5:600`) | Node admission keeps a reserved share for failover. The node can tell the class from `observe.yielded` before it admits. The cell-wide wake rate is bounded by nodes × per-node limit. A storm becomes `Retry{WakesInFlight}`, not lost work |
| **T3** | Location is computed | After a membership change, routers with cold caches hit the wrong node and pay one `observe` and one redirect. Rendezvous moves about 1/N of first choices per change | Holders never move on churn. Only cold caches pay, and only once |
| **T4** | Names, members and deadlines on object storage | Latency (a LIST is tens of milliseconds) and per-request cost. Name chains need occasional cleanup. Separate IAM blast radius per table | Only cold misses and lifecycle operations read names. The fallback is the coordinator's single DynamoDB table (Q1) |
| **T5** | Every serving node routes | A node crash also drops connections it was forwarding for other databases. Splicing shares CPU with serving. Connection count and holdings scale together | The same binary can run a separate `route` service when connections dominate. That is configuration, not design |
| **T6** | Managed private CA instead of our issuer | One CA per `{cell, pool, role-class}` at a monthly fee each. Its isolation depends on IAM and CA configuration we do not prove | The count grows with pools, not databases. The authority is still the log (OD-SP1). The CA is the isolation root, as the issuer was (`EA9`) |
| **T7** | `steward` certificates can seal any parked log in the cell | A compromised reconciler can fence holders. Each guarded claim is spaced by `q_W`, so this is a denial of service, not a safety break | Steward claims cannot append data (LK G14). They are audited log events |
| **T8** | No standby as recorded state | A failover candidate's cache is cold | The failover bound never assumed a warm cache (`SPEC:428`). A holder may still send its `rank` successor a `Warm{d}` hint (deferred) |
| **T9** | No task protection; drains run on `SIGTERM` | ECS stop timeouts are short. Holdings not yielded in time fail over guarded, after `q_W` | Release is one append per holding. Any remainder is still safe |
| **T10** | The pool manager is merged into an RTDB-side reconciler | The Logkeeper repository no longer owns its pool's automation alone | The policy is a pure function in LK. The shell can be the same `logkeeper` binary in `reconcile` mode, so either repository can host it |
| **T11** | The object loglet is deferred | Parked databases keep per-stream keeper state, and custody stays | The custodian exists already (LK `src/stream/repair/custodian.rs`). The loglet is the larger build |

---

## 7. Deferred

- The object-storage log backend (EG-W10).
- Many cells, the region placer and cross-cell moves (EG-W12). One cell per region. The anchor journal stays, as OD-SP4 fixes it.
- Standby warming (`Warm{d}` hint).
- A separate router service (a deployment option of `rtdb route`).
- Five data voters (OD-SP4 already makes it an option).
- The per-table locality key's later step (D11 step 2).

---

## 8. Open questions

| # | Question | Why it matters |
| --- | --- | --- |
| **Q1** | Do LIST latency and request cost on object storage suit the name chain and member lists at the expected miss rates, or should P2 `hints/` and `names/` sit on one DynamoDB table with conditional puts? | T4. The design is the same either way: one conditional-create store. Only the substrate changes |
| **Q2** | Can a managed private CA, together with IAM, restrict which `{pool, role}` a caller obtains, or does every scope need its own subordinate CA? | P5's law rests on it. If neither holds, a thin issuer of about 200 lines comes back |
| **Q3** | Should `Yield` be a keeper-visible fact, so that `claim(Quiet)` succeeds at once after a `Yield`? That would make one claim mode and delete `guard: None` | One claim kind is smaller. The cost is a keeper rule change (`kernel.rs:351`) |
| **Q4** | How does `custody` find the parked heads on a lost keeper without a per-stream timer or a scan? | EG14 forbids per-stream timers. A keeper-local stream list is the candidate |
| **Q5** | Is per-pool `k` for read fan-out enough, or does a hot database need a per-database `servers` value? If so, it would sit in the name chain entry as configuration | EG8's read scaling |
| **Q6** | Does an idempotent genesis from the name entry fit LK `create` and `create_floor`? | §4.5 |
| **Q7** | `observe` returning the tenure key digest to every pool reader: does it leak anything beyond the pool boundary, which already bounds isolation? | C4 |
| **Q8** | Does dropping cell-wide `WakesInFlight` and `IssueRate` satisfy EG19's "every shared dimension"? | T2, T6 |

---

## 9. What adopting this would change in `SPEC.md`

- **§3:** remove the placer, router, issuer, route store, members table, deadline table and name registry table rows. Add the reconciler and the private CA.
- **§7.3** step 6, **§7.4** and **§8** wake steps 1-2: replace with §4.2-4.4 here. Delete the stated limit at `SPEC:466`.
- **§9.1:** delete. **§9.2:** routing becomes a mode of the node, with 4 verdicts.
- **§10.1:** replace the issuer with P5. **§10.4:** the registry moves to `names/` chains. OD-SP3's rule is unchanged.
- **§16.3:** moot. No placer queues remain.
- **Retired words to add:** placer, route item, `preferred`, `standby` (as state), `Prefer`, `Unprefer`, `Held`, issuer, storage session, members table, deadline table.
