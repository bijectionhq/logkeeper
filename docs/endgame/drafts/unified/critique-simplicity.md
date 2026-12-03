# Critique of the three unified proposals: the simplicity lens

2026-12-03. Design-pass critique. Not adopted. `SPEC.md` governs.

**Lens.** Find complexity that was moved rather than removed: a primitive that is really two, a composition that needs a special case, a policy hiding a mechanism, a deferred item that is actually required. Check whether each proposal really has fewer moving parts and fewer joins between primitives.

**Proposals.** `MIN` is `drafts/unified/proposal-minimal.md`. `OPS` is `drafts/unified/proposal-operations.md`. `VER` is `drafts/unified/proposal-verification.md`. `LK` is `/Users/sachaichbiah/code/logkeeper`. `RT` is `/Users/sachaichbiah/code/rtdb`.

---

## 0. Summary

| Proposal | Real deletions | Complexity moved, not removed |
| --- | --- | --- |
| MIN | Placer, route store, standby state, 8 queues, STS sessions, issuer code | Names, members and deadlines moved into S3 sequence chains (C-SIMPLICITY-3). `Yield` re-invents an existing record (C-SIMPLICITY-1). Ingress `observe` crosses pool scope (C-SIMPLICITY-4). The issuer becomes a CA-to-scope map held by keepers (C-SIMPLICITY-6) |
| OPS | Wake and failover queues, custodian, drain queue, task protection, `Held` | Dormant tail moves the successor choice out of the log (C-SIMPLICITY-2). The route item gains several writers (C-SIMPLICITY-10). The issuer becomes an attestation function (C-SIMPLICITY-6) |
| VER | Issuer proofs, binder leftovers, per-queue laws | Two wake paths (C-SIMPLICITY-9). P5 is both a pattern and a service (C-SIMPLICITY-7). The reconciler's act set is wide enough to end a live database (C-SIMPLICITY-8) |

**Verdict in one line.** Use VER's laws, MIN's deletions and OPS's request-path rule, plus one change none of them makes: release becomes a keeper fact and the claim has one kind (C-SIMPLICITY-1). Reject the dormant tail as written. Reject the S3 name chains.

---

## 1. Issues

Severity: **blocking** means the proposal breaks a fixed invariant or an owner decision. **Important** means the simplification is not real, or it adds a hidden failure. **Minor** means a wording, count or local design problem.

### C-SIMPLICITY-1. `Yield` duplicates `Release`, and the guard choice is still left to the claimer

- **Proposal:** MIN (§1.1 `Yield{cover}`, C7). OPS too (§3.1 step 5, Q1).
- **Severity:** important.
- **Evidence.**
  - RTDB already has the record. `Entry::Release(Release { to, retire })` is at RT `rust/crates/types/src/kernel.rs:270-273` and `:295`. Its fold state `Tenancy::Released` is at RT `rust/crates/tenure/src/tenancy.rs:10-12`, `:48-52`. That answers OPS Q1: yes, the log records a release. MIN's `Yield` is a second name for the same record.
  - The keepers do not read it. `spec_writer_guard(None, _) = true` (LK `src/stream/keeper/kernel.rs:344-348`), so `spec_guard_admits` grants an unguarded writer claim at once, whether or not the holder left (`:351-355`). The claimer has to read the tail, see the `Release`, and choose `guard: None`. Any pool node with a bug, or a stale view, can make an unguarded claim and fence a live holder at once. The `q_W` spacing then does not apply.
  - So "the keepers decide" (MIN §0, OPS §3.1 step 6) is true only for guarded claims. Both proposals keep two claim kinds plus a client rule for choosing between them. That is one mechanism split across two processes.
- **Fix.** Make release a P1 operation that keepers record: `release(epoch)` marks the tenure as released at a quorum. Then delete `Guard::None` and `expect` from the claim interface. `claim(Quiet{q_W})` is granted at once when the tenure is released, and after `q_W` of quiet otherwise. The result is one claim kind and no guard choice. No new record is needed: the claimer does not read the tail before it claims, and a stray claim can never skip `q_W`. MIN Q3 asks for this. Adopt it. The cost is one keeper rule (`kernel.rs:351`) and its Verus spec. The RTDB `Release` entry can stay as the fold's view.

