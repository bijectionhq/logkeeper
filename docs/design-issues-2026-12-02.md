# Design issues: Logkeeper and RTDB Multi

Inventory as of 2026-12-02. Logkeeper at `c88f247`–`e6ca75f`; RTDB at `f8b2d3e4d6`.
Read-only review of the design documents and source of both repositories.
Paths prefixed `rtdb/` are in the RTDB repository; other paths are in this repository.

## Scope and status

- RTDB Multi has not been compiled, run or tested: `rtdb/rust/implementation-status.json:7-9` records `compilation`, `runtime_discovery` and `tests` as `not_run`, with `compatibility_claim: none`.
- Neither system has run in production (`verification/target-journal.md:10`).
- Both repositories are mid-cutover to the kernel redesign (`verification/kernel/`, `rtdb/verification/kernel/`). Switch step S has not happened.

These are design and source issues, not observed failures.
Severities are estimates.
**Checked** marks items confirmed directly in code during this review. Other items cite the evidence the review found.

## Summary

| Area | Questions | Answer |
| --- | --- | --- |
| Serverless | Is all state in managed services? | No. Workers, gateways, controller and reaper are stateless. Logkeeper keepers are fixed EC2 instances on local NVMe, at most 9 per module, enrolled by hand. The default directory is a single process with a JSON state file. |
| Horizontal scale | Does adding workers scale the system? | It scales the number of databases. One database has one holder and one stream, so its write throughput is bounded by one node and one quorum append. All databases in a cell share one keeper ensemble. Rebalancing is off by default. |
| Leader election | Is writer exclusivity sound? | Yes. A writer seals its epoch on a keeper majority and stale appends are `Fenced`. Clocks govern takeover timing and time ordering, not append exclusivity. |
| Fault recovery | Does it recover without operators? | Not yet. A short directory or keeper fault can disable every node in a cell until manual restart, failover is lazy, and quorum loss requires salvage into a new stream. |

## Critical: cell-wide availability

1. **A directory outage of about 2 s disables every node permanently.** Checked.
   The member lease is 2 s with a 500 ms heartbeat (`rtdb/rust/crates/multi/src/lease.rs:17`).
   When renewal fails past expiry, the lease cancels `lost` and returns (`lease.rs:151-155`).
   The agent then stops every holding and stops reconciling (`rtdb/rust/crates/multi/src/agent.rs:1575-1596`).
   The process does not exit or re-register, so a supervisor does not restart it.
2. **One failed state write makes the directory refuse every call until restart.** Checked.
   `persist` sets `failed = true` and every later `state()` call, reads included, returns `rtdb.directory/state-uncertain` (`rtdb/rust/crates/directory/src/lib.rs:759-776`).
   With item 1, one disk error can take down the cell.
3. **A transient directory or keeper error drops the writer.** Checked.
   In the writer watch loop, an `application_assignment` or `tick` error stops serving and releases the holding unless a handoff pin is present (`agent.rs:655-681`).
   Each database returns as a cold activation with replay on its next connection.
4. **The suspicion prober can kill live nodes, which never return.**
   A 300 ms probe timeout and two failed rounds at 1 s mark a member Dead, counting a slow pgwire probe as a failure (`rtdb/rust/crates/multi/src/admin.rs:624,637-690`).
   A Dead member gets a conflict on renewal and leaves permanently (`lease.rs:162`).
   Under load this can cascade as tenants move onto peers.
5. **The default directory is one process that rewrites all state per write.**
   `MemoryDirectory` serializes the whole state to JSON and fsyncs the file and directory while holding a `parking_lot` mutex in async code (`rtdb/rust/crates/directory/src/lib.rs:684-776`, `state_file.rs:69-83`).
   Lease heartbeats alone cost two full rewrites per second per member.
   The DynamoDB directory is behind the non-default `dynamodb` feature (`rtdb/rust/crates/multi/Cargo.toml:14-16`).
6. **The directory is on every connection and every consistent read.**
   Gateway routing makes about 4–6 uncached directory reads per connection (`rtdb/rust/crates/multi/src/gateway.rs:318-358`).
   Every consistent read calls `ReadFence::confirm`, which reads the directory (`agent.rs:636-641,714-719`).
   A slow directory degrades reads as well as placement.

## High: security

7. **The directory protocol has no authentication and no TLS.**
   It is plaintext newline-delimited JSON (`rtdb/rust/crates/directory/src/network.rs:1-6`).
   Anyone who reaches the port can mark members Dead or rewrite holders.
   `drain`, `pin-engine`, `unquarantine`, `roll-engine` and `seal-unused-writer` need no secret (`rtdb/rust/crates/multi/src/main.rs:94,116-133`).
8. **One symmetric cell secret signs every capability, grant and proof.**
   Client capabilities, control grants, node grants, Flight peer proofs and route receipts share one HMAC key, separated only by scope strings (`rtdb/rust/crates/multi/src/capability.rs:17-92`).
   Compromising any cell process grants full cell authority.
