# RTDB Multi on Logkeeper: the endgame specification

2026-12-03, revision 3. **Adopted by the owner**, who asked for the best design in the abstract, implemented as a hard cutover.

**What it is.** This is the unified design from the primitives design pass, adopted with every recommendation in section 9 (OD-SP5 to OD-SP22) and section 11. OD-SP1 to OD-SP4 still stand; Appendix A restates them.

**Precedence.** This file decides. `README.md`, the annexes and `CONTRACT.md` are detail and must follow it.

**Read section 12 for the end state, not the order.** Its migration order and interim rules (for example section 5.1's "Interim before W8-14") describe a staged path. The implementation is a hard cutover, so it builds the end state directly and skips the interim rules.

**Defaults for the open questions in section 11:**
- **O1:** `T_cert` = 24 h, renewed at 8 h.
- **O2:** assumed yes. If AWS Private CA cannot do it, the issuance function signs with a KMS-held CA key instead.
- **O3:** one storage domain per cell.
- **O4:** the loglet stays deferred until the custody window is measured.
- **O5:** `k = 3` candidates per activation, and a 20% failover share.
- **O6:** keep Λ.
- **O7 (decided by the owner):** point-in-time restore to any committed position within a per-database history window. Default 7 days, 1 day on a free tier, at most 35 days (`W_max`). Named snapshots beyond the window are `Hold`s.
- **O8:** a replica key bucket plus a multi-Region KMS key, confirmed.

**Owner decisions, 2026-12-03:**
- **Erase scope.** The default is the issuing database plus its descendants. A **family-wide erase** is a decided API, implemented after M4: one verb across the whole lineage family, authorized only with the lineage root's authority. The control plane exposes it with that check.
- **Pins never outlive `W_max` (35 d).** Every `Hold` and named pin expires within `W_max` and counts against a quota. Long-term snapshots are **parked forks**: billed for the bytes they keep, reached by erasure, and never holding the parent's floor. Paid holds are removed from the open list.
- **Erasure is verified.** An erase is complete only after a targeted check confirms that the subject's iid is gone from every candidate page. A weekly sampled sweep runs as well. A miss is an incident.
- **Feature freeze until M4.** Only fixes for real holes land until M4 is green: in-place restore, erasure through dropped ancestors, the masking bit (CONTRACT §5a) and `ForkBasis.cap`.
- **Queued after M4** (IDEAL.md draft 4 §6):
  - RTDB erasure moves to shared-keyring successors (no notices, no fork wake-ups), then to page keys with GGM puncture.
  - Logkeeper seals log records at rest under daily epoch keys held in the key home. An epoch key is deleted once its epoch is trimmed from every keeper.
  - Keeper selection becomes a hash over self-advertised keeper members, with no central roster dependency (scale law L9).

The process record (proposals, critiques, red team) is in `drafts/unified/`.


**Inputs.** Three proposals (`proposal-minimal.md` = MIN, `proposal-operations.md` = OPS, `proposal-verification.md` = VER), three critiques (`critique-soundness.md`, `critique-simplicity.md`, `critique-migration.md`, issue ids `C-SOUNDNESS-n`, `C-SIMPLICITY-n`, `C-MIGRATION-n`), and two red-team reviews (`redteam-break.md`, `redteam-completeness.md`, ids `R-BREAK-n`, `R-COMPLETENESS-n`).

---

## 0. How to read this

**Paths.** `SPEC` is `docs/endgame/SPEC.md`. `README` is `docs/endgame/README.md`. `A2`–`A5` are the annexes `docs/endgame/{2,3,4,5}-*.md`. `LK` is `/Users/sachaichbiah/code/logkeeper`. `RT` is `/Users/sachaichbiah/code/rtdb`. Line citations were checked on the working tree on 2026-12-03.

**Shape.** Section 2 gives six primitives. Each has an interface, its laws, a liveness condition, its dependencies and its failure behaviour. Section 3 gives the rules for composing them and the system theorems that follow. Sections 4 and 5 write every mechanism and every sequence as a composition. Nothing outside the primitives carries a safety law of its own. Section 13 records how each red-team finding was handled.

**What is fixed.** One writer per database. The quorum log on local NVMe as the cost floor. OD-SP1 to OD-SP4. The invariants listed in `SPEC` §2.

**Words.** As in `SPEC` §0, plus these:
- *Release*: a tenure's own end, committed at a quorum and recorded by keepers (P1). Once sent, it is irrevocable.
- *Activate*: the one composition that wakes, fails over, moves or drains a database (section 5.1).
- *Storage domain*: the unit of object and key isolation. Objects, the KMS key and the task-role grants are all per domain. A pool belongs to one domain.
- *Steward*: the certificate role a custody claimer holds. It may seal, extend onto new members and release, and never append data or change scopes.
- *GC root*: anything that keeps an object alive: the head root, the recovery roots (K = 2), reader sessions, `Hold` records, and durable `Fork` roots. The history window (O7) adds no GC root: it is version retention inside the current files (§5.9).
- *Register*: one linearizable compare-and-set cell (P4). Either a table item or a register object.

**Not in this file.** Laws already proved, gates, and implementation detail stay in the README and the annexes, read through `SPEC` §16.2 and through section 9 here.

---

## 1. The system in one page

A database is a log. The files on object storage are a cache of that log. Six primitives carry every guarantee. Everything else is a composition of them.

```text
 client ─TLS─► ingress ─(preamble, then spliced bytes)─► node (holder of d) ─append/claim/release─► keepers (P1)
                 │ reads: name, route hint, members (P4)      │                                         │
                 │                                             ├─ files, pages ─► object storage (P2) ◄─ archive
                 ▼                                             ├─ ledger CAS ─► register objects (P4)
            table (P4) ◄── holder writes route hint;           ├─ unwrap/destroy ─► key buckets + KMS (P5)
                           nodes write members; holders        └─ jobs ─► workers (P3 merge → P2 → Publish via holder)
                           write deadlines; lifecycle ops write names
 background: logkeeper reconcile (cell and region: roster, custody, deploy, drill)
             rtdb reconcile (region: deadlines, drill)
 identity:   private CA per cell + stateless issuance function (P6)
```

| # | Primitive | Laws |
| --- | --- | --- |
| **P1** | **Log**: virtual log of sealed segments on keepers | **L1** One committed history per log. Every record was committed under the tenure in force, by that tenure's key. A claim is admitted only after a release or `q_W` of quiet. **L1-T** Signed time: `f + 1` members of a verified anchor-set ensemble sign a fresh challenge |
| **P2** | **Objects**: create-only puts | A name has at most one binding at any time, and a binding's bytes never change |
| **P3** | **Fold**: pure functions over a root and a log suffix | The same root and suffix give the same state on any process |
| **P4** | **Registers**: compare-and-set cells in the table and in register objects | Each key is a linearizable compare-and-set register. Nothing more |
| **P5** | **Key**: destroyable key generations | After `destroy` returns, no stored copy of the generation exists |
| **P6** | **Identity**: node certificates | A channel's peer key belongs to an unexpired certificate naming `{node, cell, pool, role}`, never a database |

**How things work.**
- **Writes.** The holder admits a batch, assigns its time, resolves it, and appends it to P1. A quorum acknowledgement is the commit (unchanged, `SPEC:44`).
- **Storage.** A flush writes P2 files, appends `Publish` and `Announce`, and trims P1. Workers merge files. The holder accepts their results by appending. The reclamation ledger, the one mutable storage object, is a P4 register.
- **Reads and change feeds.** Any node of the pool answers at a cut, and serves the change feed, as P3 over P2 pages and a P1 slice.
- **Authority.** Only P1 decides who writes. A planned departure is a P1 `release`, which keepers record, so the next claim is granted at once. Otherwise a claim waits for `q_W` of quiet. The keepers decide both. No placer, queue or route decides anything.
- **Location.** Candidates are `rank(d, members of d's pool)` (RT `rust/crates/affinity/src/lib.rs:75`). The holder advertises itself in a route hint conditioned on its epoch, and keepers report the holder's node id in `head_lin`. All of these are hints.
- **Wake, failover, planned moves and drains are one path, `activate`.** It needs keepers, object storage, KMS and the candidate's certificate. It needs no control service.
- **Background work** is two small reconcilers with narrow effect sets. Neither is on any request path.

**What serving depends on.** P1, P2, P3, P5 unwrap (cached per holding), P6 until `T_cert`, and cached P4 reads. No reconciler, no table write and no CA call is on the write, read, failover or wake path (rule R4).

**Idle cost.** A parked database costs its bytes plus a constant bounded by configuration: one head segment on three keepers, one name item and one route item, and its archive leaves and hints until the archive horizon after `End` (5.8). It has no process, no timer and no lease.

**Counts, relative to `SPEC`.**

| | `SPEC` | This design |
| --- | --- | --- |
| Kinds of deployed process | 8: keeper, node, worker, router, placer (cell, region), issuer (cell, region), pool manager, custodian (`SPEC:88-100`, `:229-232`) | 6 services from 2 binaries (`logkeeper`: keeper, reconcile; `rtdb`: node, worker, ingress, reconcile), plus 1 stateless issuance function |
| Data services we depend on | 7: object storage, KMS, STS, 4 tables | 4: object storage (data bucket, key buckets), KMS, 1 table, private CA |
| Infrastructure APIs we depend on | Not counted | ECS, EC2 Auto Scaling with SQS lifecycle hooks, SSM, Cloud Map, IAM. None is on a request path (6.2) |
| Placer queues | 8 (`SPEC:766`) | 0. Six reconciler classes in two shells, each with its own budget |
| Claim kinds | 2: guarded and unguarded (`SPEC:382-387`) | 1 |
| Wake paths | Placer-gated (`SPEC:457-466`) | Shared with failover |
| Preamble verdicts | 6 (`SPEC:498-504`) | 5, one per ingress action |
| Name states | 3 (`SPEC:563`) | 6: adds `Creating`, `Restoring` and `Moving` (a real addition, OD-SP9) |

---

## 2. Primitives

Why six. Each one has a law that no composition of the others can give:
- P1 is the only source of order and authority. OD-SP1 puts authority there. Its keepers also sign time, because the same ensembles and the same key assumption carry both laws (L1-T, below).
- P2 is the only bulk durable store, and its law is "never changes".
- P3 is the only thing that turns bytes into answers, and its law is determinism.
- P4 is the only per-key compare-and-set outside a log. Names need it (OD-SP3 forbids a binder log), the reclamation ledger needs it (many writers, bounded state), and hints need a cheap writable store.
- P5's law is destruction, which P2 forbids and P1's archive defeats (C-SOUNDNESS-4).
- P6 is the only thing keepers can check a claimer against.

**Not primitives:**
- The reconciler. It has no safety law. It is rule R5.
- Time for authority. `q_W` is internal to P1 (VER §1). Signed time is P1's second law, L1-T.
- Routing and placement. These are compositions over P3's pure `rank` and P4 hints.
- Format versions. A `FormatFloor` record is a P1 record, read by P3 (5.5).

### P1 Log

| | |
| --- | --- |
| **Interface** | `genesis(ensemble, params ∋ q_W, writer_scope, reader_scope, config ∋ share, read_fanout)`; `claim(kind ∈ {Writer, Custody})`; `append(records)`; `release(to: Option<node>)`; `extend(next_genesis)`; `trim(through)`; `end(dispose: bool)`; `read(range)` (keepers, then archive); `head_lin() → {head, epoch, tenure_kind, holder_node, released, released_to, ended, writer_scope}`; `stamp(challenge)`; `archive_cut()` |
| **Law L1** | One committed history per log, growing only at the head. Every record was committed under the tenure in force, over a channel whose peer key matches the digest recorded in that tenure (OD-SP1). **Claim admission**, decided by each keeper atomically with its promise: fence ∧ scope ∧ (tenure released, to this claimer or to anyone ∨ the tenure quiet for the genesis's `q_W`). Scope: `Writer` needs a certificate in `writer_scope`; `Custody` needs role `steward` in the genesis cell. A `Custody` tenure never appends data, and an `Extend` it commits keeps `writer_scope`, `reader_scope`, `params` and `durability`, changing only `members`. Every genesis has `q_W ≥ Q_cell`, a cell constant |
| **Law L1-T** | A `stamp` is valid only if `f + 1` members of a verified ensemble of an anchor-set journal signed the fresh challenge (TM4, `A2:322`), under `A-keys(f)` and `A-anchor` (the anchor set is the one in force, section 6.1) |
| **Liveness** | A request completes if a majority of the tail segment's ensemble is reachable. A claim after a committed release completes at once on any quorum that holds the release. Otherwise it completes `q_W` after the last tenure activity. `stamp` completes if `f + 1` anchor-set signers are reachable |
| **Depends on** | Keepers on local NVMe; P6 (channel identity, scope); P2 (archive slices); P4 (the archive's witnessed hint object); a keeper-local monotonic clock (for `q_W` only) |
| **Failure** | One keeper of a segment lost: nothing visible, then an extend restores three voters. A majority lost: that segment's logs stop, and positions under the confirmed archive cut survive (`SPEC:225`); recovery is declared-loss salvage, an owner step (5.9). Refusals are typed and definite only when no keeper may have accepted (J16). Anchor signers lost: timed originals refuse (EG20.3) |

**What changes from today.**
- **Release becomes a keeper fact, and the claim has one kind** (C-SOUNDNESS-1, C-SIMPLICITY-1).
  - Today the keeper admits `Guard::None` unconditionally: `spec_writer_guard(None, _) = true` (LK `src/stream/keeper/kernel.rs:344-349`, used at `:351-355`).
  - `expect` is checked only by the claimer, after the seal (RT `rust/crates/tenure/src/session_rules.rs:41-47`). So two unguarded claimers fence each other, and any pool node can fence a live holder at once.
  - Under L1, `Guard::None` and `expect` leave the interface. The `Release` record already exists (RT `rust/crates/types/src/kernel.rs:270-273`, `:295`). Keepers now record it.
- **`q_W` is a genesis parameter with a cell floor.** Today the claimer passes `Guard::Quiet{ms}` (LK `kernel.rs:337-349`). The genesis already carries `params.quiet_ms`, checked only against `QUIET_MIN_MS = 10 000` (LK `history/src/kernel/types.rs:18`, `history/src/kernel/authority.rs:302`, `:415`), and every extend already keeps `params` and `durability` (`authority.rs:550-551`). The change: the floor becomes `Q_cell`, with `Q_cell ≥ Λ/(1−ρ)` checked as a deploy gate, so no genesis can break the premise that closes a displaced holder's Λ view (`00-guarantees.md:449`, G16.5) (R-BREAK-4).
- **Custody extends keep scopes** (R-BREAK-4). Today `extend_ok` lets scopes change on any extend (`authority.rs:513-519`). Writer extends still may (pool moves, 5.12). An extend committed under a `Custody` tenure must copy both scopes. Without this, a compromised steward could hand any parked database to another pool.
- **Release order** (R-BREAK-7). The holder closes its Λ view and stops appending **before it sends** `release`. A sent release is irrevocable: on an ambiguous outcome the holder never serves again under that tenure, and may serve again only through a new `claim`. This keeps T9 without the `q_W` spacing. It is also why a keeper may admit a claim on a release it has only *accepted* at the promised epoch, not yet seen committed: the holder sends a release only after it has stopped, so a release present at any keeper already implies the tenure is over. A promise quorum in which some keepers lack the release still needs `q_W` of quiet at those keepers (the claim rule is per keeper).
- **`head_lin` reports `holder_node`, `released`, `released_to` and `writer_scope`.** The RT port's `Head` (RT `rust/crates/tenure/src/port.rs:35-41`) gains these fields. `holder_node` is the node id from the claimer's certificate, recorded by keepers at the promise next to the tenure key (`Ballot.identity`, LK `history/src/kernel/types.rs:24-37`). It decides nothing. It lets an activator redirect to the true holder without the table (R-BREAK-6). It is not the tenure key, and routing still starts from P4 hints, so C-MIGRATION-1's migration order is unchanged.
- **Steward scope** (C-MIGRATION-8). After W8-14, a custody claim needs an admissible certificate. Role `steward` in the genesis cell admits `Custody` ballots only. Today's `Role::Pool` (LK `history/src/kernel/types.rs:45-56`) already means "pool manager and custodian"; the steward is that role, narrowed to the cell and to scope-preserving extends. Custody confinement is already proved (LK `Kernel/Laws.lean:279`).

**Residual race, named.** Two claimers can both reach keepers in the instant a release commits. Each keeper grants at most one promise for that tenure, so at most one claimer reaches a quorum. The loser may leave one keeper promised at a higher epoch. The winner then commits on the other two keepers until its next seal. The design narrows this race three ways: activators single-flight per incarnation on each node (section 5.1); ingress concentrates on `rank[0]`; and planned moves use an addressed release, which `head_lin` reports so that other candidates redirect instead of claiming. The FC-LOAD simulation measures what remains.

### P2 Objects

| | |
| --- | --- |
| **Interface** | `create(name, bytes) → Created \| Exists(digest)` (`If-None-Match: *`); `get(name)`; `list(prefix)`; `remove(name)` |
| **Law L2** | At most one binding of a name at any time, and a binding's bytes never change (assumption `A-obj`). **Discipline, enforced by a gate:** every name comes from a generator that never repeats. That is either a content digest, where a re-creation with the same bytes is harmless, or an id that contains the incarnation and a unique sequence (C-SOUNDNESS-5, C-SIMPLICITY-19) |
| **Liveness** | The store is reachable, and the caller's task role covers the prefix |
| **Depends on** | The regional object store; P6 indirectly, through task roles |
| **Failure** | Flushes, archive, installs, cold reads and lifecycle operations stop. Commits on awake databases continue until `U` refuses `Overloaded{UnannouncedBytes}` (`SPEC:691`) |

**Instances.** Data files and catalog pages under `data/<domain>/…`, each key carrying its incarnation (no per-incarnation directory: a fork child reads its parent's pages in place, and disposal is by reachability, OD-SP15, not by prefix). Archive leaves and records under the archive bucket (`A2:270-276`).

**Not instances.** Key generations (P5). Mutable objects: the reclamation ledger and the archive's witnessed `hint` (`A2:274`, "the only mutable object") are P4 register objects, even though they live in a bucket. The safe-removal rule is theorem T4, not part of L2. The store does not check grants. A compromised process of a domain can delete that domain's objects, as `SPEC` already accepts at pool scope (`SPEC:536-541`).

**Storage domain** (C-SOUNDNESS-16, R-BREAK-3, R-COMPLETENESS-7, R-COMPLETENESS-20). A domain is the unit of everything storage isolation needs: the object prefix `data/<domain>/`, one KMS key, and the node and worker task-role grants. A pool belongs to exactly one domain. The node task role of a pool may read and delete within its domain. The worker task role may create and read, and never delete (C-SOUNDNESS-18; `A3:735`). Pool moves and cross-pool forks within one domain cost a constant: an `extend`, no copy and no rewrap. A move across domains is a copy whose cost grows with data size, and it is an admin operation.

**Proposed default: one domain per cell** for shared pools. A tenant that needs storage isolation gets a dedicated domain at creation, and then a later move out of it is a copy. A tenant that needs only claim and compute isolation gets a dedicated pool in the shared domain, reached by a constant-cost move. This gives the domain a job its default does not erase. It weakens `SPEC:540`'s per-pool object isolation for shared pools to per-domain, which is the owner's call (open question O3).

### P3 Fold

| | |
| --- | --- |
| **Interface (pure)** | `absorb`; `admit(Announce)` with `image_complete`; `install(root, suffix)`; `publish(catalog, Publication)`; `read_cut(basis, head)`; `changes(basis, from, to)` (RT `rust/crates/fold/src/changes.rs:58`); `merge_step`; `plan_unreachable(catalog, ledger)`, where the ledger carries every GC root: sessions, `Hold`s and pulled `Fork` edges (collector and disposal); `trim_bound`; **policy functions:** `rank(key, members)`, `admit(request, budgets)`, tenure `plan`, `limits_nested` |
| **Law L3** | For any committed history `H` and cut `c`, every root `r` admitted at or below `c` gives `install(r, H(r.through, c]) = fold(H[..c])`. The functions are pure, so the same inputs give the same answer on any process |
| **Liveness** | Total and terminating on inputs bounded by configuration (`SPEC:262-272`) |
| **Depends on** | Nothing at run time. Its inputs come from P1, P2 and P4 |
| **Failure** | It refuses cleanly (RT `Recovery/Install.lean:88`, `install_refuses_cleanly`). A deterministic bug fails on every process that installs the same record (a poison record, section 5.14). A record in a format the binary cannot read is a distinct typed refusal, `FormatUnsupported`, never a poison |

Policy functions live here because they are pure. They carry no safety law (RT S0, `README:254-261`). `rank` takes the member list after two hard filters (R-BREAK-8, R-BREAK-11, R-COMPLETENESS-13):
- the member is `Serving` and its `expires_at` is in the future by the reader's clock (DynamoDB TTL deletion is cleanup only; the landed directory already carries `lease_expires_at_ms`, RT `rust/crates/directory/src/contract.rs:18`);
- the member can read the incarnation's format floor, when the caller knows it.

Revision is not a filter. An optional weight by the utilization in the member item gives load-aware placement with no service (C-SIMPLICITY-9).

### P4 Registers

| | |
| --- | --- |
| **Interface** | `get(k, consistent?)`; `put_if(k, condition, v)`; `delete_if(k, condition)`. Table only: TTL; one index over due deadlines |
| **Law (assumptions `A-table`, `A-obj-cas`)** | Each key is a linearizable compare-and-set register. The table needs a single region, conditional writes, and `ConsistentRead` for every lifecycle read; ingress reads may be eventually consistent (C-SOUNDNESS-21). A register object needs the store's conditional put on the provider version, which is strongly consistent |
| **Liveness** | The table, or the object store for register objects, is reachable |
| **Depends on** | DynamoDB in one region (the landed `directory` client, RT `rust/crates/directory/src/dynamo.rs`); the object store's conditional put (the landed ledger backend, RT `rust/crates/storage/src/reclaim/ledger.rs:38`, `ledger/remote.rs:60-80`) |
| **Failure** | Table: reads fall back to bounded caches; writes wait; serving, commits, failover and wake of cached names continue; lifecycle operations stop; deadlines fire late (`Overdue`). Register objects: as P2; collection waits; reads at old cuts on non-holder nodes refuse `basis-retired` rather than read unregistered |

**Two stores, one law.** Small, indexed, many-key state lives in the table. State tied to one incarnation's storage root and bounded by its live roots (EG5.6, `A3` OD-ST8) lives in one register object in the data bucket. Both give the same law. Splitting the law across two primitives would add a primitive with no new property.

**Key classes.** Every table key except names starts with the pool, or with the storage domain for deadlines, so that a child can arm its parent's disposal check (5.8). IAM grants write access per pool or domain through leading-key conditions (C-SIMPLICITY-18).

| Key | Store | Value | Only writer | Condition | Kind |
| --- | --- | --- | --- | --- | --- |
| `name#<name>` | Table | `{inc, state, pool, cell, lineage}`; state ∈ `Creating(inc)`, `Live(inc)`, `Dropping(inc)`, `Restoring{from, to, cut, lost?}`, `Moving{inc, from_pool, to_pool}`, `Dropped` | Lifecycle operations | Version, plus the transitions of T7 | **Authority for names** (T7) |
| `ledger` of `<inc>` | Register object under `data/<domain>/`, keyed by `<inc>` | Grants (signed by the tenure key, anchored in the fold), settlements, roots: long-read leases, `Hold`s, `Fork` edges, own `foreign_refs` (`A3:395-445`) | The holder for grants and its own `foreign_refs`; readers, workers and caches for their long-read leases | Provider version | **Safety state for collection** (T4) |
| `route#<pool>#<inc>` | Table | `{epoch, node, zone, state: Awake \| Parked, quarantine?}` | The node holding the newest epoch of `inc` | `epoch ≥ stored.epoch` | Hint |
| `member#<pool>#<node-id>` | Table | `{role: node \| worker, zone, addr, revision, formats, state: Serving \| Draining, utilization, expires_at}`, TTL | That node | Its own key | Hint |
| `worker#<domain>#<node-id>` | Table | The worker's member item, its jobs listener as `addr`, TTL. Holders route compaction jobs to a domain's workers by rendezvous over it | That worker | Its own key | Hint (a duplicated job is harmless: only the holder's `Publish` takes effect) |
| `due#<domain>#<bucket>#<inc>#<kind>` | Table | `{obligation, due_at}` | The holder that arms it, or the lifecycle handler that writes the intent | Create; delete on clear | Hint (timeliness only, EA15) |
| archive `hint` | Register object (`A2:274`) | Newest witnessed segment's genesis and base | Keepers | Provider version | Hint |

**Grants are anchored, not only signed.** A holder issuing a grant also commits its digest as a fold effect under its tenure (`GrantIssued`), so every later root carries it and `σ_cat` covers it. A grant is valid iff its digest is in the folded state of a root the checker installed; the signature (checked against the SPKI the grant carries) is defence in depth. This needs no per-epoch key lookup through P1, survives trimming and key renewal, and settled grants are pruned from the fold once destruction is confirmed. **Reads are protected by grace, not per-read leases** (owner decision, 2026-12-03). A read at a root may run until `s0 + grace/2`, where `s0` is when that root was last known current; the collection grace alone protects it. A read that runs longer takes a lease lazily (one ledger session per (node, root), refcounted locally) and then re-checks `root_registered`, refusing `root-collected` if it lost the race. There is no provisional registration of the head root: in-flight and unannounced objects are protected by grace since their creation. This keeps the ledger object off the read path. **Collection runs on nodes** (R5, OD-SP14): workers cannot delete. One node per pool, the first by `rank` over its pool's `member#` items, runs the domain's `collect`; several pools of a domain may each run it, which is safe because `collect` is duplicate-safe. Members are keyed by node id, not key digest, so a key change orphans nothing (C-SOUNDNESS-15). The route item has exactly one writer kind, ordered by epoch. `Parked` and `quarantine` are written by that same holder (C-SIMPLICITY-10). Operator `intent` is deleted. Operators use the admin requests `Release{d, to?}` and `Drain{node}` instead.

**Why the ledger is safe as a register.** A grant is signed by the tenure key and checked against an installed epoch before any delete (`A3:432-438`). So a wrong ledger value can stall collection or make a session's read fail closed (`A3:440-445`), and can never cause a delete of something reachable from `H`'s roots. Its writers are the pool's roles in its domain, and nothing outside the domain can reach it.

**Route forgery** (R-BREAK-5). IAM confines route writes to the pool, not to the true holder. Two local rules bound a forged item: readers cap `quarantine.expires` at `now + quarantine_TTL_max`; and a candidate that sees `route.epoch > head_lin.epoch` treats the item as forged and replaces it with `put_if(route == observed)`.

`share` and `read_fanout` are not on the name item. They are genesis `config` in P1, changed by a holder-committed `Config` record, so install never reads the table (R-COMPLETENESS-12). Ingress learns them from the node's preamble answer and caches them.

### P5 Key

| | |
| --- | --- |
| **Interface** | `generate(inc, unit) → gen_id`; `unwrap(gen_id)` (KMS `Decrypt` with `{domain, inc}` as the encryption context); `destroy(gen_id)`; `qualification() → {durable, irreversible_destroy, replica_in_step}` |
| **Law** | After `destroy` returns, no stored copy of that generation exists anywhere (EA17). Its assumption `A-destroy`: replacing the object in an unversioned key bucket leaves no readable copy of the old bytes |
| **Liveness** | KMS and the primary key bucket are reachable. `generate` and `destroy` also need the replica key bucket |
| **Depends on** | KMS: **one multi-Region key per storage domain**, which wraps (R-BREAK-3). **Two key buckets**: a primary in the region and one replica in the recovery region. Each is unversioned, with no replication, no backup plan and no Object Lock. An SCP denies `PutBucketVersioning` and `PutBucketReplication` on them. `generate` returns after both writes; `destroy` returns after both media hold a tombstone in place of the wrapped key. The tombstone holds no key material; it stays so that a destroyed generation id can never be created again. `qualification()` refuses to run if any of this drifts (C-SOUNDNESS-3, C-MIGRATION-7, R-COMPLETENESS-8) |
| **Failure** | No new `unwrap`. Holders keep the handles they have. Wake, failover and fork installs on nodes without a cached handle stop. `destroy` waits, so erasure is late but never false. **Keys are the single irreversible store**: a wrongful `destroy` makes every file under that generation unreadable, and the data bucket's versioning does not help |

It is implemented behind the landed `KeyService` trait and its `Qualification` (RT `rust/crates/crypt/src/service.rs:12-25`), replacing the EFS vault (`README` OS-10). Wrapped generations never enter the log, the archive or catalog pages. Those hold generation ids only.

**Why a replica.** `SPEC:366` lists a replica vault in the erasure inventory, and `A5` (OD-SC11, `A5:83`) chose cross-region recovery of "data, archive and vault", because a ciphertext replica recovers nothing without keys. Revision 1 dropped it without saying so (R-COMPLETENESS-8). Keeping it costs one more write per generation and one more delete per destroy, both bounded by the number of generations.

**Destroy delay.** A `destroy` that disposal or the collector plans is not run at once. It is armed as `due#…#<inc>#destroy` at `min(now + D_destroy, erasure deadline − margin)`. When it fires, the node recomputes `plan_unreachable` from the then-current ledgers and destroys only if the generation is still unreachable. This catches a plan computed on a stale view. It does not catch a deterministic bug in `plan_unreachable` itself; restore drills (6.1) are the control for that.

### P6 Identity

| | |
| --- | --- |
| **Interface** | `obtain(key) → cert`; `renew(key) → cert` (**the same key**); `verify(chain) → {node, cell, pool, role, not_after}` |
| **Law (assumption `A-auth`)** | A channel's peer key is held by the subject of an unexpired certificate under the region root. The certificate names `{node, cell, pool, role}` and never a database. The subject's `{cell, pool, role}` comes from the caller's task role, never from a field the caller chose. A process keeps one key for its life |
| **Liveness** | The CA and the issuance function are reachable within `T_cert/3` of each renewal |
| **Depends on** | A managed private CA per cell, plus one in region scope, in short-lived mode, under one regional root. One stateless issuance function per cell, and one in region scope, maps the caller's ECS task role to `{cell, pool, role}` and submits a CSR over the caller's key |
| **Failure** | No new certificates. Running processes serve until `T_cert` runs out, and release their holdings in order before it does (`SPEC:548`). **This is the only primitive we depend on whose outage eventually stops serving.** It is alarmed at `T_cert/3` |

**Why one CA per cell, not per pool** (C-SIMPLICITY-6). A CA per `{cell, pool, role}` would give every keeper a map from CA to scope, and pool creation would need CA provisioning. Instead keepers trust one CA per cell and read the scope from the URI SAN. The issuance function is about 200 lines, with no proof beyond `A-auth`. It is counted as a component, not hidden.

**Why the key stays fixed** (C-SOUNDNESS-15). The tenure records the claimer's key digest (OD-SP1). A renewal that rotated the key would fence every holder at every renewal. Renewal is therefore a CSR over the same key. SPIRE's default per-rotation key is ruled out.

**The port stays** (C-MIGRATION-9). `rtdb-identity` remains a thin port (`obtain`, `renew`, `verify`) with a deterministic fake for the simulator and one adapter.

---

## 3. Composition rules

Each rule is a structural gate, checked with `git grep` like `README:558-578`.

| # | Rule | Forbids | Gate (sketch) |
| --- | --- | --- | --- |
| **R1** | **Authority only in P1.** Two P4 classes carry safety state that derives from P1: the name item (T7) and the ledger (T4, whose grants are signed by a P1 tenure). No write or read of an incarnation consults the name item | A table value, certificate or cache deciding a write | No table client crate in `tenure`, `fold`, `reclaim`, `index`, or LK `src/stream/keeper` (extends G-SP2, G-SP4) |
| **R2** | **Durable state that safety reads lives in P1, P2, P5, or a P4 authority class** (names, ledgers). Every process except keepers is stateless. The anchor set is configuration under `A-anchor` (6.1) | Local durable state on nodes, workers, ingress or reconcilers | No persistence outside caches and spill in `node`, `multi`, `maintenance` |
| **R3** | **Coordination is a P1 claim or release, or a P4 compare-and-set.** Messages between processes are requests the receiver may refuse | Leases; leader election; conditional writes outside the register modules | `If-None-Match` only in the P2 writer module; `If-Match` and provider-version puts only in the P4 register-object module |
| **R4** | **The request path uses only P1, P2, P3, P5 `unwrap`, P6, P4 table reads and the P4 ledger.** Serving, failover and wake never wait on a reconciler, a table write, or a CA call | Placer-gated wake (`SPEC:466`) | Dependency gate on `agent`, `serve`, `ingress` modules |
| **R5** | **Background work is observe, then a pure plan, then acts from a declared effect set.** Two shells: the LK reconciler and the RT reconciler. Neither may make a `Writer` claim, append data, `trim`, `end`, `remove`, or `destroy`. Irreversible acts run only inside a pool-scoped node process, or inside LK's archive collector, and only with a precondition read from authority: `end` needs the name in `Dropping(inc)`, `Restoring{from: inc}`, or `Dropped` reached by a successful abort CAS from `Creating(inc)`; `remove` and `destroy` need the collector's or disposal plan under the current or final tenure, recomputed when a destroy delay fires; archive forget of an ended log needs `End` older than `H_arch` (C-SOUNDNESS-14, C-SIMPLICITY-8, R-BREAK-2, R-COMPLETENESS-10) | A background actor whose mistake ends or deletes a live database | Each loop module calls only `plan` and its act port |
| **R6** | **Every hint has one writer kind, with an order.** Route: the newest epoch. Member: its node. Due: its armer. Name: lifecycle operations | Multi-writer merges (C-SIMPLICITY-10) | IAM leading keys; writer modules |
| **R7** | **Intent first, with a deadline.** Every multi-step lifecycle operation first writes its whole intent as a name state (`Creating`, `Dropping`, `Restoring`, `Moving`) and, in the same handler, arms `due#…#<inc>#lifecycle`. Each later step is idempotent. When the item fires, the handler re-runs from the recorded state, and the last step deletes the item | Half-done operations that no one can find (C-SOUNDNESS-7, C-SOUNDNESS-8, C-SIMPLICITY-12, R-COMPLETENESS-11) | Lifecycle handler shape |
| **R8** | **One decider per count.** Nodes, workers and ingress: ECS target tracking. Keepers: the LK reconciler's roster class on ASG hooks | Two deciders (J21) | NC-TWO-DECIDERS (existing) |
| **R9** | **Every reconciler act is safe to duplicate.** Replicas run without election (R3), so each act states why a second run is harmless (table in 5.11) | Acts that assume a single runner (R-COMPLETENESS-18) | Review checklist on each act port |

### 3.1 System theorems

Each theorem cites only primitive laws and named assumptions. The numbering follows VER §4, extended.

| # | Theorem | Premises | EG | Reuses |
| --- | --- | --- | --- | --- |
| T1 | One write authority | L1 | EG1 | RT `Writer/Safety.lean:21`, `:30`; LK `Kernel/System.lean:259` |
| T2 | Hints are inert: every theorem except T4 and T7 holds with P4 hint values (route, member, due, archive hint) replaced arbitrarily | R1, R6, R5 | EG4 | Planned TR3 (`README:476`) |
| T3 | Exact reads at a cut, from any node, while the collection grace covers the read (it ends before `s0 + grace/2`), or a long-read lease or a `Hold` covers the root past that | L1, L2, L3, T4 | EG8 | `Read/Fresh.lean:15`; CU1–CU7 |
| T4 | Removal is safe: an object is removed, and a generation destroyed, only if it has been unreachable for at least the collection grace, with leases re-read at delete time, from every GC root of the incarnation, and from every descendant whose ledger does not show `foreign_refs = ∅` after its own `End` and disposal plan. The walk goes through ended descendants. A descendant with no ledger yet counts its genesis image as its references | L1 (grant under the current or final tenure), L3 (`plan_unreachable`), P4 (ledger), L2 discipline | EG6 | `Reclaim/Safety.lean:15`, `:76`; GR1, GR2; FP-3, FP-4 (`A3:404-409`, `:598`) |
| T5 | Forget is safe | L1, L3 (`trim_bound`, K = 2) | EG13 | KK23, AR2 |
| T6 | Failover is safe and bounded | L1, L3; holder-agent liveness only (C-SOUNDNESS-20) | EG3 | FO1 over `Takeover/Guard.lean:130` |
| T7 | At most one incarnation of a name is un-`End`ed, reachable and not declared lost, among those the name item mentions | A-table, L1 (`End` terminal), R5 (`end` only after a lifecycle CAS), R7, genesis before binding | EG1 (names) | New `Multi/Names.lean`, with its own register trace (C-MIGRATION-13) |
| T8 | Erasure: after generation `k` is destroyed, no copy under `k` is readable | P5 law, the inventory | EG18 | `Erase/Physical.lean:16`, `:109` |
| T9 | Λ-dependent reads stop within Λ of fencing, and before a release is sent. A sent release is never followed by service under the same tenure | L1, A-clock, release order | EG22 | `Serve/Lease.lean:40`; new lemma `release_closes_view` |
| T10 | Serving does not depend on the control plane | R4 as a gate | EG2 | G-SP2, G-SP4 |
| T11 | Bounded by configuration | L3 (`tail_bounded`), L1 (quota), EG5.6 (ledger bound) | EG3, EG5, EG13, EG14 | TB-1, PW2, FO1 |
| T12 | No live database is ended by background work | R5 | — | New, one lemma (C-SOUNDNESS-14) |
| T13 | Creation is never acknowledged on an ended log: `Live(inc)` is written only from `Creating(inc)`, and the orphan path ends `inc` only after it moved the name out of `Creating(inc)` | A-table, R5, R7 | EG1 (names) | Same `Names.lean` trace (R-BREAK-2) |

---

## 4. Every mechanism as a composition

Fates: **Kept** (as the composition shown), **Merged**, **Deleted**, **Deferred**, **New**.

### 4.1 Log tier

| Mechanism (where) | Fate | Composition |
| --- | --- | --- |
| Segments, `Extend`, chain seal from witnessed hints (`SPEC` §5.1–5.3) | Kept | P1, with the hint as a P4 register object |
| Live reconfiguration family (`README:686`, J24) | Deleted at W6-9, as planned | P1 `extend` |
| Trim, archive, forget, `create_floor` (`SPEC` §5.5) | Kept | P3 `trim_bound` → P1 `trim` → archive (P2) → forget. T5 |
| Archive collection after `End` (`README:198`, CO-12) | **Made explicit** | LK archive collector, guarded by `End` older than `H_arch` (5.8) |
| Three data voters; anchor journal with five (OD-SP4) | Kept | P1 configuration. The anchor journal has its own region-scope reconciler (6.1) |
| `ack_after_archive` (`SPEC:202`) | Kept | P1 `append` acknowledged when `archive_cut() ≥ pos` |
| Unguarded claim, `Guard::None`, `expect` (`SPEC:383`) | **Deleted** (OD-SP5) | P1 `release` recorded by keepers |
| Guarded claim `Quiet{q_W}` (`SPEC:384-387`) | **Merged** into the one claim | P1 claim admission |
| Pool manager per journal (`SPEC:229`) | **Merged** into the LK reconciler, class `roster` | ASG hooks → `Enroll`, `Retire` (LK `src/stream/journal.rs:142-213`) |
| Custodian (`SPEC:232`; LK `src/stream/repair/custodian.rs`) | **Merged** into the LK reconciler, class `custody` | Steward `claim(Custody)` → scope-preserving `extend` → `release` (5.11) |
| Keeper binary rollout | **New** | LK reconciler, class `deploy` (5.11) |
| Archive restore drill (W7-6, OS-26) | Kept | LK reconciler, class `drill`, read-only |
| Object-storage loglet (`SPEC:240`) | **Deferred** (OD-SP17) | — |
| Dormant tail (OPS §4.3) | **Rejected** (OD-SP17) | — |
| Signed time (`SPEC:654`) | Kept | P1 `stamp`, law L1-T |

### 4.2 Storage engine

| Mechanism | Fate | Composition |
| --- | --- | --- |
| Flush cut, `Publish`, `Announce`, K = 2 (`SPEC` §6.3) | Kept | Section 5.3 |
| Compaction on workers (`SPEC` §6.5) | Kept | Worker: P2 `get` → P3 `merge_step` → P2 `create` → submit. Holder: P3 `publish` → P1 `append`. Jobs go to `rank(job, worker members)` |
| Reads at a cut; fresh reads (`SPEC` §6.6) | Kept | P1 `head_lin` or token floor → P3 `read_cut` over P2 pages and the P1 slice. Short reads rely on the collection grace; a read past `grace/2` leases its root in the P4 ledger. T3 |
| Change feed below the trim floor (OD-ST5, `A3:807`) | Kept, **composed** | Section 5.15 |
| Forks, pull release (`SPEC` §6.7, `A3:390-414`) | Kept | Section 5.7. Detach is triggered by a deadline |
| Reclamation ledger (`A3:415-445`) | Kept, **placed** in P4 as a register object | The landed backend (RT `storage/src/reclaim/ledger/remote.rs`) |
| Collector by current-tenure grant (`SPEC` §6.8) | Kept | P3 `plan_unreachable` over all GC roots → grant signed by the tenure key → P2 `remove`. T4 |
| Disposal of an ended incarnation | **New, made explicit** (OD-SP15) | Section 5.8 |
| Erasure by crypto-shredding (`SPEC` §6.9) | Kept, on P5 | Section 5.10, with a pull for forked children |
| Format versions | **New** (OD-SP22) | `FormatFloor` record in P1; `formats` on member items; `rank` filter (5.5) |
| Batch times, receipts as system tables | Kept | P3 over P2 |

### 4.3 Placement, routing and control

| Mechanism | Fate | Composition |
| --- | --- | --- |
| Placer, cell and region (`SPEC:94`) | **Deleted** (OD-SP6) | `activate` (section 5.1). Pure `rank` with the member filters and an optional utilization weight |
| Route store; `preferred`, `standby`, `servers`, `intent` (`SPEC` §9.1) | **Merged** into P4 `route#` with one writer (OD-SP8) | `preferred` → `route.node`; `standby` → computed (OD-SP7); `servers` → top `read_fanout` of `rank`, with `read_fanout` from P1 config; `intent` → admin requests |
| Eight placer queues (`SPEC:766`) | **Deleted** | `wake`, `failover`, `standby` → `activate`; `park` → holder idle policy; `drain` → `SIGTERM` (5.5); `moves` → `release(to)`; `due`, `marks` → RT reconciler class `deadlines` |
| `Prefer`, `Unprefer`, `Held` (`A4:301`, `:490`) | **Deleted** | `release(to)` and `activate`; the holder writes `route#` |
| Exclusion window for displaced holders | **Deleted** | The keeper's `q_W` already spaces takeovers (`SPEC:386`) |
| Router tier (`SPEC:93`) | **Merged** into the `rtdb` binary as mode `ingress`, deployed as its own service (OD-SP16) | Section 5.1 |
| Preamble verdicts (`SPEC:498-504`) | **Merged**, 6 → 5 | `Accept`; `Redirect{to?}` (was `NotHolder`, `NotServing`); `HolderActive`; `Overloaded{dim}`; `Gone{rescope?}` |
| Members, deadlines, name registry tables | **Merged** into the P4 table | Key classes, section 2 |
| Deadline arm and clear (`SPEC:455`, SO-L1) | Kept | Section 5.13 |
| Lifecycle completion (a separate RT class in revision 1) | **Merged** into `deadlines` | R7's `due#…#lifecycle` item |
| Task protection; deploy-revision drains (`SPEC:636`, `:642`) | **Deleted**, gated on FC-SCALE (OD-SP12) | Self-drain on `SIGTERM` |
| Gray-failure watchdog `w_serve` (`SPEC:408-410`) | Kept | Holder-local: close view → P1 `release` → node exit |
| Gateway `Touch`, prober, `retry_activation` (RT `rust/crates/multi/src/control.rs:31`) | Deleted, as planned | `activate` with jittered backoff and at most `k` candidates |

### 4.4 Identity, isolation, keys

| Mechanism | Fate | Composition |
| --- | --- | --- |
| Issuer, cell and region (`SPEC:95`, §10.1) | **Replaced** (OD-SP13) | P6: private CA per cell and region plus a stateless issuance function |
| KMS-held CA key per scope | **Merged** into the managed CA | — |
| STS storage sessions (`SPEC:534`) | **Deleted** (OD-SP14) | ECS task roles per pool: node and worker roles, scoped to the pool's storage domain |
| Key service and EFS vault, replica vault (`SPEC:535`, `:366`) | **Replaced** by P5 on a primary and a replica key bucket (OD-SP15) | Landed `KeyService` trait |
| Genesis scopes, tenure key (`SPEC` §10.3) | Kept | P1 + P6. Custody extends keep scopes |
| Steward role | **New, from `Role::Pool`** (OD-SP11) | P6 role, P1 `Custody` admission |
| Name registry (`SPEC` §10.4) | Kept on P4, with `Creating`, `Restoring` and `Moving` added (OD-SP9) | T7, T13 |
| Pool and domain creation | **Owner step** (infrastructure as code), like a new cell | ECS services, task roles, KMS key, IAM leading keys, scope values |

### 4.5 Admission, scaling, time

| Mechanism | Fate | Composition |
| --- | --- | --- |
| One refusal vocabulary, `limits_nested` (`SPEC` §11.1) | Kept. `issue rate` is removed as a tenant dimension. `wakes in flight` becomes per node, with a reserved failover share applied after A6 | P3 `admit` at node and ingress |
| DRR over the share key (`SPEC` §11.2) | Kept | The share key is P1 config, read at install |
| Scaling deciders (`SPEC` §11.3) | Kept, uniform | ECS target tracking for nodes, workers and ingress. The LK reconciler for keepers. R8 |
| Timing laws (`SPEC` §12) | Kept, minus the object-loglet guard | Section 7 |

---

## 5. Sequences as compositions

Notation: `→` means "then". Each step names its primitive. "Safe by" names what makes a crash or duplicate after that step harmless.

### 5.1 `activate`: the one composition for wake, failover, moves and drains

Run by ingress, then by one candidate node.

| Step | Who | Operation | Safe by |
| --- | --- | --- | --- |
| A1 | Ingress | Resolve the SNI name to `(inc, pool)`: cache, else P4 `get(name#)`. `Creating`, `Dropping` and `Restoring` are refused retryably. `Moving` tries the target pool first | T2. A stale entry ends in `Gone` and a re-resolve |
| A2 | Ingress | Candidates: `route#<pool>#<inc>.node` if cached or readable, then `rank(inc, members(pool))` after the filters. The first fallback is in another zone than the hinted node, and that is the computed standby | T2 |
| A3 | Ingress | Preamble `Connect` to the hinted node. `Accept` → splice. `Redirect{to}` → try `to`. Unreachable or `Redirect{None}` → A4 | T2 |
| A4 | Ingress | `Activate{inc}` to the next candidate, at most `k` of them | T2 |
| A5 | Candidate | Single-flight per `inc`. P1 `head_lin`. `ended` → `Gone`. If `route.epoch > head_lin.epoch`, mark the route item forged (P4, section 2) | Read only |
| A6 | Candidate | Classify and redirect. Released to another node → `Redirect{released_to}`. A writer tenure that is not released, with a `holder_node` this node can reach → `Redirect{holder_node}`. Otherwise admit with P3 `admit`: a released tenure is a wake, an unreleased one a failover, which draws on the reserved failover share. `Overloaded` → ingress tries the next candidate | Refusal before any effect |
| A7 | Candidate | P1 `claim(Writer)`. The keepers grant it at once after a release, after `q_W` of quiet otherwise, and refuse `Active` in all other cases. `Active` → `HolderActive{holder_node}`: ingress backs off and retries the named holder, never the next candidate (C-SOUNDNESS-17) | L1 |
| A8 | Candidate | P1 `read` from the newest `Announce` → P2 top page → P5 `unwrap` → P3 `install` and catch up → `Writable`. `FormatUnsupported` → `Redirect{None}` and the candidate is skipped | L3, T11 |
| A9 | Candidate | Best-effort P4 `put_if(route#, epoch ≥ stored)`. A failure is retried in the background and ignored | T2 |

**Ingress actions, one per verdict.** Splice; try another candidate; back off and retry the named holder; refuse the client after `k`; re-resolve the name.

**Dependencies.** Keepers, object storage, KMS (or a cached handle), the candidate's certificate. It needs no reconciler, no table write and no CA. Because `head_lin` names the holder and the addressee, a stale or missing route hint costs one redirect, not a loop (R-BREAK-6).

**Bound.** `SPEC:428`'s failover bound, with the placer step gone. After a release, the `q_W` term is zero.

**Interim before W8-14.** Keepers do not yet record releases or holder nodes. Until then:
- every wake claims with `Quiet{q_W}`. A parked database has been idle far longer than `q_W`, so the claim is granted at once, and a second concurrent waker is refused `Active` (`SPEC:386`);
- unguarded claims are used only after an addressed `Release{to: me}`. This is check-then-act: a slow addressee can fence a successor that claimed after `q_W` (R-BREAK-9). That costs availability for one `q_W`, never safety, and ends at W8-14;
- `HolderActive` carries no holder. Ingress re-reads `route#` with `ConsistentRead`. If the table is down, ingress backs off and walks the remaining candidates. Failover of an uncached database during a table outage can therefore stall until the table returns. The down table marks this.

This needs a one-line change to the tenure plan's filter (RT `rust/crates/tenure/src/policy.rs:25-28` accepts unaddressed releases today) and to the Lean law `expect_iff_released` (RT `Writer/Policy.lean:62`). It also reinterprets one input: `Observation.preferred := Some(true)` exactly when the node received `Activate` (C-MIGRATION-4).

### 5.2 Write

Client → ingress (cache, or A1–A3) → holder: P3 `admit` → time assignment → resolve → P1 `append` → quorum acknowledgement. Unchanged from `SPEC:44`.

### 5.3 Flush

1. Holder: P3 freeze at `hi`.
2. P2 `create` level-0 files for `(flushed, hi]`. The holder writes them, or a worker writes them from the log.
3. P1 `append(Publish…)`, admitted by P3 `publish`.
4. P1 `append(Announce{through = hi, root, σ_cat, keys, t_through})`, admitted only if `image_complete`.
5. P1 `trim(trim_bound)` with K = 2.
6. Archive (P2), then forget (T5).

Safe by L2 and L3. Unchanged from `SPEC` §6.3.

### 5.4 Unplanned failover

`activate`, with A6 finding a writer tenure that is not released, and the holder unreachable from the candidate. A7 waits for the keepers' `q_W`.

**Mass failover after a zone loss.** Nothing marks nodes dead in bulk. Each database fails over on demand, bounded by node admission and the keepers' fair queues. Node target tracking keeps one zone of headroom (`SPEC:644`).

### 5.5 Planned move, drain, deploy and formats

- **Move one database** (admin `Release{d, to?}`, or the node's own hot-shed policy). Holder: P4 `put_if(route#…)` naming `to`, if known → close view and stop appends → P1 `release(to)` → answer `Redirect{to}`. Every candidate sees `released_to` in `head_lin` and redirects there. If `to` never claims, others are admitted `q_W` after the release.
  - If the holder is unreachable, nothing happens. A move never turns into a takeover (`SPEC:436`).
- **Drain a node** (`SIGTERM` from an ECS rolling deploy or scale-in, or admin `Drain`):
  1. P4: mark its own member item `Draining`, keeping the address (C-SOUNDNESS-9). New wakes now skip it.
  2. For each holding, at a local rate and most active first: P1 `release(to = rank successor)`.
  3. Delete the member item, then exit.

  Holdings not released within the stop timeout fail over through the guard after `q_W`. That is safe and only slower.
- **No revision herding** (R-BREAK-8, R-COMPLETENESS-13). Revision is not a filter in `rank`, so a single canary is one candidate among many. The cost: a rolling deploy may move a database more than once, which FC-SCALE × deploy measures.
- **Format floor.** A holder writes a new record or page format `v` only after it has appended `FormatFloor{v}`. It appends it only when its pure policy allows, for example when every `Serving` member of the pool has advertised `formats ∋ v` for a set time. `rank` excludes members that cannot read the incarnation's floor, and install refuses `FormatUnsupported` (not a poison) if a hint was wrong. Rolling back below `v` is a stated limit (section 8): old-binary nodes are then never candidates for that database.
- **Fleet pacing** is ECS's `minimumHealthyPercent` and `maximumPercent`. The landed `stopTimeout = 90` (`README:807`) bounds a drain. Task protection is deleted only after FC-SCALE × deploy shows that drains fit in it (C-MIGRATION-16).

### 5.6 Park and wake

**Park** (holder idle policy):
1. Flush cut at the head → `Announce` A₁ → `Announce` A₂ covering A₁ (P2, P1).
2. P1 `trim(A₁)`.
3. P4 `put_if(route#, state = Parked, epoch ≥ stored)`.
4. Close the Λ view and stop appends, then P1 `release(to = None)`.
5. Drop caches and key handles.

**While parked.**
- No actor runs for `d`, and no timer is armed for it (EG14).
- Its keeper state is the head segment, bounded by the quota.
- Obligations are `due#` items.
- A keeper loss is handled by the LK reconciler's custody class (section 5.11).

**Wake.** A request for `d` or a due deadline runs `activate`. A6 sees `released`, so A7 is granted at once. A8 installs from the top page and folds a two-record tail.

Wake depends on no placer and no route store. **The stated limit at `SPEC:466` is deleted.**

### 5.7 Create and fork

**Create name `n`.** Intent first, then genesis, then the binding (C-SOUNDNESS-6, R-BREAK-2).

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | P4 `put_if(name#n: absent \| Dropped → Creating(inc))` and `put(due#…#<inc>#lifecycle)` at `now + T_lifecycle` | R7 |
| 2 | P1 `genesis(inc)`. An unbound genesis is unreachable, because routing goes through names and ids are never reused | L1 |
| 3 | P4 `put_if(name#n: Creating(inc) → Live(inc))`, then delete the due item | T13 |
| — | **When the due item fires** with the name still `Creating(inc)`: the handler finishes if the genesis exists (step 3), else aborts: `put_if(Creating(inc) → Dropped)`, and **only if that CAS succeeded** a pool node runs P1 `end(dispose)` on `inc` | R5, T13 |

A slow creator whose step 3 races the abort loses the CAS and reports failure. It can never report success on an ended log.

Activators never create logs. A `NotFound` log is answered `Gone`.

**Fork `P` at `s` to a new name `c`.**
1. `activate(P)`.
2. The holder ensures an `Announce` at `s` (5.3). A fork below `P`'s newest `Announce` needs a retained root with `through = s` (a recovery root or a `Hold`); otherwise it refuses `basis-retired` (`A3:395-396`).
3. P1 `append(Fork{child, s})` on `P`, and P4 `put(due#…#<child>#detach)` at `now + T_detach`.
4. Steps 1–3 of create, with the child's genesis image set to `P`'s top-page digest. The name CAS is conditional on `absent | Dropped` (C-SOUNDNESS-22).

No object is copied. Parent files are released by pull (FP-3, FP-4). When `detach` fires, the deadlines class wakes the child, whose compaction takes its ancestor-owned inputs and writes child-owned outputs (`A3:414`). A cross-pool fork is allowed only within one storage domain.

### 5.8 Drop and disposal

| Step | Operation | Safe by |
| --- | --- | --- |
| 1 | P4 `put_if(name#n: Live(inc) → Dropping(inc))`, and arm `due#…#<inc>#lifecycle` | R7 |
| 2 | `activate(inc)`. The holder reads `name#n` with `ConsistentRead`, sees `Dropping(inc)`, then P1 `end(dispose = true)` | R5 precondition; `End` fences every holder and reader (`SPEC:576`) |
| 3 | P4 `put_if(Dropping(inc) → Dropped)`. The lifecycle item now names disposal | T7 |
| 4 | The deadlines class sends `Dispose{inc}` to a node of the pool | Request only |
| 5 | That node runs P3 `plan_unreachable` over `inc`'s final root and ledger, and the `foreign_refs` of every descendant that is not fully disposed, ended or not (T4). It removes the unreachable P2 objects and arms destroys (P5 destroy delay) for each generation under which no reachable file is wrapped | T4, T8 |
| 6 | If descendants still hold references, `inc` stays *disposing*. When a child detaches, its holder arms `due#<domain>#…#<parent>#dispose`, which repeats step 5 | EG14: nothing periodic |
| 7 | When disposal is complete, the node deletes `inc`'s ledger and the lifecycle item. LK's archive collector removes `inc`'s archive leaves, records and hint once `End` is older than `H_arch` | R5 (archive forget guarded by `End`), T5 |

**The grant for an ended incarnation.** `End(dispose)` is the final tenure's grant. The plan is always computed at disposal time, never before `End` (C-SOUNDNESS-2). A crash at any step is finished when the lifecycle item fires again.

**Why descendants that are ended still count** (R-BREAK-1). A dropped child `C` may still hold a durable `Fork{G}` root whose target contains a file of `P`. `C` is not live, but its grandchild `G` reads through it. Only `C`'s ledger showing `foreign_refs = ∅` after its own disposal plan releases `P`'s files, which is the annex rule (`A3:404-409`). The simulation control SS8 (`A3:692`) gains the chain `P → C → G` with `C` dropped first.

### 5.9 Restore and declared-loss salvage

**Restore** to a system time (O7, R-COMPLETENESS-4; EG-W4) is **in place**: the same incarnation, journal, keys and name. Restore and fork reach any cut `c` in the restorable range `[from, through]` (`from` = the readable floor, `through` = the head's system time), reported apart from the readable floor by `RestorePoints`. A fork carries `ForkBasis{parent, at, image, cap: Some(t_c)}` in its genesis (CONTRACT §3); a fork at the head carries `cap: None`. Lifecycle requests: `RestoreAt{name, as_of, keep_undone}` and `Fork{.., as_of}`. **Why not fork-and-rebind:** a successor reads inherited files under the predecessor's keys, so an erase in it would leave the subject decryptable in the ended predecessor's files until disposal grace, past `δ_e`, and forks taken earlier from the predecessor would miss the erase.

**The history law.** RTDB storage is bitemporal, and compaction keeps every row version whose system-time end is newer than `now − history_window`. The current root read through `with_system_time_cap(t_c)` therefore answers every cut `c` with `t_c ≥ floor = now − history_window`. Restore and fork at `c` are a fork whose basis is (current root, cap `t_c`): no archive replay, no retained old roots, no `Hold`, and the parent is not woken for history. **The readable floor** is folded and monotone: `floor = max(previous floor, newest announced t_through − history_window)`. One accessor serves the read gate, definition eviction and compaction's drop test. Widening the window applies only going forward: history grows from the change, and days already behind the floor never come back. Narrowing applies at once. A fork or restore child inherits its parent's window at the pin, and may change it later with an ordinary `HistoryWindow` record. Until the compaction retention horizon exists (after EG-W3), compaction keeps every superseded version, so as-of reads are exact back to the floor.

**Erasure reaches history (O7).** Ordinary compaction keeps every version inside the window, so erasure cannot ride on it. An `Erase` is a directed rewrite that drops every version of the erased rows regardless of the window, within `δ_e`. The same rewrite must reach every fork descendant whose root still names an affected file. Descendants are woken for it: a parent wakes each laggard at most once per grace, and every route to idle arms the erasure deadline as a due item (5.12). After it, an as-of read or restore at a cut before the erase sees the erased rows as absent. **This is a stated product limit, not a bug** (limit 12).

| Step | Operation | Safe by |
| --- | --- | --- |
| 0 | Check `t_c` is in `restorable_range` of `inc` (or a named pin). Otherwise refuse `basis-retired` before any write. The name stays `Live(inc)` throughout | Read only |
| 1 | The holder seals its tenure (no Λ view stays open across the restore) | T9 |
| 2 | With `keep_undone`, fork the pre-restore head into a new incarnation first (5.7), so the undone history stays reachable | L1, L2 |
| 3 | The holder appends `Restored{cap: t_c, at, root}` with the masking bit (CONTRACT §5a): the head's catalog becomes the root covering `t_c`, read with cap `t_c`. Idempotent: a repeat with the same `t_c` finds it | P1, L1 |
| 4 | Change feeds see a typed discontinuity; a consumer resuming between `c` and the restore is refused `feed-restored` | 5.15 |

**The fold-state rule** (which lifted the hold for reads). Every piece of fold state at `c` is one of three things:
- **user-visible state, versioned by system time or derived at `c`:** rows, deletes, receipts, `rtdb$batches`, table definitions and custody groups;
- **incarnation control state, fresh from the child's genesis and never copied;**
- **physical state, recomputed.**

A piece that fits none of these gets versioning or a stated limit, never an archive dependency.

Requests by name during the restore are refused retryably. Files superseded by the restore stay subject to ordinary collection and erasure, because they belong to the same incarnation.

**Erasure through ended ancestors.** A fork child's erase also condemns an ended (dropped) ancestor's superseded files and generations with the erase's deadline when no live database still reaches them, and arms them as obligations. Disposal grace alone would leave them decryptable past `δ_e`.

**Declared-loss salvage** (R-COMPLETENESS-5). When a segment loses its majority before archive or extend, the owner declares the loss (an owner step under EG23, `README:208`). Salvage (LK `Attest/Salvage.lean:109`) builds `inc''` with a `Lineage` record (RT `rust/crates/types/src/kernel.rs:297-300`). The name moves through the same state: `Live(inc) → Restoring{from: inc, to: inc'', cut, lost: evidence}`, precondition the `Lineage` record in `inc''`'s genesis. Step 3 is replaced by a best-effort `end` on `inc` that the lifecycle item retries, because a log with no majority cannot accept `End`. If `inc`'s keepers ever return, that `end` fences any old holder. Writes acknowledged on `inc` after the declared cut are lost; that is what the owner declared. Clients see `Gone` on old tokens and cursors (XC7).

### 5.10 Erasure

1. Holder: P1 `append(ERASE…)`. P3 applies its meaning (RT X6, X7).
2. Views admitted before it answer until `δ_e`, then refuse.
3. Compaction rewrites the affected files under a new generation. The holder accepts them by `Publish`.
4. For each child that still reaches a file under the old generation (`Fork` edges in the ledger), the holder arms `due#…#<child>#erase_pull` (R-COMPLETENESS-9). The deadlines class wakes the child, whose compaction rewrites those inputs and applies the inherited erase (SS8, `A3:692`).
5. The holder's collector arms P5 `destroy(old generation)` with the destroy delay once no reachable file, including descendants' `foreign_refs`, is wrapped under it.
6. The receipt is issued after every inventory row is confirmed, including the replica key bucket (`SPEC:361-366`).

If the database is parked when an obligation is due, its `due#` item makes the deadlines class run `activate`. **Bound.** An erasure receipt with forks takes at most `δ_e` plus one wake per descendant, so the fork fan-out limit (`SPEC:604`) is also an erasure bound.

### 5.11 Keepers: loss, replacement, deploy, drill

1. **Loss.** ASG replaces the instance. The LK reconciler's `roster` class appends `Retire` for the lost keeper and `Enroll` for the new one (LK `src/stream/journal.rs:142-213`).
2. **Awake segments.** Each holder sees the loss as a `due` cause and extends its own segment onto a healthy keeper with `place` (LK `src/stream/placement.rs:16`). With two zones left, `place` already fills the ensemble with the next keeper by score (`placement.rs:41-50`).
3. **Parked and holderless segments.** Each surviving keeper enumerates, locally, its own segments whose ensemble includes the lost keeper. That scan is bounded by its quota (C-SIMPLICITY-13). The `custody` class then runs, for each, behind live segments at a stated rate: steward P1 `claim(Custody)` (granted at once, because the tenure is released) → P1 `extend` onto new members, scopes unchanged → P1 `release(None)`.
4. **Planned retire.** `Retire` → the keeper raises `create_floor` → holders and custody extend away → the ASG lifecycle hook completes once the keeper is drained.
5. **Binary deploy** (R-COMPLETENESS-14). The `deploy` class rolls the keeper binary one keeper per zone at a time. For each keeper: ask it whether every segment it hosts has its other voters healthy (a keeper-local answer); if so, set that keeper's pinned version (SSM); its host supervisor restarts the process in place; wait until it has caught up. Instance-store data survives a process restart. A deploy gate forbids launch-template changes that replace instances (LK `deploy/terraform/logkeeper-cluster/main.tf:124`, `user_data_replace_on_change = true`, already planned for removal in `A2` and `README` OS-12).
6. **Drill** (R-COMPLETENESS-15). The `drill` class reads a sampled archive range and checks it with `verify_snapshot`. Its effect set is empty; its output is an alarm (W7-6, OS-26). The RT reconciler has the matching class: a sampled `install` of a parked database from P2 and P5 on a scratch process, with no claim. **Because the drill has no effects, the custody path is exercised elsewhere:** preview cells run keeper-loss and custody-move drills on a schedule (at least daily), not once, and a failure pages. A production cell may not take traffic until its preview cell has a clean run of both within the last week.

**Region scope** (R-COMPLETENESS-6). The anchor journal's keepers have the same four classes, run by a region-scope instance of `logkeeper reconcile` with region-scope credentials.

**Duplicate acts** (R9, R-COMPLETENESS-18).

| Act | Why a duplicate is harmless |
| --- | --- |
| `Enroll`, `Retire` | Idempotent by keeper id |
| ASG hook completion | The hook token completes once |
| Custody claim, extend, release | Work is partitioned by `rank(segment, reconciler replicas)`. A duplicate claim fences the other; the loser retries later. Liveness only |
| Keeper version pin | Same value written twice; the keeper-local health check runs before every restart |
| Due item fire (RT) | Every handler re-runs from authority state and is idempotent (R7) |
| Drill | Read-only |

**Measured control.** The window between a zone loss and the moment every parked head is back to three voters, as a function of parked heads per keeper. A second loss inside that window makes those heads unsealable until declared-loss salvage. The archived `Announce`s mean no data below the archive cut is lost. If the window exceeds its target at the planned fleet size, the object loglet becomes required (OD-SP17).

### 5.12 Cross-cell move and pool move

**Pool move `A → B`** (same storage domain only, so keys and objects need nothing):
1. P4 `put_if(name#n: Live(inc, A) → Moving{inc, A, B})`, and arm the lifecycle item.
2. Holder: P1 `extend` with `writer_scope = B` → close view → P1 `release(None)`.
3. P4 `put_if(Moving → Live(inc, B))`.

While the name is `Moving`, ingress tries pool B first, then A. An old-pool node is refused `Unauthorized`. That refusal must be definite (J16, W1-8; today it maps to `Unavailable`, LK `src/stream/proposer/mod.rs:258-263`) and must carry the newest `writer_scope`. The node then answers `Gone{rescope: B}`. Completion re-runs from `Moving` when the lifecycle item fires (C-SOUNDNESS-7).

**Cross-cell move** (deferred with many cells, OD-SP17): the same shape. The `Moving` state names the cells. Step 2 is: extend with the target cell's scope → release in the source cell → claim in the target cell → extend onto the target cell's journal (`SPEC:675-680`). Identity, positions and tokens do not change (EG15). It requires both cells in one storage domain, or a copy.

### 5.13 Deadlines

- **Arm.** The holder runs P4 `put(due#…)` before it appends the arming record (SO-L1). Lifecycle handlers arm `lifecycle` items with their intent write (R7).
- **Fire.** The RT reconciler's `deadlines` class queries the due index up to now and runs the item's handler: `activate` through ingress for database obligations (`detach`, `erase_pull`, `dispose`, `destroy`, flush and erase deadlines), or the lifecycle handler for `lifecycle` items.
- **Clear.** The holder or handler deletes the item when the obligation completes.

A lost or late item can only make the obligation late (`Overdue`), never wrong (EA15).

### 5.14 Poison records

A deterministic fold fails the same way on every node (OPS §6.4). The guard is narrow (C-SOUNDNESS-13, C-SIMPLICITY-10):
- It fires only on a typed, deterministic fold refusal (`install_refuses_cleanly`). Throttles, timeouts, memory refusals and `FormatUnsupported` never set it.
- The claimer holds the newest epoch at that point, so it may write `route#.quarantine = {pos, record digest, binary version, expires}` under the epoch condition.
- Nodes running the same binary version refuse `Activate` for that incarnation until `min(expires, now + quarantine_TTL_max)`. A node on a different version ignores it and tries.

A wrong or forged entry costs at most `quarantine_TTL_max` of availability for one database, and a forged epoch is detected at A5 (R-BREAK-5). A real bug needs a fix, which is a defect, not normal operation.

### 5.15 Change feed

(R-COMPLETENESS-3, following OD-ST5, `A3:807`.)
- **Serve.** P3 `changes` over P2 pages and `rtdb$batches` for positions at or below the newest `Announce`; above it, over the P1 slice (CF-1, `A3:609`).
- **Where.** Any node of the pool, chosen by `rank` like a read. A consumer at the head waits by the holder's push when the database is awake, or by `head_lin` polling with backoff when it is not.
- **Never wakes.** A feed request never claims. Only a write wakes a database.
- **Pins.** A cursor pins nothing in P1 (OD-ST5). Its floor is `historyFloor`. A consumer that needs a longer floor uses an explicit `Hold{FeedCursor}`, which is a GC root and, like every pin, expires within `W_max`.
- **Refusal.** A cursor below `historyFloor` is refused with a typed `historyFloor` refusal.

---

## 6. Components and what stops when each is down

### 6.1 Components

| Component | Binary and mode | State | Scaled by | Its failure means |
| --- | --- | --- | --- | --- |
| Keeper | `logkeeper` | Segments on local NVMe; `create_floor` | LK reconciler `roster` on ASG | Its segments run on the rest of their quorum, and are extended |
| LK reconciler | `logkeeper reconcile`, 2+ per cell and 2+ in region scope; classes `roster`, `custody`, `deploy`, `drill` | None | Fixed | Keeper count, custody, keeper deploys and drills wait |
| Node | `rtdb node` | Holdings, caches | ECS target tracking | Its databases fail over by `activate` |
| Worker | `rtdb worker` | None | ECS target tracking | A job is lost or duplicated; a stale result is refused |
| Ingress | `rtdb ingress` | Bounded caches of names, route hints, members, config | ECS target tracking | Clients reconnect through another ingress |
| RT reconciler | `rtdb reconcile`, 2+ per region; classes `deadlines`, `drill` | None | Fixed | Deadlines and crashed lifecycle operations fire late |
| Issuance function | Stateless, per cell and region | None | Managed | As the CA |
| Object storage | Managed | Files, pages, ledgers, archive | Managed | See 6.2 |
| Key buckets + KMS | Managed | Wrapped generations (primary and replica); one key per domain | Managed | See 6.2 |
| Table | Managed (DynamoDB, one region) | Names, route hints, members, deadlines | Managed | See 6.2 |
| Private CA | Managed, per cell and region | CA keys | Managed | See 6.2 |
| Infrastructure APIs | ECS, ASG with SQS hooks, SSM (runtime limits, pinned keeper version, anchor set), Cloud Map (discovery), IAM | Configuration | Managed | See 6.2 |

**The anchor set** (`A2:507`, SSM `/logkeeper/<region>/anchors`) is trust input to every `stamp` verifier. It is named assumption `A-anchor`: the configured set is the one the owner approved. Changing it is an owner step, checked by a deploy gate against the anchor journal's own roster.

### 6.2 Down table

Columns: **C** commits on awake databases; **R** reads; **F** failover; **W** wake; **M** planned moves, drains and deploys; **K** keeper replacement; **L** create, drop, fork, restore; **E** erasure timeliness for parked databases.

| Down | C | R | F | W | M | K | L | E |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| One keeper of a segment | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Two keepers of a three-voter segment | ✗ for that segment until extended; archived positions safe | Files and archive ✓; tail ✗ | ✗ for it | ✗ for it | ✗ for it | ✓ | ✓ others | ✓ others |
| One zone | ✓ (2 of 3) | ✓ | ✓ within headroom | ✓ | ✓ | ✓ | ✓ | ✓ |
| Object storage | ✓ until `U` refuses | Cold ✗; old cuts off the holder refuse | ✗ (install) | ✗ | ✓ (release needs no P2) | ✓ | ✗ | ✗ |
| Primary key bucket or KMS | ✓ (cached handles) | ✓ awake | ✗ without a cached handle | ✗ | ✓ | ✓ | ✗ | ✗ (late) |
| Replica key bucket | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | New generations wait | ✗ (late) |
| Table | ✓ | ✓ | ✓ cached names (after W8-14; before it, only if the route hint was written, 5.1) | ✓ cached names; ✗ uncached | ✓ (member marks wait; drains still release) | ✓ | ✗ | ✗ (late) |
| LK reconciler | ✓ | ✓ | ✓ | ✓ | ✓ (keeper deploys wait) | ✗ (parked heads wait) | ✓ | ✓ |
| RT reconciler | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | Started ones finish late | ✗ (late) |
| CA or issuance function | ✓ until `T_cert` | Same | Same | Same | New nodes ✗ | New keepers ✗ | Same | Same |
| Infrastructure APIs | ✓ | ✓ | ✓ | ✓ | Deploys and scaling ✗ | ✗ | ✓ | ✓ |
| A node | Its holdings fail over | Others ✓ | — | ✓ | ✓ | ✓ | ✓ | ✓ |
| An ingress task | Its connections drop; clients reconnect | | | | | | | |
| P3 bug on one record | ✓ others | ✓ others | ✗ for that database | ✗ for it | ✓ | ✓ | ✓ | ✗ for it |

**Rejection test** (OPS §6.1, adopted as a gate). No C or R cell is ✗ for a component we build, except P3 for one poisoned database, and P6 after `T_cert`. The table, the infrastructure APIs and the reconcilers never stop serving. The current `SPEC` fails this test for wake (`SPEC:466`).

---

## 7. Timing laws

| Law | What it bounds | Kind | Change |
| --- | --- | --- | --- |
| Λ (serving lease) | How long a node answers reads that depend on its view, and closure beyond the model | Safety, `lease::valid` | Closed before a release is sent (T9) |
| `δ` | Erasure visibility: views admitted before an erasure answer until `δ_e`, then refuse | Safety | — |
| `stamp` | Signed time from keeper ensembles | Safety (L1-T) | — |
| `q_W` (keeper-local) | Minimum quiet before a claim on a tenure that is not released; spacing of such takeovers | Safety, keeper-local, **a genesis parameter ≥ `Q_cell`**, with `Q_cell ≥ Λ/(1−ρ)` a deploy gate | No longer claimer-chosen |
| `T_cert` | How long a removed node can still claim in its old pool; how long nodes serve through a CA outage | Exposure and liveness | — |
| Collection grace | How long a root stays readable after it stops being current, and how long a new object is protected before any root names it. Reads end by `s0 + grace/2` or lease | Safety under A-clock; config floor `grace ≥ 4 × flush_max_age + 60 s` (the job lease), refused at startup otherwise | New (replaces per-read sessions) |
| `H_arch` | When LK forgets archived records (default 7 d). **Erasure bound:** archived records hold RTDB payloads, so either they are ciphertext under the database's own unit generation `(inc, gen)`, the key erasure destroys (then `H_arch` is free; a record sealed only under the domain or KMS key does not count, because erasure never destroys that key), or `H_arch + T_forget ≤ δ_e`, checked where `H_arch` is configured. **RTDB takes the ciphertext arm:** every journal entry is sealed whole under its `(inc, gen)` (RT `db/src/journal.rs:193-205`), and Logkeeper sees only framing. Verification: the end-to-end erasure test must decrypt-fail every retained journal record after `destroy_retired_generation` | Retention and erasure | New |
| `history_window` | Per database, ≤ `W_max` = 35 days, a folded `HistoryWindow` record, inherited by fork children at the pin. Readable floor = `max(prev, newest t_through − window)`, monotone. Widening only applies going forward; narrowing applies at once | Policy; extends version lifetimes only | New (O7) |
| ~~Object-loglet version guard~~ | — | — | Deferred with the loglet |

Everything else is liveness or policy and decides nothing: `w_serve`, deadline `due`, member `expires_at`, the drain rate, `T_lifecycle`, `T_detach`, `D_destroy`, `quarantine_TTL_max`, the format-floor wait, ingress backoff and `k`.

---

## 8. Stated limits

1. **One writer per database.** One holder and one quorum log bound one database's write rate. Applications shard by key across databases. The only hook is the optional per-table locality key (`SPEC:703`).
2. **The quorum log on local NVMe is the cost floor.** A parked database costs its bytes plus one head segment on three keepers and two table items, until the object loglet lands (OD-SP17).
3. **Isolation is per storage domain for objects and keys, and per pool for claims and compute.** A compromised node reaches its pool's logs and its domain's objects and keys. A dedicated domain is the remedy for storage isolation, and it must be chosen at creation.
4. **Three voters accept a narrow window.** Zone loss plus one more keeper of a segment, before archive or extend, loses unarchived acknowledged data and needs an owner-declared salvage. `ack_after_archive` closes it per database.
5. **Regional managed services are shared fate:** object storage, KMS, the table, the CA. Their outage is a stated region-wide limit, never a safety premise. The degradation order is: lifecycle first, then wake of uncached names, then wake, then cold reads, then commits after `U`, then everything after `T_cert`.
6. **One cell per region** until many cells land (OD-SP17). The cell is the blast radius of our processes in that region. `cell` stays in every scope, so no data migrates later.
7. **No cell-wide wake rate.** Wake load is bounded by node admission and keeper fair queues, and capacity by node autoscaling. FC-LOAD must pass without a global limiter.
8. **Placement is rendezvous plus admission.** A wake may land on a busy node. It is refused before any effect and goes to the next candidate.
9. **After a membership change, cold ingress caches misroute once.** That costs one `Redirect`.
10. **Custody work after a keeper loss grows with the number of parked heads.** Its window is a measured control (5.11).
11. **A move across storage domains is a copy** whose cost grows with data size.
12. **History is bounded by the window, and erasure reaches it.**
    - As-of reads reach any cut at or above the readable floor, within the database's `history_window` (default 7 days, 1 day on a free tier, at most `W_max` = 35 days). Named snapshots held by `Hold`s reach further back.
    - Restore and fork reach any cut in the restorable range (EG-W4).
    - Widening the window applies only going forward.
    - An `Erase` removes the rows from every version, so a read or restore before the erase sees them as absent.
    - The window costs storage: compaction keeps the row versions superseded within it.
13. **Keys are the single irreversible store.** A wrongful `destroy` cannot be undone. The destroy delay and drills reduce, and do not remove, that exposure.
14. **No rollback below a format floor.** Once a database has appended `FormatFloor{v}`, nodes that cannot read `v` never serve it.
15. **Forks delay a dropped parent's disposal and erasure** by up to one child wake per descendant.
16. **Counts, budgets and latencies are measured, never gates.** Structural properties are gates.
17. **Names are writable cell-wide.** `name#` keys carry no pool (names move between pools), so a compromised node can write any name in its cell. Pools isolate claims, routes and compute, not names.
18. **Fork depth is bounded.** A fork is refused when the parent's lineage depth reaches `D_fork` (default 8). A fork child's depth is its parent's plus one. A restore is in place and does not change depth. This bounds collection walks and disposal delay; flattening a deep child is later work.

---

## 9. Proposed owner decisions (OD-SP5 onward)

Each entry gives the decision, the reason and the trade-off. The SPEC and README clauses each one replaces are named.

| Id | Decision | Reason | Trade-off |
| --- | --- | --- | --- |
| **OD-SP5** | **Release is a keeper fact, and the claim has one kind.** Keepers record `release(to?)` and the holder's node id. A claim is admitted after a release (to the claimer or to anyone) or after `q_W` of quiet. `Guard::None` and `expect` are deleted. `q_W` is a genesis parameter with floor `Q_cell ≥ Λ/(1−ρ)`. Extends under a `Custody` tenure keep both scopes. A sent release is irrevocable. Lands with W8-14, which already reopens keeper authorization (J18); there is an interim rule before that (5.1). Replaces `SPEC:382-387` | Unguarded claims are unchecked (LK `kernel.rs:344-355`), so without a placer they duel and can fence a live holder. `SPEC` §10.1's blast-radius sentence is false without it (C-SOUNDNESS-1). The scope and floor checks close R-BREAK-4; the node id closes R-BREAK-6 | One keeper rule and its Verus spec are reopened, together with W8-14. A promise quorum that missed the release falls back to `q_W` |
| **OD-SP6** | **Delete the placer and the route store's placer role.** Location is `rank` over filtered members plus a holder-written route hint and `head_lin`'s holder. `activate` (5.1) is the one path for wake, failover, moves and drains. Replaces `SPEC` §7.3 step 6, §7.4, §8 wake steps 1–2, §9.1, and the limit at `SPEC:466` | A placer on the wake path is the one control dependency serving still had. Everything it decided is either a hint or a pure function | No load-aware first placement beyond an optional utilization weight in `rank`. No cell-wide view. No cell-wide wake limit (limit 7) |
| **OD-SP7** | **The standby is computed** as the first `rank` candidate in another zone. It is not stored | Removes the `standby` attribute, its queue and NC-STANDBY-CONCENTRATE's writer. Rendezvous spreads standbys by construction | Warm caches are a best-effort guess, and they reset when membership changes the hash |
| **OD-SP8** | **One P4 table** with four key classes (name, route, member, due). Keys are pool- or domain-first, with IAM leading-key conditions. The route item is written only by the node holding the newest epoch, conditional on `epoch ≥ stored`; readers cap quarantine and detect forged epochs. Its `epoch` is the LK tenure epoch. Members carry `expires_at` and `formats`. Replaces `SPEC:480-484`, `README` OS-4 to OS-7, and W5-1's "placer-only writer" | One store, one client, one outage class. Reuses the landed `directory` crate. No keeper reads for routing (C-SOUNDNESS-10) | One table outage hits all four classes together (they were already one regional service). One key class is not a hint, so R1 and R2 need gates |
| **OD-SP9** | **Name lifecycle: intent first, genesis before binding.** States `Creating`, `Live`, `Dropping`, `Restoring{from, to, cut, lost?}`, `Moving`, `Dropped`. Every intent write arms a lifecycle due item. Activators never create logs. A create's orphan abort ends the log only after a successful CAS out of `Creating`. Salvage uses `Restoring` with loss evidence. Replaces `SPEC` §10.4's create and restore steps | Closes resurrection by a stale cache (C-SOUNDNESS-6), success on an ended log (R-BREAK-2), and makes crashed operations findable without a scan (C-SOUNDNESS-7, C-SOUNDNESS-8, R-COMPLETENESS-11) | Three more states, and one due item per lifecycle operation |
| **OD-SP10** | **Two reconcilers with one shape.** The LK reconciler (`roster`, `custody`, `deploy`, `drill`; per cell and in region scope) merges the pool manager and the custodian. The RT reconciler (`deadlines`, `drill`) takes what is left of the placer. Narrow effect sets (R5), duplicate-safe acts (R9), one token bucket per class. Replaces `SPEC:94`, `:229`, `:232`, `§16.3` | The merge saves code. Splitting by privilege keeps the union of permissions out of any one process (C-SIMPLICITY-11). Each repository keeps its own engine, so their release trains are not coupled (C-MIGRATION-12) | Two deployables instead of one. Six classes have six budgets: the saving is in code, not knobs (C-SIMPLICITY-20). Keeper deploys are new code (5.11) |
| **OD-SP11** | **Steward role.** A cell-scoped certificate role, narrowed from today's `Role::Pool`, admits `Custody` ballots only, with scope-preserving extends, at W8-14, with control NC-SP1-STEWARD-WRITES | Without it, custody claims become `Unauthorized` at W8-14 (C-MIGRATION-8) | A compromised steward can fence parked logs of its cell. That is denial of service, never a data write or a scope change (LK `Kernel/Laws.lean:279`, plus the OD-SP5 extend rule) |
| **OD-SP12** | **Drains on `SIGTERM`.** Delete task protection, the placer's `drain` queue and deploy-revision drains, gated on FC-SCALE × deploy within `stopTimeout = 90`. Replaces `SPEC:636`, `:642`, OS-20 (3) | ECS already paces deploys and picks the tasks to stop | Holdings left at the stop timeout pay `q_W`. Without a revision filter, a database may move more than once per deploy |
| **OD-SP13** | **Identity is a managed private CA per cell and region, plus a stateless issuance function.** The key is fixed for the process life. The `rtdb-identity` port and its fake are kept. Replaces `SPEC:529-533`, W8-4 and W8-5's issuer, OS-2 and OS-3 | Under OD-SP1, issuance no longer depends on any database fact. What remains is a task-role-to-scope mapping | Vendor coupling, per-CA cost, and attestation by IAM. The issuance function is a small component of ours (C-SIMPLICITY-6) |
| **OD-SP14** | **Pool task roles replace STS sessions; storage domains are the isolation unit for objects and keys.** Separate node and worker roles; workers cannot delete. Objects live under `data/<domain>/`, keyed by incarnation. Proposed default: one domain per cell (O3). Replaces `SPEC:534`, W8-9, OS-9 | Under OD-SP1, sessions were already per pool prefix. One less managed service and one less renewal loop. A domain per cell makes moves into dedicated pools constant cost (R-COMPLETENESS-7) | No per-producer session tags. Object isolation between shared pools becomes per domain. Moves across domains are copies (limit 11) |
| **OD-SP15** | **Key is a primitive on two dedicated key buckets. Disposal is by reachability.** P5 is implemented behind the landed `KeyService` trait, with one multi-Region KMS key per domain, a primary and a replica key bucket, a destroy delay, and `qualification()`. `End(dispose)` is the final grant. Disposal removes objects and destroys generations only when they are unreachable from every GC root and every descendant not yet disposed. Replaces `SPEC:535`, the vault in OS-10, and amends `SPEC` §6.8 for ended incarnations | Erasure needs a destruction law (C-SOUNDNESS-4). A versioned bucket breaks it (C-SOUNDNESS-3). Dropping a forked parent must not break its children or grandchildren (C-SOUNDNESS-2, R-BREAK-1). Cross-region recovery needs keys (`A5` OD-SC11) | A forked parent's bytes persist until its children detach. Two writes per generation |
| **OD-SP16** | **Ingress is a mode of the `rtdb` binary, deployed as its own service.** Verdicts become 5, one per ingress action. Replaces `SPEC` §9.2's six verdicts. The verdict change lands only through a request to b-w7, before W8-12 | A pool-agnostic first hop keeps nodes inside their pool (C-SIMPLICITY-4). The binary already has modes (RT `rust/crates/multi/src/main.rs:95-102`) | One more stateless tier to scale. Every node routing stays a deployment option, not the design |
| **OD-SP17** | **Defer the object loglet and many cells. Reject the dormant tail as written.** A later loglet is reached by an ordinary `Extend` that the parking holder commits. Its trigger is the measured custody window (5.11). `cell` stays in the scopes | The dormant tail moves the successor's choice into an S3 race, outside the log (C-SIMPLICITY-2, C-SOUNDNESS-11). The loglet is the larger build | Parked databases keep keeper state. One cell per region |
| **OD-SP18** | **Zone plus one: immediate extend only.** Add a holder-local degraded acknowledgement only if FC-ZONE+1 shows the window matters. If it is added, it holds while any two voters share a zone | The extend uses existing code (`placement.rs:41-50`). The degraded rule as proposed was unsound (C-SOUNDNESS-12) and added a mechanism (C-SIMPLICITY-17) | Seconds of exposure stay as `SPEC:195-200` states |
| **OD-SP19** | **Poison quarantine, narrowed and capped** (5.14) | Stops one bad record from crashing the pool, one node per `q_W` | One database is unavailable for at most `quarantine_TTL_max` per poison or forged entry |
| **OD-SP20** | **Cutover: preview cells are rebuilt at the EG switch, with no data carried over** (`README` J18: no production stream exists) | No import of `DeploymentRecord`s, and no dual-read period | Preview data is discarded. If the owner needs it, the alternative is a one-time import into `name#` before W9-3's gate, replayed once in the simulator (C-MIGRATION-15) |
| **OD-SP21** | **The reclamation ledger is a P4 register object.** The landed provider-version CAS backend is kept; R3's gate names its module. Sessions, `Hold`s and `Fork` edges are GC roots in it, and `plan_unreachable` takes it whole | It is the one mutable, multi-writer storage object, and revision 1 had no primitive for it (R-COMPLETENESS-1, R-COMPLETENESS-2) | P4 now has two stores. The ledger is safety state outside P1 whose writes are not all by the holder; its integrity rests on signed grants (`A3:432-445`) |
| **OD-SP22** | **Format floors in the log.** New record and page formats are gated by a `FormatFloor{v}` record; members advertise readable formats; `rank` filters on them; revision is not a filter | Without it, a rollback or mixed-version failover turns new formats into poison quarantines, and a revision filter herds onto canaries (R-BREAK-8, R-COMPLETENESS-13) | No rollback below a floor (limit 14). One record kind and one member field |

---

## 10. Resolution of every critique issue

### 10.1 Soundness

| Id | Verdict | How |
| --- | --- | --- |
| C-SOUNDNESS-1 | Accepted (blocking) | OD-SP5: keeper-checked release and one claim kind. Interim rule before W8-14 (5.1). Residual race named (P1) |
| C-SOUNDNESS-2 | Accepted (blocking) | 5.8: disposal by reachability over descendants' `foreign_refs`, covering key generations; the plan is computed at disposal time. Extended to ended descendants by R-BREAK-1 |
| C-SOUNDNESS-3 | Accepted (blocking) | P5 on dedicated unversioned key buckets, with an SCP and `qualification()`; wrapped generations never enter the log, archive or pages |
| C-SOUNDNESS-4 | Accepted | P5 is a primitive whose law is destruction. T8 cites it, not L2 |
| C-SOUNDNESS-5 | Accepted | L2 restated as "one binding at a time", plus a gate on name generators. Name chains rejected (names on P4) |
| C-SOUNDNESS-6 | Accepted (blocking) | Genesis before binding; activators never create logs; now intent-first with `Creating` (5.7) |
| C-SOUNDNESS-7 | Accepted | Lifecycle due items; `Moving` state; definite `Unauthorized` carrying `writer_scope` (5.12) |
| C-SOUNDNESS-8 | Accepted | `Restoring{from, to, cut}` written first; `to` is chosen up front, so no orphan arises (5.9) |
| C-SOUNDNESS-9 | Accepted | Member marked `Draining` with its address kept; deleted after the last release (5.5) |
| C-SOUNDNESS-10 | Accepted | Holder-written route hint. Keepers see only the candidate's `head_lin` at A5 |
| C-SOUNDNESS-11 | Accepted | Dormant tail rejected; custody kept (OD-SP17) |
| C-SOUNDNESS-12 | Accepted | OD-SP18: no degraded rule unless the simulation needs it. If adopted, it holds while two voters share a zone |
| C-SOUNDNESS-13 | Accepted | Quarantine narrowed: deterministic refusals only, written under the newest epoch, capped TTL, version-keyed (5.14) |
| C-SOUNDNESS-14 | Accepted | R5 effect sets; irreversible acts only in pool-scoped nodes or LK's archive collector, with a precondition from authority; T12 |
| C-SOUNDNESS-15 | Accepted | P6 law: key fixed for the process life, renewal over the same key; members keyed by node id |
| C-SOUNDNESS-16 | Accepted | Storage domains; objects and KMS keys keyed by domain (P2, P5) |
| C-SOUNDNESS-17 | Accepted | `HolderActive` stays distinct: back off and retry the named holder (A7) |
| C-SOUNDNESS-18 | Accepted | Separate node and worker task roles; workers cannot delete (OD-SP14) |
| C-SOUNDNESS-19 | Does not apply | No S3 name chains |
| C-SOUNDNESS-20 | Accepted | The reconciler is a rule with two service shells. The holder agent is node code, and T6 cites only its liveness |
| C-SOUNDNESS-21 | Accepted | `A-table`: one region, conditional writes, `ConsistentRead` for lifecycle reads |
| C-SOUNDNESS-22 | Accepted | Fork to a name is a create with a conditional CAS (5.7) |

### 10.2 Simplicity

| Id | Verdict | How |
| --- | --- | --- |
| C-SIMPLICITY-1 | Accepted | OD-SP5. No `Yield`; the landed `Release` record is used |
| C-SIMPLICITY-2 | Accepted (blocking) | Dormant tail rejected; a future loglet is reached by `Extend` (OD-SP17) |
| C-SIMPLICITY-3 | Accepted | Names, members and deadlines on one CAS table; P2 stays write-once. The ledger is a P4 register object, not a P2 object |
| C-SIMPLICITY-4 | Accepted | Ingress never observes logs. Only the in-pool candidate reads `head_lin`. The ingress tier is kept as a mode and a service |
| C-SIMPLICITY-5 | Superseded | The revision filter herded wakes onto canaries (R-BREAK-8). Replaced by the format filter (OD-SP22); `Draining` stays a filter |
| C-SIMPLICITY-6 | Accepted | One CA per cell plus an issuance function, counted as a component |
| C-SIMPLICITY-7 | Accepted | The reconciler is a composition rule (R5, R9) with two deployables. Only the deployables appear in the down table |
| C-SIMPLICITY-8 | Accepted | R5: reconcilers cannot `end`, `trim`, `remove` or `destroy`, or make `Writer` claims |
| C-SIMPLICITY-9 | Accepted | One path (`activate`); no placement service. The post-failover route write comes from the holder (A9) |
| C-SIMPLICITY-10 | Partly accepted | The route item is kept, but with one writer kind ordered by epoch, and `intent` is deleted. Deleting the item outright is rejected, because routing would then load keepers (C-SOUNDNESS-10) and break the migration order (C-MIGRATION-1). Quarantine narrowed |
| C-SIMPLICITY-11 | Accepted | Two reconcilers split by privilege, one shape |
| C-SIMPLICITY-12 | Accepted | `Restoring` state |
| C-SIMPLICITY-13 | Accepted | Keeper-local enumeration, custody rate behind live segments, a measured window, and a loglet trigger (5.11) |
| C-SIMPLICITY-14 | Rejected, with reason | Key stays a primitive. Its law (destruction) contradicts P2's (never changes). Folding it into P2 would give P2 two laws, and T8 would rest on a configuration with no law. The deploy gate the critique proposes is kept as the `qualification()` check inside P5 |
| C-SIMPLICITY-15 | Accepted | The A6 redirect branch, now using `head_lin`'s holder |
| C-SIMPLICITY-16 | Accepted | Verdicts are chosen one per ingress action (5 verdicts, 5 actions) |
| C-SIMPLICITY-17 | Accepted | OD-SP18 |
| C-SIMPLICITY-18 | Accepted | Pool- or domain-first keys with IAM leading-key conditions |
| C-SIMPLICITY-19 | Accepted | L2 split into a backend assumption and a naming discipline; the grant rule is T4; the residual is stated (P2) |
| C-SIMPLICITY-20 | Accepted | Six classes reported, each with a budget. Not claimed as "one queue" |

### 10.3 Migration

| Id | Verdict | How |
| --- | --- | --- |
| C-MIGRATION-1 | Accepted (blocking) | Location comes from the holder-written hint from W5-1. `head_lin`'s `holder_node` after W8-14 is a redirect aid on the candidate, not a routing source for ingress |
| C-MIGRATION-2 | Accepted | The DynamoDB `directory` crate is reused as the P4 table |
| C-MIGRATION-3 | Partly accepted | The interim rule (guarded wake, unguarded only after an addressed release) is adopted until W8-14. The critique's "no keeper change" is rejected as the end state: W8-14 reopens keeper authorization anyway, and without a keeper-checked release a compromised pool node can fence any holder at once (C-SOUNDNESS-1). Bundling the two keeps one kernel reopening |
| C-MIGRATION-4 | Accepted | `Observation.preferred := Activate received` (5.1) |
| C-MIGRATION-5 | Accepted | Custodian kept; W6-6 before W6-9 unchanged; dormant tail deferred |
| C-MIGRATION-6 | Accepted | W5-1 restated: tenure epoch, holder writer, IAM `UpdateItem` with leading keys (OD-SP8) |
| C-MIGRATION-7 | Accepted | `KeyService` trait kept, on dedicated key buckets, with `qualification()` extended |
| C-MIGRATION-8 | Accepted (blocking) | Steward role at W8-14 (OD-SP11) |
| C-MIGRATION-9 | Accepted | Identity port and fake kept. CA choice and the fixed-key rule decided before W8-4 |
| C-MIGRATION-10 | Accepted | Ingress kept as a mode and a service. The verdict change goes through b-w7 before W8-12 |
| C-MIGRATION-11 | Accepted | Controls restated against `activate` (section 12, step 3). The global wake limit is removed only after FC-LOAD passes |
| C-MIGRATION-12 | Accepted | Two engines, one shape and one gate |
| C-MIGRATION-13 | Accepted | `Names.lean` gets its own register trace, now covering T7 and T13. `Activation.lean` is retired whole |
| C-MIGRATION-14 | Accepted | R5 is enforced first as a gate. Lemmas are added only where T6, T7, T12 and T13 cite them |
| C-MIGRATION-15 | Accepted | OD-SP20 |
| C-MIGRATION-16 | Accepted | The drain releases addressed to the `rank` successor. Task protection is deleted only after FC-SCALE × deploy within 90 s |
| C-MIGRATION-17 | Accepted | No time-dependent zone cap is added. `place`'s existing fill is used (OD-SP18) |

---

## 11. Remaining disagreements and recommendations

| # | Question | Positions | Recommendation |
| --- | --- | --- | --- |
| D1 | Keeper-checked release now, or never | Soundness and simplicity: yes, it deletes `Guard::None`. Migration: no keeper change after S; guarded wake suffices | **Yes, at W8-14, with the interim rule before it.** Guarded wake fixes duels but not the security hole, and W8-14 reopens the same predicate anyway |
| D2 | Where location comes from | MIN: computed from the log. OPS and migration: holder-written hint. Simplicity: no route item; the ranked node redirects | **Holder-written hint, one writer kind**, plus `head_lin`'s holder on the candidate after W8-14. Computing ingress routing from the log stays an option, to be adopted only on measurements |
| D3 | Names on S3 chains or a table | MIN: S3. All three critiques: table | **Table.** The chains have a correctness hole and more mechanism |
| D4 | Key as a primitive | MIN and soundness: primitive. Simplicity: a P2 instance plus a gate | **Primitive** (C-SIMPLICITY-14 resolution) |
| D5 | Router tier | MIN: every node routes. OPS: an ingress mode in the node. VER and migration: a separate mode and service | **Mode of the binary, its own service.** Revisit as a deployment change once dedicated-pool endpoints are decided |
| D6 | One reconciler or two | VER: one engine in LK. Simplicity and migration: two, split by privilege | **Two** |
| D7 | CA granularity | MIN: CA per `{cell, pool, role}`. Others: SAN plus a function | **One CA per cell, plus the issuance function** |
| D8 | Dormant tail | OPS: now. Everyone else: defer or reject | **Reject as written. Defer the loglet behind the measured custody window** |
| D9 | STS sessions | MIN: pool task roles. Migration: only if Q2 allows | **Pool task roles**, provided O2 confirms that ECS task roles per pool can be scoped to a domain prefix |
| D10 | Degraded acknowledgement | OPS: adopt. Critiques: unsound or unneeded | **Do not adopt now** (OD-SP18) |
| D11 | Cell-wide wake limit | Placer queues kept it. OPS and MIN: node admission is enough | **Delete it only after FC-LOAD passes without it.** Until then, run node admission with a reserved failover share |
| D12 | Where the ledger lives | Red team: a P4 class in the table, P1 records, or a declared CAS object | **A P4 register object, on the landed backend** (OD-SP21). Dissolving the ledger into P1 records and pure reachability is a later simplification, not a cutover task |

**Open questions for the owner.**
- **O1.** The value of `T_cert` against the longest credible CA, KMS or issuance-function outage. P6 is the one dependency whose outage eventually stops serving.
- **O2.** Can AWS Private CA in short-lived mode, behind an issuance function keyed on the ECS task role, encode `{cell, pool, role}` in the URI SAN with a fixed key? And can pool task roles be confined to a domain prefix and a per-domain KMS key? This must be answered before W8-4.
- **O3.** Storage domains: is one domain per cell the right default, so that moving a tenant into a dedicated pool is constant cost, at the price of per-domain rather than per-pool object isolation between shared pools (`SPEC:540`)?
- **O4.** The custody-window target after a zone loss, and the parked-head count per keeper at which the loglet becomes required.
- **O5.** The value of `k` (candidates per `activate`) and of the reserved failover share in node admission. FC-LOAD sets both.
- **O6.** Can Λ go? If every view-dependent read also checks `head_lin`, T9 and A-clock leave the read path, at one keeper round per such read (VER Q5). Measure before deciding.
- **O7 (decided: point-in-time within a history window, see the defaults above).** Was: is restore to retained roots (flush-interval granularity, or a `Hold`) enough for the product, or is restore to an arbitrary position a requirement? If it is, choose between a fork root with an as-of filter (A3's rejected `ForkRoot`) and keeping archive records for a retention window.
- **O8.** Cross-region key recovery: confirm `A5` OD-SC11 under P5, that is, a replica key bucket in the recovery region and a multi-Region KMS key per domain.

---

## 12. Migration order from today

The order follows `README` H.1 R1 and the migration critique's §4. Only step contents change. Nothing touches LK switch S (W1-10).

| Order | Step | Blocked on | Content |
| --- | --- | --- | --- |
| 0 | **Owner decisions, before the affected lanes launch** | Owner | OD-SP5 to OD-SP22. Before W5-1: OD-SP8. Before W5-3: OD-SP16. Before W6-1: OD-SP17 (no dormant terminal in E1's types). Before W8-4: OD-SP13, O2, O3. Before W8-10: OD-SP15, O8. Before W8-14: OD-SP5, OD-SP11. Before B4 S6's format work: OD-SP22. Now: OD-SP20, OD-SP21 |
| 1 | EG-W1, EG-W2 readiness; LK S (W1-10) with J16 (W1-8: definite `Unauthorized`, needed by 5.12); LK R | As planned | Unchanged |
| 2 | **W5-1** one table: `route#` (holder writes, `epoch ≥ stored`, tenure epoch), `member#` (node id, `Draining`, `formats`, `expires_at`), `due#` (pool- or domain-first). `name#` reserved for W9-3. Streams deleted (OS-22) | W5-0c | Reuses the `directory` DynamoDB client. OS-4 to OS-7 rewritten |
| 3 | **W5-2** shrinks to `route_step` and `rank` with the member filters. **W5-4** becomes `activate` (5.1) with the interim claim rule and `preferred := Activate received` | W5-1, W1-8 | Controls restated: NC-WAKE-UNADMITTED, NC-ACTIVATE-UNADDRESSED-DIRECT, NC-FAILOVER-STARVED replace NC-QUEUE, NC-STANDBY-*, NC-SP2-NOFALLBACK |
| 4 | **W5-5** becomes the RT reconciler (`deadlines`, `drill`), each class with its own budget | W5-4 | R5 and R9 gates on its loop modules |
| 5 | EG-W6 as planned: chain set, custodian over `StartExtend` (W6-6), then W6-9 deletes live reconfiguration | LK R | J24 order kept. No dormant terminal |
| 6 | EG-W7: the LK reconciler (`roster` = pool manager, `custody` = custodian, `deploy`, `drill`) in `logkeeper reconcile`, per cell and in region scope; W7-1c immediate extend; keeper-local enumeration of segments with a lost member; the custody-window control; removal of `user_data_replace_on_change`; W7-2 with the key buckets' `qualification()` | W6-6 | LK runs alone |
| 7 | EG-W8: the identity port with fake and the CA adapter (W8-4 and W8-5 shrunk); W8-6; **W8-14 lands the principal set, the steward role (OD-SP11), and the keeper-checked release with `q_W ≥ Q_cell`, custody scope preservation and `holder_node` (OD-SP5) as one pinned step**; W8-9 becomes pool task roles; W8-10 becomes P5 on the key buckets with the replica and the destroy delay; W8-15 | W6-3 | One kernel reopening, as J18 already plans |
| 8 | After W8-14: delete `Guard::None` and `expect` from the RT port (RT `rust/crates/tenure/src/port.rs:5-9`) and from the tenure plan. The claim has one kind | W8-14 | Gate: `git grep 'Guard::None'` is empty |
| 9 | EG-W9: admission after classification with a reserved failover share; park = flush, A₁, A₂, trim, route `Parked`, close view, `release`; wake = `activate`; names on the table with all six states, lifecycle due items and `Names.lean`; disposal by reachability through ended descendants, with archive forget after `H_arch`; detach and erase-pull deadlines; change-feed serving rules; format floor; task protection deleted after FC-SCALE × deploy (OS-20) | W8-6, step 4 | Deletes the limit at `SPEC:466` |
| 10 | Verdict change to 5, through b-w7 | Before W8-12 | Cross-repository fixture updated first |
| 11 | Cutover (OD-SP20): rebuild preview cells at the EG switch | Steps 2–9 | Binder, router and directory tables of the old surface retired (`README` §G) |
| — | **Deferred:** W10 object loglet (triggered by O4), W12 many cells and cross-cell moves, computing ingress routing from the log, the degraded acknowledgement, dissolving the ledger into P1 records (D12) | — | — |

**What the plan loses.** Most deletions are of code not yet built: `rtdb-placement`'s queues, the issuer, the loglet and the region placer (C-MIGRATION summary 1). The landed assets reused are the `directory` crate, the ledger backend, the custodian, the tenure policy (with one filter change and one reinterpreted input), the `KeyService` trait, `affinity::rank` and the binary's modes. Thrown away: the EFS vault medium, `Multi/Activation.lean` (with its theorem restated in `Names.lean`), and `Guard::None` after W8-14.

---

## 13. Red-team resolutions

Every blocking and important finding is fixed or rejected below. Minor findings are listed too. **The primitive set did not grow.** Two primitives were widened, and each widening is stated:
- **P4** became "Registers": the same law (a linearizable compare-and-set per key) in two stores, the table and register objects. R-COMPLETENESS-1 proved that a mutable, multi-writer object already existed (RT `rust/crates/storage/src/reclaim/ledger.rs:38`, `ledger/remote.rs:60-80`) and fit no primitive. Admitting it under P4's existing law is the smallest honest fix. The archive's mutable `hint` (`A2:274`) moved with it.
- **P1** now states two laws, L1 and L1-T, instead of hiding signed time under L1 (R-COMPLETENESS-17). A separate time primitive would have the same keepers, the same key assumption and the same failure, so it would add a name without adding a property.

### 13.1 Break lens

| Id | Severity | Verdict | Resolution |
| --- | --- | --- | --- |
| R-BREAK-1 | Blocking | **Fixed** | T4 and 5.8 step 5 now count every descendant whose ledger does not show `foreign_refs = ∅` after its own `End` and disposal plan, ended or not, which is the annex rule (`A3:404-409`). The walk goes through ended descendants. The chain `P → C → G` with `C` dropped first is added to SS8 |
| R-BREAK-2 | Important | **Fixed** | Create is intent-first: `Creating(inc)` → genesis → `Live(inc)`. The orphan abort ends `inc` only after a successful `Creating(inc) → Dropped` CAS, so a slow creator loses its CAS instead of reporting success on an ended log. R5's list names this precondition. Restore does not arm a separate orphan check: `Restoring.to` binds `inc'`. New theorem T13 |
| R-BREAK-3 | Important | **Fixed** | One multi-Region KMS key per storage domain, with `{domain, inc}` as encryption context (P5). Moves and forks within a domain need no rewrap. Rewrapping on move was rejected: it adds a step and a failure mode for a case the domain already covers |
| R-BREAK-4 | Important | **Fixed, narrowed** | Checked in code: `extend_ok` already keeps `params` and `durability` (LK `history/src/kernel/authority.rs:550-551`), so `q_W` cannot be lowered by an extend. Scopes can change (`:513-519`). Two keeper rules at W8-14: an `Extend` under a `Custody` tenure keeps both scopes; every genesis has `q_W ≥ Q_cell`, with `Q_cell ≥ Λ/(1−ρ)` a deploy gate |
| R-BREAK-5 | Important | **Fixed** | Readers cap `quarantine.expires` at `quarantine_TTL_max`. A candidate that sees `route.epoch > head_lin.epoch` treats the item as forged and overwrites it conditionally (P4, A5). Both are local checks, no new mechanism |
| R-BREAK-6 | Important | **Fixed after W8-14; stated as an interim limit before it** | `head_lin` reports `holder_node` and `released_to`. A6 redirects to the true holder or the addressee, and `HolderActive` names the holder. Before W8-14, keepers cannot report these; the down table now says failover of uncached databases during a table outage may stall until W8-14 |
| R-BREAK-7 | Important | **Fixed** | Release order rule: close the Λ view and stop appends before sending; a sent release is irrevocable; serve again only through a new claim. T9 restated with lemma `release_closes_view` |
| R-BREAK-8 | Important | **Fixed** | Revision is no longer a filter. Hard filters are `Serving`, unexpired, and format-compatible (OD-SP22). Cost: a database may move more than once per deploy, measured by FC-SCALE × deploy |
| R-BREAK-9 | Minor | **Accepted as interim-only** | Stated in 5.1. Availability for one `q_W`, never safety; ends at W8-14. The proposed clock-based workaround was not adopted, because it is still check-then-act |
| R-BREAK-10 | Minor | **Fixed** | Admission moved after the `head_lin` classification (A6) |
| R-BREAK-11 | Minor | **Fixed** | Readers filter on `expires_at`; TTL deletion is cleanup only |

### 13.2 Completeness lens

| Id | Severity | Verdict | Resolution |
| --- | --- | --- | --- |
| R-COMPLETENESS-1 | Blocking | **Fixed** (OD-SP21) | The ledger is a P4 register object on the landed backend. R3's gate names the register module. Option (b), dissolving the ledger into P1 records and pure reachability, is recorded as a later simplification (D12), because it reopens landed reclaim code and X41 |
| R-COMPLETENESS-2 | Blocking | **Fixed** | T4 is stated over every GC root: head, recovery (K = 2), sessions, `Hold`s and `Fork` edges. `plan_unreachable` takes the ledger, which holds them all. T3 is conditional on a session or `Hold` covering the root |
| R-COMPLETENESS-3 | Important | **Fixed** | New 5.15: served by any pool node from P2 and the P1 slice; tailing by push or `head_lin` polling; never wakes; pins nothing by default; typed `historyFloor` refusal; `Hold{FeedCursor}` is an explicit GC root |
| R-COMPLETENESS-4 | Important | **Fixed as a product limit; owner question O7** | Restore is to retained roots, checked before the intent write, so `Restoring` can never be stuck. Arbitrary-cut restore needs a decision between two larger mechanisms |
| R-COMPLETENESS-5 | Important | **Fixed** | Salvage reuses `Restoring` with `lost` evidence, preconditioned on the `Lineage` record; `end` on the lost log is best effort and retried. T7 restated as "not declared lost". The declaration is an owner step |
| R-COMPLETENESS-6 | Important | **Fixed** | LK reconciler in region scope for the anchor journal. `A-anchor` named, with an owner step and a deploy gate. Infrastructure APIs counted, with a down-table row |
| R-COMPLETENESS-7 | Important | **Partly fixed** | Pool and domain creation are owner steps (4.4). Proposed default of one domain per cell makes moves into dedicated pools constant cost (O3). The `tenant#` key class is **rejected**: the share key is an id that DRR groups by, so copies per database cost nothing, and per-tenant quotas are not a `SPEC` capability. Add it when one is |
| R-COMPLETENESS-8 | Important | **Fixed** | P5 keeps `SPEC:366`'s replica as a second key bucket in the recovery region, with `destroy` applied to both before the receipt, and a multi-Region KMS key. A destroy delay with re-planning catches stale plans. "Keys are the single irreversible store" is stated (P5, limit 13). O8 asks the owner to confirm |
| R-COMPLETENESS-9 | Important | **Fixed** | `detach` armed at fork; `erase_pull` armed per child on `ERASE`. Both are `due#` → `activate` → compaction. The erasure bound with forks is stated |
| R-COMPLETENESS-10 | Important | **Fixed** | 5.8 step 7: LK's archive collector forgets an ended log's archive once `End` is older than `H_arch`. The guard is the `End` record itself, so no RT trigger and no new grant are needed. Named in R5 |
| R-COMPLETENESS-11 | Important | **Fixed, and taken as a simplification** | R7: every intent write arms a lifecycle due item. The `lifecycle` class merged into `deadlines`. The orphan check is the same item |
| R-COMPLETENESS-12 | Important | **Fixed** | `share` and `read_fanout` are genesis config in P1, changed by a `Config` record. Ingress learns them from the preamble |
| R-COMPLETENESS-13 | Important | **Fixed** | Format floors (OD-SP22), format filter in `rank`, `FormatUnsupported` distinct from poison, no revision filter |
| R-COMPLETENESS-14 | Important | **Fixed** | LK reconciler class `deploy` with a keeper-local health precondition, one keeper per zone, and a gate against instance-replacing launch-template changes |
| R-COMPLETENESS-15 | Minor | **Fixed** | `drill` classes in both reconcilers, read-only |
| R-COMPLETENESS-16 | Minor | **Rejected** | Keeping `Moving` keeps the name item single-writer (R6) and its register trace simple. With lifecycle due items, a crashed move is found and finished by the same path as every other operation, so deleting `Moving` would save one state but add a second writer kind for `name#.pool` |
| R-COMPLETENESS-17 | Minor | **Fixed** | P1 states L1-T next to L1. No new primitive (reason above) |
| R-COMPLETENESS-18 | Minor | **Fixed** | New rule R9 and the duplicate-act table in 5.11. Custody work partitioned by `rank` over reconciler replicas |
| R-COMPLETENESS-19 | Minor | **Fixed** | Idle cost restated in section 1 and limit 2. Dependencies recounted, with infrastructure APIs listed separately |
| R-COMPLETENESS-20 | Minor | **Fixed** | Domains now carry objects, KMS keys and task-role grants, and the proposed default (one per cell) differs from the pool. The concept has a job |

### 13.3 What the fixes cost

- **New states and records.** `Creating` (a name state), `FormatFloor` and `Config` (P1 record kinds). The name has six states.
- **New keeper rules at W8-14.** Custody scope preservation, the `Q_cell` floor and `holder_node` in `head_lin`, bundled into the one planned kernel reopening.
- **New reconciler classes.** `deploy` and `drill` in LK; `drill` in RT. One RT class (`lifecycle`) was removed.
- **New due kinds.** `lifecycle`, `detach`, `erase_pull`, `destroy`. All use the existing `due#` machinery.
- **Operational cost.** A replica key bucket, a multi-Region KMS key per domain, and two writes per key generation.
- **Product limits made explicit.** Restore granularity, no rollback below a format floor, keys as the single irreversible store, and per-domain object isolation if O3 is accepted.

---

## Appendix A. Earlier owner decisions

### A.1 OD-SP1 to OD-SP4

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

### A.2 Clauses overridden by OD-SP1 to OD-SP4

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

