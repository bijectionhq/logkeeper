# Logkeeper Implementation Map (IDEAL §0)

Maps every crate, module, test suite, and deployment asset in this repository
to [SPEC.md](SPEC.md) and [CONTRACT.md](CONTRACT.md).

---

## 1. Workspace Layout

| Crate / Directory | Package Name | Role |
| --- | --- | --- |
| `contract/` | `logkeeper-contract` | Consumer contract (role traits `Heads`, `Reads`, `Writer`, `Maintenance`, `Clock`; `Head`, `SegmentGenesis`, `SegmentHeader`, `Checkpoint`, `RootBasis`, `SignKind`, `SegmentKeys`, payload sealing) |
| `contract/replay/` | `contract-check` | Standalone conformance history export verifier (`conformance::VERSION = 20`) |
| `keyhome/` | `keyhome` | Dual-bucket key home: per-segment data keys (`SegmentKeys`), pool KEKs, lineage keys, keyrings (`KEYRING_FORMAT = 3`), custody-group keys, GGM page encryption, AWS KMS multi-Region client |
| `history/` | `logkeeper-history` | `InclusionProof` (`PROOF_TAG = logkeeper/proof/v20\0`, fork descent bounded by the walk and root-fetch budget) |
| `.` (root) | `logkeeper` | The client: production `Log`, S3 head registers, keeper-hint listing and placement, recovery pacing, `TransportPort` (never links the keeper or the server) |
| `keeper/` | `logkeeper-keeper` | The keeper core: `Segments` state machine for ciphertext and opaque commitments (`core`), its WAL `SegmentStore` and `SyncMode` (`store`) |
| `server/` | `logkeeper-server` | The `logkeeper keeper` binary: `Config`, `Config::serve`, hint publishing, Prometheus exporter |
| `testkit/` | `logkeeper-testkit` | Dev-only reference log, in-memory keepers, conformance, history checks and fault injection |
| `fuzz/` | `logkeeper-fuzz` | `cargo-fuzz` harness for `SegRequest` / `keeper` (excluded from workspace) |
| `deploy/` | — | Keeper multi-arch container image, Terraform `logkeeper-cluster` module, Prometheus alerts, Grafana dashboard, config rendering tests |
| `verification/` | — | Formal verification models (Lean §0 theorems, Verus, TLA+) |

---

## 2. Module Map

### `logkeeper-contract` (`contract/src/`)
Private modules; the root (`lib.rs`) re-exports the vocabulary, so every item is
`logkeeper_contract::X`. Each module names only those listed before it (no module cycle).
- `sign.rs` — closed `SignKind::{Batch, Checkpoint, Fenced, Attestation, Witness}`,
  `Signer::sign(kind, bytes)`, `signed_bytes`, `verify_signature`, `Signature`.
- `identity.rs` — `KeyDigest`, `NodeId`, `CellId`, `PoolId` (`KEEPERS`, `CONTROL`),
  `Scope`, `IdentityId`, `Caller { key, node, scope }`, `KeeperId`, `Member`, `DbId`,
  `DbRef`; `IdentitySigner::sign(kind, bytes)`, `IdentityVerifier`, `IdentitySignature`,
  `signed_message`.
- `codec.rs` (crate-private) — the canonical byte helpers and `Cursor`.
- `segment.rs` — `Lsn`, `Record` (+ `sealed_masking`), `LOG_FORMAT = 21`, `MEMBERS`,
  `QUORUM`, `SegmentId`, `SegmentHeader`, the ciphertext chain (`ciphertext_leaf`,
  `leaf_digest`, `chain_base`, `chain_step`, `chain_fold`, ...), `BatchSeal`,
  `SignedFenced`, `FenceCertificate`.
- `checkpoint.rs` — `Checkpoint`, `CheckpointEvidence::{Committed, Sealed}`,
  `CheckpointError`, `Checkpoint::verify_evidence`, `fork_chain`, `root_digest`,
  `drop_admitted`.
- `basis.rs` — `Predecessor`, `DurablePoint`, 5-variant `RootBasis`, `LossEvidence`,
  `ForkBasis`, `FetchedRoot`, `RootFetch`, `NoRoots`.