9. **Bearer tokens travel in plaintext and can be replayed.**
   - Control grants last 30 s and are not bound to request, peer or nonce (`rtdb/rust/crates/multi/src/control.rs:206-213`).
   - The gateway sends a fresh 30 s user capability to the node over plain TCP (`gateway.rs:469-490`).
   - Flight peer proofs can be replayed for 60 s (`capability.rs:57-75`).
   - Expiry uses wall-clock time across hosts.
10. **Logkeeper has no per-stream authorization.**
    Any principal on the global `writers` allowlist can seal, trim, close or delete any stream and fence its live writer (`src/stream/transport.rs:286-287,362`; `src/stream/writer/mod.rs:982-992`).
    The repairer is a full writer, and `repair_stream` skips the idle test (`src/stream/repair.rs:629`).
11. **Key retirement does not protect past heads.**
    A majority of a retired ensemble's keys can forge heads beyond the retirement, contradicting `verification/target-journal.md` §4.10 (`verification/kernel/3-history.md:410`, HX1).
    In the shipped build, destroying old keys is a manual config removal. The launcher copies every `history-*.pk8` (`deploy/terraform/logkeeper-cluster/keeper.sh:100-105`).

## High: durability and fault tolerance

12. **Ensembles are fixed at three, and a cell has one ensemble.** Checked.
    `[KeeperId; 3]` is hard-coded (`src/stream/keeper/membership.rs:18-19`), and RTDB expects three failure domains (`rtdb/rust/crates/journal-logkeeper/src/lib.rs:173`).
    - Losing two keepers stops writes for every tenant in the cell.
    - The journal stream that governs enroll and retire has the same exposure. Recovering it requires a new anchor for every consumer.
    - The five-voter profile exists only in the kernel redesign.
13. **Majority loss loses the stream; salvage is the only path.**
    Salvage copies a survivor's certified head into a new stream (`verification/target-journal.md:1150-1198`).
    The ~10 ms loss bound is measured, not proved, and depends on the writer having piggybacked a recent certificate.
14. **Logkeeper has no backup or cross-region recovery.** A region loss loses everything unless RTDB's export covers it.
15. **There is no spare keeper in a three-AZ bootstrap.**
    A spare must sit in the lost member's AZ or an unused one (`deploy/README.md:163-167`).
    After a loss, streams run on two copies with no time limit. During an AZ outage, every stream runs on two copies.
16. **Keepers have no stop or termination protection.** Checked.
    They run on instance-store NVMe (`deploy/README.md:138`), and the Terraform sets no `disable_api_stop`, `disable_api_termination` or `prevent_destroy`.
    A stop or hibernation wipes the keeper.
17. **Changing the allowlist or limits replaces every keeper.** Checked.
    `user_data_replace_on_change = true` (`deploy/terraform/logkeeper-cluster/main.tf:124`).
    Adding a client identity wipes, re-keys and re-replicates every keeper, serially.
18. **A WAL I/O error leaves the keeper running with no WAL.** Checked.
    The WAL thread prints `stream keeper WAL stopped` and exits while the process keeps running (`src/stream/keeper/mod.rs:168-176`).
    The exit-74 behaviour in `docs/operator-guide.md:57-60` is kernel-only.
19. **The fsync setting can silently weaken durability.**
    `sync_mode: "fsync"` is accepted, and when `F_FULLFSYNC` returns ENOTSUP, EINVAL or ENOTTY, the keeper silently falls back to `fsync` (`src/stream/durability.rs:128-133`).
20. **Power-cut qualification has not been done on target hardware.**
    It is human-run and outside every gate (`verification/wave/README.md:38`). The durable-storage premise is unproven on AWS NVMe.
21. **Objects are not fenced by writer epoch.**
    Writer epochs in object paths and independently issued credentials remain open (`rtdb/dev/doc/rtdb-multi-plan.md:42`). Only the holder and conditional-put checks hold off a zombie writer.
22. **S3 errors are not retried, and each node has a small fixed I/O pool.**
    The cell store uses `max_retries: 0` (`rtdb/rust/crates/s3/src/lib.rs:262-263`).
    One `IoLane::cell()` per node allows 16 requests and 128 waiters (`rtdb/rust/crates/storage/src/io_lane.rs:15-18`).
    An S3 `SlowDown` fails immediately, and failover replay competes with live traffic.

## Medium: liveness and failover

23. **Failover is lazy.**
    Placements are not rewritten when a holder dies (`admin.rs:589-590`). The next client connection reclaims the database unless `--protected-placement` or `--rebalance` is set, and rebalancing defaults to zero (`main.rs:430`).
    The first client waits for the member lease (2 s), activation timeouts on the dead node, the predecessor writer lease (3 s + 0.25 s, `rtdb/rust/crates/server/src/multi/activation.rs:60-61`) and replay.
