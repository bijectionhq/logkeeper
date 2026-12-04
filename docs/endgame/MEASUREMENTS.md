# Logkeeper IDEAL §0 Measurements

**Date:** 2026-12-04  
**Commit:** `87bd3643` + `log-measure` harness  
**Machine:** Apple M6 (12 cores, 24 GiB RAM), macOS `Darwin 27.0.0` (arm64, Apple NVMe SSD), `rustc 1.99.0 (b940084d7 2026-09-28)` (`--release`)

---

## IDEAL §0 Measurement Harness (`verification/measure/log_measure.rs`)

`verification/measure/log_measure.rs` (`cargo run --release --features key-home --example log-measure`) drives:

- **3 live mTLS keeper servers** (`transport::Config::serve`) on loopback (`127.0.0.1`), 3 distinct zones (`z1`, `z2`, `z3`), full mTLS `{cell, pool, node}` certificate verification, and production `SyncMode::Full` (`F_FULLFSYNC` on Apple platforms) to `segments.wal` on local NVMe.
- **Real `keyhome::SegmentKeys`** over a dual-bucket unversioned `KeyHome` (both `FileKeyBucket` + `FileKms` on disk and `MemoryKeyBucket` + `MemoryKms` to isolate key-home I/O from keeper WAL I/O), with the pool KEK cached per node (**0 KMS calls per segment**).
- **`MemoryRegisters`** for the `head` CAS register (zero network RTT; see production notes below).
- **20-op warmup** before timing each case (`append` n=200, `fresh` n=300, `reseal` and `drop_segment` n=50).

### 1. Dual `FileKeyBucket` + `FileKms` KeyHome (`SyncMode::Full`, 3 live mTLS keepers on loopback)

| Operation | Samples | p50 | p95 | p99 | max | Throughput |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Append, 1 rec × 256 B (1 quorum RTT) | 200 | 10.94 ms | 14.05 ms | 16.01 ms | 17.34 ms | 92.8 ops/s |
| Append, 1 rec × 4 KiB (1 quorum RTT) | 200 | 11.00 ms | 13.02 ms | 15.04 ms | 18.12 ms | 92.9 ops/s |
| Append, 32 recs × 256 B (8 KiB batch) | 200 | 10.96 ms | 14.12 ms | 15.27 ms | 17.18 ms | 95.3 batches/s (3,050 rec/s) |
| Fresh read (`Log::fresh`: head GET + 1 quorum `Query` RTT) | 300 | 173.4 µs | 700.8 µs | 1.43 ms | 4.50 ms | 3,553.8 ops/s |
| Segment roll (`Log::reseal`: fence + parallel `K_S` create + 3× genesis + CAS) | 50 | 32.72 ms | 48.44 ms | 69.55 ms | 69.55 ms | 29.5 ops/s |
| Segment drop (`Log::drop_segment`: `admit_drop` + `Checkpoint::verify` + `K_S` tombstone + 3× `Drop`) | 50 | 19.34 ms | 31.71 ms | 35.79 ms | 35.79 ms | 48.9 ops/s |

### 2. `MemoryKeyBucket` + `MemoryKms` KeyHome (`SyncMode::Full`, 3 live mTLS keepers on loopback)

Isolates keeper mTLS + WAL `F_FULLFSYNC` + crypto cost from local disk `KeyHome` I/O:

| Operation | Samples | p50 | p95 | p99 | max | Throughput |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Append, 1 rec × 256 B (1 quorum RTT) | 200 | 11.02 ms | 13.29 ms | 14.28 ms | 16.21 ms | 92.1 ops/s |
| Append, 1 rec × 4 KiB (1 quorum RTT) | 200 | 10.99 ms | 12.18 ms | 14.42 ms | 17.51 ms | 93.0 ops/s |
| Append, 32 recs × 256 B (8 KiB batch) | 200 | 10.98 ms | 13.34 ms | 17.08 ms | 22.13 ms | 92.4 batches/s (2,957 rec/s) |
| Fresh read (`Log::fresh`: head GET + 1 quorum `Query` RTT) | 300 | 153.6 µs | 340.2 µs | 660.5 µs | 3.93 ms | 5,147.9 ops/s |
| Segment roll (`Log::reseal`: fence + parallel `K_S` create + 3× genesis + CAS) | 50 | 22.19 ms | 29.91 ms | 73.05 ms | 73.05 ms | 44.0 ops/s |
| Segment drop (`Log::drop_segment`: `admit_drop` + `Checkpoint::verify` + `K_S` tombstone + 3× `Drop`) | 50 | 10.18 ms | 12.42 ms | 13.23 ms | 13.23 ms | 104.7 ops/s |

