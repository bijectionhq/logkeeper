# Logkeeper Implementation Map (IDEAL §0)

Maps every crate, module, test suite, and deployment asset in this repository
to [SPEC.md](SPEC.md) and [CONTRACT.md](CONTRACT.md).

---

## 1. Workspace Layout

| Crate / Directory | Package Name | Role |
| --- | --- | --- |
| `contract/` | `logkeeper-contract` | Consumer contract (`LogApi`, `Head`, `SegmentGenesis`, `SegmentHeader`, `Checkpoint`, `RootBasis`, `SignKind`, `SegmentKeys`, payload sealing, `MemoryLog`, conformance suite) |
| `contract/replay/` | `contract-check` | Standalone conformance history export verifier (`log_history::VERSION = 14`) |
| `keyhome/` | `keyhome` | Dual-bucket key home: per-segment data keys (`SegmentKeys`), pool KEKs, lineage keys, keyrings (`KEYRING_FORMAT = 3`), custody-group keys, GGM page encryption, AWS KMS multi-Region client |
| `history/` | `logkeeper-history` | `InclusionProof` (`PROOF_TAG = logkeeper/proof/v13\0`, fork-only descent `D_FORK = 8`) and kernel identity types |
| `.` (root) | `logkeeper` | The client: production `Log`, S3 head registers, keeper-hint listing and placement, recovery pacing, `TransportPort` (never links the keeper or the server) |
| `keeper/` | `logkeeper-keeper` | The keeper core: ciphertext-only `Segments` state machine (`core`), its WAL `SegmentStore` and `SyncMode` (`store`) |
| `server/` | `logkeeper-server` | The `logkeeper keeper` binary: `Config`, `Config::serve`, hint publishing, Prometheus exporter |
| `fuzz/` | `logkeeper-fuzz` | `cargo-fuzz` harness for `SegRequest` / `keeper` (excluded from workspace) |
| `deploy/` | — | Keeper multi-arch container image, Terraform `logkeeper-cluster` module, Prometheus alerts, Grafana dashboard, config rendering tests |
| `verification/` | — | Formal verification models (Lean §0 theorems, Verus, TLA+) |

---

## 2. Module Map

### `logkeeper-contract` (`contract/src/`)
- `segment_keys.rs` — `SegmentKeys` trait, `MemorySegmentKeys`, `Key32` (zeroized),
  `SegmentKey`, `SegmentKeyError`, `L_KEY` (30 s), `D_SEG` (24 h),
  `MAX_SEGMENT_RECORDS` (`2^30`), `PAYLOAD_TAG`, `kek_path`, `segment_key_path`,
  `payload_aad`, `seal_record_payload`, `seal_record_payload_with_nonce`,
  `open_record_payload`, `ciphertext_leaf`, `sealed_masking`, `roll_due`.
- `next/log/keys.rs` — closed `SignKind::{Batch, Checkpoint, Fenced, Attestation, Witness}`,
  `Signer::sign(kind, bytes)`, `signed_bytes`, `verify_signature`.
- `next/log/identity.rs` — `IdentitySigner::sign(kind, bytes)`,
  `IdentityVerifier`, `IdentitySignature`, `TestIdentities`.
- `next/log/mod.rs` — `LOG_FORMAT = 14`, `SegmentHeader`, `SegmentGenesis`,
  `SegmentRef`, `Checkpoint`, `CheckpointEvidence::{Committed, Sealed}`,
  `CheckpointError`, `Checkpoint::verify` / `verify_evidence`, `fork_chain`,
  `DurablePoint`, 5-variant `RootBasis`, `Predecessor`, `Head`, `HeadRecord`,
  `Next`, `Appended`, `TimeWitness`, `SignedWitness` (`SignKind::Witness`
  over `cell ‖ keeper ‖ zone ‖ at_us ‖ nonce`), `Witnessed` (+ `check`),
  `Page`, `Query`, `Answer`, `Fresh`, `Feed`, `LogApi` (incl. `witness`),
  `drop_admitted`, `check_drop`, `admit_drop`, `feed_via`.