### C-SIMPLICITY-2. The dormant tail moves write authority out of the log

- **Proposal:** OPS (§4.3, T5, Q2).
- **Severity:** blocking.
- **Evidence.**
  - `park(slot)` commits a terminal that names an S3 key but not a successor genesis. The waker that wins `put_if_absent(slot)` chooses the successor's ensemble and genesis (OPS §4.3 wake steps 2-3). So who decides the log's next segment is an object-store race, not a tenure. That breaks OD-SP1 ("write authority lives in the log") and OPS's own R1 and R3. R3 says coordination is P4 conditional writes only, and this is a P2 conditional write.
  - Today the successor of a segment is fixed by `Extend{next}`, which carries its full genesis (`SPEC.md:150-152`). Its signed `Extend` link is what joins the per-segment trees (`SPEC.md:155`, EG10). A slot has no signed link. So the chain walk, the forget rule (`SPEC.md:214-219`) and the Merkle joining all gain a special case.
  - It also puts keeper placement on the request path. The waker runs `place` over "the cell's healthy keepers" (OPS §4.3 wake step 2; LK `src/stream/placement.rs:16`), so a serving node must read the keeper roster and health. Today only the pool manager and custodian do that, off the serving path.
  - A drop writes an `End` genesis into the slot. `End` would then live in S3, not in the log. That is a second home for the terminal fact that T7 and fencing rely on.
  - "A strict subset of the object loglet" is not accurate. The loglet keeps keeper-step semantics with one voter guarded by object versions (`SPEC.md:240`). The slot keeps none of them.
- **Fix.** Keep the dormant tail out of the unified design. Keep custody as one reconciler policy (MIN §4.10). To remove keeper state for parked databases later, do it with the deferred object loglet, reached by an ordinary `Extend` whose genesis the parking holder chooses. Authority then stays in a log record. If the owner wants the OPS goal sooner, the smallest correct version is: the parking holder commits `Extend{next = object-loglet genesis}` before release, so the successor is fixed by the tenure, not by a race.

### C-SIMPLICITY-3. Names, members and deadlines in S3 chains are more complex than one table

- **Proposal:** MIN (§1.2, T4, Q1).
- **Severity:** important.
- **Evidence.**
  - **The cleanup re-opens names.** Chain entries "below the newest two" may be deleted (MIN §1.2 table). A writer that read an old head `k` then runs `create(names/<n>/<k+1>)`. That object was deleted, so the create succeeds. The writer believes its transition won, for example `Live(inc_x)` on a create, while readers take the highest `seq` and never see it. The client is told "created", and `inc_x` is orphaned. This breaks the law MIN itself states for P2 ("a name is created at most once"). VER's L2 ("a removed name is never bound again") would forbid the cleanup, so the chains would then grow without bound.
  - **P2 becomes two primitives.** MIN's P2 has four deletion rules by prefix: tenure grant, archive retention, "never except below the newest two", and "anyone with the role". The fourth is a mutable hint store under a create-only name.
  - **Members lose TTL.** S3 has no per-object TTL short enough for liveness, so dead member rows stay until the `hygiene` policy runs. MIN had to add that policy. While the reconciler is down, about `1/N` of first choices per dead node point at a dead address, and each wake for them pays a connect timeout first.
  - **LIST is on the wake path.** A cold name lookup is a LIST plus a GET (MIN §3.3). Wake is exactly the path where cold caches are common.
  - **What is gained.** One managed service fewer. Every other count goes up: sequence numbers, `start_after` cursors, cleanup rules and a hygiene policy.
- **Fix.** Use one conditional-write table (VER P4: per-key compare-and-set only) for names, members and deadlines. Keep P2 strictly write-once (VER L2). MIN Q1 already names this fallback and says "the design is the same either way". Under the simplicity lens it is not the same: the table version has fewer mechanisms.

### C-SIMPLICITY-4. Routing by `observe` crosses the pool boundary and loads keepers with routing

