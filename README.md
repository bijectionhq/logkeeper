# Logkeeper

Logkeeper is a Rust journal of virtual logs: totally ordered, durable,
epoch-fenced sequences of opaque records. A log is a chain of segments; each
segment is replicated by a small fixed ensemble of keepers placed from a
journal's roster (3 voters, one per zone, for data journals; 5 voters, 2/2/1,
for the region anchor journal). A writer seals a tenure across the chain and
appends at virtual positions; the session extends a log onto a new segment by
itself when a keeper is lost, retiring or overloaded, so no ensemble is ever
reconfigured in place. Committed slices go to object storage, and keepers
forget what the archive holds.

The design is [`docs/endgame/SPEC.md`](docs/endgame/SPEC.md); the
consumer-facing API is [`docs/endgame/CONTRACT.md`](docs/endgame/CONTRACT.md)
(the `journal-contract` crate); the implementation map and its status are in
[`docs/endgame/IMPLEMENTATION.md`](docs/endgame/IMPLEMENTATION.md).

## Run locally

Use Rust 1.94.1 or newer.

```sh
cargo test --workspace --all-features
cargo run --features stream -- keeper --config keeper.json
```

## Components

- `logkeeper keeper --config FILE` serves one keeper over mutual TLS 1.3
  (ALPN `logkeeper/kernel/2`). Callers are authenticated by their node
  certificate: `urn:logkeeper:{node,cell,pool,role[,journal]}` URI SANs.
- `logkeeper reconcile --config FILE` runs the Logkeeper reconciler under a
  steward certificate: the roster class (enroll, retire, roster snapshots),
  the custody class (claim `Custody`, scope-preserving extend, release),
  the deploy class and the archive drill.
- `logkeeper journal init ...` bootstraps a journal and writes its anchor;
  `logkeeper journal kernel enroll|rotate|retire|end ...` writes roster
  records to the journal's own log.
- `logkeeper::stream::writer::Keepers` is a node's handle: it implements
  `journal_contract::Journal` over virtual logs.
- `logkeeper::stream::testing` (feature `testing`) holds the deterministic
  I/O schedule and `FaultJournal`.

Deployment is in [`deploy/`](deploy/) (Terraform module, keeper and reconcile
images, alerts and dashboard). Proofs are in
[`verification/`](verification/README.md). Run `logkeeper --help` for the
exact command lines.

## Integration

Pin a commit of this repository and consume the `journal-contract`,
`journal-history` and `logkeeper` crates.

```toml
logkeeper = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["stream"] }
```

The caller owns checkpoint publication and sets the safe trim boundary.
The journal owns tenure, commit position, segment placement, archiving and
record retention for each log.
