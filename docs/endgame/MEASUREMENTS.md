# Logkeeper IDEAL §0 Measurements

**Date:** 2026-12-04  
**Commit:** `87bd3643` + `log-measure` harness  
**Machine:** Apple M6 (12 cores, 24 GiB RAM), macOS `Darwin 27.0.0` (arm64, Apple NVMe SSD), `rustc 1.99.0 (b940084d7 2026-09-28)` (`--release`)

---

## Status of `verification/measure/main.rs` (`stream-measure`)

The legacy `verification/measure/main.rs` (`stream-measure`) harness **cannot compile or run locally** against `main`:

- It imports `logkeeper::stream::{transport::{Credentials, TcpTransport}, wire::KeeperId}` and client role SANs (`urn:logkeeper:client:writer`), which belonged to the pre-§0 fixed-slot keeper transport deleted during the IDEAL §0 hard cutover.
- Its `[[example]]` entry is intentionally disabled in `Cargo.toml` (`# stream-measure (verification/measure/main.rs) drove the fixed-slot legacy transport; it returns once restated over Keepers`).

---

## IDEAL §0 Local Measurement Harness (`verification/measure/log_measure.rs`)

To measure the shipped IDEAL §0 stack locally, `verification/measure/log_measure.rs` (`cargo run --release --features key-home --example log-measure`) drives:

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