---

## Takeaways & Production Extrapolation

1. **Per-record crypto overhead is negligible (< 0.1 ms even for 32-record batches).** 1×256 B, 1×4 KiB, and 32×256 B appends all land at ~10.95 ms p50 because all three local keepers serialize their `F_FULLFSYNC` NVMe cache flushes onto the same Apple M6 SSD (~10–11 ms per flush round). On Linux hosts with separate local NVMe drives per zone (where `fsync` is ~0.2–0.5 ms), within-zone / cross-zone append latency is bounded by 1 quorum network RTT (~0.5–2 ms) + local NVMe `fsync`.
2. **Fresh read costs 1 mTLS quorum RTT with zero disk writes:** ~154–173 µs p50 locally. In production, add 1 S3 head GET (when not reusing a `Hot` segment handle via `Log::query`) plus 1 keeper quorum RTT.
3. **Segment roll (`reseal`) costs 2 keeper WAL rounds (`Fence` + `Genesis`) in parallel with `K_S` creation + 1 head CAS:** 22.19 ms p50 for the two keeper `F_FULLFSYNC` rounds (`MemoryKeyBucket`), plus ~10.5 ms when the two local `FileKeyBucket` writes contend on the same SSD. In production, the `K_S` dual-bucket S3 PUT runs in parallel with keeper genesis (zero KMS calls per segment), followed by one S3 conditional PUT (~10–30 ms).
4. **Segment drop (`drop_segment`) is fail-closed in two sequential steps:** ~9.2 ms for the dual-bucket `K_S` tombstone (`RKX1`) followed by ~10.2 ms for the 3× keeper `Drop` WAL tombstone (19.34 ms p50 combined on local NVMe).

---

## Fault-Injection Chaos Campaign (`tests/chaos_log.rs`)

**Date:** 2026-12-04  
**Command:** `CARGO_INCREMENTAL=0 LOGKEEPER_CHAOS_SEEDS=1000000 cargo test --release --locked --features key-home --test chaos_log -- --nocapture`  
**Machine:** Apple M6 (12 cores, 24 GiB RAM), macOS `Darwin 27.0.0` (arm64), `rustc 1.99.0` (`--release`)

Drives real `Log` clients against real `Segments` keeper state machines (`MemoryKeepers`, alternating 3-keeper and 6-keeper 3-zone clusters), a fault-injecting head register (`ChaosRegisters`), and the real `keyhome::KeyHome` + `keyhome::SegmentKeys` over dual fault-injecting buckets and KMS through:
- keeper crashes, restarts with and without single-keeper WAL loss, asymmetric partitions, delays, negative/positive clock skews, paused/stale writers resuming after successor fencing, concurrent reseal/handover races, checkpoints, trim, drop, write-free `witness`, and two-keeper permanent declared loss;
- **(a) head register faults:** ambiguous CAS (both write-succeeded-then-errored and write-failed-then-errored), transient 5xx on GET/PUT, and S3 strong read-after-write consistency verification;
- **(b) key-home faults:** `K_S` create failures and ambiguous create timeouts before Hot CAS, `K_S` delete failures mid-drop (direct and via secondary key-bucket failure: fail-closed + retry), KMS unavailable (cached pool KEK keeps serving; fresh uncached client refuses), and secondary key-bucket outages (reads fall back to primary; writes/deletes fail closed);
- **(c) parked databases:** park (`Hot -> Cold`), wake on another node, and stale pre-park writer resume;
- **(d) fork & reroot bases:** `RootBasis::Fork { parent, cap }`, `RootBasis::Reroot { prev, leaves }`, and `RootBasis::Lost` with `durable` equal to the birth basis (`Empty` or `Fork`) for never-flushed databases.

Checks all 8 invariants on every seed: (I1) durability unless declared loss, (I2) linearizable fresh reads (`log_history::check` + direct), (I3) single writer per segment, (I4) verified `Checkpoint` byte fidelity against keeper ciphertext WALs, (I5) dropped `K_S` deletion + `Punctured` reads, (I6) per-keeper witness monotonicity, (I7) no `K_S` of any ever-head segment deleted before a covering verified `Checkpoint` exists, (I8) single head per version / no ambiguous-CAS split.