- `genesis.rs` — `SegmentGenesis`, `SegmentRef`.
- `head.rs` — `Head` (`End { cause: EndCause }`), `EndCause::{Moved, Lost, Terminal, Split}`,
  `HeadVersion`, `Versioned`, `HeadRecord` (`HEAD_TAG` v20, `MAX_HEAD_ANNEX`), `Next::{Hot, Park, Reroot, End}`,
  `Ending::{Moved, Lost, Terminal, Split}`, `MAX_TERMINAL_MEMO` and `MAX_SPLIT_SUCCESSORS`.
- `error.rs` — `Refusal` (definite), `WriteError::{Definite, Unknown}`, `Unknown`,
  `UnknownCause`, `ReadResult`, `WriteResult` (API-v1 §5).
- `verify.rs` — the checks that answer with a `Refusal`: `Checkpoint::verify` (and
  `sealed`, `committed`, `committed_from`), `FenceCertificate::{check, admits}`,
  `RootBasis::{check, fold}`, `Head::check_basis`; the law's view (`Head::shape`,
  `Next::shape`, `EndCause::kind`), `Ending::settled_by`, `Refusal::from_law`.
- `api.rs` — `BoxFuture`, `Appended`, `TimeWitness`,
  `SignedWitness` (`SignKind::Witness` over `cell ‖ keeper ‖ zone ‖ at_us ‖ nonce`),
  `Witnessed` (+ `check`), `Page`, `Query`, `Answer`, `Fresh`, `Feed`, `check_drop`.
- `keys.rs` — `SegmentKeys` trait, `Key32` (zeroized), `SegmentKey`, `SegmentKeyError`,
  `L_KEY` (30 s), `D_SEG` (24 h), `MAX_SEGMENT_RECORDS` (`2^30`), `PAYLOAD_TAG`,
  `kek_path`, `segment_key_path`, `payload_aad`, `seal_record_payload`,
  `seal_record_payload_with_nonce`, `open_record_payload`, `roll_due`.
- `roles.rs` — the role traits `Heads`, `Reads`, `Writer` (with its `compile_fail`
  doctest: no `clone`), `Maintenance`, `Clock`; `Sealed`, `ResealFailed`; `feed_via`,
  `admit_drop` (API-v1 §2.2).
- `sign.rs`'s `Signer` signs with `ed25519-dalek` (`ZeroizeOnDrop`); `verify_signature`
  stays on `ring`.
- The reference `MemoryLog` & `MemoryLogWorld`, `MemorySegmentKeys`, `TestIdentities`,
  and the conformance suite (`conformance::run`) and history checker
  (`conformance::{Recorder, check}`, `VERSION = 16`) are `logkeeper-testkit`'s; `MemoryLog`
  implements the four log roles and hands out a private `MemoryWriter`.

### `keyhome` (`keyhome/src/`)
- `segment.rs` — `SegmentKeys`: cached per-pool KEK (`keys/<domain>/kek/<pool>`),
  create-only per-segment key (`keys/<domain>/db/<db>/seg/<segment>`, SCALE-v1
  S4) recording its CAS's expected head version, AES-256-GCM wrapping with
  `(pool, db, segment, expected)` AAD, `(pool, db, segment)`-keyed `L_KEY` lease
  cache, permanent tombstones on delete, a per-database listing
  (`list_segment_keys`), `impl logkeeper_contract::SegmentKeys`.
- `home.rs` — dual-bucket primary/secondary replication with monotone revisions
  and permanent tombstones. An operation succeeds only once the secondary holds
  the primary's revision of its path, or a later one: a retry that finds its
  change already made still follows it (`KeyHome::settle`), and
  `Keyrings::settle` lets an erase confirm both buckets hold its punctures.
- `aws_kms.rs`, `files.rs`, `object_store_bucket.rs` — KMS and storage backends.
- `lineage.rs`, `keyring.rs`, `custody.rs`, `ggm.rs`, `page.rs`, `metrics.rs` —
  lineage/keyring/custody-group encryption and Prometheus counters.

### `logkeeper-history` (`history/src/`)
- `proof.rs` & `proof/tests.rs` — `InclusionProof` (`PROOF_TAG = v20`),
  checkpoint-anchored verification, fork descent with authenticated walk entries and at most
  `2 + 2 * walk.len() + steps.len()` root fetches, minimum-position
  history window checks, and refusal tests.
