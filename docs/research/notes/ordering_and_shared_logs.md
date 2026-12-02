# Ordering, shared logs and deterministic execution: scaling one database under a single total order

Scope: Calvin, FaunaDB/Fauna, Aria, Bohm, CORFU/Tango, Scalog, Boki, Delos (Virtual Consensus and Log-structured Protocols), LogDevice, BookKeeper/Pulsar, FoundationDB. Mapped to our design: one holder per database that orders, validates and applies; batches of up to 4,096 records / 4 MiB go to one quorum log stream on 3–5 NVMe keepers; epoch seal fencing; live ensemble reconfiguration inside an epoch; a swappable `Loglet` per database at an epoch boundary; transactions arrive pre-built with read-set assertions (ASSERT NOT EXISTS). Endgame steps: (1) parallel deterministic execution in the holder, (2) thin sequencer plus range-owning executors reading one log (Calvin-style), (3) striped log with sequencer and signed cuts (CORFU/Scalog-style). We also need a signed Merkle-chained history.

Source notes. Primary papers were read in full text: FDB SIGMOD 2021, Calvin SIGMOD 2012, Delos OSDI 2020, Scalog NSDI 2020, Bohm VLDB 2015 and Aria VLDB 2020. Unless marked "claim", the numbers are the authors' own measurements on their own hardware, so they are not comparable across papers. I could not get the full text of CORFU (NSDI 2012), Tango (SOSP 2013), Boki (SOSP 2021) or Delos Log-structured Protocols (SOSP 2021). Their figures below come from abstracts, slides or citing papers, and are marked as such.

---

## 1. How cheap is ordering compared with durability and execution?

### Takeaway
Assigning positions is very cheap, and the bottleneck almost never lies there. A plain sequencer reaches roughly 0.5M positions/s (CORFU/Tango). FDB's single sequencer hands out versions to batches. A single-threaded FDB resolver checks about 280K txn/s. Scalog's cut-based ordering is projected (by emulation) to 52M records/s. What actually limits throughput is durability IOPS on each shard (~15–19K 4 KB writes/s per Scalog shard), apply and execution, and fan-out from a single leader. Batching moves the ordering cost from per-transaction to per-batch.

### Cited Findings
- FDB: the Sequencer advances commit versions "at a rate of one million versions per second". Proxies batch many transactions under one commit version, so they can "commit tens of thousands of transactions per second without significantly impacting the Sequencer's performance". The batch size adapts: it shrinks under light load to cut latency and grows under heavy load — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- FDB microbenchmark: "one single-threaded Resolver can easily handle 280K TPS", where each transaction reads one random key range and writes another — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- FDB scalability test (27 machines, one DC): below 100K ops/s the mean latencies are ~0.35 ms per read, ~2 ms per commit and ~1 ms per get-read-version. At 2M ops/s the Resolvers and Proxies saturate and commit latency spikes to 368 ms. Write throughput scales from 67 to 391 MBps (5.84×) with 2→22 Proxies/LogServers for 100-op transactions, and from 73 to 467 MBps for 500-op transactions. Raw writes are 3× higher because of replication — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Scalog's own Go implementation of Corfu is "limited by the sequencer at 530K writes/sec". Scalog cites the optimized Corfu used in Tango at "about 570K writes/sec", which it calls the best totally ordered shared log it knew of. These figures are reported by Scalog, not taken from the CORFU or Tango papers — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Scalog's per-shard limit (4 KB records, f=1, 2 servers per shard, SSD, 10 Gbps): one shard peaks at 18.7K writes/s, against 13.9K for their Corfu. With 17 shards at 15K writes/s each, the prototype reached 255K totally ordered writes/s in real hardware. With emulated storage servers it reached 2.34M writes/s. In emulation "before Paxos becomes a bottleneck" it handles up to 3,500 shards with 3 aggregator layers, which is 52M writes/s at an estimated ~1.6 ms latency. Each aggregator handles 24 storage servers or 23 child aggregators. The ordering layer handles 12 shards or 22 aggregators. The 52M figure is emulation, not a real deployment — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Scalog's client-perceived latency is ~1.3 ms with no aggregators, and each extra aggregator layer adds ~0.1 ms. The cut interleaving interval was set to 0.1 ms to match Corfu's write latency — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Delos NativeLoglet: on 9 LogServers, the bottleneck "shifts to the NativeLoglet sequencer, which now has to send out each entry 8 times". The fix is a StripedLoglet over 2 NativeLoglets that share LogServers but have different sequencers ("rotating sequencer"). Throughput scaled linearly from 1 stripe (3 LogServers) to 30 stripes (90 LogServers), where clients became the bottleneck. The LogServers were on shared NVMe with 30K IOPS and a p99 of 75 ms — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Delos with a disaggregated LDLoglet (LogDevice on 5 machines) "scales to 1M+ appends/s for a log-only workload" — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Calvin's sequencing layer runs on every machine in 10 ms epochs. The paper says input replication through ZooKeeper "does not extend contention footprints, [so] transactional throughput is completely unaffected by this preprocessing step"; ordering adds latency only. It reports "half a million TPC-C transactions per second" (New Order only) on commodity EC2. Its microbenchmark ran 10,000 txn/s per node — [Calvin SIGMOD'12](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)
- Bohm's concurrency-control layer (single node, many cores, write-sets known in advance) handled "nearly 2 million transactions a second (which is nearly 20 million RMW operations per second)". On YCSB with 40 threads it reached >3M txn/s against ~1M for Hekaton and SI. Hekaton and SI are "bottlenecked by contention on the global timestamp counter" — [Bohm VLDB'15](https://www.vldb.org/pvldb/vol8/p1190-faleiro.pdf)
- Boki's slides treat "1M appends per second" as the state-of-the-art bar for shared logs, and Boki's metalog uses a Scalog-style cut protocol. I did not obtain Boki's own measured metalog throughput — [Boki SOSP'21 slides](https://www.cs.utexas.edu/users/witchel/pubs/jia21sosp-boki-slides.pdf)
- Murat Demirbas, summarizing Delos LSP (2021): "log ingestion and replay are not that costly" in datacenter environments; for Delos the bottleneck was developer productivity — [Murat, 2021](https://muratbuffalo.blogspot.com/2021/10/log-structured-protocols-in-delos-sosp21.html)

### Inferences
- A sequencer that only assigns positions (our step 2/3 "thin sequencer") can be expected to reach 10^5–10^6 positions/s per core. If it assigns per batch, as FDB does with versions and as we do with 4,096-record batches, it is effectively free. The real limits are (a) one leader's fan-out bandwidth to the replicas (Delos 9-node finding), (b) per-keeper fsync IOPS, and (c) apply/execution.
- Our holder fans out each batch to 3–5 keepers, the same pattern as the NativeLoglet sequencer. Delos's rotating sequencer (two stripes, two sequencers, the same servers) is a cheap intermediate step before full Scalog-style striping.
- FDB's 280K TPS for one single-threaded resolver is a useful benchmark for our holder's assertion validation. Range-partitioned resolvers are the FDB way to scale it.

### Gaps
- I could not get CORFU's (NSDI'12) or Tango's (SOSP'13) own sequencer figures (TLS/cert errors and timeouts). The ~530K/570K numbers are as reported by Scalog.
- Boki's measured metalog throughput and latency (its Figure 11) were not retrieved.

