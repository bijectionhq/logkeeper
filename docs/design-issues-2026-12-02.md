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

## Recommended order

1. Make nodes survive directory and keeper faults (items 1–4).
   Re-arm the member lease and re-register, keep the writer through transient errors, and relax the prober.
2. Secure the control plane (items 7–11).
   Add TLS and authentication to the directory and control protocols, bind tokens to requests, scope secrets per role, and add per-stream authorization in Logkeeper.
3. Make a replicated directory the default and take it off the per-read path (items 5–6). Add proactive failover with backoff (items 23–24).
4. Harden keeper durability (items 12, 15–20).
   Use five voters, add stop and termination protection, stop replacing keepers on allowlist changes, exit on WAL failure, and qualify power-cut behaviour on target hardware.
5. Finish the kernel cutover, retire the earlier design, and review the decisions approved together (items 44–47).

## Path to a serverless cell

Target: no fixed stateful fleet sized by an operator, capacity that follows demand in both directions, idle cost near zero, and no ceiling per cell or per database.
Items in parentheses refer to the inventory above.

### Fundamental limits

| Blocker | Why it caps scale | What would remove it |
| --- | --- | --- |
| One holder and one stream per database (31) | A database's write throughput is bounded by one node and one quorum append. Adding workers does not help a hot database. | Partitioned ordering across holders, which exists only as a parked TLA model (E38), or an accepted per-database limit with application-level sharding. |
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
7. Build partitioned ordering only if one tenant must exceed one node.
