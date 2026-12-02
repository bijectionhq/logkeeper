# Production systems already validate most of Logkeeper's endgame

The endgame for RTDB Multi on Logkeeper is not exotic. Every part of it has run in production somewhere: one writer per database fenced by an epoch held in a quorum log, object storage as the compacted copy, compute that only caches, and a control plane that gives hints but holds no authority. **Cloudflare's Durable Objects use the same fencing rule we do.** Each commit goes to 5 followers and is acknowledged by 3, and a replacement instance may start only after 3 of the old instance's followers confirm it can no longer commit ([Cloudflare](https://blog.cloudflare.com/sqlite-in-durable-objects/)). Neon fences its single writer with terms in its safekeeper quorum. FoundationDB, Delos and BookKeeper show how to seal a log and recruit a new writer. Each weakness on our list has a precedent with a fix:

- The holder that keeps the whole database in RAM matches the problem Neon, SlateDB and XTDB solve with delta flushes and compaction workers.
- The directory on the hot path is an anti-pattern Vitess forbids outright.
- The rule that nodes stop after 2 s without the directory recreates the failure mode CockroachDB spent a SIGMOD paper removing.
- The manually enrolled keepers match Neon's static safekeeper sets, which Neon replaced with generation-numbered configurations under a controller.

The literature does **not** cover live ensemble reconfiguration inside an epoch. Delos deliberately keeps that out of its log segments, and BookKeeper shows it can silently lose acknowledged entries. That piece and the cold-tenant log backend need the most care. Object-storage logs commit in **100–500 ms on S3 Standard and roughly 6–170 ms on S3 Express One Zone**, against 2–4 ms on keepers, and no one has published DynamoDB-backed log latency. Scaling one database while keeping a single order matches the FoundationDB/Calvin/Fauna lineage. Aurora DSQL, which partitioned ordering, shows what that costs: hard transaction limits, snapshot isolation only, and hotspots on monotonic keys.

## Every known weakness maps to a published fix

The table pairs each current weakness with the closest precedent and the specific idea worth taking. The sections after it explain the reasoning and the caveats.

| Current weakness | Closest precedent | Concrete borrowing |
|---|---|---|
| Holder keeps the whole DB in RAM and rewrites it every 131k records | Neon pageserver LSM; SlateDB memtable caps; XTDB Arrow L0 flushes; Cloudflare SRS snapshot rule | Flush only deltas as L0 Arrow files; cap unflushed bytes with backpressure; take a full snapshot when the log since the last one exceeds the DB size |
| Keeper fleet fixed, manually enrolled, 3 members | Neon RFC 035; Aurora protection groups; PlanetScale Metal | Configuration generations in a CAS store with joint quorums; small repair units; treat disks as disposable and track rebuild time |
| Directory single-process and on the hot path | Vitess topo; CockroachDB proxy directory; Turso proxy's local SQLite copy | Cached routes corrected by data-plane replies; the authoritative store is read only at startup, in the background, or on a miss |
| Nodes stop all databases after ~2 s without the directory | CockroachDB's move from a centralized liveness range to Leader Leases | Fence on your own lease or epoch in the log, never on whether the directory can be reached |
| Prober marks slow nodes dead | VTOrc shard lock plus re-read; GitHub's 2018 incident | Take the epoch or lock, re-validate, then act; damp with a minimum interval between failovers |
| Lazy failover | Neon's 2024 pageserver incident; Neon's storage controller | A controller that reassigns proactively from lapsed leases |
| One shared HMAC secret, plaintext control traffic | CockroachDB per-tenant certificates delivered at stamping | Short-lived per-tenant, per-epoch credentials over mTLS, checked at the storage and log tiers |

## The epoch-fenced log is proven, but in-epoch reconfiguration is not

### Fencing by sealing a quorum is the industry's safest choice

Logkeeper's central mechanism is to seal the old epoch in the log so a stale holder cannot gather a write quorum. Three production systems use the same idea. **Cloudflare's Storage Relay Service will not start a replacement Durable Object until 3 of the old instance's 5 followers confirm the old one can no longer get writes acknowledged.** Because any two majorities intersect, the old leader can never again collect 3 acks. An "Output Gate" holds each response until storage confirms the write, so no client ever sees a result built on an unacknowledged write ([Cloudflare](https://blog.cloudflare.com/sqlite-in-durable-objects/)). Neon's compute bumps a Raft-style term in its safekeepers, which reject WAL from earlier terms. Neon checked the design in TLA+ and states the governing rule: durability must not depend on the control plane, which could "spawn hundreds of compute nodes" ([Neon](https://neon.com/blog/paxos)). Aurora's writer increments a volume epoch on recovery, and storage nodes reject older epochs. That fact is recalled from the SIGMOD 2018 paper and was not re-fetched ([Aurora SIGMOD 2018](https://dl.acm.org/doi/10.1145/3183713.3196937)).

The weaker alternatives show why quorum sealing matters. LiteFS used Consul leases and detected split-brain only afterwards, with a rolling checksum. Fly warns that an old primary can corrupt data ([Fly docs](https://docs.fly.io/litefs/how-it-works)). Fly has since put LiteFS on "use with caution" status, and Litestream v0.5 replaced Consul with a time-based lease built on S3 conditional writes ([Fly.io](https://fly.io/blog/litestream-revamped/)). Lease-only fencing depends on timing. Quorum sealing does not, and our design already chose it.

Neon's version also shows where liveness breaks even when safety holds. Two computes contending for the same timeline stall each other without corrupting anything. Liveness therefore depends on the orchestrator keeping only one alive ([Neon](https://neon.com/blog/paxos)). Our proactive controller needs the same discipline. The endgame already specifies backoff and jitter. A floor on the time between failovers of the same database, like Vitess's default of one minute, should be added ([Vitess](https://vitess.io/docs/reference/features/vtgate-buffering/)).

### Three log-protocol details are worth copying exactly

First, **every append should carry the holder's committed watermark.** BookKeeper piggybacks the last-add-confirmed (LAC) value on each entry, FoundationDB carries the proxy's known committed version (KCV), and Aurora tracks a volume durable LSN. Each lets a new writer find the end of the log by reading a quorum, without scanning ([BookKeeper](https://bookkeeper.apache.org/docs/development/protocol); [FDB](https://www.foundationdb.org/files/fdb-paper.pdf)). FDB recovers in a **median of 3.08 s and p90 of 5.28 s, "not bounded by the data or transaction log size"** ([FDB](https://www.foundationdb.org/files/fdb-paper.pdf)).

Second, **a writer change must fence the last two segments, not one.** During a roll the old writer may still be appending to the second-to-last ledger ([BookKeeper](https://bookkeeper.apache.org/docs/development/protocol)). Any roll, trim or backend switch that leaves an older segment writable needs this check.

Third, Aurora caps in-flight log at the durable LSN plus 10 million. This bounds how far the writer can outrun storage ([Aurora SIGMOD 2018](https://dl.acm.org/doi/10.1145/3183713.3196937), recalled from the paper). The bounded-memory holder needs the same hard limit.

### The pooled, self-managing keeper tier has a template

Neon followed almost exactly the path from fixed, manually enrolled keepers to a pooled tier. Replacing a lost safekeeper originally "needs a human to confirm the old node is down" ([Neon](https://neon.com/blog/paxos)). **RFC 035 moved to generation-numbered safekeeper sets per timeline.** Configurations are stored in an external CAS store. A joint configuration needs majorities of both the old and new sets, and new members are seeded by `pull_timeline`. The procedure is idempotent and can be rolled back until the final CAS. A storage controller with reconcilers for each safekeeper drives it ([Neon RFC 035](https://github.com/neondatabase/neon/blob/main/docs/rfcs/035-safekeeper-dynamic-membership-change.md)). The pain points the RFC lists are worth reading as a checklist before we automate enrollment: ad hoc migration scripts, selection per tenant instead of per stream, implicit creation of streams on any member, and evicted streams that could not be pulled.

Aurora makes the matching point about repair units. Segments of **10 GB re-replicate in about 10 s on a 10 Gbps link**, which keeps the window for a double fault small. The same repair path handles heat management and fleet maintenance ([Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases), recalled from the paper). A tail-only log tier gets this property for free, because a stream holds only writes since the last flush. That is the strongest argument for making the tail-only rule hard.

PlanetScale Metal reaches the same conclusion about local NVMe. Disks are disposable, durability comes from acknowledgment in two AZs, failed nodes are rebuilt from daily backups that are tested by restoring them, and rebuild time sets the window in which a second failure causes an outage ([PlanetScale](https://planetscale.com/blog/planetscale-metal-theres-no-replacement-for-displacement)).

Cloudflare adds a trick that suits our parking model. **If a follower does not hear that a batch reached object storage before a timeout, it uploads the batch itself** ([Cloudflare](https://blog.cloudflare.com/sqlite-in-durable-objects/)). Keepers that can flush an orphaned tail to object storage could park a database whose holder died without first waking a new holder.

### Live ensemble change inside an epoch is the riskiest piece

Delos is the closest analogue to our `Loglet` seam. Its design lesson cuts against one of our features. A Delos Loglet needs only a static configuration and a highly available `seal`. **All reconfiguration lives in the VirtualLog, as a chain of sealed segments stored in a MetaStore.** That split let Facebook swap ZooKeeper for NativeLoglet in production with no downtime and a **10× p99 improvement**. Reconfigurations take tens of milliseconds, and one cluster saw 98 in a month, mostly from deployments rather than failures ([Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)).

BookKeeper does what we do, changing the ensemble mid-ledger, and Jack Vanlightly's TLA+ analysis shows the hazard. When the ack quorum is smaller than the write quorum, **entries can reach only the ack quorum, and a later ensemble change can make committed entries unreadable or let recovery truncate them.** In practice "write quorum is best-effort; ack quorum is the minimum guaranteed replication factor" ([Vanlightly](https://jack-vanlightly.com/blog/2021/12/7/tweaking-the-bookkeeper-protocol-guaranteeing-write-quorum)). The planned 2/2/1 layout with five voters would have this shape if commits are acknowledged at 3 of 5 while bytes go to all 5.

Two ways out exist. One is to never drop a keeper that holds acknowledged entries not yet on the new quorum, by tracking a fully-replicated watermark. The other is to replace in-epoch change with a Delos-style `reconfigExtend`: seal the segment and start a new one with the new ensemble. Delos's measurements suggest the second costs only tens of milliseconds. Either way, Vanlightly's `bookkeeper-tlaplus` spec is a ready template for the model checking.

## Bounded-memory holders flush deltas and let workers compact

### Nobody else holds the whole database in memory

None of these systems requires the database to fit in RAM. Neon's compute caches pages in front of a pageserver that answers "page X at LSN Y" from local NVMe, fetching layer files from S3 when missing. **Across a sampled production fleet, 99.46% of page accesses hit the compute cache, and object storage saw about 39 requests per second, about 1 in 28 million accesses** ([Neon](https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage)). That is vendor telemetry, not an independent measurement.

SlateDB bounds memory by configuration rather than by data size. `max_unflushed_bytes` caps the memtable, `l0_max_ssts` caps level 0, and writes stall when flushing falls behind ([SlateDB settings](https://docs.rs/slatedb/latest/slatedb/config/struct.Settings.html)). Litestream's VFS goes furthest. It never downloads the whole database: it fetches individual pages with S3 range requests, using a page index stored in each file's trailer at about 1% of the file size, plus an LRU cache of hot pages ([Fly.io](https://fly.io/blog/litestream-vfs/)). Arrow files have footers that can serve the same purpose. Fetching per row group with a footer index is the direct analogue for write-time lookups of prior versions.

### Incremental flush needs an explicit policy for full images

The current full rewrite every 131k records is the anti-pattern that LSM layering replaces. Neon flushes WAL as L0 delta layers covering the whole key range, compacts them into L1 layers split by key range, and writes image layers that capture a key range at one LSN ([Neon pageserver doc](https://github.com/neondatabase/neon/blob/main/docs/pageserver-storage.md)). The lesson came later: read amplification depends on how often images are written. **Neon had to create image layers "more eagerly" to bring p99 replay depth down to about 6 deltas per page read** ([Neon](https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage)).

Cloudflare uses a simpler rule that maps directly onto our checkpoint: **upload a new snapshot once the log since the last snapshot exceeds the database's size.** Reconstruction then downloads about 2× the database size, and total storage stays near 2× ([Cloudflare](https://blog.cloudflare.com/sqlite-in-durable-objects/)). That rule also bounds wake time, which matters for scale-to-zero.

XTDB v2 is closest to our Arrow-plus-bitemporal storage. It flushes an in-memory live index to Arrow L0 files at a threshold, reportedly about 100K rows or 4 hours according to a maintainer in a community chat ([Clojurians log](https://clojurians-log.clojureverse.org/xtdb/2025-06-01)). It then compacts into levels split by 2-bit prefixes of the entity-ID hash, with a target file size of about 100 MB. At L1 it **separates current rows from historical ones and partitions history by recency, so queries about "now" never read history** ([XTDB](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)). This confirms the endgame's plan to split files by key prefix and by recency.

### Compaction belongs on fenced, idempotent workers

SlateDB runs compaction outside the writer. A coordinator schedules jobs, stateless workers claim them, results go into the manifest with one CAS, a `compactor_epoch` fences compactors, and GC deletes only below recorded boundaries ([SlateDB distributed compaction](https://ryandielhenn.github.io/blog/distributed-compaction/); [SlateDB RFC 0001](https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md)). Its documented failure mode is instructive: **starting two compaction coordinators fences the writer and halts the database.** Our endgame avoids that failure because workers only propose a new root and the holder accepts it with a log record, so a duplicate proposal becomes a stale proposal rather than a fencing event.

XTDB adds a property worth designing for. Compaction is deterministic, so two nodes compacting the same inputs produce byte-identical outputs. Redundant work is then harmless and needs no coordination ([XTDB](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)). With content-addressed file names, a worker that timed out and was retried costs only compute.

Bufstream's documentation names the condition to monitor: if archiving or compaction falls behind ingest, metadata grows without bound ([Bufstream](https://buf.build/docs/bufstream)). Compaction lag must feed the holder's backpressure.

### Stateless readers can borrow from Aurora, D1 and WarpStream

Aurora DSQL shows that a materialized state can be non-durable and rebuilt when there is an ordered durable log plus snapshots in object storage. Its storage servers do not fsync; a new server restores a key range from S3 and subscribes to the log ([DSQL paper](https://arxiv.org/html/2607.13276)). Aurora replicas apply redo records only to pages already in their cache and discard the rest, which keeps replica lag around 20 ms ([Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases), recalled from the paper). That is a cheap way for stateless readers to keep a cache current from the log tail.

D1 adds a freshness mechanism the endgame lacks. Each write returns a **bookmark that increases per database. A replica serves a session only once it is at least as fresh as the client's bookmark, which gives read-your-writes and sequential consistency without asking the primary** ([Cloudflare D1](https://blog.cloudflare.com/d1-read-replication-beta/)). The endgame takes freshness from a quorum read of the log head. A client-carried (epoch, position) floor would let most reads skip that quorum round trip. D1 also feeds replicas in parallel with the durability followers and keeps entries hidden until the quorum confirms them, so replicas do not wait for an extra hop.

WarpStream's "distributed mmap" addresses the cost of many readers hitting object storage. Files are assigned to nodes on a consistent-hash ring, fetched in aligned 4 MiB chunks, and concurrent requests are deduplicated, so each chunk is downloaded once per AZ ([WarpStream](https://www.warpstream.com/blog/minimizing-s3-api-costs-with-distributed-mmap)).

Neon gives one warning. When pageservers were sharded, every shard had to read the whole WAL and filter it, which Neon calls "computationally expensive" ([Neon sharding](https://neon.com/blog/how-we-scale-an-open-source-multi-tenant-storage-engine-for-postgres-written-rust)). Many stateless readers tailing the same hot stream will multiply load on the keepers unless they read from a cache or the tier can serve filtered reads.

## Routing hints and log leases beat a directory on the hot path

### The rule everyone follows: never read metadata per query

Vitess states the rule outright: the topology service is not used "as part of serving individual queries". It is read at startup and in the background. Live tablet state comes from health streams that the tablets report themselves. **If the global topology service is down, cells keep serving** and only reparents fail ([Vitess](https://vitess.io/docs/22.0/reference/features/topology-service/)). CockroachDB's serverless proxy serves from an in-memory directory fed by Kubernetes watches ([CockroachDB](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/)). Turso's proxy keeps a local SQLite copy of the routing map ([Turso](https://turso.tech/blog/we-rewrote-large-parts-of-our-api-in-go)).

Our endgame design matches this pattern: a managed key-value store, routes cached in gateways, and invalidation on a `Fenced` reply. It mirrors how vtgate corrects its view from what tablets report.

### Stopping on directory loss reproduces CockroachDB's mistake

CockroachDB once kept every node's liveness in one range. **If that range became slow, every centralized lease in the cluster suffered.** The fix was a decentralized "Liveness Fabric" that merged leader and leaseholder roles, cut lease-maintenance CPU by up to 85% and recovers in seconds, with the safety model checked in TLA+ ([CockroachDB](https://cockroachlabs.com/blog/distributed-database-leader-leases)). Our rule that a node stops all databases after about 2 s without the directory has the same structure: one shared dependency whose slowness becomes cell-wide unavailability. Removing that rule should come before any other control-plane work.

CockroachDB's history also warns about the endgame's own choice of failure detection. Expiration-based leases cost a Raft write per range on every renewal, which was too expensive at millions of ranges ([CockroachDB](https://cockroachlabs.com/blog/distributed-database-leader-leases)). A writer lease renewed by its own log append for every awake database has the same scaling shape. That is an inference, not something measured. It can be avoided by treating any data append as a renewal, so only idle-but-awake databases pay for heartbeats, and by parking databases quickly. A further option is to aggregate liveness per holder node the way CockroachDB's store liveness does, while the database epoch remains the only authority.

### Failover should be serialized, damped and proactive

Vitess separates detection from authority. VTOrc instances poll tablets, but before acting each takes a shard lock in the topology service and **re-reads state, because polled data can be stale and could trigger "unnecessary or incorrect recoveries"** ([VTOrc](https://vitess.io/docs/24.0/reference/vtorc/architecture/)). Our prober, which marks slow nodes dead, lacks that step and can amplify gray failures. In the endgame the epoch claim in the log is the lock, and the controller should re-check the lease after claiming.

GitHub's 2018 outage shows the cost of getting this wrong. A **43-second partition led Orchestrator to fail over to a topology the application could not support, causing 24 h 11 min of degraded service** ([GitHub](https://github.blog/2018/10/30/oct21-post-incident-analysis/)). Epoch fencing prevents the split writes GitHub suffered, but the lesson about automation that outruns application assumptions still applies.

Neon's history argues against lazy, human-assisted failover. On 2024-08-14 a pageserver hosting **17,037 projects** hung. Human-driven migration took about 40 minutes and left most projects impaired for 30–60 minutes. Neon responded with a storage controller that runs its own heartbeats and fails over in seconds, by Neon's account ([Neon incident review](https://neon.com/blog/incident-review-pageserver-outage-in-us-east-1)). Vitess buffers primary-bound queries for up to 10–20 s during *planned* failovers only ([Vitess buffering](https://vitess.io/docs/reference/features/vtgate-buffering/)). A gateway-side buffer for planned holder moves, such as drains and rebalancing, is a cheap addition.

### Per-tenant credentials replace the shared secret

CockroachDB Serverless never relies on one secret for all tenants. **Each SQL pod gets a per-tenant TLS certificate at stamping time, over a temporary endpoint that shuts down afterwards, and storage nodes allow each tenant to touch only its own key prefix** ([CockroachDB](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/); [CockroachDB](https://www.cockroachlabs.com/blog/how-we-built-cockroachdb-serverless/)). This is the endgame's plan for per-tenant, per-epoch storage credentials over mTLS. Issuing credentials at epoch claim, the analogue of stamping, also means a stale holder's credentials expire along with its epoch.

For a shared fleet, CockroachDB's admission control is a model for per-tenant limits. It keeps fair queues per tenant on each node and token budgets per store, uses epoch-LIFO in 100 ms epochs under overload, and costs about 1% of CPU ([Vanlightly on CockroachDB](https://jack-vanlightly.com/analyses/2023/11/21/serverless-cockroachdb-asds-chapter-4-part-2)).

## Cold databases trade 100× commit latency for zero fixed cost

### Object-storage logs are viable only for latency-tolerant tenants

The per-database backend choice depends on numbers that vary widely by vendor and are mostly vendor-reported:

| Log backend | Commit latency | Durability | Source |
|---|---|---|---|
| Logkeeper NVMe quorum | 2–4 ms | Across AZs | Our design |
| Turso on S3 Express One Zone, 4 kB | 6.4 avg / 7 p99 ms, plus a 10–100 ms batching window | Single AZ | [Turso](https://turso.tech/blog/turso-cloud-goes-diskless) |
| WarpStream on S3 Express quorum | 105 median / 170 p99 ms (33 / <50 ms with relaxed ordering) | Across AZs via several buckets | [WarpStream](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing) |
| AutoMQ on EBS or NFS WAL | Under 10 ms | Across AZs | [AutoMQ](https://www.automq.com/blog/kip-1150-explained-diskless-topics-kafka-future) |
| S3 Standard (WarpStream, AutoMQ, Bufstream) | ~400–500 ms p99 | Regional | [WarpStream](https://www.warpstream.com/blog/minimizing-s3-api-costs-with-distributed-mmap); [AWS](https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html) |

Turso's figure is fast but single-AZ, and Turso calls a second AZ "one added millisecond" without confirming it ships one. WarpStream's lower figure gives up returned offsets and external consistency ([WarpStream](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing)). **No source in this research measured DynamoDB as a database log**, so that option remains unquantified. The endgame doc already flags this as the main open trade-off.

The fencing protocol for an S3-backed log is settled. SlateDB stores a `writer_epoch` in a manifest updated with CAS. A new writer then **claims the next WAL slot with a create-only write, so a zombie writer that only appends WAL objects is stopped too** ([SlateDB RFC 0001](https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md)). S3 has supported If-None-Match since August 2024 and If-Match since November 2024, at no extra charge ([AWS](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html)). That makes a cold log possible without any external store, at one PUT per commit.

Three operational details matter. Prefixes throttle at about **3,500 PUT/s and return 503 errors while S3 repartitions**, so keys should start with a hash of the database ID ([AWS](https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html)). Appends to S3 Express objects stop at 10,000 parts, so log segments must roll ([AWS](https://docs.aws.amazon.com/AmazonS3/latest/userguide/directory-buckets-objects-append.html)). And PUTs must happen only on writes, with no idle heartbeat PUTs. An S3 Express PUT costs $0.00113 per thousand since April 2025 ([AWS](https://aws.amazon.com/blogs/aws/up-to-85-price-reductions-for-amazon-s3-express-one-zone)), so one writer flushing every 250 ms would spend about $12 a month on PUTs alone. That is fine for an active database and wasteful for an idle one.

Turso and WarpStream both make object-storage logs affordable by **packing commits from many tenants into one object**. Turso put the cost of S3 Express without batching at about $57 per customer per month, falling to about $0.57 per database at 100 active databases per PUT, at the older price ([Turso](https://turso.tech/blog/turso-cloud-goes-diskless)). Cross-tenant batching conflicts with per-database fencing unless a shared sequencer assigns ownership inside each object, as WarpStream's control plane does. Cold databases that write rarely do not need it.

Switching backends at an epoch boundary is proven by Delos. It swapped ZooKeeper for NativeLoglet live, and it switched between converged and disaggregated logs under a load jump, bringing p99 from over 1 s back under 15 ms ([Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)). A cold database that warms up can move from S3 to keepers by claiming a new epoch on the new backend.

### Wake time is dominated by recovery and orchestration, not compute

Every vendor that scales to zero reached sub-second wake by avoiding cold paths rather than speeding them up. **Neon went from 3–6 s cold starts to about 500 ms with pools of pre-started compute.** It doubts 50 ms is achievable, and it moved configuration work off the wake path ([Neon](https://neon.com/blog/cold-starts-just-got-hot)). CockroachDB stamps a pre-warmed, unbound pod with tenant identity in under 1 s, where a cold pod takes 10–60 s, and the proxy triggers the wake rather than the operator's reconcile loop ([CockroachDB](https://www.cockroachlabs.com/blog/crdb-kubernetes-serverless/)). Turso's free tier wakes in up to 500 ms ([Turso](https://docs.turso.tech/features/scale-to-zero)).

Our databases are files and logs, not processes, which is closer to Turso and Cloudflare. Wake cost is therefore reading the root, claiming an epoch and replaying the tail. Two ideas shorten it. Turso's diskless design **serves reads straight from S3 while it warms the cache in the background**, and pre-streams data before planned moves ([Turso](https://turso.tech/blog/turso-cloud-goes-diskless)). Cloudflare's rule of snapshotting when the log exceeds the database size bounds replay. Neither vendor publishes wake-latency percentiles, so "unpark to first commit, with a cold cache" should be our own benchmark.

### Many tenants per cell break the control plane first

Neon's 2025 incidents came from control-plane capacity, not from the storage protocol. Agent-driven database creation grew more than 5× and branch creation more than 50×. **Kubernetes degraded beyond about 10,000 concurrent databases per cluster, IP allocation capped active databases near 12,000, and control-plane queries slowed from hundreds of milliseconds to over a minute.** Neon responded with cells, limits on every workload dimension, branch caps, and a small separate service for start and suspend ([Neon](https://neon.com/blog/an-apology-and-a-recap-on-may-june-stability)).

The lesson for us is to put per-dimension limits on database creation, forks and wakes from day one, and to keep the wake path separate from slow reconcile loops. Cloudflare's per-database ceilings are a useful reference point for what the market accepts: about 10 GB per database and about 1,000 requests per second for a single-threaded writer ([Cloudflare D1](https://developers.cloudflare.com/d1/platform/limits/); [Cloudflare DO](https://developers.cloudflare.com/durable-objects/platform/limits/)).

## One order scales further than DSQL suggests

### Ordering is cheap; execution and fan-out bind first

The literature confirms the endgame's claim that ordering rarely binds. **FoundationDB's single sequencer advances one million versions per second and hands one version to a whole batch, and one single-threaded resolver checks about 280K transactions per second** ([FDB](https://www.foundationdb.org/files/fdb-paper.pdf)). Sequencer-bound CORFU implementations peak at about 530–570K writes per second, as reported by Scalog ([Scalog](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)).

What binds first is the leader's fan-out and per-node I/O. With 9 LogServers, Delos's NativeLoglet sequencer became the bottleneck because it "has to send out each entry 8 times". A **StripedLoglet of about 300 lines, with rotating sequencers over the same servers, scaled linearly to 30 stripes** ([Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)). That is a cheaper intermediate step than full Scalog-style striping. The catch is that a striped loglet must be sealed as a whole.

### Each of our three steps has a working ancestor

For step 1, parallel execution in the holder, the models are Bohm and Aria. **Bohm's concurrency-control layer handled nearly 2 million transactions per second on one machine** by partitioning records among threads, which prepare version placeholders before execution ([Bohm](https://www.vldb.org/pvldb/vol8/p1190-faleiro.pdf)). Aria executes a batch against one snapshot and decides commits deterministically. It reports up to 2× over baselines, but **a single 20 ms straggler in a 1K batch slowed throughput by about 81%** ([Aria](https://www2.cs.arizona.edu/~caolei/papers/Aria.pdf)). Work per transaction inside a batch should therefore be bounded.

For step 2, Fauna fits our model better than Calvin. Calvin needs read and write sets before execution and resorts to reconnaissance queries and deterministic restarts for dependent transactions ([Calvin](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)). **Fauna instead executed at a snapshot, logged the reads and writes, and had every replica re-validate the reads at the log position, so the log append was the only consensus step** ([Fauna](https://fauna.evanweaver.com/consistency-without-clocks-the-fauna-distributed-transaction-protocol/)). Our Bijection batches already arrive with `ASSERT`s, so executors split by key range can reach the same verdict without two-phase commit. Calvin's pattern of passive participants forwarding reads to active ones handles the assertions that span ranges.

Fauna shut down on 30 May 2025. The company cited the capital intensity of a global service and did not blame its architecture ([Fauna](https://fauna.evanweaver.com/the-future-of-fauna/)). That supports keeping each database on a single-region quorum.

For step 3, Scalog's "write first, order by cut" design suits signed history. Each periodic global cut is a small vector that can be signed and chained. In emulation the design reached **52 million writes per second**, against 255K on real hardware ([Scalog](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)). Its authors say it is not suited to low or predictable tail latency and does not address security. I found no published system that pairs deterministic ordering with a signed Merkle history, so that combination appears to be ours alone.

### DSQL shows the price of partitioning the order

Aurora DSQL scales one database's writes the other way. It runs key-sharded adjudicators for conflict checks, horizontally scaled journals, and a crossbar that merge-sorts them by timestamp, relying on EC2 precision clocks ([DSQL paper](https://arxiv.org/html/2607.13276)). The costs are explicit:

- at most **3,000 rows and 10 MiB per transaction, and a 5-minute limit** ([AWS](https://docs.aws.amazon.com/aurora-dsql/latest/userguide/CHAP_quotas.html));
- snapshot isolation only, with write skew possible;
- foreign keys deferred;
- an unresolved hotspot problem for sequences and timestamp-ordered indexes.

DSQL does share one rule with us. Clock error degrades linearizability and liveness but never isolation or durability, which matches our rule that safety never depends on wall clocks.

FoundationDB offers two more constraints worth adopting. **Its 5 s MVCC window bounds resolver and storage memory and transaction length**, and the paper argues that exceeding the window usually exposes an inefficiency in the application ([FDB](https://www.foundationdb.org/files/fdb-paper.pdf)). Its deterministic simulator injects machine, network and disk faults into the real code, and the paper cites **over 0.5 million disk-years in CloudKit without a single data-corruption event** ([FDB](https://www.foundationdb.org/files/fdb-paper.pdf)). DSQL's authors similarly report that most distributed bugs live in error-handling code ([DSQL paper](https://arxiv.org/html/2607.13276)).

Neon's regret about fixing the shard count at creation ([Neon sharding](https://neon.com/blog/how-we-scale-an-open-source-multi-tenant-storage-engine-for-postgres-written-rust)) means key-range ownership for executors and compaction must allow later splits. DSQL's approach of letting storage splits overlap shows this can stay simple.

## Conclusion

The research changes where the risk lies. The parts of the endgame that look ambitious are well-trodden: stateless readers, compaction workers, a log that holds only the tail, routing hints, and scale-to-zero. The parts that look like housekeeping are where precedent is thin or negative. In-epoch ensemble change is the case Delos deliberately avoided and BookKeeper shows can lose acknowledged data when the ack quorum is smaller than the write quorum. Per-database writer leases written to the log could repeat the renewal-cost problem CockroachDB hit with leases per range. Cold-tenant logs have unmeasured latency on DynamoDB and a single-AZ trap on S3 Express. These three deserve TLA+ models and benchmarks before the storage-engine work fixes the interfaces.

The work order is also clearer. Removing the "stop after 2 s without the directory" rule and the prober are low-cost changes with high impact, and they should not wait for the storage engine. The storage engine should adopt three rules before it is built, because they are hard to retrofit:

- Cloudflare's "snapshot when the log exceeds the database size" rule, which bounds replay and wake time.
- A Neon-style policy for creating full images, which bounds read amplification.
- Deterministic, content-addressed compaction outputs as in XTDB, which make duplicate workers harmless.

D1-style client bookmarks are the one feature missing from the endgame that most directly lowers the cost of stateless reads.
