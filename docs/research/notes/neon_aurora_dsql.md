# "Log is the database" disaggregated designs: Neon, Amazon Aurora, Aurora DSQL (inspirations for Logkeeper)

Research date: 2026-12-02. Source provenance:
- **[fetched]**: the page was fetched and read in this session.
- **[paper-recall]**: Aurora facts taken from the SIGMOD 2017 and 2018 papers as I remember them. I did not re-fetch the PDFs in this session. They are well-known published numbers, but check them against the PDFs before quoting them exactly.
- Vendor claims are marked "(vendor claim)". Measured figures are marked "(measured, vendor-reported)" when the vendor publishes them as production telemetry.

Primary sources used:
- Neon "Architecture decisions in Neon": https://neon.com/blog/architecture-decisions-in-neon [fetched]
- Neon "Paxos" blog: https://neon.com/blog/paxos [fetched]
- Neon sharding blog: https://neon.com/blog/how-we-scale-an-open-source-multi-tenant-storage-engine-for-postgres-written-rust [fetched]
- Neon RFC 035, safekeeper dynamic membership: https://github.com/neondatabase/neon/blob/main/docs/rfcs/035-safekeeper-dynamic-membership-change.md [fetched]
- Neon pageserver storage doc: https://github.com/neondatabase/neon/blob/main/docs/pageserver-storage.md [fetched]
- Neon architecture overview: https://neon.com/docs/introduction/architecture-overview [fetched]
- Neon/Lakebase "reads never touch object storage" (Nov 2026): https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage [fetched]
- Neon pageserver incident (2024-08-14): https://neon.com/blog/incident-review-pageserver-outage-in-us-east-1 [fetched]
- Neon May–June 2025 stability recap: https://neon.com/blog/an-apology-and-a-recap-on-may-june-stability [fetched]
- Aurora DSQL paper, arXiv 2607.13276 (Jul 2026): https://arxiv.org/abs/2607.13276 (HTML: https://arxiv.org/html/2607.13276) [fetched]
- Brooker DSQL posts: https://brooker.co.za/blog/2024/12/03/aurora-dsql.html, https://brooker.co.za/blog/2024/12/04/inside-dsql.html, https://brooker.co.za/blog/2024/12/05/inside-dsql-writes.html, https://brooker.co.za/blog/2026/07/19/dsql-paper.html [fetched]
- DSQL quotas: https://docs.aws.amazon.com/aurora-dsql/latest/userguide/CHAP_quotas.html [fetched]
- Aurora SIGMOD 2017: https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases [paper-recall]
- Aurora SIGMOD 2018, "On Avoiding Distributed Consensus for I/Os, Commits, and Membership Changes": https://dl.acm.org/doi/10.1145/3183713.3196937 [paper-recall]

---

## Q1. How do they split ordering, durability and state materialization? Where does the WAL live, and for how long? How are log and storage nodes added, removed and rebalanced?

### Takeaway
All three systems pull the three concerns apart, but they draw the lines differently:
- **Neon:** the single writer (compute) does the ordering. Durability comes from a Paxos-style quorum of safekeepers. Materialization happens in a separate, multi-tenant pageserver that builds an LSM of immutable layer files on S3.
- **Aurora:** the writer does the ordering. Durability and materialization are fused into one storage fleet that keeps 6 copies of each 10 GB segment.
- **DSQL:** ordering and conflict checks go to key-sharded adjudicators. Durability goes to a Journal. Materialization goes to range-sharded storage that is not durable on its own and is rebuilt from S3 snapshots plus the Journal.

Neon matches Logkeeper's shape most closely. Its membership history (static safekeeper sets, then RFC 035 generations with joint consensus run by a storage controller) is close to the path from "fixed, manually enrolled keepers" to a pooled log tier.

