# Sharding one database: requirements for the design pass

2026-12-05. This is the only design input for the blind designers. It states **what** the system must do, never **how**. It adds to `endgame-ideal/REQUIREMENTS.md` (`/Users/sachaichbiah/endgame-ideal/REQUIREMENTS.md`), which still holds in full.

## The question

Today one database has one writer process and one log, so its write throughput is bounded by one machine. Design the platonic ideal of **one database whose writes are spread over N shards**, where the system we run is the case **`n_shards = 1`**:
- one design, one set of laws, one set of formats, valid for every N;
- N = 1 is not a special mode. It is the base case of the same design, and it must cost exactly what today's single-writer system costs;
- going from N = 1 to N = 2 (and back) must be cheap, online and safe.

The owner intends to build the design's foundations now, during a hard cutover with no production data, and to turn on N > 1 only when a tenant needs it. Judge in the abstract, but runtime cost counts and so does how much of today's verified Logkeeper you would have to reopen.

## Requirements

1. **One database, one history.** For every N, a database keeps one totally ordered history. Every guarantee in `endgame-ideal/REQUIREMENTS.md` holds unchanged:
   - linearizable fresh reads;
   - exact reads at any past point inside the history window, from any node of the pool;
   - ordered, resumable change feeds;
   - forks and in-place restore at any point inside the window, copying nothing;
   - erasure of entities everywhere within the legal deadline;
   - scale to zero, isolation by pool and domain, serving without a control plane;
   - no safety property depends on a clock.
2. **Strict serializability.** If transaction T1 is acknowledged before T2 starts, T2 follows T1 in the history, whichever shards they touch.
3. **N = 1 costs nothing extra.** At N = 1 there is no extra network hop, no extra keeper round, no extra object written, and the same memory bound as today. The on-disk and on-log formats may carry a few bytes of framing for N, nothing more.
4. **Throughput scales with N for partitionable work.** A transaction whose reads and writes stay inside one shard costs about what it costs today and never aborts because of concurrency. Aggregate write throughput grows roughly linearly with N for such transactions, up to well beyond one machine (the target is 10^5–10^6 write transactions per second for one database).
5. **Transactions across shards are allowed and correct.** They may cost more (state how much: rounds, stalls, aborts). Whether they may abort is a design choice to justify.
6. **Switching N is one online act.** Splitting or merging shards needs no data copy, keeps the database available (a pause of about one storage round trip is acceptable), and is safe under crashes at any step.
7. **Failures.** The failure of one shard's process affects that shard for about one failure-detection interval, or less. State what happens to transactions in flight and to the rest of the database. Failover of the whole database stays as fast as today.
8. **Scale to zero is unchanged.** A parked database costs its bytes plus a small constant, whatever N it had when awake.
9. **Bounded memory.** Each process's memory stays bounded by configuration.
10. **Global state.** Some state is global by nature: schema and definitions, custody groups, erase requests, idempotency receipts for client retries, the write-batch history read by change feeds, derived structures ("stores") with their own writer fences, unique constraints and secondary indexes. Say where each lives and how it stays correct for every N.
11. **Data model.** Say how keys map to shards, what the application must declare (if anything), and what happens to tables that declare nothing.
12. **Time.** The engine is bitemporal: every row version has a system time and a valid time, and some decisions read time (expiry, timed transactions, defaults such as "valid from now"). Say who assigns system time and positions, when, and how a decision that depends on time stays deterministic and correct for every N.
13. **Verification.** Say which laws are new, which existing laws change, and how one proves that N = 1 behaves exactly like today's system.

## The current system (read it; it is the baseline you design from)

- Logkeeper's adopted specification: `docs/endgame/SPEC.md` (one head register per database decided by compare-and-set, hot segments on three keepers, a `Writer` capability, batch seals with a hash chain, `Checkpoint`, `RootBasis`, one reader rule), with `HEADS-v1.md`, `SCALE-v1.md`, `API-v1.md` and `CONTRACT.md` in the same folder. Paths are under `/Users/sachaichbiah/code/logkeeper/.claude/worktrees/shard-v1-design/`.
- The IDEAL design it implements: `/Users/sachaichbiah/endgame-ideal/IDEAL.md` and `REQUIREMENTS.md`.
- RTDB, the database engine: `/Users/sachaichbiah/code/rtdb`. Start with `dev/doc/bounded-writer-design.md`, `dev/doc/ideal-cutover.md`, `dev/doc/crate-graph-target.md`, and the write path in `rust/crates/writer/src/multi/pipeline.rs`, `rust/crates/tx`, `rust/crates/resolve`, `rust/crates/fold`.
- Prior notes on scaling one database: `docs/design-issues-2026-12-02.md` §D11 (in the Logkeeper tree above).

Ground your design in what exists: cite files and line numbers where your design depends on today's code, and say what it reuses, changes or deletes.