24. **Failover retries have no backoff.**
    `retry_activation` retries at fixed 25 or 100 ms intervals for up to 35 s, with about five directory reads and up to four Activate calls per attempt (`rtdb/rust/crates/multi/src/control.rs:29-43`, `gateway.rs:33-35`).
    Many clients on a dead holder cause a retry storm.
25. **Lease timing depends on wall clocks across hosts.**
    Member lease expiry is compared across hosts with no drift margin (`directory/src/lib.rs:107-116`).
    A renewal can hang for the 5 s client timeout against a 2 s lease (`directory/src/network.rs:452`).
    Writer-lease skew above 250 ms breaks the time-ordering guarantee. Append exclusivity still rests on the keeper epoch.
26. **The repairer races live writers.**
    - It tests idleness, then seals without re-checking (`src/stream/repair.rs:324` vs `630-660`).
    - On `Fenced` it re-seals up to three times without a new idle test (`repair.rs:43,650-673`).
    - A parked stream with no spare gains a `Seal` link every pass.
    - It acts only on unreachable keepers, so quarantined or re-keyed copies of idle streams never move (`verification/target-journal.md` §18).
    - `idle_ms` resets on keeper restart.
    - It may fence a quiet live writer (D10).
    - The guidance is to run one repairer, which Terraform does not deploy (`docs/operator-guide.md:204`).
27. **RTDB cannot tell a repair fence from a competing writer,** so it waits a full lease of 3–5 s.
28. **Failover leaves some outcomes unknown.**
    A partly answered command, or a transaction begun on a former holder, is reported as an unknown outcome (`rtdb/dev/doc/rtdb-multi-plan.md:40`).
29. **Logkeeper reports Unauthorized as Unavailable,** which the contract defines as "maybe committed" (`src/stream/proposer/mod.rs:238`).
30. **Losing a gateway drops every client session it carries.**

## Medium: scaling ceilings

31. **Each database has one holder.**
    `DeploymentRecord` has one `holder` (`rtdb/rust/crates/directory/src/lib.rs:202`).
    One node and one stream bound a database's write throughput. Sharded ordering is a parked model.
32. **Keeper capacity is manual and capped at nine per module** (`deploy/README.md:147`). All of a cell's databases share one ensemble.
33. **Control loops run full scans.**
    The controller and each gateway list all members every second, and rebalancing lists all deployments (`admin.rs:593-596`, `member_roster.rs:12`).
    In DynamoDB these are consistent full table scans (`dynamo.rs:899-981`).
34. **Certificate overhead is unmeasured at scale.**
    Piggybacked certificates cost about 1 KB per active stream per keeper every 10 ms, written to the WAL.
    Existing measurements come from a single Mac on loopback (`verification/measure/RESULTS.md:1-7`).
35. **Repair and key rotation cost one operation per stream.**
36. **The servers have no resource bounds.**
    The control and directory servers have no connection cap or idle timeout (`control.rs:200-203`, `network.rs:27-44`).
    After a directory restart, every subscriber re-pulls the full deployment set.
37. **Nodes have no default cap on active databases** (`agent.rs:57`).

## Operability

38. **Logkeeper has no upgrade path.**
    A new release means a fresh cluster and journal (`deploy/README.md:173-177`), and formats change by hard cutover.
39. **Keeper metrics are not exposed in AWS.**
    The launcher configures no `metrics_listen` and publishes only port 5448 (`keeper.sh:106-110,210`), so the shipped alerts cannot fire.
40. **Routine tasks are manual.**
    - Certificate renewal every 90 days by restarting each keeper.
    - Rolling out the routed URL before each enrollment.
    - Enrolling one keeper at a time.
    - Running the repairer by hand (`deploy/README.md:150-151,179`).
41. **Rebalancing is off by default, and controllers have no leader election** (`admin.rs:702`).
42. **The operator surface is large.**
    More than 20 administrative commands plus recovery, staging, restore and disposal flows, each with exact-replay receipts (`rtdb/dev/doc/rtdb-multi-plan.md:27-343`).
43. **Failed fork cleanup leaves orphans** that need manual removal (`rtdb-multi-plan.md:276-277`).

## Design coherence and governance

44. **Two designs are live at once.**
    `rtdb/dev/doc/rtdb-multi-writer-driven.md:8-11` defers to the kernel redesign, while `rtdb/allium/rtdb-multi.allium:157,223` still requires the RTDB lease and `WriterClockAgreesWithKeepers`, which U1 removes.
    The plan, the Bijection doc and the writer-driven doc describe the directory and the journal epoch differently as the fence (`rtdb-multi-plan.md:1646-1649`, `rtdb-multi-bijection.md:306-308`).
    `rtdb/rust/DESIGN-DIVERGENCES.md:334` is stale.