- `next/log/reference.rs` (now `testkit/src/reference.rs`) — `MemoryLog` & `MemoryLogWorld` (in-memory reference
  implementation with per-segment keys, `D_seg` / `max_segment_records` rolling,
  guarded `drop_segment`, and `witness` signed by the three test keepers).
- `conformance/log.rs` (now `testkit/src/conformance/log.rs`) — `check_log` conformance suite run against both
  `MemoryLog` and real `Log`.
- `conformance/log_history.rs` (now `testkit/src/conformance/`) — deterministic history export & linearizability
  checker (`VERSION = 14`).

### `keyhome` (`keyhome/src/`)
- `segment.rs` — `SegmentKeys`: cached per-pool KEK (`keys/<domain>/kek/<pool>`),
  create-only per-segment key (`keys/<domain>/seg/<segment>`), AES-256-GCM
  wrapping with `(pool, segment)` AAD, `(pool, segment)`-keyed `L_KEY` lease
  cache, permanent tombstones on delete, `impl logkeeper_contract::segment_keys::SegmentKeys`.
- `home.rs` — dual-bucket primary/secondary replication with monotone revisions
  and permanent tombstones.
- `aws_kms.rs`, `files.rs`, `object_store_bucket.rs` — KMS and storage backends.
- `lineage.rs`, `keyring.rs`, `custody.rs`, `ggm.rs`, `page.rs`, `metrics.rs` —
  lineage/keyring/custody-group encryption and Prometheus counters.

### `logkeeper-history` (`history/src/`)
- `proof.rs` & `proof/tests.rs` — `InclusionProof` (`PROOF_TAG = v13`),
  checkpoint-anchored verification, fork-only descent (`D_FORK = 8`), minimum-position
  history window checks, and refusal tests.
- `kernel.rs` — `Caller { key, node, scope }`, `CellId`, `PoolId`, `NodeId`,
  `KeeperId`, `KeyDigest`, `Scope` (no `Role`: IDEAL L7).