- The root re-exports the proof API only; the identity types (`Caller`, `KeeperId`, ...)
  are the contract's (no `Role`: IDEAL L7).

### `logkeeper` (`src/`)
Private modules; the root (`lib.rs`) is the API (`logkeeper::Log`, `logkeeper::KeeperPort`, ...).
- `net/src/transport/` (`logkeeper-net`) and `server/src/serve.rs` (`Config::serve`) — mTLS 1.3 (`ALPN = logkeeper/kernel/3`), `NodeIdentity`,
  `ReloadingIdentity` (content-fingerprinted hot reload of `cert`/`key`/`ca` for
  both `TlsAcceptor` and `IdentitySigner`/`IdentityVerifier`; a renewal keeps the
  key and is installed into the acceptor's certificate resolver in place),
  `CaIdentityVerifier`, `Config::serve`, `connect`, `Transport::renew`,
  Prometheus `/metrics`. Short-lived certificates (SPEC §7.3): `Validity` and
  `Standing`; a certificate outside its window is never presented in a
  handshake nor signed with; the keeper logs and exports its standing
  (`logkeeper_certificate_*`). Peer certificate expiry (SPEC §7.4): every
  connection keeps the end of its peer's verified path (`PeerExpiry`, from
  the trust anchors a `KeeperAcceptor` or the client carries) and leaves the
  connection there on a timer.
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
- Each TLS connection carries HTTP/2 streams. `net/src/kwire.rs` transfers canonical segment bodies with
  stream flow control. `net/src/transport/serve.rs` reserves wire bytes across connections and closes
  idle sockets. `proto/src/kwire/` owns the transport message types and standalone frame codec.