45. **All open decisions were approved wholesale.** Checked.
    The owner applied every recommended decision and launched the wave without separate approval (`verification/kernel/DECISIONS.md:3-6`, `rtdb/verification/kernel/DECISIONS.md:4-6`).
    This includes semantic changes, and U0 deletes managed writer grants that RTDB currently pins.
46. **Authority concepts overlap.**
    Concepts include:
    - journal epoch, quiet guard, Custody and Writer tenure, `Release`
    - serving lease, legacy `Lease`, `WriterRelease`, `DeploymentRetirement`, ordered writer grants
    - directory epoch, placement pins, the activation control stream
    - permits, holds and pins
    The kernel plans 38 deletions to collapse them (`rtdb/verification/kernel/README.md:902-946`).
47. **The Bijection contract is mid-migration.**
    It is moving from `rtdb.store.v1` to the unbuilt `rtdb.adapter.v1`.
    Embedding the node as a library is unspecified (`rtdb-multi-bijection.md:252-254`).
    The upstream Logkeeper endgame spec is still being written (`rtdb-multi-writer-driven.md:63`).
48. **Ten or more parallel workstreams change shared files,** which risks integration drift.

## Product gaps

49. **Long-lived pins are missing** (Bijection Gap 1).
    The reaper protects only snapshots shorter than `max_snapshot_lifetime`, so long reviews or Flight readers can lose objects (`rtdb-multi-bijection.md:236`).
50. **There is no change feed below the checkpoint** (Bijection Gap 2). `fold::changes` is unbuilt (`rtdb-multi-bijection.md:238`).
51. **Assertion erasure remains open.**
    It has no multi-custodian destruction barrier (`rtdb/verification/redesign/R7-eraser.md`).
    Erasure across forks is undecided (`rtdb-multi-plan.md:1656-1657`). Independent exports fall outside erasure.
52. **Default read freshness and submit-and-walk-away semantics are undecided** (`rtdb-multi-plan.md:1654-1655`).
53. **Several features are restricted.**
    - Forks refuse oversized transactions and copy objects.
    - Cell moves are not production-qualified.
    - The Flight gateway serves one cell and is tied to the writer.
    - Read tiers lack a cell planner (`rtdb-multi-plan.md:46-50`).
54. **`crates/tenure` is unused.** No other crate depends on it.

## Premises and verification gaps

55. **Clock premises carry safety-adjacent clauses.**
    They assume ρ = 1,000 ppm, bounded clock error and D > Λ/(1−ρ)+2ε (`rtdb/verification/kernel/README.md:106-113`).
    Bijection has not accepted the f+1 clock premise for timed originals.
    Grace-period GC needs a bound D that is not established (`verification/118-holds-vs-grace/README.md`).
56. **Other contracts are assumed.**
    Linearizable S3 CAS, unrecoverable destroyed keys, CRC-32 damage detection, AZ independence and a 128-bit truncated `StreamId`.
57. **The proofs have gaps** (`verification/formal-inventory.md`).
    - No proof covers `Writer::reconfigure`, the repairer or liveness.
    - J5 durability before reply, C1 no fork across `Reconfigure` and C4 two copies after a change are modelled only.
    - The reply-publication order is checked by source text at 1 of about 12 sites.
    - The Lean restart step is a stutter, so every G1 and G2 proof assumes atomic durable rounds.
58. **The tests have gaps.**
    - The simulator never appends a batch (`src/stream/keeper/simulation/mod.rs:129`).
    - Lone-survivor salvage is not simulated.
    - The default run is 44 seeds.
    - The contract checker is an unproved oracle that rejects a valid seal-adoption history.
    - RTDB has no whole-cell simulation of directory, provider and runtime faults together (`rtdb-multi-plan.md:51`).
59. **The latest results qualify the superseded consensus-keeper design** (`rtdb/verification/results/2026-11-26-consensus-keeper.adoc`, `2026-11-27-logkeeper-operations.adoc`).
    - They record a 64-client failure.
    - Three tests also fail on main.
    - Loaded throughput was inconclusive.
    - Composition across query admission, custody, directory settlement and trimming is unproven.

## High: database size and holder memory

Added after the first inventory. Checked in code unless marked otherwise.

60. **The holder keeps the whole database in RAM.**
    `BranchIndex` holds every branch, table, entity and version as `Value` trees (`RowImage { cells: StructFields<Value> }`, `rtdb/rust/crates/index/src/branches.rs:124-139,212-228,275-288`). It is not paged.
    Memory grows with total data, including all bitemporal history, and nothing is deleted except by `ERASE`.
    The node budget defaults to half of physical memory, or 1 GiB when unknown. Placement admits databases on declared size, not measured state.
