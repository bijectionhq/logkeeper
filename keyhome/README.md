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
  - Each `K_S` envelope (v3, R88) records the pool whose KEK wraps it; the
    AAD binds it. Envelopes before v3 are refused `Unsupported` (hard cutover).
  - `SegmentKeys::list_segment_keys(db)` takes no pool and lists one database's prefix
    only (`Bucket::list`), leaves out tombstoned keys and reports each live
    key's wrapping pool and recorded version, each authenticated under the KEK
    of the pool its envelope names, for orphan collection across a live move.
  - Deleting `K_S` overwrites the object with a permanent tombstone in both
    buckets; subsequent reads refuse `SegmentKeyError::Punctured` once any
    cached `K_S` expires after `L_KEY`, and no future `create` can reuse the
    segment id.
  - Implements `logkeeper_contract::segment_keys::SegmentKeys` under the
    `logkeeper` feature.
- **Lineage keys** (`LineageKeys`), **keyrings** (`Keyrings`, `KEYRING_FORMAT = 3`),
  **custody-group keys** (`CustodyKeys`), and **GGM page encryption** (`ggm`, `page`).

## Durability & multi-Region KMS

- `KeyHome` exposes `read`, conditional `write`, `settle`, and `tombstone`
  for callers that own their key format. A `StoredKey` used to replace an
  object must come from the same home and path. Both buckets implement
  `logkeeper_proto::Bucket`, which uses the same conditional `Objects` API
  as the head register and keeper directory. Hosted callers use
  `logkeeper_net::S3Objects` with their regional S3 clients.
- The primary bucket decides every conditional write; the secondary follows by
  monotone revision so a slow writer never rolls back a puncture.
- An operation succeeds only once the secondary holds the primary's revision of
  what it changed, or a later one. That holds for a retry that finds its change
  already made, a keyring update that changes nothing, a create that finds the
  object stored, or a repeated retirement: each follows what the primary holds.
  A write whose follow failed is not acknowledged, and its retry finishes it.
- `Keyrings::settle(lineage, name)` brings a keyring's secondary copy up to the
  primary's and answers `Settled::Live` or `Settled::Retired` only once the
  secondary holds it. Every revision keeps every earlier puncture, so an erase
  whose punctures were read in the keyring is complete in the key home once a
  later `settle` succeeds. It needs the primary, refuses `Error::Unavailable` (or
  `Busy`) while either bucket lags or is out of reach, and reads no key material.
- A read falls back to the secondary only while the primary is unreachable. It
  serves a revision at or past every acknowledged one, so it never brings back a
  key whose puncture or tombstone was acknowledged. A destruction still in
  flight, taken by the primary but not yet followed, can be read there until
  its retry or a `settle` finishes it.
- A segment key is sealed only under a pool KEK the secondary holds.
- `AwsKms::with_replica` wraps under the primary multi-Region KMS key and
  unwraps under the primary, falling back to the replica (same blob and
  encryption context) on availability errors only — never on access, key-state,
  or integrity refusals.
- `keyhome::secondary_repair_stuck()` exposes the process-wide counter
  `keyhome_secondary_repair_stuck_total` (`keyhome::SECONDARY_REPAIR_STUCK_TOTAL`)
  for Prometheus export.

## Features

- `aws`: enables `AwsKms` (AWS SDK for KMS).
- `logkeeper`: implements `logkeeper_contract::segment_keys::SegmentKeys` for
  `keyhome::SegmentKeys`.

A default build pulls in no AWS SDK. With `aws`, keyhome still links no AWS
SDK HTTP client or TLS stack: `AwsKms` takes `aws_sdk_kms::Client`s built
over the embedding process's own transport.

```toml
keyhome = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["logkeeper", "aws"] }
```