### `logkeeper` (`src/`)
- `net/src/transport.rs` (`logkeeper-net`) and `server/src/config.rs` (`Config::serve`) — mTLS 1.3 (`ALPN = logkeeper/kernel/2`), `NodeIdentity`,
  `ReloadingIdentity` (content-fingerprinted hot reload of `cert`/`key`/`ca` for
  both `TlsAcceptor` and `IdentitySigner`/`IdentityVerifier`), `CaIdentityVerifier`,
  `Config::serve`, `connect`, `Transport::renew`, Prometheus `/metrics`.
  Identity (IDEAL L7): `named` reads only the `urn:logkeeper:{node,cell,pool}`
  URI SANs and skips a `urn:logkeeper:role:` SAN. A keeper is a `keepers`-pool
  certificate (`Named::is_keeper`, `PoolId::KEEPERS`): `serve`, the acceptor,
  `ReloadingIdentity`, `KeeperVerifier` and `Client::open` refuse any other.
  `serve_connection` closes a connection whose certificate names another cell
  (`admit`); each segment request is then authorized by the writer key or by
  `keeper::in_scope` (the genesis's cell and pool, never a reserved pool). The
  wire has no keeper-only or admin request, so `keepers` and `control` get
  nothing more. `CaIdentityVerifier::verify_identity` (fence replies, manifests)
  accepts only a `keepers`-pool leaf naming the keeper; `verify_node`
  (attestations) only a leaf of the database's `{cell, pool}` naming the node.
- `stream/kwire/` — frame codec (`VERSION = 2`), continuations (`0xff`),
  segment tags (`0x20`, `0xa0`), refusal of retired rev-3 tags.
- `stream/log/mod.rs` — `Log` implementing `LogApi`: parallel `K_S` creation in
  `prepare`, AES-256-GCM sealing in `append`, `D_seg` + `max_segment_records`
  enforcement, `read` decryption via `SegmentKeys`, `query` & `fresh` (single
  reader rule with exponential backoff on unchanged fenced head), `seal`,
  `reseal`, `checkpoint`, `drop_segment` (deletes `K_S` before keeper drop),
  `witness` (one `Witness` round to every keeper in the `KeeperSet` the hints
  fill; keeps verified answers naming the listed keeper and zone; needs
  `QUORUM` distinct zones; no write, no segment).
- Witness inliers (`contract/src/next/log/mod.rs`, `law/src/acceptance.rs`):
  `Witnessed::inliers` keeps the answers at most `MAX_WITNESS_STEP` above the
  lower median of their times (`logkeeper_law::witness_inliers` over
  `witness_median`, Verus-verified); `Witnessed::of` computes `lo`/`hi` over
  them and keeps every answer; `Witnessed::check` and `Log::witness` require
  the kept answers to span `QUORUM` zones (`Unavailable`).
- `law/src/segment.rs` — pure decision functions for keeper laws K1–K7, writer
  rules, query combination, and the witness time (`witness_time`) (K8 deleted).
- `proto/src/wire.rs` (`logkeeper-proto`) — canonical `SegRequest`, `SegReply`, `Event` encoding
  (`wire::VERSION = 0xEF`; request `11` = `Witness`, reply `0x88` = `Witnessed`,
  refusal `16` = `Unavailable`).
- `stream/log/hints.rs` — `HintStore`, `S3Hints` (listing), `keeper_set`; the
  `KeeperHint` record (`v5`) is `proto/src/hint.rs`'s, the `Advertiser` `server/src/hints.rs`'s.
- `stream/log/node.rs` — `NodeConfig`, `KeyHomeConfig` (`keys/<domain>/seg/`),
  `KeeperDirectory`, automatic client identity hot-reload task.
- `stream/log/register.rs` — S3 conditional-PUT head register store (`If-None-Match`
  / `If-Match`) and `MemoryRegisters`.
- `stream/log/recovery.rs` & `admission.rs` — paced zone-loss reseal scheduler
  and token-bucket limiter.
- `stream/log/memory.rs` and `fuzzing.rs` (now `testkit/src/`), `net.rs`, `port.rs` — in-process fault-
  injecting keepers, `TransportPort`, `KeeperPort`, fuzz harness.
- `stream/log/tests.rs` (now `tests/log.rs`) & `law_tests.rs` (now `keeper/src/core/law_tests.rs`) — unit, integration, fault-injection,
  conformance, and randomized keeper-law tests.

### `logkeeper-keeper` (`keeper/src/`)
- `core.rs` (`logkeeper_keeper::core`) — ciphertext-only `Segments` state machine (zero keys,
  zero key-home access), `BatchSeal` verification (`SignKind::Batch`),
  `SignedFenced` signing (`SignKind::Fenced`), `Checkpoint::verify_evidence` on
  genesis predecessors, and `Witness` (answered before any segment lookup or
  expiry, no event; `SignedWitness` under the keeper identity, only to a
  caller of the keeper's own cell, set by `with_cell` /
  `StoreSettings::cell`, else `NotInScope`). The signed `at_us` is monotone
  per keeper: `max(wall, last)` through `logkeeper_law::witness_time`; a wall clock
  more than `MAX_WITNESS_STEP` (10 min) plus the monotonic time since the
  incarnation's last signature past `last` refuses `Unavailable` (logged by
  the store). `witness_last` / `with_witness_last` carry `last` across a
  restart; the first signature of an incarnation is bounded below only.
  `MAX_WITNESS_STEP` is the contract's (`next::log::MAX_WITNESS_STEP`),
  re-exported at the crate root.