61. **The cold open is only a startup optimisation.**
    A fresh holder serves from the checkpoint's Arrow runs and a short tail (`ColdWriter`, `rtdb/rust/crates/db/src/multi/cold_sql.rs`).
    The first due checkpoint (`cold_sql.rs:570`) or full-state operation (`pipeline.rs:1468,1502`, `multi.rs:1902,2004`) calls `hydrate_cold_sql` (`multi.rs:2032`). That replays everything into the full in-memory index, and the node stays hydrated.
    A full fold reserves three times the writer pack's size (`writer_checkpoint.rs:355-362`).
62. **Every checkpoint rewrites the whole database.**
    `RunPack::build` snapshots the entire main branch from the in-memory index and requires exactly one live segment per table (`rtdb/rust/crates/db/src/multi/sql_checkpoint.rs:189-230`).
    It runs every 131,072 journal records (`multi.rs:226`). Writes are refused at 196,608 records, and the limit is 262,144.
    Write amplification is about the whole database per checkpoint. As the database grows, checkpoint time lowers the sustainable write rate.
    The multi engine has no levelled compaction.
63. **Queries off the head rebuild the whole branch.**
    Queries at other points in time, on other branches, or over custody and visibility history build an Arrow snapshot of the whole branch from `Value` trees. One is cached per cut (`rtdb/rust/crates/node/src/multi_serving.rs:872-903`).
64. **Size-bound caps.**
    Ranked indexes allow a 1 MiB catalog and 256 MiB of files, each loaded fully (`rtdb/rust/crates/db/src/multi/ranked.rs:17-18`).
    Prepared moves allow a 1 MiB catalog, a 1 MiB descriptor and an 8 MiB tail.
    Arrow files are written uncompressed (inferred from the write path).
    GROUP BY and DISTINCT do not spill, and joins copy rows one at a time.

Object storage and Arrow do not limit size. The practical limit is the holder's memory and the cost of each checkpoint, which grows linearly with size.
This is implementation debt, not a fundamental limit: one writer per database does not require the whole database in memory.

## Recommended order

1. Bound holder memory independently of database size, with incremental flush and levelled compaction (items 60–64). Measure in-memory bytes per stored byte and checkpoint time against size first.
2. Make nodes survive directory and keeper faults (items 1–4).
   Re-arm the member lease and re-register, keep the writer through transient errors, and relax the prober.
3. Secure the control plane (items 7–11).
   Add TLS and authentication to the directory and control protocols, bind tokens to requests, scope secrets per role, and add per-stream authorization in Logkeeper.
4. Make a replicated directory the default and take it off the per-read path (items 5–6). Add proactive failover with backoff (items 23–24).
5. Harden keeper durability (items 12, 15–20).
   Use five voters, add stop and termination protection, stop replacing keepers on allowlist changes, exit on WAL failure, and qualify power-cut behaviour on target hardware.
6. Finish the kernel cutover, retire the earlier design, and review the decisions approved together (items 44–47).

## Path to a serverless cell

Target: no fixed stateful fleet sized by an operator, capacity that follows demand in both directions, idle cost near zero, and no ceiling per cell or per database.
Items in parentheses refer to the inventory above.

### Fundamental limits

| Blocker | Why it caps scale | What would remove it |
| --- | --- | --- |
| One holder and one stream per database (31) | A database's write throughput is bounded by one node and one quorum append. Adding workers does not help a hot database. | Separate ordering, durability and execution while keeping one order per database (see Scaling one database). Until then, accept a per-database limit with application-level sharding. Independent partitioned orders (E38) are not recommended. |
| A quorum log on local disks (12, 16, 32) | Low-latency quorum durability needs self-run stateful storage. It can be made elastic, but it remains a fleet with a cost floor. | An elastic keeper tier, or a log on a managed store such as S3 Express One Zone or DynamoDB conditional writes, trading latency. |

### Keeper fleet

This is the main component that is not serverless.

1. Keepers are fixed EC2 instances on instance-store NVMe, with no autoscaling group. A stop wipes a keeper (16).
2. A module allows at most nine keepers, with three fixed bootstrap slots (32).
3. Enrollment is manual: a Terraform slot, a staged route rolled out to every client, then `journal enroll`, one keeper at a time. Retirement is also manual (40).
4. Ensembles are fixed at three, and a cell has one journal. The journal stream that governs enrollment is itself three copies (12).
5. New streams are placed by rendezvous over the roster, but nothing moves existing streams onto new keepers for balance. Live reconfiguration runs only on loss or retirement. This is inferred from the specification and not checked in code.
6. The fleet cannot scale to zero. A parked cell still pays for its keepers.
7. Operations are manual and disruptive (17, 38–40).
   - Certificate renewal every 90 days by restarting each keeper.
   - Replace-on-change for allowlist edits.
   - No upgrade path.
   - Unexposed metrics.
   - A hand-run repairer.
8. Keepers host the signed clock mount used by timed originals and clock agreement. Any replacement of the log must also replace that service.

Options:

- **Elastic keepers.** An autoscaling group with automatic enroll and retire, spare selection and stream rebalancing through live reconfiguration, five voters, and several journals per cell. This is serverless to the user, not to the operator.
- **Managed log.** The log runs on a managed store. This is serverless, but it is a Logkeeper redesign.

### Directory and control plane

9. The default directory is a single process with a JSON state file. The DynamoDB directory is behind a non-default feature (5).
10. The directory is on every connection and every consistent read. At large scale it is a hot spot even on DynamoDB (6).
11. Control loops run consistent full scans every second, which is O(cell) work per second per component (33).
12. Controllers have no leader election. Directory sizing ignores many forks per deployment (41).
13. Worker autoscaling lives outside RTDB, in the Go cell controller and ECS.
    RTDB exposes only status signals (`status --placements-only`, `--load-listen`).
    The loop from demand to ECS capacity is not in this codebase.

### Workers

Workers are stateless, but adding or removing them has little effect today.

14. Rebalancing is off by default, so scaling out helps only new or unheld databases (41).
15. Failover is lazy, and retries have no backoff. Scale-in or node loss causes retry storms (23–24).
16. Node fragility interacts badly with autoscaling. Load-driven scaling will trigger all three (1, 3, 4).
    - A directory blip of about 2 s disables a node permanently.
    - A transient error drops the writer.
    - The prober kills slow nodes.
17. Moving a database means a cold replay. Warm replicas exist but are opt-in.
18. Each node has fixed object-storage limits: 16 concurrent requests and no retry on `SlowDown` (22).

### Beyond one cell

19. The cell is the unit of scale, and one keeper journal, one directory and one secret bound it. Unbounded scale means many cells under a regional controller.
20. Cross-cell moves are not production-qualified, and the source reaper lacks its key authority (53).
21. The Flight gateway serves one cell, is tied to the writer, and has no cross-cell routing (53).
22. Hosted recovery requires versioned S3 with Object Lock. Multi mode has no GCS or Azure backend.

### Tenant isolation on a shared fleet

23. One HMAC secret per cell, plaintext control and gateway traffic, and an unauthenticated directory (7–9). On a shared elastic fleet, one compromised worker reaches every tenant.
24. Per-epoch storage credentials (21) and per-stream authorization in Logkeeper (10) are open. Both are required for tenant isolation on shared infrastructure.

### Readiness

25. RTDB Multi has never been compiled or tested, and neither system has run in production.
26. The kernel cutover has not happened. Two designs coexist, and its decisions were approved together (44–45).

### Order of work

1. Make nodes resilient (16). Without this, autoscaling makes things worse.
2. Make DynamoDB the default directory, remove full scans, cache routing, and take the directory off the read path (9–12).
3. Enable rebalancing and proactive failover with backoff, make warm replicas the default, and connect the autoscaling loop to ECS (13–17).
4. Secure the control plane and isolate tenants (23–24).
5. Choose the keeper strategy: elastic keepers or a managed log. This choice decides whether the cell is serverless.
6. Qualify multi-cell operation (19–22).
7. Scale one database by separating execution and durability from ordering, only if one tenant must exceed one node (see Scaling one database).

## Endgame design

The target design in the abstract, independent of current effort.
These are design choices, not facts read from the code.

**Principle.** The log is the database. Object storage is a compacted copy of the log. Compute nodes only cache it.
Each component has one job, and only two concepts carry authority: the log epoch and the storage root.

### Components

**1. Sequencer: one holder per database.**
- The holder only orders writes, checks transactions and appends them to the log.
- Its RAM holds the live tail, the index roots and a bounded cache, so memory does not grow with database size.
- Compaction, index builds, checkpoints and historical reads move off the holder. Only serial work stays on the serial path, which raises the per-database ceiling.
- Write-time lookups go through the tail, then per-file key filters, then that entity's pages from object storage. These cover prior versions for bitemporal splits, constraints and upserts.

**2. Log: a pooled tier that holds only the tail.**
- Its contract is append under an epoch fence, quorum durability across failure domains, read and trim. Logkeeper's seven verbs already fit.
- It retains only writes since the last flush. The tier stays small, moving a stream is cheap, and a parked database holds no log bytes.
- It runs as a self-managing pool:
  - keepers join and leave automatically;
  - streams are spread by rendezvous and rebalanced through live reconfiguration;
  - five voters in a 2/2/1 layout;
  - many journals per region.
- The backend is chosen per database:
  - NVMe keepers for hot databases, with 2–4 ms commits;
  - a log on S3 conditional writes or DynamoDB for cold or small databases, with no fixed cost.
  - The `Loglet` seam allows this choice at an epoch boundary.
- A pool with a cost floor shared by many tenants is the best case. No design in the abstract avoids it.