- **Proposal:** MIN (C4, §4.2 step 6, T5, Q7).
- **Severity:** important.
- **Evidence.**
  - "Every serving node accepts on the cell's load balancer and forwards to the holder" (MIN §3.3). A node in pool A that receives a connection for a database in pool B cannot `observe` B's log, because keepers serve reads only inside `reader_scope` (`SPEC.md:552`). So C4's "Holder = `observe(d).tenure_key`" holds only inside one pool. Cross-pool ingress needs another rule, which is a special case in the composition.
  - Every cold router cache and every router restart becomes keeper `observe` rounds. Keeper load then follows client connection churn, which today it does not.
  - Mapping a key digest to an address needs member rows indexed by key digest. That is a second index on members.
- **Fix.** The ingress uses only `rank(d, members of d's pool)` and the name entry, which gives the pool. It never observes. The node it reaches is inside the pool: it accepts, or it answers `Redirect{holder}` from its own `observe`. One rule, no cross-scope read, and keeper load from routing only on misses inside the pool. Settle candidate 8 the way VER Q3 does. Either keep a pool-agnostic first hop (a binary mode), or publish per-pool endpoints. Do not claim that every node can route for every pool.

### C-SIMPLICITY-5. Self-drain plus rendezvous moves a database several times per rolling deploy

- **Proposal:** MIN (§4.4, T9). OPS (§4.5, T4).
- **Severity:** important.
- **Evidence.** Today the placer drains old-revision nodes and places their databases on new-revision nodes (`SPEC.md:642`). With self-drain, a released database goes to the next node in `rank` among the current members, and most of those are still on the old revision early in the deploy. A database lands on an old node with probability equal to the old fraction left, so it is moved again and again. The expected number of moves per awake database per deploy grows like `ln N`: about 5 for `N = 100`. Each move costs a release, a claim, an install and a cold cache. Neither proposal names this cost.
- **Fix.** One filter in the input to the pure ranking: drop members whose `revision` is older than the newest revision seen in the pool, and members marked draining. MIN's member row already carries `revision` (§1.2). This keeps the deletion and adds no queue.

### C-SIMPLICITY-6. An off-the-shelf CA moves the issuer; it does not delete it

- **Proposal:** all three (MIN P5 and T6, OPS P6 and T7, VER P6 and §10 item 6). Coordinator candidate 4.
- **Severity:** important.
- **Evidence.**
  - **MIN.** One subordinate CA per `{cell, pool, role-class}`, so pool and role come from which CA signed the certificate. Every keeper then needs a map from CA to `{cell, pool, role}` to check `writer_scope` (`SPEC.md:548-550`). Creating a pool becomes creating four CAs and sending that map to every keeper. Dedicated pools per tenant (`SPEC.md:540`) multiply the CA count and its monthly fee. Pool creation thus gains a provisioning step that may need a human, which conflicts with "no step of normal operation needs a human".
  - **OPS and VER.** These put `{pool, role}` in the URI SAN. Then something has to decide which SAN a task may get: "a stateless attestation function" (OPS P6) or SPIRE, which is a stateful server we run (VER Q7). That function is the issuer's policy under another name.
- **Fix.** Count it honestly as one small component: one managed CA per cell in short-lived mode, behind one stateless issuance function that maps the caller's task role to `{cell, pool, role}`. That is about the 200 lines MIN Q2 names, with no proofs beyond `A-auth`. Keepers then trust one CA per cell and read scope from the SAN. Do not use a CA per pool.

### C-SIMPLICITY-7. In VER, P5 is two things: a coding pattern and a deployed service

- **Proposal:** VER (P5 "Instances", §2).
- **Severity:** important.
- **Evidence.** VER lists the per-holding tenure agent, the collector, the archive uploader, the flush policy and the serving watchdog as P5 instances, next to the placer and the pool manager. Its failure row then says "P5 down: … serving and failover continue". If the tenure agent is P5, P5 down means the node is down. One name covers both "code shaped as observe, pure plan, act" and "a background service with its own failure domain". That is the "primitive that is really two" pattern.
- **Fix.** Follow MIN's split. The pattern is a composition rule: MIN C5, or VER R4 as a `git grep` gate. VER's `Reconcile.lean` theorem stays, as the proof of that rule. The background service is one deployable. Only the service appears in dependency and down tables.

### C-SIMPLICITY-8. VER's reconciler act set can end a live database