---

## 2. Calvin and FaunaDB: dependent transactions, cross-partition reads, latency, and what went wrong

### Takeaway
Calvin replicates transaction inputs in a global order (10 ms epochs) and executes them deterministically with ordered locks, which removes 2PC. The cost is that read/write sets must be known before execution. Dependent transactions need OLLP: a reconnaissance read, then deterministic restart if the read changed. Remote reads are pushed from passive to active participants. Fauna dropped the "known sets in advance" requirement. It executes speculatively at a snapshot, logs the reads and writes, and every replica re-validates the reads deterministically at the log position. That is close to our "declared read-set assertions". Fauna shut down on 30 May 2025 for capital and funding reasons. I found no primary source blaming its architecture.

### Cited Findings
- Calvin's three layers: the sequencer orders inputs and replicates and logs them; the scheduler uses deterministic locking equivalent to the serial order; storage is pluggable. 10 ms epochs: each machine's sequencer batches its requests, replicates the batch, then sends each partition's scheduler (node ID, epoch, relevant inputs). Schedulers interleave all sequencers' batches round-robin to form the global order — [Calvin SIGMOD'12](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)
- Calvin's replication is either async or Paxos. The Paxos mode used ZooKeeper, "not optimized for storing high data volumes, and may incur higher total latencies than the most efficient possible Paxos". The latency experiment used 4 EC2 machines per replica, 40,000 txn/s (10% multipartition) and 3 replicas, with ~1 ms intra-DC ping, plus a cross-DC (US East/West, EU) variant — [Calvin SIGMOD'12](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)
- Dependent transactions (those that must read to learn their read/write set) "are not natively supported". Calvin uses OLLP instead: "an inexpensive, low-isolation, unreplicated, read-only reconnaissance query" discovers the sets. The real transaction is then sequenced, and its reads are rechecked; the process "may be (deterministically) restarted" if they changed. The paper argues restarts are rare when the dependency is on rarely updated secondary indexes. TPC-C Payment never restarts — [Calvin SIGMOD'12](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)
- Cross-partition execution: each worker computes local read/write sets. "Active participants" hold write-set elements; "passive participants" hold only read-set elements. Passive participants forward their local reads to all active participants and do not execute the transaction logic. Active participants execute with the collected remote reads and write only local data. There is no commit protocol — [Calvin SIGMOD'12](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)
- Calvin's disk handling: because ordered locking stalls everyone behind a transaction waiting on disk ("disk stalls upwards of 10 ms"), the sequencer prefetches cold data before the transaction enters the lock pipeline. Checkpointing: naive synchronous checkpointing (freeze one replica), asynchronous Zig-Zag, or MVCC snapshots. Determinism "completely removes the need for physical REDO logging" because inputs are replayed — [Calvin SIGMOD'12](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf)
- Aria's critique of Calvin: transactions with predicates on non-key attributes must execute "at least twice … and possibly more times". Calvin "requires the use of a single-threaded lock manager per database partition, which significantly limits the concurrency it can achieve" — [Aria VLDB'20](https://www2.cs.arizona.edu/~caolei/papers/Aria.pdf)
- Fauna protocol (Abadi, Freels, Weaver, 19 Oct 2018): the receiving replica acts as coordinator. It picks a recent snapshot, reads at that snapshot and buffers writes, then appends the transaction with its reads and writes to a single distributed log (optimized Raft, batched, both replicated and partitioned). Log insertion is "the only part of the Fauna protocol that requires consensus across replicas". The log position is the transaction ID. Every replica independently re-reads the read set at that log position; if the values match it commits, otherwise it aborts and restarts with no further coordination. Read-only transactions run at a snapshot on any sufficiently caught-up replica with no consensus. The post claims one global consensus round where other geo-replicated systems need two — [Fauna/Evan Weaver archive](https://fauna.evanweaver.com/consistency-without-clocks-the-fauna-distributed-transaction-protocol/)
- Abadi (21 Sep 2018, a FaunaDB advisor): Calvin/Fauna use "a single, global consensus protocol per database" rather than per-shard consensus plus 2PC. Calvin achieved >500,000 txn/s with 10 ms batches. In comments he argued that partitioned and global consensus "have the same latency"; a reader disputed this for cross-region sequencing and it was not settled — [DBMS Musings](https://dbmsmusings.blogspot.com/2018/09/newsql-database-systems-are-failing-to.html)
- Jepsen (FaunaDB 2.5.4) describes Fauna's intended isolation as ranging from snapshot isolation to strict serializability, depending on whether a transaction is read-only and whether indices are used. Fauna's later DTE blog says only log nodes generate epochs, with clocks synchronized by NTP, so the design moved beyond pure "no clocks". I saw this only through search snippets — [Jepsen FaunaDB 2.5.4](https://jepsen.io/analyses/faunadb-2.5.4); [Fauna DTE blog](https://fauna.com/blog/inside-faunas-distributed-transaction-engine-dte)
- Fate: announced 19 Mar 2025 by "The Fauna Team". Scaling a global operational database service is "very capital intensive", and the board and investors concluded they could not raise that capital in the current market. No new customers were accepted. Fauna committed to open-sourcing the core and FQL — [The Future of Fauna](https://fauna.evanweaver.com/the-future-of-fauna/)
- The service ended 30 May 2025 at 12:00 PT, and data was deleted afterwards. A forum reply said the open-source release would not be ready by then — [Fauna EOL FAQ](https://docs.fauna.com/fauna/current/eol-faq); [Fauna forum](https://forums.fauna.com/t/fauna-service-is-ending-on-may-30-2025/4164)
- The Register (24 Mar 2025): Fauna raised $27M in VC in 2020 and claimed 25,000 developers. Co-founder Evan Weaver left in 2023. Peter Zaitsev (Percona) commented that starting open source might have driven wider adoption — [The Register](https://www.theregister.com/2025/03/24/faunadb_shut_down/)

### Inferences
- Our transactions already arrive as "finished batches with declared read-set assertions". That is the Fauna model (execute elsewhere, log reads and writes, validate deterministically at the log position), not the original Calvin model (log inputs, execute after ordering). So our step-2 executors do not need OLLP or ordered locks. Each executor evaluates the assertions on its own key range at the log position. The commit/abort decision is a deterministic function of the log prefix, so every executor reaches the same verdict without 2PC.
- The one cross-range problem left is an assertion on range A combined with writes on range B. Calvin's answer fits directly: the passive owner (A) pushes its assertion result to the active owner (B). Because the result is deterministic, B could alternatively wait for A's published "validated up to position p" watermark.
- Calvin's latency floor is the epoch length (10 ms) plus input replication. Our batches are size- or time-bounded and need the same adaptive batching that FDB uses.
- Fauna's failure does not show that Calvin-style ordering fails technically. The only primary reason given is capital intensity of a global managed service. Lesson for us: global multi-region consensus on every write is expensive to run. Our per-database, single-region quorum avoids that cost.

### Gaps
- I found no first-party post-mortem or technical retrospective on Fauna's architecture after shutdown. Whether the open-source release happened (after May 2025) was not verified.
- Calvin's exact latency numbers per replication mode were in a figure I could not read numerically.
- The full text of Fauna's DTE blog timed out.

---

## 3. Deterministic and batched execution inside one node (step 1): Bohm and Aria

### Takeaway
Bohm shows that, given a log of transactions with known write-sets, a partitioned concurrency-control phase can pre-create version placeholders and let execution threads run in parallel without read tracking. It reached ~2M txn/s on one multicore box. Aria removes the known-sets requirement. It executes a whole batch against one snapshot, then decides commits deterministically using reservation tables and WAW/RAW rules, with deterministic reordering. Aria's weak points are stragglers in a batch and WAW-heavy workloads, which need a fallback phase.

### Cited Findings
- Bohm splits work into two phases. First, concurrency-control threads each own a partition of records, scan the transaction log, and for each write create a placeholder version linked to the previous one. Then execution threads fill in the placeholders and read the correct version by following version chains. Reads never block writes and need no bookkeeping. It is pessimistic (no validation aborts). It requires "entire transactions with deducible write-sets in advance". It scales linearly to ~20M record accesses/s — [Bohm VLDB'15](https://www.vldb.org/pvldb/vol8/p1190-faleiro.pdf)
- Because records are partitioned among CC threads, "there is no contention in the concurrency control phase", and hot-record versions are written by a single thread, avoiding cache-coherence traffic — [Bohm VLDB'15](https://www.vldb.org/pvldb/vol8/p1190-faleiro.pdf)
- Aria: "first executes a batch of transactions against the same database snapshot in an execution phase, and then deterministically (without communication between replicas) chooses those that should commit … in a commit phase". Transactions reserve writes in a table, and the smallest TID wins. Commit is decided from WAW and RAW dependencies on earlier transactions. Deterministic reordering turns RAW dependencies into WAR so that more transactions commit. A fallback phase re-runs WAW-aborted transactions following dependencies — [Aria VLDB'20](https://www2.cs.arizona.edu/~caolei/papers/Aria.pdf)
- Aria results: "up to a factor of two" over nondeterministic and deterministic baselines on YCSB and TPC-C on 8 nodes. Batch sizes were 1K (YCSB) and 500 (TPC-C) on a single node, and 80K and 4K multi-node. Straggler sensitivity: one 20 ms straggler in a 1K batch causes ~81% slowdown; with the same total delay spread over >100 transactions the slowdown is <20% — [Aria VLDB'20](https://www2.cs.arizona.edu/~caolei/papers/Aria.pdf)

### Inferences
- Our holder's step 1 maps almost exactly onto Bohm-style range partitioning. Write-sets are known, because transactions arrive finished, and assertions are read predicates. Partition keys among K validator threads. Each thread checks ASSERT NOT EXISTS against its partition's state plus earlier writes in the same batch, in batch order. Results combine deterministically. This keeps a single total order (the batch position) while parallelizing work.
- Aria's batch-snapshot approach also fits. Validate all assertions in a 4,096-record batch against the pre-batch snapshot, then resolve intra-batch conflicts by position. The straggler result argues for bounding the work per transaction inside a batch.

### Gaps
- I did not retrieve PWV (Faleiro et al.) or later deterministic systems (e.g., Caracal, Lotus) for comparison.

---

## 4. FoundationDB: role separation, range-partitioned resolvers, epoch recovery, simulation

### Takeaway
FDB is the closest proven blueprint for splitting our holder's roles. The singleton Sequencer issues read and commit versions. Stateless Proxies batch. Range-partitioned Resolvers run OCC on key ranges with a 5 s MVCC window. LogServers make the log durable, and StorageServers pull the log asynchronously. Recovery is a generation change: lock the coordinated state, stop the old LogServers, compute the recovery version from their KCV/DV, recruit a new generation. It takes seconds and is not bounded by data size. Deterministic simulation is what made the system and its rewrites trustworthy.

### Cited Findings
- Commit path: the client gets a read version (Proxy→Sequencer), reads from StorageServers, and buffers writes. At commit it sends the read and write key ranges to a Proxy. The Proxy (1) gets a commit version from the Sequencer, (2) sends to range-partitioned Resolvers for read-write conflict checks, (3) sends to LogServers. The transaction is committed when all designated LogServers reply. The Proxy then reports to the Sequencer so later read versions follow the commit — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Resolvers keep recently modified key ranges with their commit versions (a "version-augmented probabilistic SkipList"). They check a transaction's read ranges against writes of concurrent committed transactions (which prevents phantoms), then add its write ranges. The commit version is chosen before conflict detection, unlike write-snapshot isolation, so version assignment and conflict detection can be batched. A drawback: a resolver may record writes of transactions that another resolver aborts, causing false positives, which are bounded by the 5 s MVCC window. Resolver key ranges are rebalanced dynamically — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- OCC suits FDB's workload: conflict rate is "less than 1%", and 0.73% averaged over a month in CloudKit — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Logging: the Proxy tags each mutation with the StorageServer tags, and sends it to the preferred LogServers plus enough others to meet replication. Other LogServers get an empty body, so all LogServers see every version. Headers carry LSN, previous LSN and the Proxy's known committed version (KCV). StorageServers pull from LogServers "before they are durable", off the commit path. The production 99.9th percentile of the average and maximum SS lag was 3.96 ms and 208.6 ms — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Recovery / epochs: if any Proxy, Resolver or LogServer fails, or the configuration changes, the Sequencer terminates. The ClusterController recruits a new Sequencer, and each such generation is an epoch. The new Sequencer reads the previous configuration from the Coordinators (a disk Paxos group) and locks it. It stops the old LogServers and recruits new Proxies, Resolvers and LogServers. It computes the Recovery Version from the old LogServers' DVs and KCVs: PEV = max KCV, RV = min DV over a quorum. It copies the log between them to the new LogServers, discards data after RV, writes the new configuration to the Coordinators, and accepts commits. There is no checkpoint and no redo or undo replay; StorageServers replay asynchronously — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Measured recovery: reconfiguration times have a median of 3.08 s and p90 of 5.28 s, "not bounded by the data or transaction log size". A production cluster had one recovery in August 2020, taking 8.61 s ("five 9s"). The same production cluster has average and p99.9 read latencies of ~1 ms and 19 ms, and commit latencies of ~22 ms and 281 ms (multi-DC with a satellite) — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Lesson from the 5 s MVCC window: it limits Resolver and SS memory and transaction length. Long jobs are split into smaller transactions, and exceeding the window "often exposes inefficiency in the application" — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Lesson on architecture: later gains came from splitting roles further, such as DataDistributor and Ratekeeper out of the Sequencer, and GRV proxies apart from commit proxies — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Simulation: the real code runs in a deterministic discrete-event simulator in which network, disk, time and RNG are abstracted. Flow, an actor extension of C++, makes this possible, with one process per core and no threads. Faults injected include machine, rack and DC failures, network partitions, corruption of unsynced writes on reboot, and randomized timing. "Buggification" points, swarm testing (random cluster, workload, fault and tuning parameters per run) and TEST() coverage macros are used. Bugs found in the wild are first reproduced in simulation. The paper cites more than 0.5M disk-years in CloudKit "without a single data corruption event" — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)

### Inferences
- Directly borrowable for us:
  - **Range-partitioned assertion checking**: our ASSERT NOT EXISTS is a read-conflict range, and our validation is FDB resolution done deterministically in log order rather than by OCC.
  - **Committed-version watermarks** (KCV/DV) piggybacked on appends, so recovery can compute RV from a quorum.
  - **Seal-and-recruit epochs** rather than repairing in place.
  - **Readers pulling the log asynchronously**, so durability is decoupled from apply.
  - **Simulation-first testing** of holder, keepers and recovery.
- Difference: in FDB, any failure triggers a full transaction-system epoch change, taking seconds. Our live ensemble reconfiguration without a new epoch is more ambitious; Delos and BookKeeper are the precedents for that (sections 5 and 6).
- FDB keeps the sequencer as a singleton and scales everything else. That supports our step 2, where the "thin sequencer" stays single and executors scale by range.

### Gaps
- The paper gives no CPU-hours of simulation or bug-discovery-rate numbers in the parts I read.

---

## 5. Delos: virtual log over swappable loglets, sealing, reconfiguration; Log-structured Protocols

### Takeaway
Delos's VirtualLog and Loglet split is almost exactly our `Loglet` trait. The lesson is to keep each Loglet minimal: a static configuration, no leader election, no reconfiguration, only a highly available `seal`. All reconfiguration lives in the VirtualLog, as a chain of loglet segments stored in a MetaStore. That enabled production swaps (ZK→Native, 10× latency improvement), converged/disaggregated switches and cold-storage segments. Reconfigurations take tens of ms and happen often (98 in one month on one cluster).

### Cited Findings
- Loglet requirements are "minimal": a totally ordered, durable shared log that "can operate within a static configuration". It need not support membership changes or leader election, and appends need not be highly available. It must provide "a highly available seal command that prevents new appends from being successfully acknowledged" — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- NativeLoglet: a sequencer plus LogServers. It "becomes unavailable for appends if the sequencer fails". `seal` "sets a bit on a quorum of servers". `checkTail` is a compact state machine for seal status and global tail. Reads need no quorum (locate any copy of a committed entry). It took "just under 4 months to implement and deploy" production-quality — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- VirtualLog = client library + MetaStore holding the chain (e.g., `[0→A, 100→B, …]`). The MetaStore started as a single ZooKeeper key; it later became an embedded MetaStore built with Lamport's sequence-of-Paxos-instances construction. Reconfiguration triggers: planned operator changes (Loglet upgrades); `reconfigTruncate` after a prefix trim drops the first sealed loglet; and Loglets without their own failover detecting failure and calling `reconfigExtend`. "An old chain only has to be sealed if it conflicts with a newer chain" — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Loglets in production: ZKLoglet, LogDeviceLoglet, BackupLoglet (an HDFS-like cold store that gives "seemingly infinite capacity" and point-in-time restore), NativeLoglet, and StripedLoglet (~300 lines of code, "consists entirely of invocations on the underlying Loglets"). A StripedLoglet "has to be sealed as a whole … even if only one of its stripes needs to be changed"; selective stripe sealing was future work — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Position subtlety: LogDevice "embeds an epoch number … within the log position, so that positions are typically contiguous but can skip forward if an internal reconfiguration takes place" — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Timeline: Delos reached production in 8 months on ZKLoglet. It went live with NativeLoglet for the first time on 2 April 2019, about 4 months later, with no downtime and a 10× p99 improvement for multi-gets and indexed queries and 5× for multi-puts. At publication it had been in production more than 18 months and processed >1.8B transactions/day — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Overheads: virtualization adds 100–150 µs to p99 for append and checkTail (async Future API) and a few µs for readNext. Reconfigurations take "10s of ms". `reconfigTruncate` (no seal) is faster than `reconfigExtend`. Most reconfigurations come from continuous deployment and host preemption; "actual failures constitute a small percentage". One cluster saw 98 reconfigurations in 1 month — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Converged vs disaggregated: on production hardware with shared SSDs, NativeLoglet latency rises at 15K puts/s because the log and the database contend. LDLoglet on 5 other machines reaches 150K ops/s (10×, partly from 2× the hardware) under a 15 ms p99. On dedicated-NVMe hardware the gain is 33% (139K→190K ops/s). A live switch from NativeLoglet to LDLoglet under a load jump brought p99 from >1 s back under 15 ms. Delos+NativeLoglet reached ~26K puts/s against ZooKeeper's >30K (RocksDB vs in-memory); an in-memory variant reached 40K — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- Log-structured Protocols (SOSP 2021): the state machine above the log is a stack of "engines", like a protocol stack. 2 production databases were built using 9 log-structured protocols. Leasing and batching engines improved latency by up to 100× and throughput by up to 2× (abstract claim). Example stacks: DelosTable = base + ViewTracking; Zelos (ZooKeeper API) adds LogBackup and SessionOrdering; Zelos2 adds Batching — [Unpaywall/ACM record](https://unpaywall.org/10.1145%2F3477132.3483544); [Murat, 2021](https://muratbuffalo.blogspot.com/2021/10/log-structured-protocols-in-delos-sosp21.html)

### Inferences
- Our `Loglet` trait should demand only append, checkTail, readNext and an HA seal. Our "live ensemble reconfiguration without a new epoch" is functionality Delos deliberately moved **out** of the Loglet and into the VirtualLog (seal + extend the chain, tens of ms). That makes our in-epoch membership change the most novel and risky part of Logkeeper. Consider whether a `reconfigExtend`-style segment switch (new segment with the new ensemble, same database epoch semantics at the VirtualLog level) gives the same availability with less protocol surface.
- Our Merkle-chained history should be computed over **virtual** positions, not loglet-internal ones. Otherwise a loglet like LogDevice, whose positions can skip on internal reconfiguration, would break chain contiguity. Recording each segment boundary (start position, loglet ID, seal tail) in the chain makes swaps auditable.
- A BackupLoglet-style cold segment gives point-in-time restore and long retention, which supports audit retention.
- The finding that a StripedLoglet must be sealed as a whole applies directly to our step 3 (striped log): plan for whole-stripe-set seals.

### Gaps
- I did not read the full LSP paper. Engine APIs (propose/apply/postApply/sync) and per-engine numbers are unverified here.

---

## 6. BookKeeper (and LogDevice) fencing and ensemble changes vs Logkeeper

### Takeaway
BookKeeper is the canonical design for "fencing by recovery" and "ensemble change within a log segment". A single writer per ledger; ensemble E, write quorum Qw, ack quorum Qa. On a bookie failure, a new fragment with a replacement starts at the first unacknowledged entry, via CAS on metadata. Fencing marks a ledger IN_RECOVERY, after which the old writer cannot gather Qa. Its subtleties are the warning for us. With Qa<Qw, ensemble changes can leave committed entries under-replicated or even lost, and correct log-level leader change requires fencing the last two ledgers.

### Cited Findings
- E ≥ Qw ≥ Qa. Entry i is written to Qw consecutive bookies starting at `i % E` (striping when Qw<E). It is acknowledged after Qa acks **and** after all lower entries are acknowledged. The ledger tolerates Qa−1 failures. Metadata lives in ZooKeeper with CAS. Ledger states: OPEN, IN_RECOVERY, CLOSED — [BookKeeper protocol](https://bookkeeper.apache.org/docs/development/protocol)
- Ensemble change: the writer picks a replacement bookie and adds a new fragment (e.g., "B1 replaced by B4 starting at entry 12") via a metadata CAS. If the CAS fails and the ledger is no longer OPEN, outstanding writes fail — [BookKeeper protocol](https://bookkeeper.apache.org/docs/development/protocol)
- Fencing: the recoverer sets IN_RECOVERY and sends fence requests to all bookies of the last fragment. Each bookie persists the fence before replying. Fencing completes after (Qw−Qa)+1 responses from each write quorum, so the old writer cannot reach Qa anywhere. A LedgerFenced error is ambiguous: the entry may or may not exist — [BookKeeper protocol](https://bookkeeper.apache.org/docs/development/protocol)
- Recovery: take the highest LAC from (Qw−Qa)+1 replies per write quorum, read forward and re-replicate each entry to full Qw, then CAS to CLOSED with the last entry. Concurrent recoverers converge via CAS — [BookKeeper protocol](https://bookkeeper.apache.org/docs/development/protocol)
- Ledgers to logs: a log is a list of ledgers. A new leader must fence **the last two** ledgers, because the old leader may still write to the second-to-last during a roll. It then creates a new ledger and CAS-writes the list. BookKeeper offers no leader election, and the log itself must enforce a single writer — [BookKeeper protocol](https://bookkeeper.apache.org/docs/development/protocol)
- DistributedLog (Twitter): "with the built-in fencing mechanism in storage layer and metadata updates, DistributedLog doesn't require strict leader election" — [DistributedLog design doc](https://apache.googlesource.com/distributedlog/+/refs/tags/0.3.51-RC0/docs/design/main.rst)
- Jack Vanlightly (8 Dec 2021, TLA+-verified analysis): with AQ<WQ, "a ledger can have multiple blocks of entries that only ever reach Ack Quorum and not Write Quorum". Ensemble changes can make committed entries unreadable or truncated by recovery. Under-replication is found only by an expensive periodic full scan (default weekly). Proposed fixes: remove add ops only at WQ, and pin bookies that hold committed-but-under-replicated entries during ensemble change; close only when no adds are pending; recovery from the start of the last fragment, or a new "Last Add Fully Replicated" marker. In practice "write quorum is best-effort; ack quorum is the minimum guaranteed replication factor" — [Vanlightly 2021](https://jack-vanlightly.com/blog/2021/12/7/tweaking-the-bookkeeper-protocol-guaranteeing-write-quorum)
- LogDevice (Facebook, 31 Aug 2017): one sequencer per log. LSN = (epoch, offset). Each new sequencer gets a new epoch from the epoch store (ZooKeeper), so new LSNs exceed old ones without scanning data. LSNs can have gaps. Copies go to any node in the log's node set, which can be changed via metadata history. Many-to-many rebuilding restores replication at 5–10 GB/s — [Meta Engineering](https://engineering.fb.com/2017/08/31/core-infra/logdevice-a-distributed-data-store-for-logs/)

### Inferences
- Logkeeper's epoch-seal fencing matches BookKeeper fencing and the Delos `seal`. The key check for us is the "fence the last two segments" rule. Any roll or reconfiguration that leaves an older segment writable by the old holder must be included in the seal.
- Our live in-epoch ensemble reconfiguration is the BookKeeper ensemble change. Vanlightly's finding is the exact hazard: never drop a keeper that holds acknowledged entries not yet on the full new quorum. If our ack quorum equals the write quorum (or we track a "fully replicated" watermark), we avoid the hazard. Otherwise we need the pinning rule and a TLA+ model; his spec repo (`bookkeeper-tlaplus`) is a template.
- LAC piggybacked on every entry (BookKeeper) and KCV (FDB) are the same idea. Our append headers should carry the holder's committed watermark so a new holder can find the end of the log from a quorum of keepers.

### Gaps
- I found no first-party Twitter, Salesforce or Pulsar post-mortems on BookKeeper operations in this pass; Salesforce has only a slide deck ([SlideShare](https://www.slideshare.net/salesforceeng/apache-bookkeeper-distributed-store-a-salesforce-use-case)). Pulsar-specific lessons (managed ledger, bookie disk/journal tuning) were not covered.

---

## 7. Scalog, Boki and CORFU: total order over striped durability

### Takeaway
CORFU puts a sequencer on the append path: get a token, then write to the striped storage units. Its throughput limit is the sequencer, about 0.5M/s as reported by Scalog. Scalog reverses the order: write to shard replicas first, then the ordering layer (Paxos plus an aggregator tree) periodically turns per-shard "local cuts" into a "global cut" that assigns the total order. Ordering capacity then scales with the number of shards, not with records, and storage keeps accepting writes while the ordering leader fails over. Boki applies the same cut-vector approach (the "metalog") to serverless and reconfigures by sealing the metalog.

### Cited Findings
- Scalog message flow: (1) the client appends to a shard primary; (2) the primary replicates to backups; (3) servers send local cuts (per-replica counts) to the ordering layer; (4) the ordering layer (Paxos plus aggregators) commits a global cut and sends it to all servers; (5) servers acknowledge clients with the position — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Under Paxos leader failure, "records are temporarily unable to commit", but "storage servers can continue receiving new records", which are committed once ordering resumes. Storage-failure options trade off: Finalize & Add (f+1 replicas, short recovery), Remove & Replace (f+1, long), Mask (2f+1, zero recovery time) — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Reconfiguration: Scalog adds and finalizes shards without a throughput drop. In Corfu, "throughput … ceases for roughly 30 ms because all storage servers must be notified before the new configuration can be used" — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Limitations stated by the authors: Scalog is not suited to "ultra-low latency … highly predictable latency and throughput, or low tail latencies", and "Scalog's design does not address security concerns" — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Reads: 280K records/s from memory (NIC limit); 4.5K records/s at 0.31 ms per random read from disk for finalized shards — [Scalog NSDI'20](https://www.usenix.org/system/files/nsdi20-paper-ding.pdf)
- Boki (SOSP 2021, Jia & Witchel): LogBooks are multiplexed onto physical logs. The metalog "periodically issues cut vectors to form a total order across log shards" (Scalog's protocol). The metalog "decouples the read and write path". Reconfiguration seals the metalog, changes the configuration and starts a new metalog. Reported speedups for serverless workloads are up to 4.2× (SOSP) or 4.7× (later version) — [Boki slides](https://www.cs.utexas.edu/users/witchel/pubs/jia21sosp-boki-slides.pdf); [NSF PAR record](https://par.nsf.gov/biblio/10541621)

### Inferences
- For our step 3, Scalog's "write first, order by cut" model fits signed cuts naturally. Each global cut is a small, periodic, totally ordered record (a vector of per-stripe counts) that a signer can sign and that a Merkle chain can commit to. Each stripe's records can be hashed per stripe, and the cut binds them into the global order. This beats signing every sequencer token (CORFU style).
- The cost is latency: ordering waits for the cut interval (0.1 ms in the paper's setup, more in practice) plus Paxos. Scalog's authors explicitly note poor tail-latency predictability. Our step 2 (single log plus thin sequencer) already gives 10^5+ positions/s. Step 3 is only justified when one keeper ensemble's durability IOPS or bandwidth (or one leader's fan-out) is the limit. Delos's rotating sequencer or StripedLoglet is the cheaper intermediate step.
- Boki's "seal the metalog, start a new one" matches our epoch seal. Ordering-layer reconfiguration can reuse our epoch mechanism.

### Gaps
- I did not obtain primary CORFU/Tango numbers or Boki's metalog throughput figures.
- None of these systems addresses Byzantine or auditable logs. Scalog disclaims security, so signed cuts and Merkle history are our own extension; other researchers on transparency logs may cover this.

---

## 8. Overall mapping to our endgame steps

### Takeaway
The literature supports the staged plan. Step 1 is Bohm/Aria inside the holder. Step 2 is Calvin/Fauna-style: one ordered log, range-owning executors, deterministic validation of declared assertions, no 2PC. FDB's resolvers and recovery serve as the engineering template. Step 3 is Scalog-style cuts, with Delos's StripedLoglet and rotating sequencer as the cheaper bridge. The riskiest piece is not ordering but in-epoch ensemble reconfiguration, which both Delos and BookKeeper show to be subtle.

### Cited Findings
- Batching makes ordering cost per batch, not per transaction (FDB proxies batch and adapt) — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)
- Deterministic validation at log position replaces 2PC (Fauna) — [Fauna 2018](https://fauna.evanweaver.com/consistency-without-clocks-the-fauna-distributed-transaction-protocol/)
- Loglets should be minimal, with reconfiguration in the virtual log (Delos) — [Delos OSDI'20](https://www.usenix.org/system/files/osdi20-balakrishnan.pdf)
- AQ<WQ plus ensemble changes can lose committed entries without extra rules (BookKeeper analysis) — [Vanlightly 2021](https://jack-vanlightly.com/blog/2021/12/7/tweaking-the-bookkeeper-protocol-guaranteeing-write-quorum)
- Deterministic simulation as the correctness backbone (FDB) — [FDB SIGMOD'21](https://www.foundationdb.org/files/fdb-paper.pdf)

### Inferences
- Concrete borrowings, in priority order:
  1. Piggyback committed and durable watermarks (KCV/DV, LAC) on every append for recovery.
  2. Fence the previous **two** segments on a holder change.
  3. Range-partitioned assertion validators (FDB resolvers, Bohm CC threads) in step 1.
  4. Calvin's passive→active forwarding for cross-range assertions in step 2.
  5. Chain or Merkle hashing over virtual positions, with segment and loglet boundaries recorded.
  6. Sign global cuts rather than individual records in step 3.
  7. An FDB-style deterministic simulator plus a TLA+ model for in-epoch reconfiguration.
- Commercial lesson from Fauna: per the company, it failed on capital intensity of running a global service, not on the deterministic design. Keep the design cheap to operate (single-region quorum per database, disaggregation optional, as in Delos).

### Gaps
- I found no published system that combines a Calvin-style deterministic log with a cryptographically signed, auditable history. That pairing appears novel relative to these sources.