- `src/log/` — `Log` implementing `Heads`, `Reads`, `Maintenance` and `Clock`
  (`RootFetch` fixed at `Log::new`): `seal` through `logkeeper_law::transition`
  (API-v1 §4.1; TERM-v1), parallel `K_S` creation in `prepare`, AES-256-GCM
  sealing in the writer's `append` (outcome by `law::append_outcome`), `D_seg` +
  `max_segment_records` enforcement, `read` decryption via `SegmentKeys`, `query`
  & `fresh` (single reader rule with exponential backoff on unchanged fenced
  head; reads at a terminal end's final cut), `drop_segment` (deletes `K_S` before keeper drop),
  `witness` (one `Witness` round to every keeper in the `KeeperSet` the hints
  fill; keeps verified answers naming the listed keeper and zone; needs
  `QUORUM` distinct zones; no write, no segment).
- `writer.rs` — the `Writer` capability: `WriterCore` (state, lanes, beacons'
  target), `Secrets` (signer, `K_S`, own predecessors' signers: taken, and so
  zeroized, when the handle drops), `WriterHandle` (`Box<dyn Writer>`; not `Clone`),
  and `SegmentIo`, through which the writer requests register, witness and reseal effects.
  `Log`'s `Inner::writers` holds `Weak<WriterCore>` only.
- Witness inliers (`contract/src/api.rs`, `law/src/acceptance.rs`):
  `Witnessed::inliers` keeps the answers at most `MAX_WITNESS_STEP` above the
  lower median of their times (`logkeeper_law::witness_inliers` over
  `witness_median`, Verus-verified); `Witnessed::of` computes `lo`/`hi` over
  them and keeps every answer; `Witnessed::check` and `Log::witness` require
  the inliers to span `QUORUM` zones. `Log::witness` returns
  `Refusal::NotInScope` if a keeper refused the scope and no inlier quorum
  remains, or `Refusal::Unreachable` for other failures to reach quorum.
- `law/src/segment.rs` — pure decision functions for keeper laws K1–K7, writer
  rules, query combination, and the witness time (`witness_time`) (K8 deleted); `append_outcome`
  (API-v1 §5.2).
- `law/src/head.rs` — the seal table: `transition(head, next, recovered)` over
  `HeadShape`, `NextShape`, `Recovered`, giving a `Transition` or a `law::Refusal`
  (API-v1 §3; Verus-shaped, proof owed: `docs/endgame/PROOF-TASKS.md`).
- `proto/src/wire/encode.rs` and `proto/src/wire/decode.rs` (`logkeeper-proto`) — canonical
  `SegRequest`, `SegReply`, and `Event` codecs
  (`wire::VERSION = 0xDD`; request `11` = `Witness`, reply `0x88` = `Witnessed`,
  refusal `16` = `SegRefusal::Unavailable`, refusal `18` = `SegRefusal::Equivocated`.
  Owner advances use request `15`, reply `0x8C` and refusal `21` for `CursorExpired`.
  The owner tail uses request `16` and reply `0x8D`; a held tail read carries an `AdvanceHold`
  after the view and ends with reply `0x8D`, or `0x92` = `AdvanceElapsed` when its bound runs out).
- `hints.rs` — read-only `HintStore` and `keeper_set`. The hint records and shared
  trie operations live in `logkeeper-proto`.
- `node.rs` — `NodeConfig`, `KeyHomeConfig` (`keys/<domain>/seg/`),
  `KeeperDirectory`, automatic client identity hot-reload task.
- `register.rs` — S3 conditional-PUT head register store (`If-None-Match`
  / `If-Match`) and `MemoryRegisters`.
- `recovery.rs` & `admission.rs` — paced zone-loss reseal scheduler
  and token-bucket limiter.
- `net.rs`, `port.rs` (and, in `testkit/src/`, `memory.rs` and `fuzzing.rs`) — in-process fault-
  injecting keepers, `TransportPort`, `KeeperPort`, fuzz harness.
- `tests/log/` & `law_tests.rs` (now `keeper/src/core/law_tests.rs`) — unit, integration, fault-injection,
  conformance, and randomized keeper-law tests.

### `logkeeper-keeper` (`keeper/src/`)
- `keeper/src/core/` (`logkeeper_keeper`) — `Segments` state machine for ciphertext and opaque commitments (zero keys,
  zero key-home access), `BatchSeal` verification (`SignKind::Batch`),
  `SignedFenced` signing (`SignKind::Fenced`), `Checkpoint::verify_evidence` on
  genesis predecessors, and `Witness` (answered before any segment lookup or
  expiry, no event; `SignedWitness` under the keeper identity, only to a
  caller of the keeper's own cell, set by `with_cell` /
  `StoreSettings::cell`, else `NotInScope`). The signed `at_us` is monotone
  per keeper: `max(wall, last)` through `logkeeper_law::witness_time`; a wall clock
  more than `MAX_WITNESS_STEP` (10 min) plus the monotonic time since the
  incarnation's last signature past `last` returns `SegRefusal::Unavailable` (logged by
  the store). `witness_last` / `with_witness_last` carry `last` across a
  restart; the first signature of an incarnation is bounded below only.
  `MAX_WITNESS_STEP` is the contract's (`logkeeper_contract::MAX_WITNESS_STEP`).
