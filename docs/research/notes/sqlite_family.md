# Single-writer SQLite-family serverless databases (Turso/libSQL, Litestream/LiteFS, Cloudflare D1/Durable Objects)

Research date: 2026-12-02. Dates are given for every source. "Vendor claim" means a figure the vendor states that I found no independent measurement of. Context: Supabase announced on 2026-10-02 that it is acquiring Turso, so Turso's roadmap after that date may change ([Supabase blog](https://supabase.com/blog/supabase-is-acquiring-turso); [SiliconANGLE, 2026-10-02](https://siliconangle.com/2026/10/02/database-startup-supabase-raises-150m-acquires-turso/)).

## Q1. Where durability is achieved, at what latency, and the data-loss window on node loss

### Takeaway
The three families sit at three points on one spectrum:
- **Cloudflare (DO/D1):** synchronous quorum. Each commit goes to 5 followers in different datacenters and is acknowledged at 3 of 5. Object storage is filled asynchronously in batches. The data-loss window is zero for acknowledged writes. This is structurally the closest match to Logkeeper.
- **Turso Cloud (since 2025):** synchronous to object storage. Commits are acknowledged only after the WAL lands in S3 Express One Zone, batched across many databases. Turso measured about 6 ms per upload. The loss window is zero, but durability is single-AZ.
- **Litestream and LiteFS:** asynchronous. The window is about 1 s or more for Litestream, and LiteFS leaves unreplicated writes lost on primary failure.