| Metric | Count (seeds `0..1,000,000`) |
| --- | ---: |
| Seeds verified (0 violations) | 1,000,000 (716.31 s, 1,396.0 seeds/s) |
| Acknowledged appends verified durable | 4,342,632 |
| Linearizable fresh reads (`log_history::check` + direct) | 2,042,645 |
| Winning seals / handovers | 3,279,881 |
| Concurrent seal / handover races | 3,025,126 |
| Stale / paused / pre-park writer resume attempts | 2,192,548 |
| Keeper crashes & WAL-preserving restarts | 1,337,415 |
| Single-keeper WAL wipes (`restart_without_wal`) | 90,971 |
| Asymmetric link partitions injected | 755,602 |
| Verified `Checkpoint`s checked against keeper ciphertext WALs | 2,653,890 |
| Dropped segments (`K_S` deleted + `Punctured` read verified) | 716,015 |
| Write-free `witness` rounds (per-keeper monotonicity verified) | 2,318,247 |
| Two-keeper declared losses (`RootBasis::Lost`) | 73,782 |
| Head register ambiguous CAS (write succeeded, reply lost) | 504,822 |
| Head register ambiguous CAS (write failed, reply lost) | 504,315 |
| Head register transient 5xx faults (GET / PUT) | 755,644 |
| `K_S` create failures & ambiguous create timeouts | 646,785 |
| Mid-drop `K_S` delete fail-closed + retry checks | 392,158 |
| KMS unavailable outages (cached KEK served; uncached refused) | 503,225 |
| Secondary key-bucket outages (primary read OK; write/drop refused) | 503,702 |
| Park → wake-on-other-node + stale pre-park writer sequences | 483,867 |
| Fork children (`RootBasis::Fork { parent, cap }`) verified | 321,944 |
| Cold reroots (`RootBasis::Reroot { prev, leaves }`) verified | 241,489 |
| Never-flushed birth-basis losses (`Empty` & `Fork`) verified | 200,802 |

### Violations found and fixed during the initial 15,000-seed campaign (0 further violations in 1,000,000 seeds)

1. **Seed 42 (`85bf1e57`):** `Log::trim` trimmed ahead of a lagging or offline keeper, allowing the two ahead keepers to reclaim `(m, through]` while the third keeper was at `accepted = m`; a subsequent single-keeper WAL loss left the lagging keeper unrepairable (`Trimmed`). Fixed by bounding `Log::trim` to `min(coverage.through, min_accepted)` across all three members.
2. **Seed 0 (`a6a8e989`):** `Log::read` on a dropped segment whose successor was also dropped returned `Err(LogError::Fenced)` when `recorded_end` could not walk past the tombstoned successor. Fixed to check `segment_keys.get` for `SegmentKeyError::Punctured` before returning `LogError::Fenced`.
3. **Seed 561 (`b4164b5f`):** `Log::drop_segment` returned `Err(LogError::NotFenced)` **after** permanently deleting `K_S` when a lagging minority keeper had missed the earlier quorum fence while offline. Fixed to treat lagging-keeper `NotFenced` on `Drop` as hygiene (fencing + dropping that minority keeper and returning `Ok(())` once `admit_drop` and `K_S` deletion succeeded), and hardened `Log::drop_orphans` to fail closed on incomplete predecessor walks.

---

## Fuzz Campaign (`fuzz/fuzz_targets/segment_request.rs`)

**Date:** 2026-12-04  
**Command:** `ASAN_OPTIONS=symbolize=0 fuzz/target/aarch64-apple-darwin/release/segment_request fuzz/corpus/segment_request -print_funcs=0 -max_total_time=600 -print_final_stats=1`  
**Toolchain:** `nightly-2026-06-28-aarch64-apple-darwin` (ASan + `sancov`, 45 seeded inputs)

- **Runs:** 2,861,954 in 601 s (4,761 exec/s avg)
- **Coverage:** `cov: 1959`, `ft: 6233`, 2,823 new corpus units (reduced corpus: 703 inputs / 562 KB), peak RSS 475 MB
- **Findings:** 0 crashes, 0 timeouts, 0 ASan errors