- `store.rs` (`logkeeper_keeper::store`) — durable WAL (`MAGIC = b"LKSEGW17"`, CRC-32 framed,
  crash-safe truncation of torn tail frames), and `<dir>/witness`
  (`LKWITN01 ‖ i64 at_us ‖ crc32`, replaced atomically and synced before a
  `Witnessed` reply leaves; damaged refuses to open).
  `SegmentStore::witness_ahead_us` / `witness_stuck`: how far `last` is ahead
  of the wall clock, and whether by more than `MAX_WITNESS_STEP`; checked at
  open, after each `Witnessed` reply and at each scrape, with an incident
  logged when it becomes stuck and when it recovers. The exporter
  (`server/src/config.rs`, `render_metrics`) adds
  `logkeeper_witness_ahead_seconds` and `logkeeper_witness_stuck`.
- `store/durability.rs` — `SyncMode` (`full`; `fsync` only in unit-test builds) and the file and directory syncs.

### `logkeeper-server` (`server/src/`)
- `main.rs` (binary `logkeeper`) — CLI entry point: `logkeeper keeper --config FILE` (only subcommand;
  `logkeeper retire` deleted).
- `config.rs` — `Config`, `HintConfig`, `Config::serve` (store, identity reload, hint and metrics tasks, accept loop over `logkeeper_net::serve_connection`), `KeeperService` (the store as `logkeeper_net::SegmentService`), `render_metrics`.
- `hints.rs` — `Advertiser`, `S3Hints` (publishing), `publish_local`.
- `metrics.rs` — the `/metrics` HTTP exporter.

---

## 3. Verification Commands

```sh
# Full workspace test suite (all features + default features)
cargo test --locked --workspace --all-features
cargo test --locked --workspace

# Strict lints
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy --workspace --all-targets -- -D warnings

# Standalone history replay checker
cargo test --manifest-path contract/replay/Cargo.toml

# Fuzz harness build check
cargo check --manifest-path fuzz/Cargo.toml --bin seed-corpus

# Deploy config rendering check
deploy/tests/keeper-config.sh
```

---

## 4. Formats (hard cutover)

No old version of any format below is read.

**Masking bit in the sealed record (AGY-QUESTIONS §2, option 1).** A sealed
record is `masking u8 ‖ nonce 12 ‖ ct ‖ tag 16`
(`seal_record_payload`); its leaf stays the plain `SHA-256(sealed)`
(`ciphertext_leaf`), which so binds the masking bit at keepers, in batch
seals, checkpoints and inclusion proofs without `K_S`. The bit stays in the
AES-256-GCM AAD too (`payload_aad`, `"logkeeper/payload/v2\0"`). On the log,
`Record.masking` must equal `bytes[0]` (`Record::masking_matches_sealed`;
the field is kept, since plaintext records share the type):

- a keeper refuses an `Append` or `Repair` carrying a mismatch (`Malformed`;
  a bit flipped together with its byte breaks the chain under the writer's
  seal: `Forged`), so a malicious in-scope repairer cannot move a lagging
  keeper's `last_masking` (K4);
- readers refuse it on open (`open_record_payload`: `Corrupt`, surfaced as
  `LogError::Corrupted`);
- `InclusionProof::verify_with` refuses it (`ProofError::Masking`);
- the segment wire, the WAL and proofs carry a record as its sealed bytes
  alone and derive the bit from the leading byte (`Record::sealed`); a
  leading byte other than 0 or 1 does not decode.

| Artifact | Current | Was |
| --- | --- | --- |
| `SegmentGenesis.format` | `LOG_FORMAT = 14` | 13 (masking bit outside the sealed bytes) |
| Payload AAD tag | `"logkeeper/payload/v2\0"` | `v1` (`nonce ‖ ct ‖ tag`) |
| Segment wire / WAL event version | `wire::VERSION = 0xEF` (exact match; adds the `Unavailable` refusal) | `0xF0` (no `Unavailable`); `0xF1` (no `Witness`); `0xFF` (masking u8 before each record); `0xF2..=0xFE` earlier |
| Keeper WAL magic | `LKSEGW17` | `LKSEGW16` and older |
| Keeper witness file | `LKWITN01` (new) | none |
| `InclusionProof` tag | `"logkeeper/proof/v13\0"` | `v12` (masking u8 apart from the record) |