- **Proposal:** VER (L5, "no policy needs a safety proof").
- **Severity:** important.
- **Evidence.** L5 allows any P1 operation, including `end` and `trim`. The log stays safe under any caller, as LK S0 shows. But `end` is irreversible. A reconciler bug that ends `inc` while its name is `Live(inc)` leaves the name pointing at an ended log, and the database is gone for good. T7 still holds, because it only says "at most one un-ended", so the proof does not catch it. "Inherited safety" covers the log's laws but not the user's property that a live name has a usable log.
- **Fix.** Narrow the act set. The reconciler may `claim` (custody), `extend`, `release`, create and delete hint and table items, and send requests that nodes may refuse. `End` runs only inside a lifecycle operation, after a successful `Dropping` or `Restoring` compare-and-set. Add that ordering to T7 as a premise. Data appends and `trim` stay with the holder.

### C-SIMPLICITY-9. VER keeps two wake paths, and the route write after failover has no source

- **Proposal:** VER (§6.1 step 6, §6.3, §10 item 4).
- **Severity:** important.
- **Evidence.**
  - Wake goes through placement by headroom, and falls back to rendezvous when placement is down. That is two code paths for one function. The fallback runs only during outages, so it gets little testing.
  - After failover, "P5 placement records `route.preferred := self`" (§6.1). P5 can learn that only from a report, which is `Held` again, or from scanning `head_lin` across logs, which grows with the number of databases (EG14). VER does not say which.
- **Fix.** Use one path for wake and failover (OPS §3.1 `activate`), with placement deleted as MIN proposes. If headroom-aware first placement is wanted, make it a pure input to `rank`: weight members by the utilization in their member row. It should not be a service on the path.

### C-SIMPLICITY-10. OPS's route hint has several writers, and quarantine can turn a transient error into a human step

- **Proposal:** OPS (P4 `route#`, T2, §6.4, T12).
- **Severity:** important.
- **Evidence.**
  - "The holder writes its own route hint" with `epoch ≥ stored` (OPS P4). The same item is also written by a node that failed an install (`Quarantined`, §6.4), by the park step (`state = Parked`, §4.3 step 5) and by operators (`intent#`). A non-holder has no epoch to order its write, so the epoch condition no longer orders the item. The single-writer rule that `SPEC.md:482-484` gave is replaced by an unstated merge.
  - "Install fails twice → `Quarantined`". An S3 throttle or a KMS blip can fail an install twice. The quarantine then makes every node refuse the database until a human lifts it.
- **Fix.** Delete the route item, as MIN does. The holder is found from `rank` plus `Redirect`. `read_fanout` is a pool setting, or a field of the name entry. Keep quarantine only for a typed, deterministic fold refusal (`install_refuses_cleanly`, RT `Recovery/Install.lean:88`). Key it by record position and binary version, and lift it automatically when a newer binary version installs. Then a human is needed only for a real bug.

### C-SIMPLICITY-11. Merging three control services into one reconciler takes the union of their permissions

- **Proposal:** coordinator candidate 1. MIN §4.10, OPS §5.1, VER §10 item 1.
- **Severity:** important.
- **Evidence.**
  - MIN's merged reconciler holds `steward` claims over every parked log in the cell (T7). Its `deadline` policy also runs P4 `destroy` and P2 `delete data/<pool>/<inc>/…` for every pool (§4.6 step 4, §4.10). So one process can seal any log, destroy any key and delete any pool's data. Before the merge, these permissions were split across the custodian, the key service and the holder.
  - VER puts the engine in LK, while the placement and lifecycle policies are RTDB's. That creates a dependency between the two repositories that the separate services did not have.
  - The merge saves code (one loop shell, one rate limiter), not moving parts. Each policy keeps its own inputs, permissions and budget (VER §11: "the saving is in code, not in configuration").
- **Fix.** Merge the code, not the privileges. Write one small library (observe, pure plan, act, token buckets per class) used by two deployables:
  - **LK keepers reconciler.** Roster `Enroll` and `Retire`, ASG hooks and custody, under a custody role that cannot append data (LK G14).
  - **RTDB lifecycle reconciler.** Deadlines, lifecycle completion and hygiene. It acts only by sending `Activate` and lifecycle requests to pool nodes. Disposal, key destruction and grant-based deletes then run inside a pool-scoped process. This process has no data rights.

