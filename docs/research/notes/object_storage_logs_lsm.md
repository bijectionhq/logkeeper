# Object-storage-native logs and LSM storage engines (SlateDB, WarpStream, AutoMQ, Kafka diskless, Bufstream, S3 primitives, Delta/Iceberg, XTDB v2)

Scope note: research done 2026-12-02 with a limited tool budget (~20 calls). Vendor numbers are labelled "vendor claim". The only third-party verification found is Jepsen's Bufstream analysis. Several primary pages (SlateDB config defaults, XTDB v2 storage docs, Delta PROTOCOL.md) returned 404s or did not contain the numbers. Those items are listed under Gaps rather than filled in from memory.

## Q1. Commit latency on S3 Standard vs S3 Express One Zone vs DynamoDB-based logs; batching; cost per write; rate limits and key layout

### Takeaway
On S3 Standard, a log write costs about 100–200 ms per request. Systems that put the log on Standard accept about 400–500 ms p99 produce latency and batch about every 250 ms. On S3 Express One Zone (single-AZ), WarpStream's own numbers are about 105 ms median and 170 ms p99, or about 33/50 ms if the metadata commit is taken off the ack path. None of these comes close to a 2–4 ms NVMe quorum, so an object-storage log fits cold or latency-tolerant databases only. With batching, PUT cost scales with time and throughput, not with key or partition count.