- `store/{wal,checkpoint,commit}.rs` — `LKSEGW27` generation files, `LKCUT017`
  checkpoint cuts, `LKSLOT08` slot images, `LKADV003` feed shards and `LKAFLO01` feed watermarks. Formats also bind the segment
  wire version. Group commit syncs the WAL before publishing the durable read
  view and acknowledging writes. Startup replays only the uncovered generation
  tail. See [SCALE-v1](SCALE-v1.md#keeper-wal-and-group-commit-audit-2-s8).
- `store/witness.rs` — `<dir>/witness` (`LKWITN01 ‖ i64 at_us ‖ crc32`),
  replaced atomically and synced before a `Witnessed` reply leaves.
  `SegmentStore::witness_ahead_us` / `witness_stuck`: how far `last` is ahead
  of the wall clock, and whether by more than `MAX_WITNESS_STEP`; checked at
  open, after each `Witnessed` reply and at each scrape, with an incident
  logged when it becomes stuck and when it recovers. The exporter
  (`server/src/metrics.rs`, `render_metrics`) adds
  `logkeeper_witness_ahead_seconds` and `logkeeper_witness_stuck`.
- `store/durability.rs` — `SyncMode` (`full`; `fsync` only in unit-test builds) and the file and directory syncs.

### `logkeeper-server` (`server/src/`)
- `main.rs` (binary `logkeeper`) — CLI entry point: `logkeeper keeper --config FILE` (only subcommand;
  `logkeeper retire` deleted).
- `config.rs` — `Config`, `HintConfig`, serde defaults and `Config::read`.
- `serve.rs` — `Config::serve` (store, identity reload, hint and metrics tasks, accept loop over `logkeeper_net::serve_connection`).
- `service.rs` — `KeeperService` (the store as `logkeeper_net::SegmentService`).
- `hints.rs` — `Advertiser` publishes over proto's `Objects`. The S3 adapter is
  `logkeeper_net::S3Objects`. The loopback file adapter is in `hints/local.rs`.
- `metrics.rs` — the `/metrics` HTTP exporter and `render_metrics`.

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

# Host certificate renewal schedule (SPEC §7.3)
deploy/tests/certificate-renewal.sh

# Keeper alert rules
promtool test rules deploy/prometheus/logkeeper-alerts.test.yml
```

---

## 4. Formats (hard cutover)

No old version of any format below is read.

**Masking bit in the sealed record (AGY-QUESTIONS §2, option 1).** A sealed
record is `masking u8 ‖ nonce 12 ‖ ct ‖ tag 16`
(`seal_record_payload`); its leaf is `SHA-256(record.masking as u8 ‖ sealed)`. This binds
the masking bit in batch seals, checkpoints and inclusion proofs without `K_S`. The bit stays in the
AES-256-GCM AAD too (`payload_aad`, `"logkeeper/payload/v2\0"`). On the log,
`Record.masking` must equal `bytes[0]` (`Record::masking_matches_sealed`;
the field is kept, since plaintext records share the type):

- a keeper refuses an `Append` or `Repair` carrying a mismatch (`Malformed`;
  a bit flipped together with its byte breaks the chain under the writer's
  seal: `Forged`), so a malicious in-scope repairer cannot move a lagging
  keeper's `last_masking` (K4);
- readers refuse it on open (`open_record_payload`: `Corrupt`, surfaced as
  `Refusal::Corrupted`);
- `InclusionProof::verify_with` refuses it (`ProofError::Masking`);
- the segment wire, the WAL and proofs carry sealed bytes beside the plaintext
  commitment. They derive the masking bit from the leading ciphertext byte
  (`Record::sealed`); a
  leading byte other than 0 or 1 does not decode.

| Artifact | Current | Was |
| --- | --- | --- |
| `SegmentGenesis.format` | `LOG_FORMAT = 21` | 20 (sealed-bytes-only leaf); 19 (head annex); 18 (plaintext commitments); 17 (split ending); 16 (feed-key genesis); 15 (no feed key); 14 (112-byte seals); 13 (masking bit outside the sealed bytes) |
| `BatchSeal` | 184 bytes, signed under `"logkeeper/batch/v3\0"` (signs `plain_root`) | 112 bytes, `batch/v1` |
| Payload AAD tag | `"logkeeper/payload/v2\0"` | `v1` (`nonce ‖ ct ‖ tag`) |
| Segment wire / WAL event version | Wire `0xDD` and WAL events `0xE6` (log format 21) | Retired wire `0xDE` (no catchup), `0xDF` (no held tail read), `0xE0`, `0xE1` through `0xE7`; `0xE8` (keeper-wide advance feed); `0xEA` (head annex); `0xEB` (plaintext commitments); `0xEC` (split ending); `0xED` (pool advances); `0xEE` (no pool advances); `0xEF` (112-byte seals); `0xF0` (no `SegRefusal::Unavailable`); `0xF1` (no `Witness`); `0xFF` (masking u8 before each record); `0xF2..=0xFE` earlier |
| Keeper WAL and checkpoints | `LKSEGW27`, `LKCUT017`, `LKSLOT08`, `LKADV003`, `LKAFLO01`, `LKSRC005`, `LKSRP005`, `LKSLEAS1` | Every earlier tag |
| Keeper witness file | `LKWITN01` (new) | none |
| `InclusionProof` tag | `"logkeeper/proof/v20\0"` | `v19` (sealed-bytes-only leaf); `v18` (head annex); `v17` (plaintext commitments); `v16` (split ending); `v15` (log format 16); `v14` (no feed key); `v13` (112-byte seal); `v12` (masking u8 apart from the record) |