### C-SIMPLICITY-12. Restore has no intermediate name state, so "lifecycle completion" cannot find a half-done restore

- **Proposal:** OPS (§4.10, §5.1 priority 3). VER (§6.5). MIN (§4.7). The gap comes from `SPEC.md:578-583`.
- **Severity:** important.
- **Evidence.** Restore runs: fork `inc'`, `End inc`, then `Live(inc) → Live(inc')`. If it crashes after `End`, the name stays `Live(inc)` on an ended log. Every request answers `Gone`, the router re-resolves, and gets `inc` again. OPS's priority 3 says "restore half done" is completed by P5, but the name item does not show that a restore is pending. The reconciler would have to scan for `Live` names whose logs ended. Drop has `Dropping` for exactly this reason. Restore needs the same.
- **Fix.** Add one state, `Restoring{from: inc, to: inc'}`, written by compare-and-set before `End inc`. The reconciler completes every `Restoring` and `Dropping` item it finds. This also gives T7 a premise that covers both drop and restore.

### C-SIMPLICITY-13. Custody at scale is deferred work that is actually required, and MIN's lookup cannot run

- **Proposal:** MIN (§3.1, §4.10, T11, Q4). VER (§11 "Defer loglet").
- **Severity:** important.
- **Evidence.**
  - MIN Q4 says the parked heads on a lost keeper can be found when "the keeper lists its own streams". A lost keeper cannot list anything.
  - The work grows with the number of parked databases. With the object loglet deferred, a zone loss leaves about a third of all parked heads with two of three voters. Custody must extend each one. A second keeper loss on a segment before its extend makes that head unsealable. The two `Announce` records are archived, so no data is lost, but wake then stops for those databases until declared-loss salvage (LK `Attest/Salvage.lean:109`). The proposals do not say whether salvage needs a human. VER calls this "a cost, not a correctness issue"; it is also an availability window that grows with the number of databases.
- **Fix.**
  - The surviving keepers enumerate their own segments whose ensemble includes the lost keeper. That scan is local to each keeper and bounded by its quota.
  - Prioritize custody behind live segments, at a stated rate.
  - Make the window a measured control: the time to re-protect all parked heads after a zone loss, as a function of parked heads per keeper.
  - If the window exceeds the target at the planned fleet size, the object loglet is required, not optional.

### C-SIMPLICITY-14. Key as a primitive: its law is a bucket setting plus an inventory

- **Proposal:** MIN (P4 Key).
- **Severity:** minor.
- **Evidence.** MIN argues Key must be a primitive because P2's law forbids destruction. VER's P2 law allows removal, and treats key generations as an instance of write-once names (`key_never_recreated`, RT `Erase/Keys.lean:68`). The extra promise "no copy exists anywhere" comes from where the generations are stored: a prefix with no versioning, no replication and no backup. That is a configuration with a deploy gate, not new behaviour. OPS T8 names the same inventory risk.
- **Fix.** Key generations become a P2 instance in a dedicated bucket. A deploy gate checks that versioning, replication and backup are off. KMS wraps the generations under the pool key. That leaves five primitives with Identity, or four, plus one gate.

### C-SIMPLICITY-15. MIN's `activate` can displace an idle holder because a router cache is cold

- **Proposal:** MIN (§4.3 wake steps 2-3).
- **Severity:** important.
- **Evidence.** After a failover, `d` is held by its second-ranked node. A router with a cold cache sends `Activate{d}` to the first-ranked node. MIN's wake text assumes `yielded` and claims. If the holder has been idle for `q_W`, a guarded claim succeeds and moves a healthy database, because a cache was cold. `SPEC.md:388-389` allows displacing an idle holder, but nothing should cause it on purpose.
- **Fix.** Specify `activate` once, for wake and failover alike:
  - log ended: answer `Gone`;
  - tenure released: claim;
  - writer tenure whose holder is reachable: answer `Redirect{holder}`;
  - otherwise, after the two-path check: claim.

  OPS §3.1 step 5 is close to this. Add the redirect branch.

