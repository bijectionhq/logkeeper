# Logkeeper

Logkeeper is a Rust durable log engine for virtual databases: totally ordered,
fenced, encrypted sequences of opaque records backed by a pool of stateless,
keepers that store ciphertext and opaque plaintext commitments.

- **Per-segment data keys (`K_S`).** At segment genesis, the node generates a
  fresh data key `K_S`, stores it create-only in `keyhome` at
  `keys/<domain>/db/<db>/seg/<segment>` (wrapped under a cached pool KEK at
  `keys/<domain>/kek/<pool>`), and seals every record payload inside `Log` with
  AES-256-GCM and a fresh random 96-bit nonce before append. Keepers store
  ciphertext only and hold no keys or key-home credentials. Writers roll `K_S`
  every `D_seg` (24 h) or `2^30` records.
- **One authority act.** Each database has one head register
  (`head/<pool>/<hh>/<db>`) whose compare-and-set inside `seal` decides who
  writes (`Hot`), parks onto an immutable root (`Cold`), or terminates (`End`).
  No clock takes part in safety.
- **One `Checkpoint`.** Parked roots, flush roots, handover checkpoints, fork
  parents, cold re-roots, declared loss, and segment drop coverage all use a
  single `Checkpoint` type verified by one rule (`Checkpoint::verify`).
- **One reader rule.** A fresh read answers only from a post-invocation query
  response from a quorum that is all unfenced and shows `commit >= target`.
- **One signing operation & hot reload.** Every signature goes through
  `sign(SignKind, bytes)` over a closed enum; keeper and node mTLS/signing
  identities hot-reload automatically when their certificate files change on disk.

See:
- [SPEC.md](docs/endgame/SPEC.md) — system specification (IDEAL §0).
- [CONTRACT.md](docs/endgame/CONTRACT.md) — consumer API (`logkeeper-contract`).
- [IMPLEMENTATION.md](docs/endgame/IMPLEMENTATION.md) — workspace & code map.
- [deploy/README.md](deploy/README.md) — keeper container and Terraform module.

## Run locally

Use Rust 1.94.1 or newer.

```sh
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo run -p logkeeper-server -- keeper --config keeper.json
```

Keepers need no key-home configuration or KMS permissions: they store
ciphertext only in `<data>/segments/segments.wal` and serve the segment wire
over mutual TLS 1.3 (ALPN `logkeeper/kernel/2`).

## Workspace crates

- `logkeeper-contract` ([contract/](contract/README.md)) — the consumer
  contract (`logkeeper_contract`), with role traits `Heads`, `Reads`,
  `Writer`, `Maintenance` and `Clock`, plus `Head`, `SegmentGenesis`,
  `SegmentHeader`, `Checkpoint`, `RootBasis`, `SignKind`, `SegmentKeys` and
  payload sealing and opening.
- `keyhome` ([keyhome/](keyhome/README.md)) — dual-bucket key home for
  per-segment data keys (`keys/<domain>/db/<db>/seg/<segment>` wrapped under cached pool
  KEKs), lineage keys, keyrings, and custody-group keys.
- `logkeeper-history` ([history/](history/)) — inclusion-proof verification
  (`InclusionProof`, `PROOF_TAG = logkeeper/proof/v16\0`). The supplied walk
  and a proof-sized root-fetch budget bound descent through forks.
- `logkeeper` (root crate) — the client: the `Log` implementation, keeper-hint
  listing and placement, S3 head registers, recovery pacing. It never links the
  keeper or the server.
- `logkeeper-keeper` ([keeper/](keeper/)) — the keeper core: the ciphertext-only
  `Segments` state machine and its WAL `SegmentStore`.
- `logkeeper-server` ([server/](server/)) — the `logkeeper` binary
  (`logkeeper keeper --config FILE`): configuration, hint publishing, metrics
  and the mTLS serving loop.
- `logkeeper-proto`, `logkeeper-net`, `logkeeper-law` — the wire, the transport
  (mTLS with identity hot reload) and the pure safety rules.
- `logkeeper-testkit` ([testkit/](testkit/)) is a dev dependency with
  `MemoryLog`, `MemoryKeepers`, fault injection and the conformance suite.

## Integration

Pin a commit of this repository and depend on `logkeeper-contract`,
`logkeeper-history`, `keyhome`, and/or `logkeeper`:

```toml
logkeeper-contract = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>" }
logkeeper-history  = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>" }
keyhome            = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["logkeeper", "aws"] }
logkeeper          = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["stream", "key-home"] }
```

The caller owns root publication and passes a verified covering `Checkpoint` to
`drop_segment` once a fenced segment's records are durable in a root. Logkeeper
owns writer fencing, segment placement, per-segment payload encryption, and
acknowledgement of committed positions.