### Cited Findings
- AWS guidance: small-object latency (and first-byte latency for larger objects) on S3 is "roughly 100–200 milliseconds". AWS points to CloudFront or ElastiCache for single-digit ms. — [AWS S3 performance best practices](https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html)
- S3 request rates: "at least 3,500 PUT/COPY/POST/DELETE or 11,000 GET/HEAD requests per second per partitioned prefix". Scaling is gradual, and 503 Slow Down errors appear while it happens. A new hot prefix with no prior traffic will throttle at first. "/" has no special meaning. AWS recommends spreading keys over a stable set of prefixes, for example a leading hash character. (Note: the current page says 11,000 GET/s. Older AWS guidance said 5,500.) — [AWS S3 performance best practices](https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html)
- WarpStream, classic write path on S3 Standard: each agent writes one file "every 250ms, or once it has accumulated 4MiB of writes, whichever comes first". One file holds many topic-partitions, sorted by topic then partition. Stated P99 write latency is about 400 ms, against a design target of under 1 s end-to-end P99. (vendor claim) — [WarpStream: distributed mmap](https://www.warpstream.com/blog/minimizing-s3-api-costs-with-distributed-mmap)
- WarpStream cost reasoning: writing one file per partition every 250 ms would cost about $50/month in PUTs per partition. With shared files, PUT volume follows throughput, not partition count; adding 1024 partitions caused no visible change in request volume. In their example workload (~140 MiB/s in, 560 MiB/s total), inter-AZ networking would have cost ~$641/day against under $40/day in object-storage API costs. (vendor claim) — [WarpStream: distributed mmap](https://www.warpstream.com/blog/minimizing-s3-api-costs-with-distributed-mmap)
- WarpStream on S3 Express One Zone, classic topics: 105 ms median and 170 ms p99 produce latency. A typical low-latency config (50 ms batch) breaks down as ~30 ms buffering, ~20 ms writing to an S3EOZ quorum, and ~50 ms for the control-plane commit. With Lightning Topics, a 25 ms batch timeout, and S3EOZ: 33 ms median and under 50 ms p99. (vendor claim) — [WarpStream: The Art of Being Lazy(log)](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing); docs say under 150 ms p99 for S3EOZ with a reduced batch timeout — [WarpStream docs: S3 Express](https://docs.warpstream.com/warpstream/kafka/advanced-agent-deployment-options/low-latency-clusters/s3-express); 169 ms p99 in the earlier benchmark — [WarpStream S3EOZ benchmark](https://www.warpstream.com/blog/warpstream-s3-express-one-zone-benchmark-and-total-cost-of-ownership); ~500 ms p99 for the default tier — [WarpStream Diskless Kafka guide](https://www.warpstream.com/diskless-kafka)
- WarpStream writes to an S3EOZ "quorum" (multiple single-AZ buckets) to get durability across AZs, because one S3EOZ bucket is single-AZ. An AutoMQ write-up flags the single-AZ durability trade-off and the relaxed consistency of Lightning Topics. — [WarpStream Lazy(log)](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing); [AutoMQ on WarpStream latency](https://www.automq.com/blog/warpstream-latency-and-performance-production-test)
- AutoMQ, which has a pluggable WAL: the default S3 WAL gives "~500 ms end-to-end latency" at the lowest cost. A regional EBS or NFS WAL gives "sub-10 ms" with multi-AZ durability. AutoMQ claims ~$21.8k/month versus ~$103k/month for self-managed Kafka (300 MiB/s, 2× fanout, 72 h retention), a 79% reduction. (vendor claims, from AutoMQ's calculator) — [AutoMQ: KIP-1150 explained](https://www.automq.com/blog/kip-1150-explained-diskless-topics-kafka-future)
- Bufstream: with default settings and etcd as the metadata store (OpenMessaging Benchmark), 260 ms median and 500 ms p99 end-to-end. Lowering the flush interval cuts latency at the cost of more object-storage writes. Buf claims it is 10x cheaper than Kafka. (vendor claim) — [Bufstream cost docs](https://buf.build/docs/bufstream/cost) (via search summary)
- S3 Express One Zone pricing: on 2025-04-10 PUT prices fell 55%. In us-east-1, PUT went from $0.0025 to $0.00113 per 1,000 requests (up to 512 KB). Upload and retrieval per-GB charges fell 60% and now apply to all bytes. — [AWS News Blog: up to 85% price reductions for S3 Express One Zone](https://aws.amazon.com/blogs/aws/up-to-85-price-reductions-for-amazon-s3-express-one-zone); [AWS What's New 2025-04](https://aws.amazon.com/about-aws/whats-new/2025/04/amazon-s3-express-one-zone-reduces-storage-request-prices)
- S3 Express append: `PutObject` with `x-amz-write-offset-bytes` set to the current object size. Directory buckets in S3 Express One Zone only. Each append creates a part, with a maximum of 10,000 parts per object (`TooManyParts` error; `CopyObject` resets the count). Each append is up to 5 GB, has no minimum size, and "is billed as a PutObject request". Readers can read the object while it is being appended. — [AWS docs: appending data to objects in directory buckets](https://docs.aws.amazon.com/AmazonS3/latest/userguide/directory-buckets-objects-append.html)

### Inferences
- Cost per write: about $0.005/1k PUT on S3 Standard (the commonly cited us-east-1 price; not re-verified here, see Gaps) versus $0.00113/1k on S3EOZ. A writer that flushes every 250 ms makes ~10.4M PUTs/month, about $52/month on Standard (matching WarpStream's "$50/month per partition") or ~$12/month on S3EOZ. At 100 ms flush it is ~26M PUTs/month, about $130 on Standard. For "cold DBs with no fixed cost", PUTs must happen only when there are writes (no idle heartbeat PUTs), and batching windows should be adaptive.
- The S3EOZ append limit of 10,000 parts means an append-based log segment must roll at least every 10k appends. At one append every 10 ms, that is about every 100 s. S3EOZ is single-AZ, so a durable log needs a quorum of S3EOZ buckets in different AZs (WarpStream's approach) or acceptance of AZ-loss risk.
- Key layout: put the DB id, or a hash of it, at the front of keys so that many cold DBs spread across S3 partitions. Do not use a shared time-ordered prefix, which would hotspot a single partition at ~3,500 PUT/s.

### Gaps
- I did not find published DynamoDB-based commit latency for an object-store log (for example, the Delta S3DynamoDBLogStore, or SlateDB's original two-phase CAS that used DynamoDB). DynamoDB's single-digit-ms claim was not re-verified in this session.
- No independent (non-vendor) benchmark of S3 Standard versus S3EOZ conditional-PUT latency was found. Lightning Topics p99 has no independent confirmation.
- The S3 Standard PUT price ($0.005/1k) was not re-fetched from the AWS pricing page in this session.
- Latency of S3 Express append and of conditional writes on directory buckets was not found in primary sources.

## Q2. Fencing and ownership when the storage is S3

### Takeaway
Two patterns dominate. (a) CAS on a monotonically numbered manifest object, now native via S3 conditional writes, combined with a writer epoch stored in the manifest and stamped on every WAL object. A new writer bumps the epoch and then "claims" the next WAL slot to fence older writers (SlateDB). (b) Delegating ordering and ownership to an external strongly consistent control plane or metadata store, and treating S3 objects as invisible until committed there (WarpStream, Bufstream, the KIP-1164 coordinator, Iceberg catalogs). Both avoid split-brain the same way: the commit point is a single linearizable CAS, and writers that lose the CAS halt.

### Cited Findings
- S3 conditional writes: If-None-Match (create-only), launched Aug 2024, and If-Match (ETag compare-and-swap), launched 2024-11-25. Both are available "at no additional charge in all AWS Regions". With concurrent writers, the first write to finish wins and later writers get 412 Precondition Failed. Writers may get 409 Conflict and retry. Supported on PutObject and CompleteMultipartUpload in general-purpose and directory buckets. Requires HTTPS or SigV4. If-Match needs s3:PutObject and s3:GetObject permissions. Buckets can enforce conditional writes through bucket policy. — [AWS docs: conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html); [AWS What's New 2024-11](https://aws.amazon.com/about-aws/whats-new/2024/11/amazon-s3-functionality-conditional-writes); [AWS What's New 2024-08](https://aws.amazon.com/about-aws/whats-new/2024/08/amazon-s3-conditional-writes); [AWS docs: enforce conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes-enforce.md)
- SlateDB manifest RFC (0001):
  - Manifests are 20-digit zero-padded, contiguous, monotonically increasing IDs, and "the manifest with the highest ID is considered the current manifest".
  - An update reads the latest manifest, modifies it, and CAS-writes the next ID. If the CAS fails, the client retries the whole process.
  - The `writer_epoch` is "a monotonically increasing u64 that is transactionally incremented by a writer on startup". "A zombie writer is a writer with an epoch that is less than the writer_epoch in the current manifest."
  - After bumping the epoch, a new writer "must then fence all older clients. This is done by writing an empty SST to the next SST ID in the WAL." If an older writer already took that slot, the new writer moves to the next ID and retries. If a newer epoch holds the slot, the writer halts. If its own epoch is already there, that is an illegal state and it panics.
  - Each WAL SST carries `writer_epoch` in its metadata.
  - The manifest also has a `compactor_epoch`.
  - The original design used a two-phase CAS on S3 (temp object, DynamoDB intent record, copy, commit, delete temp) and expected to drop it once S3 gained native CAS.
  — [SlateDB RFC 0001 manifest](https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md)
- SlateDB distributed compaction: "You should not start more than one compaction coordinator". Running two fences the writer and halts all DB operations. — [Distributed Compaction in SlateDB (June 2026 write-up)](https://ryandielhenn.github.io/blog/distributed-compaction/)
- WarpStream: agents are stateless and leaderless. An agent uploads a file, then commits the file metadata to the control plane, which sequences records and assigns offsets before the produce is acked. The file "does not 'exist' in WarpStream until this step is completed". The control plane is the single ordering authority. — [WarpStream Lazy(log)](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing)
- Bufstream uses PostgreSQL, Spanner, or etcd as its metadata and coordination store, with data in S3, GCS, or Azure. Each partition present in each intake file needs a metadata entry. If archiving falls behind the produce rate, metadata growth is unbounded. — [Bufstream docs](https://buf.build/docs/bufstream) (via search summary)
- Kafka diskless: KIP-1150 (meta KIP) was accepted on 2026-03-02 with 9 binding and 5 non-binding votes. Implementation is split into KIP-1163 (Diskless Core: produce and consume paths) and KIP-1164 (Diskless Coordinator, a batch coordinator that orders batches in shared objects). As of the sources found, those were not yet accepted. Brokers keep small local disks for KRaft metadata, caching, and staging. KIP-1176 (extend tiered storage to active segments) is a competing approach. KIP-1183 (Slack) was dropped in favour of 1150. Open issues include produce-path latency, the batch coordinator's scaling, compacted topics, transactions, and EOS. — [Aiven: KIP-1150 accepted](https://aiven.io/blog/kip-1150-accepted-and-the-road-ahead); [AutoMQ: KIP-1150 explained](https://www.automq.com/blog/kip-1150-explained-diskless-topics-kafka-future); [KIP-1150 wiki](https://cwiki.apache.org/confluence/display/KAFKA/KIP-1150%3A+Diskless+Topics); [KIP-1163 wiki](https://cwiki.apache.org/confluence/display/KAFKA/KIP-1163:+Diskless+Core)
- Iceberg commits are an atomic swap of the catalog's pointer from the old metadata file to the new one (CAS). The loser retries by writing a new metadata tree on top of the new current state. Glue-based setups historically needed DynamoDB for locking. — [MinIO: Iceberg catalog as atomic pointer manager](https://blog.min.io/icebergs-catalog-api-the-atomic-pointer-manager-behind-your-iceberg-tables); [Iceberg reliability docs](https://iceberg.apache.org/docs/1.7.2/reliability); [gist on Delta/Iceberg concurrency](https://gist.github.com/arielshaqed/fa2cc601e8445ee7a933e3a83df8ea8e)
- Delta Lake commits by creating the next numbered JSON in `_delta_log` with put-if-absent semantics (the LogStore abstraction). Before S3 had put-if-absent, multi-writer on S3 required an external lock service (DynamoDB LogStore); otherwise all writes had to come from a single Spark driver. — [vutr: how Iceberg/Delta/Hudi ensure atomicity](https://vutr.substack.com/p/how-do-iceberg-delta-lake-and-hudi); [gist](https://gist.github.com/arielshaqed/fa2cc601e8445ee7a933e3a83df8ea8e)

### Inferences
- Our design (epoch in a quorum log, one writer per DB) maps directly onto SlateDB's model. For the object-storage-log backend, the equivalent is: epoch in a manifest object that is CAS'd with If-Match, plus a WAL slot claim with If-None-Match on the next sequential WAL key. The If-None-Match claim on the next WAL ID is what stops a zombie from appending after a new writer exists. A manifest CAS alone is not enough, because the zombie may only be writing WAL objects. Readers must ignore WAL objects whose epoch is lower than an epoch already seen at a lower slot.
- Delta's "next sequential log file via put-if-absent" is itself a complete object-storage log protocol with no external store. It costs one PUT per commit plus a LIST or probe to find the tail on recovery.

### Gaps
- No public SlateDB doc found on how the current (post-2024) implementation uses native S3 If-Match/If-None-Match instead of the DynamoDB two-phase CAS. The likely answer is that it uses object_store's conditional put, but this was not confirmed.
- KIP-1164 coordinator internals (whether coordinator state lives in a Kafka topic and how it fences) were not fetched.
- The Delta PROTOCOL.md and Iceberg spec primary documents were not fetched; the findings above come from secondary sources.

## Q3. Compaction design: where it runs, how results commit, reader consistency, GC

### Takeaway
Every system here runs compaction outside the write path. SlateDB has a single coordinator that schedules jobs for stateless workers. WarpStream agents compact. XTDB nodes compact deterministically. Results become visible through one manifest or metadata commit. Readers stay consistent because files are immutable and old files are only deleted once no live manifest, snapshot, or checkpoint references them. GC is a separate, boundary-driven sweep.

### Cited Findings
- SlateDB: compaction can run inside the writer or as a separate process (`run-compactor`). RFC-0025 adds a coordinator (`run-compactor --no-embedded-worker`) and multiple stateless workers (`run-worker`) that claim jobs. The coordinator records scheduled jobs in `compactions/` files, and outputs go to `compacted/`. GC uses `gc/manifest.boundary` and `gc/compactions.boundary` and deletes manifest versions and `.compactions` files at or below those boundaries. Subcompactions (RFC-0028) parallelise within one worker; the parent does a single manifest update that advances the L0 watermark once. — [Distributed Compaction in SlateDB](https://ryandielhenn.github.io/blog/distributed-compaction/); docs.rs 0.15.0 lists a `compaction_worker` module (RFC-0025) — [docs.rs slatedb 0.15.0](https://docs.rs/slatedb/0.15.0/slatedb/)
- SlateDB RFC 0001 (original design):
  - The compactor bumps `compactor_epoch`, merges WAL SSTs into L0 of `leveled_ssts`, and updates `wal_id_last_compacted` in the manifest via CAS.
  - Readers take a snapshot by CAS-writing a manifest that contains a snapshot entry (`id`, `manifest_id`, `snapshot_expire_time_s`). "A compactor may not delete SSTs that are referenced by any active manifest."
  - GC deletes inactive manifests, WAL SSTs below the minimum `wal_id_last_compacted` across active manifests, unreferenced level SSTs, and orphaned temp files older than a day. It uses `<` rather than `<=` so the last compacted WAL SST survives and `writer_epoch` can still be recovered from it.
  - The worst-case manifest size is estimated at about 5.6 MiB.
  — [SlateDB RFC 0001](https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md)
- SlateDB's overview: writes go to a mutable memtable, which is frozen into an immutable memtable, then written as L0 SSTs. Background compaction merges L0 into range-partitioned sorted runs. Manifest changes are written atomically. — [SlateDB design overview](https://slatedb.io/docs/design/overview/)
- WarpStream: agents compact small ingestion files into larger ones with streaming, low-memory compaction that costs one GET per input file. Data more than a few seconds old is effectively compacted, which cuts read amplification for lagging consumers. Under Lightning Topics, a control-plane scheduler assigns scan jobs that commit any files left uncommitted, and compaction removes expired files. — [WarpStream distributed mmap](https://www.warpstream.com/blog/minimizing-s3-api-costs-with-distributed-mmap); [WarpStream Lazy(log)](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing)
- XTDB v2: files on object storage are immutable and deterministic. Two nodes compacting the same input produce byte-identical output, which removes the need for compaction coordination and makes cache invalidation trivial. When the fourth L2 file is written, the L1 inputs become "superseded" and the L2 files "live". — [XTDB: Building a bitemporal index 3, storage](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)
- Bufstream: if archiving or compaction falls behind ingest, metadata growth is unbounded. — [Bufstream docs](https://buf.build/docs/bufstream) (via search summary)

### Inferences
- A pattern that fits our endgame: one compaction coordinator per DB, or a shared scheduler, fenced by a compactor epoch in the manifest. Stateless workers write output files under unique (UUID or content-hash) keys and never overwrite. The coordinator, or the writer through the log, publishes a new manifest root that swaps inputs for outputs. GC deletes only files below a "min live manifest version" boundary that accounts for readers' leases, snapshots, and fork references.
- XTDB's determinism trick (identical output from identical input) means redundant compactions are harmless and idempotent. That is a useful property if workers can be duplicated after a timeout.

### Gaps
- How SlateDB merges a compactor's manifest update with concurrent writer manifest updates (field-level merge on CAS retry) is not documented in the fetched pages.
- SlateDB's reader lease and expiry defaults were not found.

## Q4. Memory model: what must be in memory and how it is bounded

### Takeaway
Memory is bounded by (a) a memtable size or count cap with backpressure (`max_unflushed_bytes`, `l0_sst_size_bytes`, `l0_max_ssts`), (b) the manifest, which is small (MiB scale), (c) per-SST bloom filters and indexes, and (d) a bounded block or object cache, possibly on local disk. The full dataset is never held in RAM. Readers and query nodes fetch large aligned chunks from S3 and cache them.

### Cited Findings
- SlateDB settings, as described on docs.rs (defaults not shown on that page):
  - `l0_sst_size_bytes`: "the minimum size a memtable needs to be before it is frozen and flushed to L0".
  - `l0_max_ssts`: "max total number of SSTs in L0".
  - `max_unflushed_bytes`: "max number of unflushed key/value pair bytes that should reside in memory".
  - `min_filter_keys`: write a bloom filter if the SST has at least that many keys.
  - `flush_interval`: if None, automatic flushing is disabled.
  - `manifest_poll_interval`.
  - `object_store_cache_options`: deprecated since 0.18.1.
  — [docs.rs slatedb Settings](https://docs.rs/slatedb/latest/slatedb/config/struct.Settings.html)
- SlateDB write path: writes go to an in-memory WAL table that a flusher freezes and uploads asynchronously. `put`, `write`, and `delete` return a handle; `handle.await_durable()` waits for the object-storage write. On restart, the max seqnum is recovered from the manifest and any unflushed WAL. — [SlateDB writes design](https://slatedb.io/docs/design/writes/)
- WarpStream read cache ("distributed mmap"): a consistent-hash ring assigns each file to one agent. That agent fetches fixed, aligned 4 MiB chunks and deduplicates concurrent requests, so each chunk is downloaded once per AZ. Without this, 1024 partitions would need ~4096 GET/s, over $4,200/month for one consumer. — [WarpStream distributed mmap](https://www.warpstream.com/blog/minimizing-s3-api-costs-with-distributed-mmap)
- XTDB v2: compute nodes have "large local caches" and are otherwise replaceable. A 1–10 MB object takes about the same time to fetch as a 1–10 kB one, so large files (target ~100 MB) are preferred. Files carry min/max for numeric columns and bloom filters for others, so non-matching files can be skipped. — [XTDB bitemporal index 3](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage); "caching as much as possible locally helps, but local copies are no longer a hard requirement" — [XTDB dev diary Feb 24](https://xtdb.com/blog/dev-diary-feb-24)

### Inferences
- Our current holder rewrites everything every 131k records and keeps the whole DB in RAM. Moving to "memtable ≤ N bytes + manifest + bloom/index blocks + bounded LRU block cache (RAM, then local NVMe)" bounds memory by configuration rather than by DB size. Backpressure, meaning stalling commits when unflushed bytes exceed the cap, is the standard way to keep it bounded when flush or compaction lags.

### Gaps
- No SlateDB numeric defaults were obtained. The commonly quoted `flush_interval` of 100 ms is unverified; the docs.rs page did not show defaults and the slatedb.io configuration page returned 404.
- XTDB buffer-pool and memory caps were not found.

## Q5. XTDB v2 specifics

### Takeaway
XTDB v2 keeps a single total-ordered transaction log and an in-memory live index (HAMT/trie). It flushes the live index to object storage as Arrow L0 files when a threshold is reached (reportedly about 100K rows by default, or every 4 hours). Background, deterministic compaction then builds levels partitioned by the bits of the entity-ID hash, and at L1 it splits current ("survivor") rows from historical rows. Historical rows are further partitioned by recency, so queries for "now" touch only a small current set and history never has to be in RAM.

### Cited Findings
- The trie or HAMT is keyed by a hash of the entity ID. XT uses 2 bits per level (branching factor 4) instead of Clojure's 5 bits (32). Leaves split above 1024 entries. A hitchhiker-tree variant defers sorting within leaves until promotion. — [XTDB bitemporal index 3](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)
- The live index holds the newest transactions in memory and is persisted to object storage at a size threshold, producing L0 files. — [XTDB bitemporal index 3](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)
- Flush threshold: a maintainer said objects are pushed to object storage only after about 100K rows of novelty accumulate by default, or every 4 hours, and that both are configurable. At that time there was no way to force or await compaction; `live-index/finish-block!` and `compactor/compact-all!` were mentioned. (secondary: community chat log) — [Clojurians log #xtdb 2025-06-01](https://clojurians-log.clojureverse.org/xtdb/2025-06-01)
- Levels:
  - L0 to L1: once a number of L0 files accumulate, they merge into L1. This is a concat of all bitemporal events, not a dedupe. L0 files are superseded once L1 is written.
  - L1 to L2: four L1 files become four L2 files, split by the next 2-bit IID prefix (00, 01, 10, 11).
  - Deeper levels continue the same way, for example four L3 files with prefix "21" become L4 files 210 to 213.
  - Target file size is about 100 MB.
  — [XTDB bitemporal index 3](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)
- Recency (since 2.0.0-beta7, replacing a 6-dimensional k-d tree): recency is "the maximum timestamp T for which the row was believed valid" for valid-time and system-time equal to T. It may over-estimate but never under-estimate. At L1, survivors (current rows) are sharded by entity ID only, and historical versions are first partitioned by recency, meaning when the row was superseded. This assumes superseding happens before a row leaves L1, a rule that "seems to work enough of the time to be a useful rule". — [XTDB bitemporal index 3](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)
- Unlike typical LSMs, XTDB compaction does not drop superseded versions, because history is queryable. The only removal is the irrevocable ERASE. Files are Arrow. Historical data can live in cheaper object storage. An index format upgrade writes a new `/v1` root directory, and old files are removed once the new nodes stabilise. The transaction log is either standalone or Kafka with long retention. — [XTDB dev diary Feb 24](https://xtdb.com/blog/dev-diary-feb-24)
- Nodes communicate only through the transaction log and object storage. — [XTDB bitemporal index 3](https://www.xtdb.com/blog/building-a-bitemp-index-3-storage)

### Inferences
- Splitting current from historical rows at L1, plus recency partitions, is how XTDB keeps "as-of-now" reads cheap while history grows without bound. The equivalent for us is to keep the latest version of each key in "current" runs and push superseded versions into time-bucketed historical runs that only time-travel queries read.
- XTDB has no per-DB writer fencing in the storage layer. Its single log orders everything and all nodes compute the same index. That is a different model from our single-writer-per-DB design, though it is compatible with log-published manifests.

### Gaps
- The XTDB v2 storage docs page (docs.xtdb.com/about/storage) returned 404. The exact IID definition (believed to be a 16-byte hash of the entity id), the official live-index threshold names, the weekly-or-other recency bucket granularity, and XTDB 2.x's own log implementation were not confirmed from primary sources in this session.

## Q6. Zero-copy forks, branches, snapshots and time travel

### Takeaway
Because SST/Arrow files are immutable, forks and snapshots are pure metadata. A new manifest references the parent's files, and GC must treat those references as roots. SlateDB implements checkpoints (pinned manifest versions) and clones (a new DB whose manifest references a checkpoint of the source DB's SSTs as "external DBs"). Iceberg and Delta give time travel by keeping old metadata or log versions.

### Cited Findings
- SlateDB RFC-0004 describes checkpoints as references to a manifest version that pin SSTs against GC, and proposes creating clones from a checkpoint to start a new writer on a forked copy. The 0.15.0 README marks clones as complete (issue #49). — [SlateDB 0.15.0 README](https://docs.rs/crate/slatedb/0.15.0/source/README.md); [rfc 0004 mirror (search summary)](https://rust-digger.code-maven.com/src/slatedb-0.3.0/rfcs/0004-checkpoints.md)
- The SlateDB manifest snapshot includes "external dbs, checkpoints etc." — [Distributed Compaction in SlateDB](https://ryandielhenn.github.io/blog/distributed-compaction/)
- The original snapshot mechanism adds a snapshot entry (`manifest_id`, expiry) to the manifest so the compactor and GC won't delete referenced SSTs. — [SlateDB RFC 0001](https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md)
- Iceberg and Delta: each commit produces a new metadata file or log entry and prior versions remain readable (time travel) until expired. The catalog pointer or log tail defines "current". — [MinIO Iceberg catalog](https://blog.min.io/icebergs-catalog-api-the-atomic-pointer-manager-behind-your-iceberg-tables); [vutr](https://vutr.substack.com/p/how-do-iceberg-delta-lake-and-hudi)
- XTDB: time travel is native, since history is never compacted away. — [XTDB dev diary Feb 24](https://xtdb.com/blog/dev-diary-feb-24)

### Inferences
- O(1) forks in our design: the fork's manifest root references the parent's file set at a version, plus a fork entry in the parent's manifest (or a global refcount) so GC does not delete shared files. SlateDB's "external DBs + checkpoint" design is the closest prior art. Cross-DB GC needs either a reference registry or a rule that parent files referenced by any child checkpoint are not deleted until that checkpoint expires or is released.

### Gaps
- The SlateDB RFC-0004 text (checkpoint fields, lifetime/expiry, cross-DB GC rules for clones) was not fetched directly (404 on the mirror); details come from a search summary.

## Q7. Known pitfalls and incidents

### Takeaway
The recurring pitfalls are latency floors (100–500 ms) unless you pay for single-AZ S3EOZ or keep a non-S3 WAL; consistency relaxations taken to cut latency (WarpStream Lightning); runaway metadata when compaction or archiving lags (Bufstream); accidental double coordinators fencing the writer (SlateDB); single-AZ durability for S3EOZ; and S3 503 throttling on new or hot prefixes.

### Cited Findings
- Jepsen analysed Bufstream 0.1.0 (2024-11-12) and observed data loss in tests using auto-commit, which it assumed was intended behaviour. Buf markets Bufstream as Jepsen-verified. — [Jepsen: Bufstream 0.1.0](https://jepsen.io/analyses/bufstream-0.1.0)
- WarpStream Lightning Topics give up returned offsets (produce responses return offset 0), idempotent producers, transactions, and external consistency: a record produced later can get a lower offset if an earlier commit failed and was sequenced by the slow path. During a control-plane outage ("Ripcord mode"), produce continues but consume, admin, and new-agent startup are blocked. — [WarpStream Lazy(log)](https://www.warpstream.com/blog/the-art-of-being-lazy-log-lower-latency-and-higher-availability-with-delayed-sequencing)
- SlateDB: two compaction coordinators fence the writer and halt all DB operations. — [Distributed Compaction in SlateDB](https://ryandielhenn.github.io/blog/distributed-compaction/)
- The original SlateDB design noted that two-phase CAS on S3 is inefficient (an extra DynamoDB dependency). — [SlateDB RFC 0001](https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md)
- S3 returns 503 Slow Down while it re-partitions for a new high request rate. — [AWS S3 performance](https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html)
- KIP-1150 acceptance is "the foundation, not the finish line". Latency, coordinator scaling, compacted topics, and transactions remain unresolved. — [Instaclustr: Kafka diskless status](https://www.instaclustr.com/support/documentation/announcements/apache-kafka/kafka-diskless-proposals-status-insights/); [AutoMQ](https://www.automq.com/blog/kip-1150-explained-diskless-topics-kafka-future)

### Inferences
- For our per-DB backend choice, cold DBs on an object-storage log should expect about 100–500 ms commits on S3 Standard. A cold DB promoted to hot should switch its log backend at an epoch boundary (a new writer epoch with a new backend recorded in the manifest), so the fencing domain changes atomically.

### Gaps
- No public postmortems were found for SlateDB, WarpStream, AutoMQ, or XTDB data-loss incidents. The search budget did not allow a dedicated incident search.