### C-SIMPLICITY-16. Fewer preamble verdict names keep the same number of router actions

- **Proposal:** MIN (§3.3, 6 to 4 verdicts).
- **Severity:** minor.
- **Evidence.** `Retry{dimension}` merges `HolderActive` (back off and stay on this holder) with `Overloaded` (try the next candidate). The router still branches on `dimension`. The count of names drops, but the count of behaviours does not.
- **Fix.** Count router actions, not names: accept, try another candidate, back off, re-resolve. Pick the verdicts so each maps to exactly one action.

### C-SIMPLICITY-17. OPS's zone-plus-one rule partly exists already

- **Proposal:** OPS (§6.3, T11).
- **Severity:** minor.
- **Evidence.** "A per-zone cap of 2 is allowed while a zone is out" is already how `place` works. When fewer than three zones remain, it fills the ensemble with the next keepers by score (LK `src/stream/placement.rs:41-50`). What is new is the per-segment `ack_after_archive` switch. It adds a mechanism, in a pass meant to delete them.
- **Fix.** Keep the immediate extend, which uses existing code. Add the degraded acknowledgement only if the FC-ZONE+1 simulation shows that the window matters.

### C-SIMPLICITY-18. Deadline and member items are writable across pools

- **Proposal:** MIN (`hints/<cell>/…`, "anyone with the role"). OPS (`due#<bucket>#<inc>`).
- **Severity:** minor.
- **Evidence.** Holders create and delete deadline items. When the key does not include the pool, a compromised node of pool A can delete pool B's erasure deadlines. B's erasure is then late, and a node's reach goes past its pool (`SPEC.md:536-541`).
- **Fix.** Key every hint item by pool first: `due#<pool>#…`, `member#<pool>#…`. Scope write access by key prefix, using IAM leading-key conditions on the table.

### C-SIMPLICITY-19. The P2 deletion law is a code discipline, not a property of the store

- **Proposal:** OPS (P2 law). VER (L2, `remove(name, &VerifiedGrant)`).
- **Severity:** minor.
- **Evidence.** S3 does not check a grant, and it allows a create again after a delete. "Deletion only under a grant" and "a removed name is never bound again" hold only because callers follow the rule and because names are never reused: they carry the incarnation and a unique id, or they are content-addressed. With pool task roles (MIN) or pool sessions (`SPEC.md:534`), any pool process can delete any object in the pool's prefix. OPS also lists deletions with no tenure at all, for archive retention.
- **Fix.** State L2 as two parts. **Backend:** create-only creates (`A-obj`). **Discipline:** a name is never reused, enforced by a gate on how names are built. Make the grant rule a composition theorem, VER T4, bounded by the pool's IAM prefix. Say plainly that a compromised pool process can delete its own pool's objects, as `SPEC.md` already accepts.

### C-SIMPLICITY-20. One prioritized queue with a budget per class is mostly a rename

- **Proposal:** coordinator candidate 2. VER (§10 item 2, §11). MIN (§4.10).
- **Severity:** minor.
- **Evidence.** VER says the saving is in code, not in configuration. A queue with seven classes and seven token buckets has the same number of knobs as seven queues. The real deletion is MIN's and OPS's: wake, failover, park, drain and standby leave the reconciler altogether.
- **Fix.** Count the classes left after those deletions: keepers, custody, deadlines, lifecycle, and optional rebalance. Report that number, not "one queue".

---

## 2. Count check

| Claim | Holds? | Note |
| --- | --- | --- |
| MIN: 7 managed services to 3 | Partly | It drops DynamoDB, but adds chain cleanup and a hygiene policy (C-SIMPLICITY-3). The CA brings a per-pool provisioning step (C-SIMPLICITY-6) |
| MIN: 8 kinds of process to 2 binaries in 4 services | Yes, with C-SIMPLICITY-11 | 5 services if the reconciler is split by privilege. That is still a large reduction |
| MIN: 8 queues to 0 | Yes | Classes remain inside the reconciler (C-SIMPLICITY-20) |
| OPS: custodian deleted | No, as written | Needs the dormant tail, which is blocked (C-SIMPLICITY-2) |
| OPS: only P3 and P6 can stop serving | Yes | A useful acceptance test. Keep it |
| VER: J-row ledger 6 gone, 7 inside, 10 compositions | Yes | J13 as "P5" depends on C-SIMPLICITY-7's split |
| All: issuer deleted | No | Moved into a function or a CA map (C-SIMPLICITY-6) |