**3. Storage: an LSM of Arrow files on object storage.**
- Files are immutable, compressed Arrow, split by key prefix (like XTDB tries) and by recency, so current-state queries do not read history.
- Each database has one versioned, content-addressed root (manifest) naming its live files, published by a checkpoint record in the log. Storage state is a pure function of the log.
- Flushes are incremental: the tail becomes new level-0 files.
- Levelled compaction runs on stateless workers. They propose a new root, and the holder accepts it with one log record.
- A fork is a new root pointing at the same files, so it costs O(1).
- Garbage collection removes files unreachable from live roots, explicit holds, and pins with leases. Long-lived pins become ordinary holds.

**4. Readers: stateless and unlimited.**
- Any node can serve a read at a basis from the root's files plus the log tail through that basis, read directly from the log.
- Warm replicas are not needed to scale reads; caches only add speed.
- Freshness comes from the log head (a quorum read index), never from a lease.
- Read throughput grows with the number of nodes, even for one hot database.

**5. Control plane: hints, never authority.**
- The directory is a replicated managed key-value store, such as DynamoDB, used as a routing hint.
  - Gateways cache routes.
  - A `Fenced` or not-holder reply invalidates the cached route.
  - The directory is consulted only on a miss and never on the read path.
- Failure detection comes from the log. A holder is dead when its lease in the log lapses, and the epoch fence keeps reassignment safe.
  - Member heartbeats, the prober and node self-termination are removed.
- Failover is proactive. A controller works from an index of expired leases, not full scans, and re-places databases with backoff and jitter.

### Cross-cutting rules

| Concern | Rule |
| --- | --- |
| Authority | Two concepts only. The log epoch decides who may write, and the storage root decides what the state is. A lease in the log is liveness only. The directory epoch, member leases, writer grants and placement pins no longer carry authority. |
| Time | Safety never depends on wall clocks. Keepers enforce the quiet guard with local elapsed time (U1). Commit timestamps are `max(now, head + 1µs)`. Quorum-signed clock samples are used only where a feature needs true time, such as timed originals. |
| Erasure | Crypto-shredding with one key per erasure unit, in a vault separate from storage. Erasure destroys the key, and compaction later drops the bytes. Backups and forks share the keys, so erasure reaches them. |
| Security | mTLS everywhere. Capabilities are signed asymmetrically and bound to the channel. Storage credentials are scoped per tenant and per epoch, so a stale writer cannot write to storage or to the log. Log permissions are per stream. No shared cell secret. |
| Idle cost | A parked database is a root plus an empty, trimmed tail, and costs only its object bytes. Waking reads the root, claims an epoch and serves. |
| Cells | A cell bounds failures, not scale. A database's durable state is its root plus a small tail, so a move between cells is a park followed by a wake elsewhere. |
| Hot databases | Keep one order per database and scale around it: parallel execution in the holder, then executors split by key range, then a striped log. See Scaling one database. Independent orders with two-phase commit are off the roadmap. |
| Verification | Prove a small kernel: the log contract, epoch fencing, root publication and the replay function. Everything else follows from the log and is tested. |

### Scaling one database

The endgame has two goals with different priorities.
1. **Primary:** an unbounded number of databases at near-zero idle cost.
2. **Secondary:** one database's write throughput scales close to linearly with hardware for workloads that split by key.

The second goal does not require partitioning the order.
Independent orders per partition force a cross-partition commit protocol:
- two-phase commit, which blocks on coordinator failure and adds latency;
- or a timestamp oracle or bounded clocks, which add clock premises the kernel removes.

Either breaks "a basis is one LSN". That would mean redesigning cuts, signed history, checkpoints, holds, forks, erasure and idempotency, and redoing their proofs.

A database's write path has three jobs, which one holder and one ensemble perform together today:

| Job | Cost | Rough ceiling on one machine |
| --- | --- | --- |
| Ordering: assign each batch a position | A counter increment | Millions per second with batching |
| Durability: place bytes on a quorum | Network and disk bandwidth | One ensemble's NICs and NVMe |
| Execution: validate read sets, resolve bitemporal versions, apply | CPU and memory | One serial path on one node |

These are orders of magnitude, not measurements.
Execution binds first, then durability. Ordering rarely binds.
Each step below keeps one total order and a basis of one position.

1. **Parallel execution in the holder.**
   - Execute a group-commit batch in parallel against its starting snapshot, then resolve conflicts in a fixed, reproducible order, as in Aria and Bohm.
   - Bijection batches declare read and write sets through `ASSERT`s, so conflict detection is mostly set intersection.
   - Output equals serial execution, so the log, replay and proofs are unchanged.
   - The ceiling moves from one core path to one machine.
2. **Execution separate from ordering.**
   - The holder becomes a thin sequencer that fences, assigns positions and appends.
   - Executors each own a key range of the state, read the same ordered log, and apply the parts touching their keys in log order.
   - Deterministic execution (Calvin) means a batch never aborts because a node failed, so no two-phase commit is needed. Only logic aborts it, such as a failed `ASSERT`.
   - A batch whose assertions span ranges costs one exchange of verdicts among executors. That exchange does not block on failure.
   - A read at LSN *n* asks each executor for its state at *n*, or reads files plus the log.