### Cited Findings
**Cloudflare Durable Objects / D1 (Storage Relay Service, SRS)**
- SRS runs SQLite in WAL mode and hooks the VFS to capture writes. On every committed transaction it forwards the change log to "five follower machines", each in a different physical datacenter. A write is confirmed once 3 of the 5 acknowledge — [Cloudflare blog, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Changes go to object storage (R2-like) in batches of up to 10 seconds or 16 MB, whichever comes first. If a follower doesn't receive a "persisted" notice before a timeout, it uploads the change to object storage itself, so the followers are a temporary durability buffer — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- A new snapshot is uploaded once the logs since the last snapshot exceed the database's size. This bounds reconstruction to about 2x the DB size downloaded and total storage to about 2x. It is a log-proportional checkpoint, not a full rewrite every interval — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Writes look synchronous to application code, but the "Output Gate" holds the outgoing response until storage confirms. If the write fails, the response becomes an error and the object restarts. This lets the app skip awaiting each write without exposing unconfirmed state to clients — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- No quorum-commit latency figure is published. For D1 the primary sends each WAL entry to replicas and durability followers in parallel — [Cloudflare D1 read replication, 2025-04-10](https://blog.cloudflare.com/d1-read-replication-beta/)

**Turso Cloud (diskless, 2025)**
- Before the change, local disks held durable state and backups went to S3 asynchronously after the write was acknowledged. Turso admits "a period when writes were not really durable anywhere except the local disk." Pods were tied to data, which made Kubernetes StatefulSets painful — [Turso blog, Glauber Costa, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- Since then, commits are acknowledged only after the data is in S3 or S3 Express One Zone. Compute nodes can be replaced at any time, and local disks are only a cache. This applies to users who registered or upgraded after 2025-03-17 — [Turso docs: Durability](https://docs.turso.tech/cloud/durability)
- The new WAL goes to S3 Express One Zone first, as the short-term layer. It is periodically folded (checkpointed) into the main DB file on standard S3, "every couple of minutes" — [Turso docs](https://docs.turso.tech/cloud/durability); [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- Measured upload latency, avg / p95 / p99 in ms, from Turso's own benchmark (1,000 operations from EC2 us-east-1):

  | Operation | S3 Express, same AZ | S3 Express, cross-AZ | Standard S3 |
  |---|---|---|---|
  | 4 kB upload | 6.4 / 7 / 7 | 7 / 8 / 8 | 31 / 60 / 102 |
  | 512 kB upload | 7.5 / 8 / 10 | 7.7 / 9 / 10 | 83 / 176 / 233 |

  A local fsync is about 2 ms, so S3 Express adds about 4 ms — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- The commit window adds a ceiling of extra latency per commit: Free 100 ms, Developer 50 ms, Scaler 25 ms, Pro and above 10 ms. Commits are batched across many databases and over time. A commit arriving at the start of the window waits the whole window; one arriving at the end waits nothing — [Turso docs](https://docs.turso.tech/cloud/durability)
- Durability is single-AZ: S3 Express offers 11 nines durability and a 99.95% uptime SLA within one AZ. Writing to a second AZ costs about "one added millisecond". Turso framed multi-AZ writes as a future consideration — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- Batching economics: PUTs cost $0.0025 per 1,000 on S3 Express and $0.005 per 1,000 on standard S3. Without batching, S3 Express would cost about $57 per customer per month. Batching across 100 active DBs brings it to about $0.57 per DB per month — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)

**Litestream**
- Original design (2020–2024): Litestream holds a long-lived read transaction to block WAL checkpoints, copies a "shadow WAL" to S3, and organises data into "generations" — [Fly.io blog, Litestream Revamped](https://fly.io/blog/litestream-revamped/)
- v0.5 (Oct 2025) moved to LTX files. L0 files upload every second, L1 compacts 30-second windows, a top level covers 1-hour windows, and there are daily full snapshots. The data-loss window is therefore about 1 s of async lag (my inference from the 1 s L0 cadence; no official loss window is stated) — [Fly.io blog, Litestream VFS](https://fly.io/blog/litestream-vfs/); [Fly.io blog, v0.5.0](https://fly.io/blog/litestream-v050-is-here/)

**LiteFS**
- Replication is asynchronous: the primary doesn't wait for replicas. If the primary fails, writes that were never replicated are lost. Synchronous and time-bounded async replication were listed as planned but not available — [Fly docs: LiteFS how it works](https://docs.fly.io/litefs/how-it-works)

### Inferences
- Cloudflare's design is the closest analogue to Logkeeper. They use a 3-of-5 cross-datacenter quorum for commit, then lazily move batches to object storage (10 s / 16 MB), and followers upload if the leader dies. Logkeeper does 2–4 ms quorum append on local NVMe and checkpoints to object storage. Two Cloudflare choices worth copying:
  - **Followers finish the upload** if the leader vanishes, so there is no need to wait for a new holder before the log reaches object storage.
  - **Snapshot when log size reaches DB size.** This bounds replay at about 2x and storage at about 2x without full rewrites every interval. It directly addresses our "full rewrites at checkpoint" weakness.
- Turso's S3 Express path (about 6–8 ms p99 per upload, plus a batching window of up to 10–100 ms) is slower and weaker (single-AZ) than a 2–4 ms 3-AZ keeper quorum. It does remove the fixed keeper fleet, though. Its lesson: batching commits from many tenants per PUT is what makes object-storage-as-WAL affordable.

### Gaps
- Cloudflare publishes no p50/p99 for the 3-of-5 commit. Its five followers are in different datacenters, but whether that means a metro or wider is not stated.
- Whether Turso now writes to two AZs is unconfirmed after April 2025.

## Q2. How the single writer is chosen, fenced and failed over, and what prevents split-brain

### Takeaway
The four designs fence differently:
- **Cloudflare:** a replacement instance may start only after a quorum (3 of 5) of the old instance's followers confirms the old one can no longer get writes acknowledged. This is quorum-based fencing, like an epoch seal.
- **Litestream v0.5:** a time-based lease built from conditional writes to object storage, called "CASAAS".
- **LiteFS:** Consul leases. It detects split-brain after the fact with a rolling checksum and recovers by re-snapshotting.
- **Turso:** no public description.

### Cited Findings
- Cloudflare guarantees exactly one instance per name: "there is exactly one DO for each name". Each object runs single-threaded on one machine — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Before starting a replacement instance, SRS must confirm the old instance cannot confirm writes. It does this by contacting at least 3 of the 5 followers. Any two majorities intersect, so the old leader can never again collect 3 acks — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Output gates mean no client ever sees a result based on a write that the quorum did not acknowledge, even if the old instance kept running — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Litestream v0.5 uses "CASAAS" (compare-and-swap as a service). It is a time-based lease built on S3/Tigris conditional writes and replaces LiteFS's Consul dependency. Only one Litestream instance can replicate to a destination, so overlapping ephemeral nodes (for example during a deploy) don't fork generations — [Fly.io blog, Litestream Revamped](https://fly.io/blog/litestream-revamped/)
- LiteFS: on startup a node checks a Consul key for the current primary. If none exists, it tries to acquire the lease and writes its API URL to the key. The replication position is (TXID, rolling checksum of DB contents). A divergence is detected via the checksum and fixed by automatically snapshotting from the new primary. Fly warns that an old primary could corrupt data if it applied the new primary's transactions — [Fly docs](https://docs.fly.io/litefs/how-it-works)
- Turso: neither the diskless post nor the docs describe how ownership of a DB by one node is fenced — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless); [Turso multitenant post, 2024-10-16](https://turso.tech/blog/a-deep-look-into-our-new-massive-multitenant-architecture)

### Inferences
- Cloudflare's rule "a new leader must reach a write-quorum of the old leader's followers before starting" is the same pattern as our epoch seal through the Logkeeper quorum. It confirms the design is sound and production-proven at very large object counts.
- Litestream's lease-over-S3-conditional-writes is a cheap way to drop a fixed coordination fleet. But lease-only fencing depends on clock and lease timing, and LiteFS needed checksum-based detect-and-repair. Both are weaker than quorum sealing.

### Gaps
- Cloudflare's DO failover time (how long a DO is unavailable after a machine loss) is not published.
- How Cloudflare picks the 5 followers, and whether follower sets move with the DO, is not published.

## Q3. Hosting very many databases cheaply (density, scale-to-zero, cold start)

### Takeaway
- **Cloudflare** treats each DB or DO as an actor that starts on request and shuts down when idle. Idle storage sits in object storage plus follower logs. D1 allows 1,000,000 DBs per paid account, and DO counts are unlimited.
- **Turso** pivoted twice:
  - 2024: one small VM per user that scales to zero, with a rewritten event-loop server.
  - 2025: diskless, multi-tenant nodes that batch commits across DBs. Turso dropped edge replicas, multi-DB schemas and `ATTACH` for new users, and claimed "no cold starts" on AWS.

  Cold-start numbers are scarce on both sides.

### Cited Findings
- DOs are placed near where they are accessed, started "as needed when requests arrive", and shut down when idle. The design principle is to scale out to more objects rather than up — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- DO limits: unlimited objects; 10 GB per object on Workers Paid; about 1,000 requests per second soft limit per object, with an "overloaded" error beyond it; 30 s CPU per request by default, configurable up to 5 min — [Cloudflare DO limits](https://developers.cloudflare.com/durable-objects/platform/limits/)
- D1 allows 1,000,000 databases per paid account (first 100,000 included), 10 GB per DB, and 1 TB per account — [Cloudflare D1 limits](https://developers.cloudflare.com/d1/platform/limits/)
- Turso, Oct 2024: the control plane gives each user "a small VM" that "scales to zero" after inactivity, and idle DBs "cost nothing". A new synchronous-Rust event-loop server cut mean single-query latency from 20.4 ms to 3.3 ms (local HTTP, 30 connections; vendor benchmark). One customer created about 5,000 DBs in a couple of hours, which exposed a deadlock — [Turso blog, 2024-10-16](https://turso.tech/blog/a-deep-look-into-our-new-massive-multitenant-architecture)
- Turso, Jan 2025: free-tier users moved to AWS, which "has no cold starts" (vendor claim). The new multi-tenant server is closed source, and staff were cut to focus on the Rust rewrite ("Limbo" renamed to "Turso") — [Turso blog, 2025-01-21](https://turso.tech/blog/upcoming-changes-to-the-turso-platform-and-roadmap)
- Turso diskless recovery: if a pod dies, a new pod can serve reads directly from S3 immediately at higher latency while background recovery streams the data. For planned moves, data is pre-streamed before switchover — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- Litestream v0.5 can replicate a wildcard directory (`/data/*.db`) of "hundreds or thousands" of databases — [Fly.io, Litestream Revamped](https://fly.io/blog/litestream-revamped/)

### Inferences
- Both large vendors make an idle DB cost only object storage plus metadata. Cloudflare's durable state at rest is object storage plus follower logs, with no resident process. That matches our park/wake model.
- Turso's "read from S3 immediately, warm the cache in the background" is a direct template for faster wake-from-park without loading the whole DB first.

### Gaps
- No vendor publishes DO or D1 cold-start (wake) latency figures, and I found no independent measurements in this pass.
- Density figures (DBs per node) are not published by Turso or Cloudflare.

## Q4. Read replica consistency (frame numbers, bookmarks, read-your-writes)

### Takeaway
- **D1:** bookmarks (per-DB Lamport timestamps) carried by the client through the Sessions API. A replica must be at least as fresh as the bookmark, which gives sequential consistency including read-your-writes.
- **Turso embedded replicas:** page-level WAL frames pulled on `sync()`, with read-your-writes only on the replica that did the write. Turso now steers new users to logical CDC ("Turso Sync").
- **LiteFS:** position is TXID plus checksum.
- **Litestream VFS:** polls LTX files in object storage.

### Cited Findings
- D1 Sessions API: `withSession(bookmark | "first-unconstrained" | "first-primary")`. Each write gets a bookmark, a Lamport timestamp that strictly increases per DB. The serving replica must be at least as up to date as the bookmark, and the primary always is. The result is sequential consistency: read-your-writes, writes-follow-reads, and a total order of writes. Without sessions the only guarantee is "read committed", which Cloudflare calls "not very useful at all". Writes sent to replicas are forwarded to the primary — [Cloudflare, 2025-04-10](https://blog.cloudflare.com/d1-read-replication-beta/)
- D1 replicas receive WAL entries in parallel with the durability followers, before quorum. They hold those entries hidden until the leader confirms them. Measured confirm lag tracks round-trip time: ENAM to WNAM 45 ms, ENAM to WEUR 55 ms, ENAM to EEUR 67 ms, WNAM to EEUR 75 ms — [Cloudflare, 2025-04-10](https://blog.cloudflare.com/d1-read-replication-beta/)
- D1 replica placement is a static set of replicas in every supported region, and responses report `served_by_region` and `served_by_primary`. Replicas carry no extra charge — [Cloudflare, 2025-04-10](https://blog.cloudflare.com/d1-read-replication-beta/)
- Turso embedded replicas: a local file replicates from the remote primary with page-level frames of 4 kB, so a 1-byte write ships 4 kB. Writes go to the primary by default. The writing replica sees its own write immediately; others see it only after `sync()` or a periodic `syncInterval`. Opening the file during sync can corrupt it — [Turso docs: embedded replicas](https://docs.turso.tech/features/embedded-replicas/introduction)
- Turso recommends "Turso Sync" (logical CDC, local-first writes, explicit `push()`/`pull()`, less bandwidth) for new projects. Edge replicas are deprecated for new users; Turso cites that "70% of Turso users never create geographical replicas" — [Turso docs](https://docs.turso.tech/features/embedded-replicas/introduction); [Turso blog, 2025-01-21](https://turso.tech/blog/upcoming-changes-to-the-turso-platform-and-roadmap)
- LiteFS position: hex TXID plus rolling checksum, exposed in a `<db>-pos` file — [Fly docs](https://docs.fly.io/litefs/how-it-works)
- Litestream VFS polls object storage for new LTX files and updates its page index incrementally, giving a "near-realtime" replica — [Fly.io, Litestream VFS](https://fly.io/blog/litestream-vfs/)

### Inferences
- Our warm replicas could adopt D1-style bookmarks, where the commit position (epoch, log offset) returned to the client is a freshness floor. That gives read-your-writes without routing every read to the holder. Holding unconfirmed entries hidden until quorum confirmation lets replicas be fed in parallel with the keepers.

### Gaps
- Turso's internal frame-number protocol for libSQL replication was not re-verified in this pass.

## Q5. Memory model: must the DB fit in RAM? Page cache and lazy fetch from S3

### Takeaway
None of these systems needs the whole DB in RAM. All are SQLite B-trees on disk with a page cache:
- Cloudflare treats memory and then local disk as cache layers over the log and object storage.
- Turso's local NVMe is a write-through cache over S3.
- Litestream VFS fetches individual pages from S3 with Range requests, using an index built from LTX trailers.

### Cited Findings
- On Cloudflare, data is "probably cached in memory" in most cases, and local disk is treated as just another cache layer. No cache sizes are given — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Turso's local disk is a write-through cache. Reads hit local media when it is warm and fall back to S3 when it is cold. Turso's earlier storage work split DB files into 128 kB segments (snippet-level evidence only) — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- Litestream VFS works as follows — [Fly.io, Litestream VFS](https://fly.io/blog/litestream-vfs/); [Litestream docs: VFS](https://litestream.io/how-it-works/vfs/):
  - It overrides SQLite's read methods and maps each page number to (LTX file, offset, size).
  - It fetches the page with an S3 Range GET and never downloads the whole DB.
  - Each LTX file ends in a trailer holding a page index of about 1% of the file size. The VFS fetches only trailers to build a full page map.
  - An LRU cache keeps hot pages (inner B-tree pages, rightmost leaves).
  - Fly positions it for moderate read workloads, not high-concurrency OLTP.

### Inferences
- Our "holder keeps the whole DB in RAM" is an outlier. The common pattern is page-addressed storage, with object-storage files carrying an index trailer and local RAM/NVMe acting as an LRU cache. For Arrow checkpoints, the analogue is to make files addressable per row group or page with a footer index (Arrow/Parquet already have footers) and fetch on demand.

### Gaps
- No published cache-hit or latency figures for Litestream VFS or for Turso's S3-fallback reads.

## Q6. Branching and point-in-time restore

### Takeaway
All three provide PITR by keeping old snapshots and logs and replaying to a timestamp:
- **Cloudflare:** 30 days, on by default.
- **Turso:** each commit is a restore point, with a 24 h to 30 days window depending on plan (one page says up to 90 days). Branches are new databases created from a point in time.
- **Litestream:** multi-level LTX compaction makes PITR replay cheap, and the VFS can query the past without a restore.

### Cited Findings
- DO/SRS PITR replays the change log from the last snapshot. Old logs and snapshots are marked for deletion 30 days later rather than deleted. It is on for all SQLite DOs with no opt-in — [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- D1 "Time Travel" retention is 30 days on paid plans and 7 days on Free — [Cloudflare D1 limits](https://developers.cloudflare.com/d1/platform/limits/)
- Turso diskless: checkpoints upload new DB versions without deleting old ones, so continuous backups are "free" — [Turso blog, 2025-04-07](https://turso.tech/blog/turso-cloud-goes-diskless)
- Turso retention:
  - PITR docs: backups at each commit; paid plans restore up to 30 days back, free plans 24 h.
  - Branching docs: a branch is a separate DB created from an existing one or from a point-in-time snapshot.
  - Copy-on-write internals are not documented officially. A Turso Cloud explainer claims up to 90 days, which conflicts with the PITR docs.

  Sources: [Turso PITR docs](https://docs.turso.tech/features/point-in-time-recovery); [Turso branching docs](https://docs.turso.tech/features/branching); [Turso durability post](https://turso.tech/blog/how-does-the-turso-cloud-keep-your-data-durable-and-safe)
- Litestream compaction keeps only the newest version of each page per merged range. A restore starts from the nearest snapshot plus the minimal set of LTX files per level, and reads backward from the end, skipping pages already found. `PRAGMA litestream_time = '5 minutes ago'` queries past state through the VFS — [Fly.io, Litestream VFS](https://fly.io/blog/litestream-vfs/); [Fly.io, Revamped](https://fly.io/blog/litestream-revamped/)

### Inferences
- Immutable checkpoints plus a retained log give PITR and branching nearly free. Branching is just "new DB whose base is checkpoint X plus log up to T". Arrow checkpoints in object storage already fit this if they are never overwritten.

### Gaps
- Copy-on-write branch internals and branch creation time for Turso are not officially documented.

## Q7. Known limits, incidents and design reversals

### Takeaway
- **Per-DB throughput is capped by a single thread:** D1 runs one query at a time, so 1 ms queries cap it at about 1,000 QPS; a DO soft-caps at about 1,000 requests per second.
- **Size caps are about 10 GB per DB/object.**
- **Reversals are common:**
  - Turso moved from local disk with async S3 to diskless.
  - Turso dropped edge replicas, `ATTACH` and multi-DB schemas for new users.
  - Turso closed-sourced its server.
  - Turso was acquired by Supabase.
  - Fly sunset LiteFS Cloud and put LiteFS on caution status.
  - Litestream v0.5 changed format and dropped Age encryption.

### Cited Findings
- D1: "Each individual D1 database is inherently single-threaded, and processes queries one at a time". 1 ms queries mean at most 1,000 QPS. Max 10 GB per DB (500 MB on Free); 1,000 queries per Worker invocation — [Cloudflare D1 limits](https://developers.cloudflare.com/d1/platform/limits/)
- DO: 10 GB per object (1 GB during the 2024 beta), about 1,000 requests per second soft limit, 8 MB row/BLOB limit — [DO limits](https://developers.cloudflare.com/durable-objects/platform/limits/); [Cloudflare, 2024-09-26](https://blog.cloudflare.com/sqlite-in-durable-objects/)
- Turso reversals:
  - 2025-01-21: edge replicas, multi-DB schemas and `ATTACH` removed for new users; new server closed source; layoffs; free tier moved to AWS — [Turso blog](https://turso.tech/blog/upcoming-changes-to-the-turso-platform-and-roadmap)
  - 2025-04: moved to diskless, conceding earlier writes could be durable only on local disk — [Turso blog](https://turso.tech/blog/turso-cloud-goes-diskless)
  - 2026-10-02: Supabase is acquiring Turso; Turso says "nothing changes" for current users and Turso Database stays open source — [Supabase blog](https://supabase.com/blog/supabase-is-acquiring-turso); [SiliconANGLE](https://siliconangle.com/2026/10/02/database-startup-supabase-raises-150m-acquires-turso/)
- LiteFS Cloud (managed backups and PITR for LiteFS):
  - Fly announced its wind-down for 2024-10-15, then postponed it several months.
  - LiteFS itself continues, with Litestream recommended for disaster recovery.
  - A community fork "litefs-backup" exists.
  - Fly docs say LiteFS is outside their scope of support: "Use with caution."

  Sources: [Fly community: Sunsetting LiteFS Cloud](https://community.fly.io/t/sunsetting-litefs-cloud/20829); [Fly docs](https://docs.fly.io/litefs/how-it-works)
- Litestream's original "generations" model made failover and read replicas hard, which drove the move to LTX and a single lease-protected writer. v0.5 can't restore v0.3 WAL segments and removed Age encryption — [Fly.io, Revamped](https://fly.io/blog/litestream-revamped/); [Fly.io, v0.5.0](https://fly.io/blog/litestream-v050-is-here/)

### Inferences
- Both vendors accept a single-threaded writer per DB with a cap around 1k ops/s and 10 GB, and push users to shard into more DBs. Our per-DB holder model is in line with industry practice. The differentiators are cheap wake, no RAM-resident requirement, and incremental checkpoints.
- Turso and Fly both retreated from operationally heavy features: geo edge replicas, FUSE plus Consul, and managed LiteFS backups. Simple building blocks (object storage, leases via conditional writes) won out.

### Gaps
- I found no public postmortems specific to D1 or DO storage durability in this pass.
- The status of Turso's concurrent-writes (MVCC) feature, advertised as a waitlist, was not verified.
- The libSQL `sqld` "bottomless" S3 replication specifics (async WAL upload, generations) were not re-fetched. The 2025-04 Turso post describes the pre-diskless design generically as async S3 backup.