### Cited Findings
**Neon**
- Postgres streams WAL to safekeepers over the network. Safekeepers run consensus, which gives durability and ensures only one primary is active. Pageservers store committed WAL and reconstruct any page at any LSN. Separating the services was chosen so that each could use hardware suited to its I/O pattern (safekeepers are append-only; pageservers read, write and update) and so that the consensus code is easier to verify — [Neon architecture decisions](https://neon.com/blog/architecture-decisions-in-neon)
- The pageserver buffers and indexes incoming WAL in memory, then flushes it to new immutable files. Background compaction merges files and GCs page versions no longer needed for PITR (LSM-inspired). Pageservers are multi-tenant and act as a cache over object storage, using local SSDs — [Neon architecture decisions](https://neon.com/blog/architecture-decisions-in-neon)
- Safekeepers are "the primary storage for new data not yet offloaded to S3". A transaction commits when a quorum of safekeepers acknowledges it. Neither Neon page states an exact WAL retention window on safekeepers — [Neon Paxos blog](https://neon.com/blog/paxos); [Neon architecture overview](https://neon.com/docs/introduction/architecture-overview)
- Static membership was the original design. Replacing a permanently lost safekeeper "currently needs a human to confirm the old node is down" — [Neon Paxos blog](https://neon.com/blog/paxos)
- RFC 035 makes the safekeeper set per timeline dynamic:
  - Configurations carry a generation number. A joint configuration requires majorities of both the old and new sets.
  - Configurations are stored in an external CAS store (e.g., Postgres).
  - New members are seeded with `pull_timeline`, and the term is bumped on the new set.
  - The change algorithm is idempotent and restartable, and can be rolled back before the final CAS.
  - The storage controller holds safekeeper registration and scheduling policy (active/paused/decommissioned) and pushes `g#<generation>:`-prefixed safekeeper lists to computes. Per-safekeeper reconcilers retry operations, so a minority of unreachable nodes doesn't block progress.
  - Pain points the RFC names: ad hoc migration scripts, safekeeper selection per tenant instead of per timeline, computes implicitly creating timelines on any safekeeper, and evicted timelines not working with `pull_timeline`.
  
  — [Neon RFC 035](https://github.com/neondatabase/neon/blob/main/docs/rfcs/035-safekeeper-dynamic-membership-change.md)
- With pageserver sharding, every shard subscribes to the safekeepers and filters the WAL down to its own pages. Neon calls this "computationally expensive" and plans shard-aware safekeepers — [Neon sharding blog](https://neon.com/blog/how-we-scale-an-open-source-multi-tenant-storage-engine-for-postgres-written-rust)
- Pageserver rebalancing and failover are handled by the storage controller, a reconciliation-loop service in production since May 2024. It runs its own heartbeats and moves work off failed nodes "in seconds" (vendor claim). Secondary pageserver locations are kept warm — [Neon pageserver incident review](https://neon.com/blog/incident-review-pageserver-outage-in-us-east-1)
- Lakebase (Databricks) runs on the same architecture. The Neon docs say "Lakebase Postgres runs on the same architecture on both Neon and Databricks" — [Neon architecture overview](https://neon.com/docs/introduction/architecture-overview) (search snippet; I found no 2026 changelog describing a safekeeper or pageserver redesign)

**Aurora** [paper-recall]
- "The log is the database": only redo log records cross the network from the writer to storage. Pages are never written by the database tier. Storage nodes materialize pages in the background:
  - Foreground and synchronous: receive the record, queue it, persist it, ACK.
  - Background and asynchronous: sort and group, gossip with peers to fill gaps, coalesce into data pages, back up to S3, GC old versions, scrub CRCs.
  
  — [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)
- The volume is split into 10 GB segments, each replicated 6 ways (2 per AZ across 3 AZs) as a "protection group" (PG). Write quorum is 4/6 and read quorum is 3/6. This tolerates losing an AZ while still writing, and AZ+1 while still reading and repairing. A 10 GB segment repairs in about 10 s on a 10 Gbps link. That keeps the window of a double fault small, and it is why the segment size is 10 GB — [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)
- Heat management and fleet maintenance reuse the same repair path: a segment is marked bad and re-replicated elsewhere. OS patching and software upgrades are done one AZ at a time — [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)
- Membership changes use "membership epochs" with overlapping quorums and no consensus round. Replacing F with G moves the PG to a transitional state that needs "4/6 of ABCDEF AND 4/6 of ABCDEG". The change can be reversed if F comes back — [Aurora SIGMOD 2018](https://dl.acm.org/doi/10.1145/3183713.3196937)
- Mirrored MySQL compared with Aurora on SysBench write-only: 35x more transactions with 7.7x fewer I/Os per transaction (paper figure; vendor-run benchmark) — [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)

**Aurora DSQL**
- Components: query processor (Postgres engine in a Firecracker MicroVM, no durable state), adjudicators (write-write conflict detection, commit timestamps), Journal (durable ordered atomic stream), crossbar, storage, control plane, and a per-database proxy:
  - The crossbar merge-sorts Journal streams into a total order per storage shard.
  - Storage holds logical rows and index entries, not pages, and does not fsync. Its durability comes from the Journal plus S3 snapshots.
  
  — [DSQL paper](https://arxiv.org/html/2607.13276)
- The Journal is chain-replicated within a region and uses a Paxos variant across regions. Each transaction is written atomically to one Journal, and the number of Journals grows with load. A 2-of-3 XOR erasure code across three Journals is used for latency and availability. The paper says the Journal has been used internally for over a decade (S3, DynamoDB, MemoryDB) at "many millions of transactions per second" (vendor claim) — [DSQL paper](https://arxiv.org/html/2607.13276)
- "Once a transaction is written to the Journal, it is committed". Storage replicas consume it without 2PC, Raft or Paxos — [Brooker, DSQL writes](https://brooker.co.za/blog/2024/12/05/inside-dsql-writes.html)
- Elasticity:
  - The control plane tracks heat and size and predicts splits before resources run out.
  - A new storage server restores its range from S3, subscribes to the crossbar, then joins the partition map.
  - Storage splits may overlap, so they need not be atomic.
  - Adjudicator splits are stricter: each key has at most one adjudicator owner.
  - Each new database starts with one adjudicator partition and one storage partition.
  
  — [DSQL paper](https://arxiv.org/html/2607.13276)

### Inferences
- In Neon the log tier (safekeepers) is per timeline and holds only the tail until the pageserver has ingested the WAL and it has reached S3. That is close to Logkeeper's "tail until checkpoint". Neon's path toward a pooled tier went through:
  1. a control-plane-assigned safekeeper set per tenant,
  2. generation-numbered configurations per timeline in an external CAS store, with joint consensus,
  3. a controller with reconcilers.
  
  This is a tested template for replacing "fixed, manually enrolled keepers".
- Aurora's design rests on small repair units (10 GB): fast re-replication makes membership churn cheap, and quorum overlap makes it safe without consensus. The Logkeeper analogue is to make the "tail segment" per DB small and quick to re-replicate, so that keepers can be drained or replaced freely.
- DSQL shows that state materialization (storage) can be non-durable and rebuildable when an ordered durable log plus object-store snapshots exist. That supports "stateless readers reading files + log tail".
- Neon's "every shard reads the whole WAL" cost is a warning for any design where several materializers consume one per-DB log. Either filter or partition at the log tier, or accept read amplification of the log.

### Gaps
- Exact safekeeper WAL retention and offload rules (when WAL is uploaded to S3 by safekeepers; timeline eviction thresholds) were not found in the fetched pages.
- I found no 2025–2026 public statement on whether RFC 035 is fully rolled out across the fleet.
- Aurora's current storage limit (128 TiB) and current repair times are from memory, not fetched.

---

## Q2. How is the single writer fenced, how fast is failover, and what are the known failure modes?

### Takeaway
- **Neon:** fences with Raft-style terms in the safekeepers (a new compute bumps the term and needs a majority vote; WAL from older terms is rejected), plus membership generations.
- **Aurora:** fences with volume epochs that are bumped on writer recovery and stored on storage nodes. It avoids consensus on the I/O path because the writer alone assigns LSNs.
- **DSQL:** sidesteps writer fencing for user data, since there is no single writer. Adjudicator ownership is fenced by leader election over small state, and the paper says little about the mechanism.

Failure modes in practice were mostly about control-plane and orchestration capacity, not the log protocol.

### Cited Findings
- Neon:
  - A new compute asks for the last term, increments it, and sends a Proposal (Phase 1 / RequestVote). Once it has a majority it replicates (AppendEntries).
  - Safekeepers reject WAL from earlier terms.
  - WAL records carry no term because the Postgres WAL format is unchanged. Storing terms separately "would double fsync() calls", so a term-history approach was evaluated instead.
  - The design is checked in TLA+.
  - Duelling computes can stall each other: safety holds, but liveness relies on the control plane (Kubernetes) keeping only one compute. Durability must not depend on the control plane, which could "spawn hundreds of compute nodes".
  
  — [Neon Paxos blog](https://neon.com/blog/paxos)
- Neon RFC 035: safekeepers reject messages from lower generations. The walproposer restarts if it sees a higher generation. The term is bumped on the new majority so that two computes never share a term — [Neon RFC 035](https://github.com/neondatabase/neon/blob/main/docs/rfcs/035-safekeeper-dynamic-membership-change.md)
- Neon pageserver outage, 2024-08-14:
  - An EC2 pageserver became unresponsive without warning. 17,037 projects were assigned to it, about 0.4% of us-east-1 projects.
  - Computes stalled whenever they needed a page not already in their buffer cache.
  - Failover was human-in-the-loop: alert at 17:38, migration started at 17:58, the semi-manual script took about 40 min, and about 20 projects with in-flight operations needed manual repair. Impact lasted 30–60 min for most and up to about 2 h for some.
  - No data loss and no split-brain. Secondary locations gave warm caches after the move.
  - Fix: storage controller with independent heartbeats and autonomous failover "in seconds" (vendor claim).
  
  — [Neon incident review](https://neon.com/blog/incident-review-pageserver-outage-in-us-east-1)
- Neon May–June 2025 (control plane, not the storage protocol):
  - Agent-driven database creation rose more than 5x and branch creation more than 50x. Users and platforms create more than 40,000 projects per day.
  - Kubernetes degraded beyond about 10,000 concurrent databases per cluster and the EKS etcd memory limit was approached. us-east-1 IP allocation capped concurrently active databases at about 12,000.
  - Control-plane Postgres queries went from hundreds of ms to over 1 min.
  - May outages totalled about 5.5 h. Inactive databases couldn't start, while active ones were unaffected. About 3.5% of monthly active databases fell below 99.95% uptime in May.
  - Remediations: "Cells" (multiple Neon deployments per region), limits on every workload dimension, and moving start/suspend into a small separate hot-path service.
  
  — [Neon May–June recap](https://neon.com/blog/an-apology-and-a-recap-on-may-june-stability)
- Aurora [paper-recall]:
  - The writer allocates LSNs and tracks durability points:
    - VCL (volume complete LSN)
    - VDL (volume durable LSN, the highest consistency-point LSN ≤ VCL)
    - SCL (per-segment complete LSN)
    - PGCL (per-protection-group complete LSN)
  - LSN allocation is bounded by LAL = VDL + 10 million, so the writer cannot outrun storage.
  - Commits are acknowledged asynchronously once VDL ≥ the commit LSN, with no 2PC.
  - Crash recovery: the new writer reads a quorum from each PG to rebuild VDL, truncates records above it, and increments the **volume epoch**, which is written to storage nodes. Requests carrying an older epoch are rejected, which fences the old writer.
  - Redo replay happens in storage in parallel and on demand, so the database opens quickly (the 2017 paper cites recovery under 10 s even after heavy write load).
  - Normal reads go to a single up-to-date segment chosen from the writer's bookkeeping, not a quorum. Quorum reads happen only at recovery.
  
  — [Aurora SIGMOD 2018](https://dl.acm.org/doi/10.1145/3183713.3196937); [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)
- DSQL:
  - Failed adjudicators are replaced by standbys through leader election, which is "quick because the critical state is small".
  - An adjudicator "knows for sure" whether it leads a partition at a given τ_commit, and misdirected requests are rejected. The paper does not describe epochs or leases.
  - A QP failure aborts only the in-flight transaction.
  - In a cross-adjudicator commit, if the leader fails before its Journal write the transaction is abandoned. Promises expire at τ_max, so no fault-tolerant coordinator is needed.
  
  — [DSQL paper](https://arxiv.org/html/2607.13276)

### Inferences
- Logkeeper's "epoch sealed in the quorum log" matches Neon terms and Aurora volume epochs. Neon's lesson is to keep term or epoch checks in the log tier so that safety never depends on the control plane or directory. Only liveness should depend on them (duelling holders).
- Aurora's LAL (bounded in-flight log) is a useful idea for a bounded-memory holder: a hard cap on unflushed log forces backpressure.
- Neon's worst incidents came from orchestration capacity limits (pods, IPs, the metadata database) and manual failover, not from the consensus protocol. For Logkeeper, "failure detection via the log lease" plus automatic reassignment addresses the 2024 failure mode directly. The 2025 failures argue for per-dimension limits and a small dedicated wake-up service.
- I found no published Neon compute failover time. Because compute is stateless, failover is a compute start (hundreds of ms) plus a cold cache.

### Gaps
- No primary-source figure for Neon compute failover time or Aurora DSQL adjudicator failover time.
- Current AWS-documented Aurora failover times (often quoted as "typically under 30 s"; faster with RDS Proxy or the AWS JDBC driver) were not fetched in this session.

---

## Q3. How does compute stay memory-bounded, and what are the read-amplification and cold-cache costs?

### Takeaway
Neon and Aurora bound compute memory by treating it as a cache over page storage that can serve any page version:
- **Neon:** shared buffers, then a Local File Cache about the size of RAM, then the pageserver via GetPage@LSN, which serves from local NVMe or fetches layers from S3.
- **Aurora:** buffer cache backed by a quorum storage read.
- **DSQL:** avoids large caches entirely. It pushes filters and projections to row-based storage and keeps only metadata cached.

Neon's sampled fleet telemetry shows 99.46% of page accesses served by the compute cache, and object storage is touched about once per 28 million accesses. Cold restarts still lose the cache.

### Cited Findings
- Neon read tiers: compute local cache, then pageserver NVMe via `GetPage@LSN`, then object storage only when layers are missing locally. Sampled production fleet (measured, vendor-reported):
  - about 1.1 billion page accesses/s served by the compute cache (~99.46%)
  - about 6 million/s by pageserver NVMe (~0.54%)
  - about 39 requests/s to object storage (≈1 in 28M)
  
  — [Neon reads-never-touch-object-storage, Nov 2026](https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage)
- Read amplification, measured as deltas applied per GetPage: p90 under 1 and p99 about 6, after a rollout that creates image layers "more eagerly" to shorten WAL replay chains — [Neon reads blog](https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage)
- Object-storage reads can take "hundreds of milliseconds", but compute never reads object storage directly — [Neon architecture overview](https://neon.com/docs/introduction/architecture-overview)
- The LFC sits between shared buffers and pageserver storage and is sized by default to about the compute's RAM. Neon claims that with an LFC matching the working set, performance equals over-provisioned Postgres on local NVMe (vendor claim). Buffer cache and LFC are lost on restart, which motivated a "prewarming" feature — [Neon LFC search results: neon extension docs](https://neon.tech/docs/extensions/neon), [separation of storage and compute perf](https://neon.com/blog/separation-of-storage-and-compute-perf), [prewarming](https://neon.com/blog/prewarming) (search snippets; not fully fetched)
- Pageserver sharding:
  - Stripes are 256 MiB by default (32k × 8 KiB pages). The block number divided by the stripe size is hashed to pick a shard, and compute routes reads to shards itself, with no proxy.
  - Shard count is fixed at tenant creation; splitting was future work at the time of writing. Small projects stay single-shard until they pass a threshold.
  - Neon claims databases can be 10x larger than before, and "tens of TB" (vendor claim).
  
  — [Neon sharding blog](https://neon.com/blog/how-we-scale-an-open-source-multi-tenant-storage-engine-for-postgres-written-rust)
- DSQL:
  - Avoids "a large coherent cache next to the SQL engine" and caches only low-write-rate metadata. QPs request rows, not pages, and push down filtering, aggregation and projection.
  - Reads go to the nearest replica, usually in-AZ, without a leader or lock state.
  
  — [Brooker, DSQL reads](https://brooker.co.za/blog/2024/12/04/inside-dsql.html)
- Further DSQL points:
  - Large caches were avoided because they complicate failover and read scaling. Packing many workloads per machine reduces peak-to-average load (roughly √loads).
  - Each query is limited to 128 MiB of base memory per transaction.
  
  — [Brooker, DSQL paper post](https://brooker.co.za/blog/2026/07/19/dsql-paper.html); [DSQL quotas](https://docs.aws.amazon.com/aurora-dsql/latest/userguide/CHAP_quotas.html)
- Aurora read replicas [paper-recall]:
  - Up to 15 replicas share the same storage volume and add no storage cost or write I/O.
  - The writer streams redo to replicas. A replica applies records only to pages already in its buffer cache and discards the rest.
  - Replica lag is typically in the tens of ms (the 2017 paper cites about 20 ms).
  
  — [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)

### Inferences
- For Logkeeper's bounded-memory holder, Neon's numbers suggest that a RAM-plus-NVMe cache sized to the working set, over a page or file service that can answer "state at log position X", absorbs over 99% of reads. Object storage only needs to be fast enough for rare misses if a materializer tier keeps hot files on local disk.
- The amount of read amplification is set by image-layer frequency. Neon had to create images more eagerly to cap p99 replay depth at about 6. Logkeeper's incremental-flush and compaction workers need a similar policy: periodic full images per key range, plus delta files.
- DSQL's alternative is to push predicates down to storage and keep no big cache at compute. That makes stateless readers simple, but it requires the storage tier to execute queries. With Arrow files, readers could scan files plus the log tail directly.
- Aurora's "apply redo only to cached pages" is a cheap way to keep reader caches fresh from the log tail. It maps to stateless readers tailing Logkeeper.

### Gaps
- No published Neon latency numbers per tier (e.g., GetPage p50/p99 from pageserver NVMe), and no published cold-cache penalty in absolute terms.
- Aurora buffer cache sizing and miss latency figures were not fetched.

---

## Q4. Scale-to-zero and cold-start figures for Neon; cost floor of the safekeeper and pageserver fleets; multi-tenancy density

### Takeaway
Neon scales compute to zero after inactivity (5 min on the free plan) and restarts in "a few hundred milliseconds" (vendor claim). Historical vendor p50 figures are about 500 ms, achieved with pools of pre-started computes. Storage fleets stay on and are shared across many tenants: one pageserver held 17,037 projects in 2024. Neon has not published the dollar floor of its safekeeper or pageserver fleets.

### Cited Findings
- Compute activation from idle "generally takes a few hundred milliseconds". Projects idle for more than 7 days may see longer activation — [Neon compute lifecycle docs](https://neon.com/docs/introduction/compute-lifecycle) (search snippet)
- About 500 ms startup in many cases, achieved with pre-started compute pools. Neon doubted it could reach 50 ms. In 2023, cold starts were fastest in US East (Ohio) at about 500 ms (vendor claims) — [Neon "cold starts just got hot"](https://neon.com/blog/cold-starts-just-got-hot); [Neon changelog 2023-07-25](https://neon.com/docs/changelog/2023-07-25) (search snippets)
- The free plan scales to zero after 5 min and this cannot be disabled. Paid plans can configure or disable it — [Neon FAQ](https://neon.com/faqs/cloud-postgres-services-scale-zero-data) (search snippet)
- A single pageserver (pageserver-7, us-east-1) had 17,037 projects assigned at the time of the 2024 incident — [Neon incident review](https://neon.com/blog/incident-review-pageserver-outage-in-us-east-1)
- Orchestration density limits: about 10,000 concurrent databases per Kubernetes cluster, and about 12,000 concurrently active databases per us-east-1 network configuration. These led to "Cells" — [Neon May–June recap](https://neon.com/blog/an-apology-and-a-recap-on-may-june-stability)
- DSQL: storage up to 10 TiB by default (256 TiB with an increase). Connections are capped at 10,000 per cluster and 100 new connections/s. Connection lifetime is at most 60 min — [DSQL quotas](https://docs.aws.amazon.com/aurora-dsql/latest/userguide/CHAP_quotas.html)

### Inferences
- In Neon, scale-to-zero applies only to compute. The log and page tiers are always-on, multi-tenant fleets. Logkeeper's "parking" plus a shared keeper fleet has the same structure, and the cost floor is set by the pooled log tier plus object storage, not per-DB.
- Cold start, as distinct from first-query latency after a cold start, is dominated by orchestration (pods, IPs, VM boot), hence Neon's pre-warmed pools. Logkeeper should benchmark "unpark to first commit" including the cold cache.
- Neon's density problems were in the control plane and orchestrator (Kubernetes, IPs, metadata database), not the storage fleet. That supports keeping Logkeeper's directory off the hot path.

### Gaps
- No public dollar or hardware cost floor for Neon safekeeper or pageserver fleets, and no current numbers on tenants per safekeeper.
- No 2025–2026 Neon or Lakebase cold-start p50/p99 published in primary docs.

---

## Q5. Branching via copy-on-write timelines; GC and retention (PITR); layer compaction (image vs delta)

### Takeaway
Neon's pageserver stores per-timeline LSMs of immutable layer files:
- Delta layers hold WAL or page images over a key range × LSN range.
- Image layers hold a snapshot of a key range at one LSN.
- L0 layers cover the whole key range and are compacted into key-partitioned L1 layers.

A branch is a new timeline that points at its parent and an LSN, and reads recurse into the parent. GC deletes layers older than the retention horizon unless they are the newest version or still needed by a child branch.

### Cited Findings
- Image layer: all keys in a key range at one LSN, and absent keys are known not to exist. Delta layer: records over [start LSN, end LSN) for a key range. Files are immutable.
- Flushed layers start as L0, covering the whole key range. Enough L0s are merged and re-partitioned into L1s by key range. The read path treats L0 and L1 alike.
- Default `DEFAULT_GC_HORIZON` is 64 MB of LSN. PITR and branching are possible at any LSN within the horizon.
- A child branch records its creation LSN, and reads of unmodified relations recurse to the parent. Parent files needed by a child are kept even beyond the horizon. Pruning parent files already superseded in the child was unimplemented when the doc was written.
- Layers are uploaded to cloud storage and fetched back to local disk on demand.

— [Neon pageserver-storage doc](https://github.com/neondatabase/neon/blob/main/docs/pageserver-storage.md) (note: this doc is old, and several parameters are marked TODO)

- Immutable files made branching "straightforward". PITR replaces backups and WAL archives because storage keeps history — [Neon architecture decisions](https://neon.com/blog/architecture-decisions-in-neon)
- Branches are copy-on-write pointers into history. A restore reattaches compute to a past point instead of copying data ("fast even for multi-terabyte databases"; vendor claim, no timings) — [Neon architecture overview](https://neon.com/docs/introduction/architecture-overview)
- Image layers are now created more eagerly to cap replay depth (p99 about 6 deltas) — [Neon reads blog](https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage)
- Branch creation can overload a system: a 50x increase in branches overloaded Neon's control-plane metadata database in June 2025. Neon then capped branches per project and per customer — [Neon May–June recap](https://neon.com/blog/an-apology-and-a-recap-on-may-june-stability)
- Aurora [paper-recall]: storage nodes continuously back up segments and log to S3, which enables PITR. GC of old page versions happens on storage nodes below the protection group's minimum read point — [Aurora SIGMOD 2017](https://www.amazon.science/publications/amazon-aurora-design-considerations-for-high-throughput-cloud-native-relational-databases)
- DSQL: storage GCs versions older than τ_expiry, currently 5 minutes before wall-clock time. Older reads are rejected, which gives the 5-minute transaction limit and avoids tracking active transactions — [DSQL paper](https://arxiv.org/html/2607.13276)

### Inferences
- Logkeeper's "rewrite the whole DB at every checkpoint" is the anti-pattern that Neon's L0/L1 plus image/delta scheme replaces:
  - Flush only the deltas since the last checkpoint (L0 Arrow files).
  - Have compaction workers merge them into key-partitioned files and periodically emit images.
  - Readers resolve "files ≤ position + log tail".
- Copy-on-write branching falls out of immutable files plus a (parent, position) pointer. It still needs GC accounting for "held by a child".
- DSQL ties its version retention horizon to wall-clock time (5 min). This bounds both the reader snapshot age and the storage MVCC cost, a simple policy if Logkeeper readers serve snapshots.

### Gaps
- Current Neon defaults for history retention (PITR window per plan), L0 compaction thresholds and layer target sizes were not obtained from primary sources in this session.

---

## Q6. Aurora DSQL: how does it scale writes for one database, what clock assumptions does it make, and what transaction limits exist? Lessons for scaling one DB without partitioned ordering

### Takeaway
DSQL scales writes for a single database by:
- deferring all coordination to COMMIT (OCC, with writes buffered in the QP),
- sharding conflict detection by key across adjudicators,
- using a 2PC-like "candidacy vote" only for transactions that touch several adjudicators, with atomicity from a single write to the leader's Journal,
- scaling the Journal horizontally and re-merging streams per storage shard through the crossbar.

Ordering is global by timestamp, using EC2 precision clocks. Clock errors beyond bounds degrade linearizability, not isolation. The hard limits (3,000 rows, 10 MiB, 5 min) exist to bound tail latency and MVCC retention.

### Cited Findings
- Before COMMIT, an UPDATE only records the change in the QP. At COMMIT the steps are: (1) conflict check by the adjudicator, (2) durable and atomic write to the Journal, (3) replication to every AZ and region. At snapshot isolation, aborts happen only on write-write conflicts or `SELECT … FOR UPDATE`. Brooker's advice is to avoid write hot spots — [Brooker, DSQL writes](https://brooker.co.za/blog/2024/12/05/inside-dsql-writes.html)
- Adjudicators promise never to commit a later transaction at an earlier timestamp. They advance commit points in lockstep with physical time via heartbeats. Storage serves a read at τ_start once it has seen a timestamp greater than τ_start from every adjudicator — [Brooker, DSQL writes](https://brooker.co.za/blog/2024/12/05/inside-dsql-writes.html)
- Cross-adjudicator commit, in the paper's words "an atomic vote on commit candidacy", inspired by Warp:
  1. A leader adjudicator is chosen.
  2. The QP sends prepare. Each adjudicator returns its time and promises no conflicting commit until τ_max = time + timeout.
  3. τ_commit = max(times). The transaction is abandoned if τ_commit > min(τ_max).
  4. The leader writes to its own Journal, then broadcasts "go ahead".
  
  Deadlocks are resolved by aborting the later transaction. Commit latency grows with the number of adjudicators involved — [DSQL paper](https://arxiv.org/html/2607.13276)
- Non-unique secondary index writes skip conflict checks (a blind-write optimization). Foreign keys are not enforced in the first release because they would need read-write conflict checks and more multi-adjudicator commits. READ COMMITTED is not supported, and write skew is possible under snapshot isolation — [DSQL paper](https://arxiv.org/html/2607.13276)
- Clocks:
  - τ_start comes from the QP's local clock, backed by EC2 precision time with microsecond accuracy and error bounds. τ_commit combines adjudicator clocks and the highest observed sequence numbers.
  - Typical skew is "well below one network RTT".
  - If clock error exceeds bounds:
    - too-high τ_start: reads are delayed
    - too-low τ_start: linearizability may break, but not isolation
    - too-high τ_commit: later transactions block until time catches up
    - too-low τ_commit: liveness suffers
  - In each case the system degrades from strong snapshot isolation to snapshot isolation. Excess skew is monitored and treated as a failure.
  
  — [DSQL paper](https://arxiv.org/html/2607.13276)
- Multi-region:
  - Commit needs one cross-region round to reach 2 of 3 regions, with a witness region. The system chooses consistency over availability (PC/EC).
  - Measured p99 (paper, vendor-run), us-east-1 and us-east-2 with a us-west-2 witness:
    - PK SELECT about 2 ms and UPDATE about 3 ms (in-AZ)
    - read-write COMMIT about 30 ms multi-region versus 7.4 ms single-region
    - read-only COMMIT under 1.5 ms
  - The paper gives no absolute DSQL throughput figure.
  
  — [DSQL paper](https://arxiv.org/html/2607.13276)
- Limits (AWS docs):
  - 10 MiB of modified data per write transaction
  - 3,000 mutated rows per transaction
  - 5 min maximum transaction time
  - 60 min maximum connection duration
  - 128 MiB query memory per transaction
  - 1 database per cluster, 1,000 tables, 24 indexes per table
  - 1 KiB key size, 2 MiB row size
  
  — [DSQL quotas](https://docs.aws.amazon.com/aurora-dsql/latest/userguide/CHAP_quotas.html)
- Reasons for the limits: size limits bound tail latency (Little's Law; large writes block others). The runtime limit comes from τ_expiry GC. The paper notes customer pushback from bulk loaders and says a change is planned — [DSQL paper](https://arxiv.org/html/2607.13276)
- Known open problem: sequences, low-cardinality indexes and timestamp-ordered indexes create hot spots under range partitioning. The planned fix is hash-distributing sub-ranges — [DSQL paper](https://arxiv.org/html/2607.13276)
- Verification: TLA+ and P models, and deterministic simulation with Rust "turmoil". The paper says most distributed-system bugs are in error-handling code — [DSQL paper](https://arxiv.org/html/2607.13276)

### Inferences
- DSQL's recipe for scaling one database:
  - execution: many stateless QPs
  - ordering: timestamps from good clocks, with conflict detection sharded by key
  - durability: many Journals, each transaction atomic in one
  - materialization: storage shards fed by a merge (crossbar)
  
  This is exactly "separate ordering, durability and execution". The total order is not one log: it is reconstructed per consumer by merge-sorting timestamped Journals, and safe-to-read watermarks come from adjudicator heartbeats.
- For Logkeeper, the minimal step toward this is: keep one holder for ordering, and scale execution with stateless readers plus durability with a pooled log. Going further (multi-writer) requires something like OCC with key-sharded validation and a timestamp or watermark scheme. DSQL also shows the costs: hard per-transaction size and duration limits, no read-write conflict checks (snapshot isolation only, foreign keys deferred), and hotspot problems for monotonic keys.
- DSQL's clock dependency affects only linearizability and liveness, not isolation or durability. That separation is a good design rule if Logkeeper ever uses time-based snapshots.

### Gaps
- The paper doesn't give DSQL write throughput per database or adjudicator counts at scale. Journal-count scaling limits are not quantified.
- The crossbar's internal design and the apparent tension between "erasure-coded Journals" and "storage needs all Journals readable" are not resolved in the paper (noted by the fetch summary).

---

## Q7. Published incidents and design reversals

### Takeaway
Neon's public record shows reversals in four places:
1. **Pageserver placement and failover:** from a manually placed, single pageserver per tenant with human failover to a reconciling storage controller with secondaries and heartbeats (2024).
2. **Pageserver sharding:** from unsharded to sharding with 256 MiB stripes and a fixed shard count, later evolving.
3. **Safekeeper membership:** from static sets to RFC 035 generations with joint consensus.
4. **Control plane:** from one deployment per region to Cells (2025) after agent-driven growth.

DSQL's paper admits limits it plans to relax: transaction size and hotspots under range partitioning.

### Cited Findings
- 2024-08-14 pageserver outage: human failover took 30 min to 2 h. This led to the storage controller with autonomous failover, in production since May 2024. At the time, all projects over 64 GiB were already on it, and the rest were being migrated — [Neon incident review](https://neon.com/blog/incident-review-pageserver-outage-in-us-east-1)
- Sharding: the shard count is fixed at creation, called "excessive" for small tenants and an upper bound for large ones. Shard splitting was planned. The stripe size might be lowered. Safekeepers were to become shard-aware to avoid the expensive fan-out — [Neon sharding blog](https://neon.com/blog/how-we-scale-an-open-source-multi-tenant-storage-engine-for-postgres-written-rust)
- Safekeeper membership: manual replacement of lost safekeepers is replaced by RFC 035's automated, generation-based changes run by the storage controller — [Neon Paxos blog](https://neon.com/blog/paxos); [Neon RFC 035](https://github.com/neondatabase/neon/blob/main/docs/rfcs/035-safekeeper-dynamic-membership-change.md)
- 2025 control-plane capacity outages led to Cells, limits on every dimension, and a separate start/suspend service. Neon had forecast these limits in January 2025, but the load arrived before Cells were ready — [Neon May–June recap](https://neon.com/blog/an-apology-and-a-recap-on-may-june-stability)
- An October 14, 2025 us-east-1 degradation of database operations lasted about 2 h. I found no postmortem — [isdown summary](https://isdown.app/status/neon/incidents/458612-degradation-of-database-operations-for-projects-in-aws-us-east-1) (third-party aggregator)
- After the Databricks acquisition, Neon's architecture is the basis of Databricks Lakebase. Databricks claims the SafeKeeper and PageServer combination delivers "up to 5X higher write throughput and 2X lower read latency" (marketing claim; baseline unclear) — [Databricks Lakebase LTAP blog](https://www.databricks.com/blog/lakebase-ltap-rethinking-database-storage) (search snippet)
- The Nov 2026 Neon blog describes a read-path change: more eager image-layer creation that reduced p99 replay depth — [Neon reads blog](https://neon.com/blog/lakebase-postgres-reads-never-touch-object-storage)
- DSQL: transaction size limits frustrate bulk loaders, and a change is planned. Monotonic-key hotspots remain open, with hybrid hash sub-ranges planned. Foreign keys were deferred for time to market — [DSQL paper](https://arxiv.org/html/2607.13276)

### Inferences
- Neon's reversals map to Logkeeper's known weaknesses:
  - manual keeper enrollment corresponds to Neon's static safekeeper sets, fixed by RFC 035 plus a controller
  - a holder that keeps the whole DB in RAM corresponds to the case for a pageserver LSM with image and delta layers plus a local cache
  - a directory on the hot path corresponds to Neon's control-plane overload and its separate hot-path start/suspend service
- Neon's fixed shard count at creation was a regret. Any Logkeeper key-range split for compaction or readers should support splitting later, like DSQL's control-plane-predicted splits with overlap allowed for storage.

### Gaps
- I found no public postmortem specifically about safekeeper scaling or safekeeper data loss.
- I found no primary source describing architecture changes to the safekeeper or pageserver protocol made by Databricks after the acquisition (2025–2026). Only "same architecture" statements and marketing performance claims.
- Aurora incident or design-reversal history (e.g., the I/O-Optimized pricing model, Aurora Limitless sharding) was not researched in this session.