3. **A striped log.**
   - Separate position assignment from byte storage, as in CORFU and Scalog.
     - A sequencer hands out position ranges.
     - Batches go to many ensembles.
     - Periodic cuts across the stripes are signed.
   - Durability scales with the number of ensembles while positions stay global.
   - Signed history becomes one Merkle chain of cuts, each committing to the stripes' batch roots, so the no-fork argument carries over at the cut level.
   - The sequencer handles positions, not data, and fails over by epoch like the holder today.

**Remaining limits.**
- Writes to one hot key serialize under any design.
- Deterministic execution needs read and write sets up front. Interactive transactions finish on the Bijection side and arrive as batches, which is the current model. A transaction whose writes depend on values it reads needs a check step and a retry.
- Each cross-range batch costs one exchange round. A mostly cross-range workload pays the latency without the throughput gain.

**Workloads that split by key.**
In step 2 each executor owns a key range.
- A single-range transaction keeps all its reads, writes and `ASSERT`s in one range, so one executor handles it without coordination.
- A transaction touching k ranges costs about k units of work and one exchange round.

Throughput scales roughly as N executors divided by the average number of ranges per transaction.
If transactions touch one range, adding executors scales almost linearly. If they touch every range, it adds no write throughput.

| Splits well | Splits badly |
| --- | --- |
| Per-user state: settings, sessions, inbox, activity | Transfers between two arbitrary accounts |
| Per-document or per-world edits | A global counter or sequence, which is one hot key |
| Per-account ledgers posting to one account | Uniqueness on a secondary attribute, such as email, when data is split by user |
| Ingestion keyed by device, tenant or stream | Foreign-key checks across tables split by different keys |
| | `ASSERT NOT EXISTS` over a predicate that does not include the split key |

Consequences for this system:
1. **Default keys split badly.** Storage is ordered by IID, a hash of `_id`, so a split by key prefix is a split by hash. Related rows scatter, and most multi-key transactions become cross-range.
2. **Splitting well requires a locality key.** Each table would declare a key that groups what transactions touch together, such as a user, document or world ID, like a partition key in Spanner, DynamoDB or Cosmos DB. Hashing applies only within that group.
3. **Read-set validation dominates.** Bijection turns each read range into an `ASSERT NOT EXISTS`. Point reads route to one range. Range and predicate reads span every range unless the predicate includes the locality key.
4. **Only writes are affected.** Stateless readers scale reads regardless of the split.
5. **The engine cannot infer the locality key.** It is a data-model decision. If a workload has no natural locality key, its write throughput stays near one machine's, and the remedies are application-level sharding or accepting the limit.

**Decision for now.** Keep the interfaces separable while one holder does all three jobs:
- a log position that can become global;
- execution that reads the log;
- state split by key prefix;
- batches with declared read and write sets;
- a per-table locality key in the schema, even while unused.

Each step can then be added when a tenant needs it, without redesigning cuts, history or proofs.
Independent partitioned orders with two-phase commit come off the roadmap.

### Endgame against the code today

| Area | Today | Endgame |
| --- | --- | --- |
| Holder memory | Full history as `Value` trees (60–61) | Tail, roots and a bounded cache |
| Checkpoint | Whole-database rewrite every 131k records (62) | Incremental flush and compaction on workers |
| Historical and branch reads | Whole-branch rebuild (63) | Files plus tail, from any node |
| Read scaling | Opt-in warm replicas | Stateless readers |
| Directory | Single process, on every read (5–6) | Managed key-value store, cached hint, off the read path |
| Failure detection | Member heartbeats, prober and self-termination (1–4) | Writer lease in the log, epoch fence, proactive reassignment |
| Keepers | Fixed fleet, three voters, manual operations (12–20, 32) | Self-managing pool, five voters, tail only, backend per database |
| Authority concepts | 15 or more (46) | Two |
| Security | One HMAC secret, plaintext (7–11) | mTLS, channel-bound asymmetric capabilities, per-epoch credentials |

### Order of work

1. Storage engine: a bounded-memory holder with incremental flush and compaction. This carries the most risk.
2. Authority: collapse it to the log epoch and the storage root, which the kernel redesign already targets.
3. Directory and control plane: make the directory a hint, and detect failure from the log.
4. Reads: stateless readers.
5. Keepers: turn the fleet into a self-managing pool, and add a managed-log backend for cold tenants.
6. Security throughout.
7. Scaling one database in three steps, each added only when a tenant requires it. Keep the interfaces separable now.

The main open trade-off is choosing the log backend per database. Latency and cost on S3 conditional writes and DynamoDB need measurement before cold tenants are moved off keepers.
