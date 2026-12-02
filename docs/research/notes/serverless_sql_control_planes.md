# Serverless / multi-tenant distributed SQL control planes: routing, failover, autoscaling, isolation, scale-to-zero

Scope: CockroachDB Serverless/Basic, TiDB Cloud Starter / TiDB X, PlanetScale (Vitess, Metal), Neon, Turso. Research done 2026-12-02 (15 tool calls). Most sources are vendor blogs and docs, so treat their claims as vendor claims unless noted. Context for the inferences: our cell has a directory (JSON file or DynamoDB) read on every connect, gateways splice to one holder, nodes hold 2 s leases and stop if the directory is unreachable for about 2 s, a prober kills slow nodes, failover is lazy, one HMAC secret signs all capabilities, and control traffic is plaintext.

## 1. Keeping the routing/metadata service off the hot path and avoiding a single point of failure

### Takeaway
None of these systems reads the authoritative metadata store per query. Vitess states this rule outright. The CockroachDB proxy serves from an in-memory directory fed by Kubernetes watches, and the Turso proxy keeps its own local SQLite copy of the routing map. CockroachDB's later work goes further: it removed a centralized liveness range because one slow metadata range could hurt every lease in the cluster. This supports our endgame of a cached routing hint invalidated by "not holder" replies. It also argues that losing the directory should never, on its own, stop data nodes.