---

## 3. Best ideas to keep

### From MIN
1. **Delete the placer and the route store.** A node's location is computed as `rank(d, pool members)` (RT `rust/crates/affinity/src/lib.rs:75`). The holder is known from the log. This is the largest real deletion in the pass.
2. **The reconciler is a composition rule, not a primitive.** It has no safety law of its own (C5).
3. **One path** for wake, failover, planned moves, drains and deploys: `Activate` in rank order, with the keepers deciding.
4. **Drains on `SIGTERM`.** This deletes the drain queue and task protection, given the revision filter in C-SIMPLICITY-5.
5. **Pool task roles instead of STS sessions.** This is a real deletion. Under OD-SP1, the nodes and workers of a pool already share one prefix policy.
6. **The standby is computed, not stored.**
7. **The trade-off table names what each deletion gives up** (T1 to T11).

### From OPS
1. **Rule R4.** The request path uses only P1, P2, P3, P6 and cached P4 reads. The **rejection test** follows from it: only P3, for one database, and P6, after `T_cert`, can stop serving. Use both as acceptance criteria for the unified design.
2. **`activate` as one composition, with the claim kind read from the log.** Once C-SIMPLICITY-1 lands, the keepers decide the claim kind.
3. **The failure-domain table (§1)** as the justification for each primitive.
4. **The cost table for a million parked databases (§6.6).** Keep it as a measured control, even without the dormant tail.
5. **Poison records** named as a real failure mode of a deterministic fold, with the narrowed quarantine of C-SIMPLICITY-10.
6. **Keeper binary upgrades restart in place,** with no extends.

### From VER
1. **P2's law is write-once only.** The grant rule becomes composition T4, so files, archive slices, hint objects and key generations share one law.
2. **P4's law is per-key compare-and-set only.** "Hints are inert" (T2) and "one live incarnation per name" (T7) are composition theorems. T7 reuses RT `Multi/Activation.lean:81`.
3. **Time is not a primitive.** `stamp` is a P1 operation and `q_W` is internal to P1.
4. **Each composition rule written as a `git grep` gate.**
5. **The J-row ledger and the proof surface:** what is reused, what is new, and what is retired.
6. **Keep `cell` in the scopes now,** so deferring many cells migrates no data.
7. **Keep a pool-agnostic first hop as a binary mode** (VER Q3), because pool isolation needs one (C-SIMPLICITY-4).

---

## 4. Recommended shape for the unified design

| # | Primitive | Law | Change from the coordinator's hypothesis |
| --- | --- | --- | --- |
| P1 | Log | Exactly one tenure writes. Release is a keeper fact, and the claim has one kind (`Quiet`), granted at once after a release | `Guard::None` and `expect` deleted (C-SIMPLICITY-1) |
| P2 | Write-once objects | A name is bound at most once and never reused. Removal under a grant is theorem T4 | Key generations are an instance (C-SIMPLICITY-14). No mutable hints in P2 (C-SIMPLICITY-3) |
| P3 | Fold | Same root and suffix give the same state | `rank` and `admit` are pure policy inside it |
| P4 | Register table | Per-key compare-and-set | Names, members and deadlines only. No route items (C-SIMPLICITY-10) |
| P5 | Identity | Says who, never what may be done now | One CA per cell plus a stateless issuance function, counted honestly (C-SIMPLICITY-6) |

**Composition rules.**
- **Reconciler.** Observe, pure plan, act from a narrow set that excludes `End` and `trim` (C-SIMPLICITY-8). Two deployables split by privilege, sharing one library (C-SIMPLICITY-11).
- **Request path.** OPS R4.
- **`activate`.** Specified once, as in C-SIMPLICITY-15.

**Deferred.** The object loglet, behind a measured custody window (C-SIMPLICITY-13), and many cells.

**Rejected.** The dormant tail as written, and the S3 name chains.
