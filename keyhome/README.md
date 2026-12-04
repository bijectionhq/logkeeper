# keyhome

The key home: the one place key material exists. It stores key objects in two
unversioned buckets under `keys/<domain>/`, wraps them under KMS (the `Kms`
trait: `AwsKms` with the `aws` feature, `FileKms`, `MemoryKms`), and serves:

- **Per-segment data keys** (`keyhome::SegmentKeys`, `IDEAL.md` §0.1):
  - Per-pool key-encryption keys (KEK) at `keys/<domain>/kek/<pool>`, wrapped
    under KMS and cached in process memory.
  - Per-segment data keys (`K_S`) at `keys/<domain>/db/<db>/seg/<segment>`
    (each 32 lowercase hex digits; per database since SCALE-v1 S4), written
    create-only and wrapped with AES-256-GCM under the pool's cached KEK (zero
    KMS calls per segment). The envelope records the head version the
    creating genesis attempt's CAS expected (KS-ORPHAN-v1); the AAD binds
    `(pool, db, segment, expected)`.
  - Readers cache unwrapped `K_S` keyed by `(pool, db, segment)` for at most
    `L_KEY` (30 s).
  - `SegmentKeys::list_segment_keys(pool, db)` lists one database's prefix
    only (`KeyBucket::list`), leaves out tombstoned keys and reports each live
    key's recorded version, for orphan collection.
  - Deleting `K_S` overwrites the object with a permanent tombstone in both
    buckets; subsequent reads refuse `SegmentKeyError::Punctured` once any
    cached `K_S` expires after `L_KEY`, and no future `create` can reuse the
    segment id.
  - Implements `logkeeper_contract::segment_keys::SegmentKeys` under the
    `logkeeper` feature.
- **Lineage keys** (`LineageKeys`), **keyrings** (`Keyrings`, `KEYRING_FORMAT = 3`),
  **custody-group keys** (`CustodyKeys`), and **GGM page encryption** (`ggm`, `page`).

## Durability & multi-Region KMS

- The primary bucket decides every conditional write; the secondary follows by
  monotone revision so a slow writer never rolls back a puncture.
- Writes and tombstones acknowledge only once both buckets acknowledge.
- `AwsKms::with_replica` wraps under the primary multi-Region KMS key and
  unwraps under the primary, falling back to the replica (same blob and
  encryption context) on availability errors only — never on access, key-state,
  or integrity refusals.
- `keyhome::secondary_repair_stuck()` exposes the process-wide counter
  `keyhome_secondary_repair_stuck_total` (`keyhome::SECONDARY_REPAIR_STUCK_TOTAL`)
  for Prometheus export.

## Features

- `object-store`: enables `ObjectStoreBucket` (S3 / `object_store`).
- `aws`: enables `AwsKms` (AWS SDK for KMS).
- `logkeeper`: implements `logkeeper_contract::segment_keys::SegmentKeys` for
  `keyhome::SegmentKeys`.

A default build pulls in no AWS SDK.

```toml
keyhome = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["logkeeper", "aws"] }
```