### Cited Findings
- **Vitess topology service:** It is a lock manager plus a small metadata store (etcd, ZooKeeper or Consul). "Vitess will not use the global or local topology service as part of serving individual queries"; it is read at startup and in the background. — [Vitess topo docs v22](https://vitess.io/docs/22.0/reference/features/topology-service/)
- **Vitess topo split:** Global topo holds Keyspace, Shard and VSchema data, changes rarely, and must survive a cell going down. Each cell has a local topo with Tablet records, the replication graph, and the rolled-up serving graph (SrvKeyspace, SrvVSchema). — [Vitess topo docs](https://vitess.io/docs/22.0/reference/features/topology-service/)
- **vtgate routing:** vtgate routes using two inputs: SrvKeyspace (the shard map) and health-check streams from every candidate tablet. Each tablet reports its own keyspace, shard and tablet type, so live tablet state comes from the tablets themselves, not from topo. — [Vitess topo docs](https://vitess.io/docs/22.0/reference/features/topology-service/)
- **Vitess topo failure modes:**
  - If global topo is down, cells keep working but reparents may fail.
  - If a cell's local topo is down, that cell is "usually in bad shape".
  - If local topo is unrecoverable, wipe it and restart tablets; they re-register themselves and no MySQL data is lost.
  - Suggested sizing: about 5 global servers across cells and 3 local servers per cell.
  - Source: [Vitess topo docs](https://vitess.io/docs/22.0/reference/features/topology-service/)
- **CockroachDB Serverless proxy directory (2022):** The tenant directory maps cluster ID to stamped SQL pods. It is filled from the Kubernetes API server and backed by an in-memory cache plus Kubernetes watchers to cut API calls. The proxy reads the cluster ID from the connection options and routes with weighted-CPU load balancing. — [CRDB blog, May 17 2022](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/)
- **Tenant identification:** The proxy reads the tenant ID from the SNI header or a Postgres connection option. Many tenants share one IP. A later description says the proxy balances with "least connections". — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **CockroachDB liveness lesson:**
  - The old "centralized" leases kept every node's health in a single Range. If that Range becomes slow or unavailable, every centralized lease in the cluster is affected.
  - Expiration-based leases avoid that, but each renewal is a Raft write per Range, which is costly at millions of Ranges.
  - Leader Leases add a decentralized node-to-node "Liveness Fabric" and merge the leader and leaseholder roles.
  - Reported results: lease-maintenance CPU down "up to 85%", and recovery in seconds for crashes, partitions and disk stalls. The safety model is checked in TLA+.
  - Source: [CRDB Leader Leases blog, May 26 2026 (SIGMOD 2026 paper)](https://cockroachlabs.com/blog/distributed-database-leader-leases)
- **Store liveness in current docs:** CockroachDB keeps the leaseholder and the Raft leader on the same replica. A node that stops updating its store liveness loses all its leases. — [CRDB replication layer docs v25.3](https://www.cockroachlabs.com/docs/v25.3/architecture/replication-layer); [v25.2](https://www.cockroachlabs.com/docs/v25.2/architecture/replication-layer)
- **Turso proxy:** Every request goes through a proxy that maps a database URL to its physical location. The core API and the proxy each hold a copy of the map. The proxy loads the initial mapping from the core API and stores it in a local SQLite database for fast access. — [Turso blog: API rewrite in Go](https://turso.tech/blog/we-rewrote-large-parts-of-our-api-in-go)
- **Neon proxy:** The proxy caches some internal IP addresses to avoid waiting on internal DNS. On a connect to an idle endpoint it asks the control plane to start the compute. — [Neon blog, Jul 2023 / updated Mar 2024](https://neon.com/blog/cold-starts-just-got-hot)
- **TiDB X routing:** Virtual clusters share compute and storage and are "isolated through metadata and routing". tidb-proxy, first built for online upgrades, became the gateway. Routing internals are not described. — [PingCAP, Dec 16 2025](https://www.pingcap.com/blog/tidbx-origins-architecture/)

### Inferences
- **Common pattern:** An authoritative store gets written on control actions (Vitess topo, Kubernetes API, Turso core API). Routers hold a local copy refreshed by watch or pull, and fresh liveness comes from the data plane, such as Vitess tablet health streams. Our per-connection directory read is the outlier.
- **Our 2 s "stop all databases" rule:** It reproduces the CockroachDB centralized-liveness failure mode, where one slow shared metadata dependency causes cluster-wide unavailability. CockroachDB spent a SIGMOD paper's worth of work moving to decentralized liveness. Vitess goes the other way: a global topo outage leaves cells serving. A node should fence on evidence about its own ownership (the writer lease or epoch in the log), not on whether the directory can be reached.
- **Our "fenced / not holder" invalidation:** It matches how vtgate uses tablet-reported type to correct its view, rather than trusting the topo snapshot.

### Gaps
- I did not fetch primary sources for these, which I believe from background knowledge but have not verified in this session:
  - vtgate's srvtopo cache, its watch/TTL behavior, and how long it serves stale SrvKeyspace when topo is down.
  - CockroachDB's range descriptor cache and its invalidation via NotLeaseHolderError / RangeKeyMismatch redirects.
  - The PD region cache in TiDB clients, invalidated by "NotLeader / EpochNotMatch" region errors.
  - The writer should confirm these from vitess.io, CockroachDB "distribution layer" docs and TiKV client docs.
- The PD role in TiDB X is not covered by the TiDB X source.
- No source describes Turso's cache invalidation when a database moves.

## 2. Failure detection and failover decisions, and incident lessons

### Takeaway
The systems differ in who decides failover:
- **Vitess:** An external detector (VTOrc) polls tablets and must hold a topo shard lock before it acts. It re-reads state after taking the lock to avoid acting on stale observations.
- **CockroachDB:** Lease and liveness logic inside consensus decides, now decentralized.
- **TiDB X:** State is rebuilt from object storage.

Incident lessons favor fewer automated, data-integrity-safe decisions over aggressive ones. Vitess buffers queries only for planned reparents.

### Cited Findings
- **VTOrc detection and repair:**
  - Polls each vttablet every `instance-poll-time` and reads the desired topology every `topo-information-refresh-duration`.
  - Fixes problems by RPCs to vttablets.
  - Running several VTOrc instances is recommended.
  - Before a fix, each VTOrc or vtctld takes a shard lock in topo, so only one actor changes a shard at a time. After taking the lock, VTOrc refreshes its local data, because polled data can be stale and could trigger "unnecessary or incorrect recoveries".
  - Source: [VTOrc architecture v24](https://vitess.io/docs/24.0/reference/vtorc/architecture/)
- **vtgate buffering:**
  - A vttablet returns `CLUSTER_EVENT` during failover or resharding, and vtgate buffers PRIMARY-bound requests.
  - Defaults: off; buffer size 1000; window 10s; max failover duration 20s; drain concurrency 1; min time between failovers 1m.
  - Buffering is "not intended for, nor active during, unplanned failovers". Applications must still handle errors.
  - Source: [VTGate buffering, v24 docs updated Dec 18 2025](https://vitess.io/docs/reference/features/vtgate-buffering/)
- **GitHub, Oct 21 2018:**
  - A 43-second loss of connectivity between the US East network hub and the primary US East data center led Orchestrator to fail over to a topology with only West Coast servers.
  - Writes landed in both data centers and could not be safely failed back.
  - The result was 24h11m of degraded service, because GitHub chose consistency over a fast recovery.
  - GitHub's stated lesson: Orchestrator can build topologies the application cannot support, so its configuration must match application expectations.
  - Source: [GitHub post-incident analysis, Oct 30 2018](https://github.blog/2018/10/30/oct21-post-incident-analysis/)
- **CockroachDB leader leases:** Recovery takes seconds for crashes, partitions and disk stalls (vendor claim). An unofficial docs mirror cites internal tests where leaseholder–follower partitions heal in under 20 s. — [CRDB blog](https://cockroachlabs.com/blog/distributed-database-leader-leases); [search summary of mintlify mirror, unofficial](https://www.mintlify.com/cockroachdb/docs/architecture/replication-layer)
- **TiDB X recovery:** Local state is mainly a cache of durable replicated storage, so a failed instance can be replaced by pulling its state from object storage. — [PingCAP: separation of compute and storage](https://www.pingcap.com/blog/separation-of-compute-and-storage-lakebase-tidb-x/) (via search summary)
- **PlanetScale Metal:** Failed replicas are replaced automatically from backups. The post does not say who decides failover. — [PlanetScale Metal design post, Mar 11 2025](https://planetscale.com/blog/planetscale-metal-theres-no-replacement-for-displacement)

### Inferences
- **Our prober marking slow nodes dead:** This is the "aggressive health check" pattern. Without a fence-and-lock step (VTOrc's shard lock plus re-validation), it can amplify gray failures. Failover should take a per-database lock or bump an epoch in the log, re-check, then act, and do this proactively with backoff and rate limits. That matches our endgame. It also matches Vitess's `buffer_min_time_between_failovers` style of damping.
- **Detector versus authority:** Vitess separates the detector (VTOrc, possibly many) from the authority (the topo lock). Our endgame of "failure detection from the writer lease in the log" makes the log the authority, which is closer to CockroachDB.
- **Lazy failover:** With lazy failover on next connect, the client that triggers it pays the detection and promotion latency. The Vitess approach buffers briefly at the router, about 10–20 s at most.

### Gaps
- Not fetched: VTOrc analysis names (DeadPrimary and others), EmergencyReparentShard versus PlannedReparentShard, and durability-policy details.
- I found no public PlanetScale or CockroachDB Serverless postmortem about cascading health-check failures. I did not search specifically for CockroachDB Cloud or Neon status-page incidents.

## 3. How serverless SQL pods start and stop, with cold-start numbers

### Takeaway
Every vendor reaches sub-second cold start with a pool of pre-started, unbound compute that is "stamped" with tenant identity and config on demand. Starting from scratch takes 10–60 s on Kubernetes and 3–6 s for Neon before pools. The figures below are vendor claims, not independent measurements.

### Cited Findings
- **CockroachDB, overall:** Resume takes "within a few hundred milliseconds" / "a fraction of a second". All of a tenant's SQL pods terminate when traffic and connections reach zero, so only storage is billed. A Serverless cluster is created in "a few seconds", against 20–30 minutes for Dedicated. — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **CockroachDB pod start:**
  - A cold pod start without a cached image takes 10–60 s.
  - Pre-warmed unbound pods sit in a Kubernetes Deployment. To claim one, the operator removes it from the selector and sets its OwnerRef to the CrdbTenant.
  - TLS certificates are delivered over a temporary HTTPS endpoint that shuts down after stamping. Stamping takes under 1 s.
  - Scaling from 0 to 1 is triggered by the SQL proxy, which updates the CrdbTenant resource. The operator does not handle it.
  - Source: [CRDB k8s blog, May 2022](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/)
- **CockroachDB SIGMOD 2025 paper:** "CockroachDB Serverless: Sub-second Scaling from Zero with Multi-region Cluster Virtualization". Claims sub-second cold starts and more than 4 years in production with thousands of tenants. The blog gives no millisecond percentiles. — [CRDB blog, Nov 3 2025](https://www.cockroachlabs.com/blog/academic-paper-cockroachdb-cloud-affordable-resilient-scalable/)
- **Neon:**
  - Before the changes: 3–6 s cold starts. After compute pools: about 500 ms in many cases.
  - Pools came in at 0.6–0.75 s, config-loading changes saved another about 0.2 s, and config application (1–1.5 s) moved to first connect only.
  - Pooled computes are recycled periodically. A fallback to on-demand creation exists and is measured.
  - Starts are fastest in us-east-2 and slowest in ap-southeast-1. The control plane is being moved closer to computes.
  - The author doubts 50 ms is achievable.
  - Source: [Neon blog](https://neon.com/blog/cold-starts-just-got-hot)
- **Neon docs:** Default suspend is after 300 s idle. Activation takes "500 ms to a few seconds". A community forum reports 3–5 s in EU/Asia (anecdotal). — [Neon compute lifecycle docs](https://neon.tech/docs/introduction/compute-lifecycle); [Neon connection latency docs](https://neon.tech/docs/connect/connection-latency); [community thread](https://community.neon.tech/t/prisma-neon-cold-starts-taking-11-12s/805)
- **Turso:** Free Starter databases scale to zero after 1 h of inactivity, with up to 500 ms delay on wake. — [Turso scale-to-zero docs](https://docs.turso.tech/features/scale-to-zero)
- **Turso storage model:** S3 Express One Zone is the durable source of truth and local NVMe is a read cache. Each database is a file, so one node can host millions of databases "with no cold start". — [AWS Storage blog on Turso](https://aws.amazon.com/blogs/storage/how-turso-built-a-transactional-database-using-amazon-s3-express-one-zone/)
- **TiDB X:** Goals rather than measurements: clusters created in seconds, and scaling from 0 to 100M QPS and back. Before TiDB X, a cluster took minutes to start and rebalancing took days. — [PingCAP, Dec 2025](https://www.pingcap.com/blog/tidbx-origins-architecture/)

### Inferences
- **Our situation:** Our databases are files and logs owned by a holder node, which is closer to Turso's "database is a file, no per-tenant process" model. Cold start for us is mostly open, recover and replay on the holder, plus a directory round-trip. Pre-warmed process pools matter less than keeping recovery and replay short, through snapshots or checkpoints.
- **Wake triggers:** The proxy-triggered wake (CockroachDB, Neon) is the same pattern as our wake-on-connect. Both vendors keep the wake path off the general control-plane reconcile loop, or make it fast.

### Gaps
- I did not find the SIGMOD 2025 paper's actual cold-start percentiles; the PDF was not fetched.
- I did not find official TiDB Cloud Starter cold-start numbers.

## 4. Autoscaling loops

### Takeaway
CockroachDB scales SQL pods with an operator loop over 5-minute average and peak CPU. Baselines are deliberately over-provisioned, and draining is slow and conservative, up to 10 minutes. Neon and TiDB X scale stateless compute; TiDB X's selling point is that scaling storage no longer means moving data, because S3 is the source of truth.

### Cited Findings
- **CockroachDB autoscaler signals:** It uses the average and the peak CPU over the last 5 minutes. The average sets an over-provisioned baseline, and peak spikes add pods above it. It "avoids too-frequent scaling". — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **CockroachDB controller behavior:**
  - The autoscaler writes the desired count to the CrdbTenant resource, and a controller reconciles at a controlled rate.
  - It reuses draining pods before taking pooled ones and caps the number of draining pods.
  - It drains the lowest-CPU pods first.
  - A drain ends when connections close or after 10 min.
  - Connection migration was not yet implemented in May 2022.
  - Source: [CRDB k8s blog](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/)
- **CockroachDB connection migration:** A later description says the proxy moves connections off draining pods transparently. — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **TiDB X:** The SQL layer is stateless behind a load balancer, and the shared cache scales on CPU or disk. Scale-down means "updating routing and shutting nodes off". — [TiDB X architecture docs](https://docs.pingcap.com/tidbcloud/tidb-x-architecture/); [PingCAP origins](https://www.pingcap.com/blog/tidbx-origins-architecture/)

### Inferences
- **Damping:** Proactive reassignment in our endgame should use similar damping: windowed signals, hysteresis, limits on concurrent moves, and moving the least-loaded first. Draining a holder needs a handoff, such as a fenced epoch bump, so that gateways re-resolve; the equivalent of connection migration.

### Gaps
- I did not find details of Neon's autoscaling loop or the CockroachDB Serverless "estimated CPU" model.

## 5. Tenant isolation, security between proxy, compute and storage, and per-tenant limits

### Takeaway
- **CockroachDB:** Isolation comes from a per-tenant SQL process with cgroups, keyspace prefixing enforced by storage nodes using per-tenant TLS certificates, network policies, and shared-KV admission control with per-tenant fair queues.
- **TiDB X:** Tenants are logical virtual clusters with key prefixes.
- **Common thread:** Storage authenticates each compute as a specific tenant. None of these systems relies on one shared secret for all tenants.

### Cited Findings
- **CockroachDB tenant keys:** Tenant keys are prefixed `/<tenant-id>/<table-id>/...`. Storage nodes authenticate all SQL-node traffic and allow each tenant to touch only its own prefix. — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **CockroachDB pod isolation:** Each SQL pod serves one tenant. Network rules block pods from talking to each other unless they share an owner. The proxy detects and responds to suspected abuse. — [same source](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **CockroachDB certificates:** Per-tenant TLS certificates let a SQL pod authenticate to KV as its tenant. They are delivered at stamping, not baked into the image. — [CRDB k8s blog](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/)
- **CockroachDB layered isolation:**
  - The SQL layer uses cgroups on CPU, memory and network, with no explicit rate limit there.
  - Shared storage needs rate limiting. The proxy and storage layers are shared processes with logical isolation.
  - Tenants are oversubscribed and managed by rate limiting, heat management and autoscaling.
  - Source: [Jack Vanlightly, ASDS ch.4 pt.2, Nov 2023](https://jack-vanlightly.com/analyses/2023/11/21/serverless-cockroachdb-asds-chapter-4-part-2)
- **CockroachDB admission control:**
  - A slot-based KV-CPU queue, plus per-store token queues for Pebble writes.
  - A top-level heap orders tenants; each tenant's own heap orders by priority, then transaction start time.
  - Token budgets are set over 15 s windows, with ticks of 1 ms when the store is overloaded and 250 ms otherwise.
  - Epoch-LIFO with 100 ms epochs avoids FIFO collapse. Lock holders get a priority bump.
  - Overhead is about 1% of CPU.
  - Source: [Vanlightly](https://jack-vanlightly.com/analyses/2023/11/21/serverless-cockroachdb-asds-chapter-4-part-2)
- **CockroachDB fair share:** Each tenant gets "a roughly equal allocation" of CPU and storage I/O for KV requests. Users can set a monthly resource limit with alerts. — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **CockroachDB design rationale:** Sharing the SQL layer was judged too risky, because "one tenant's runaway SQL query could easily disrupt the performance of other tenants". Isolating everything would lose shared-KV efficiency. — [same](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **TiDB X tenants:** Tenant keys are prefixed with a tenant ID. Virtual clusters are isolated by metadata and routing, not by dedicated instances. — [PingCAP origins](https://www.pingcap.com/blog/tidbx-origins-architecture/)

### Inferences
- **Our shared HMAC secret:** One secret for all capabilities is the opposite of CockroachDB's per-tenant certificates checked at storage. Leaking it from any gateway compromises every tenant. Our endgame items map directly onto the CockroachDB model: mTLS, channel-bound capabilities, and per-tenant per-epoch storage credentials. Short-lived credentials issued at stamp or assignment time, and never baked into images, are the precedent.
- **Admission control shape:** Our per-tenant limits could borrow CockroachDB's shape: per-node fair queues across tenants, token buckets sized to the background work of the log or compaction, and epoch-LIFO under overload.

### Gaps
- I did not fetch the CockroachDB request-unit (RU) definition, tenant token-bucket rate limiter details, or current Basic/Standard tier limits.
- Neon proxy authentication (SNI/endpoint ID, SCRAM passthrough) was not fetched.
- PlanetScale's per-tenant isolation in its shared offering was not researched.

## 6. PlanetScale Metal: local NVMe and durability through semi-sync replication

### Takeaway
PlanetScale moved MySQL (and later Postgres) to local NVMe for microsecond-latency I/O and an order of magnitude more IOPS per dollar. Ephemeral disks are made durable by semi-sync replication to two replicas in three availability zones (acknowledged once the write is on stable storage in two AZs). Failed nodes are replaced from tested daily backups rather than by re-attaching a volume. This is directly analogous to our local-NVMe keepers.

### Cited Findings
- **Launch and rollout:** GA on Mar 11 2025, after about 3 months in production with 5 trillion queries over 5 PB. Some workloads saw p99 down up to 65% and cost 53% lower than Aurora (vendor claims). Available on Azure for Postgres and Neki by Oct 13 2026. — [Announcing Metal](https://planetscale.com/blog/announcing-metal)
- **Latency and IOPS:**
  - Network-attached storage has about 1 ms I/O latency; local NVMe is "on the order of microseconds".
  - An i4i.4xlarge does 220k random-write and 400k random-read IOPS.
  - An r6i with EBS tops out at 40k IOPS.
  - A 1M-QPS customer saw p99 drop from 9 ms to 4 ms.
  - Source: [Metal design post, Richard Crowley, Mar 11 2025](https://planetscale.com/blog/planetscale-metal-theres-no-replacement-for-displacement)
- **Cost:** Network storage costs $80–$2,573/TB. i4i delivers about 58 IOPS/$ against 13.2 IOPS/$ for the best EBS (gp3) option. Reserved Instances apply to instance storage but not to EBS. — [same](https://planetscale.com/blog/planetscale-metal-theres-no-replacement-for-displacement)
- **Durability model:**
  - Semi-synchronous row-based MySQL replication, one primary and two replicas across three AZs.
  - A write is acknowledged only after it reaches stable storage in two AZs.
  - Backups are taken at least daily, and each is tested by restoring it and starting MySQL.
  - Failed replicas are replaced automatically from backup.
  - Source: [same](https://planetscale.com/blog/planetscale-metal-theres-no-replacement-for-displacement)
- **Failure model:**
  - The post argues EBS volumes "fail, or get slow" often enough that they cannot be the basis of durability.
  - Its model assumes 1% of EC2 instances fail within 30 days, which it says is pessimistic compared with what it observes.
  - It compares a 5 h restore with a 5 min volume re-attach.
  - Estimated loss of write availability: about 1e-6%. Estimated data loss: about 3e-11%. Both are modelled, not observed.
  - Source: [same](https://planetscale.com/blog/planetscale-metal-theres-no-replacement-for-displacement)

### Inferences
- **What this means for our keepers:** Our local-NVMe keepers should treat each disk as disposable. Durability must come from quorum acknowledgment across failure domains before commit, plus regularly *tested* restores. Rebuild time, measured in hours for big databases, sets the window during which a second failure causes unavailability, so rebuild speed is a first-class metric. TiDB X and Turso shorten this window further by making object storage the source of truth and the local disk a cache.

### Gaps
- The Metal post does not say who triggers primary failover (VTOrc on PlanetScale is likely but unconfirmed here). It also does not give real restore and rebuild times or semi-sync timeout and fallback behavior. MySQL semi-sync can fall back to async when its timeout expires; whether PlanetScale disables that is not stated.

## 7. Trade-offs and lessons across systems

### Takeaway
Shared storage plus isolated compute plus a caching proxy is the converged design. The key lessons are to keep metadata off the data path, decentralize liveness, serialize failover through a lock or epoch, pre-warm instead of making cold paths fast, and authenticate compute to storage per tenant.

### Cited Findings
- **CockroachDB:** Stateless SQL pods can be created and destroyed freely, while storage pods need careful commissioning. Most tenants use no CPU, which makes free tiers viable. — [How we built CockroachDB Serverless](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)
- **Neon:** Avoid unneeded work, such as reconfiguring on every connect. Pre-start instead of making on-demand fast, and measure the fallbacks. — [Neon blog](https://neon.com/blog/cold-starts-just-got-hot)
- **TiDB X:**
  - Millions of cold tenants require logical clusters, not per-user hardware.
  - Swapping in S3 alone is not enough; full service decomposition is needed.
  - Incremental work could not deliver the needed roughly 1000x, so the engine was restarted in 2022 and rewritten in Rust.
  - Source: [PingCAP origins](https://www.pingcap.com/blog/tidbx-origins-architecture/)
- **GitHub:** Automated failover can create topologies the application cannot support. Integrity should come before uptime. — [GitHub 2018](https://github.blog/2018/10/30/oct21-post-incident-analysis/)
- **CockroachDB:** A centralized liveness range is a cluster-wide single point of failure, and per-range leases cost too much CPU at scale. The answer was decentralized store liveness verified in TLA+. — [CRDB Leader Leases](https://cockroachlabs.com/blog/distributed-database-leader-leases)

### Inferences
- **Ranked by how directly they address our known weaknesses:**
  1. Stop fencing on directory reachability; fence on the log/lease epoch.
  2. Cache routes in gateways, invalidated by holder replies.
  3. Take a per-database lock or epoch before any failover, with damping.
  4. Use per-tenant, short-lived, channel-bound credentials over mTLS.

### Gaps
- No independent (non-vendor) benchmarks of cold start or isolation were found for any of these systems.
