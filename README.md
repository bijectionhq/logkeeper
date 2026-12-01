# Logkeeper

Logkeeper is a Rust journal for named streams of opaque records.
A writer holds an epoch, seals a quorum of a stream's keepers at that epoch, and appends once a write quorum holds each entry durably.
Readers receive committed entries in stream order.
The system is specified in [`verification/target-journal.md`](verification/target-journal.md), and [`docs/operator-guide.md`](docs/operator-guide.md) covers running it.

## Run locally

Use Rust 1.94.1 or newer.

```sh
cargo test --locked --workspace --all-features
cargo run --locked --features stream -- keeper --config keeper.json
```

## The writer-driven journal

A journal is a set of streams over a roster of keepers. Each stream lives on an ensemble of keepers; its writer seals a quorum at its epoch, recovers the committed history onto it and appends.
Keepers sign what they commit, and a writer or reader proves any entry against the journal's anchor.
The consumer-facing interface is the `journal-contract` crate.
The protocol, the on-disk formats, the operator CLI and the metrics are specified in [`verification/target-journal.md`](verification/target-journal.md); [`verification/writer-driven-endgame.md`](verification/writer-driven-endgame.md) is the design record.

Components:

- `logkeeper keeper --config FILE` serves one keeper over mutual TLS 1.3.
  `logkeeper keeper inspect|verify|forget` work offline on a stopped keeper's directory.
- `logkeeper journal init|enroll|retire` creates the journal and changes its roster.
- `logkeeper repair --config FILE` runs the repairer, which reconfigures streams off lost keepers.
- `logkeeper dev` starts loopback keepers for local development (feature `testing`).
  Use `--timed` with a fresh directory to commission a signed test clock. The
  directory's anchor retains that mode for subsequent starts. A timed fixture
  can atomically replace `--clock-offset-file PATH` with a signed decimal offset
  in microseconds. The test clock rereads it on every sample. For a live reduced
  core, atomically publish one zero-based URL route index to `--stop-keeper-file PATH`.
  The process stops that keeper and emits `LOGKEEPER_DST_CORE` on stderr.
- `logkeeper::stream::writer::Writer` is the client; `logkeeper::stream::testing::Cluster` is the public test harness.

Deployment is in [`deploy/`](deploy/) (Terraform module, image, alerts and dashboard). Proofs are in [`verification/`](verification/README.md).
Run `logkeeper --help` for the exact command lines.

## Integration

Pin a commit of this repository and consume the `journal-contract`, `journal-history` and `logkeeper` crates.

```toml
logkeeper = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["stream"] }
```

The caller owns checkpoint publication and sets the safe trim boundary.
The journal owns the persisted promise, commit position and record retention for each stream.
The keeper, the writer and the journal formats ship together.

## Recovery simulation

Run the keeper simulation with the repository's Cargo configuration. The recovery
core campaign audits stopped media before a seal, after recovery, and after a
fresh append. It runs with one voter isolated, fail-slow, or isolated across an
idle interval. The tests also exercise loss beyond the recoverability boundary.

```sh
LOGKEEPER_SIM_RECOVERABLE_CORE=1 LOGKEEPER_SIM_FIRST_SEED=0 LOGKEEPER_SIM_SEEDS=72 \
  cargo test --locked --features testing --lib stream::keeper::simulation -- --test-threads=1
```

`LOGKEEPER_SIM_EVENT_TRACE` writes the recovery milestones as JSON Lines.
`LOGKEEPER_SIM_FAILURE_ARTIFACTS` retains the seed, events, packet decisions,
and keeper publication trace when the stream campaign fails.

A CLI built with `testing` can read an authenticated entry with `logkeeper
journal prove`. Save the public anchor and the canonical inclusion proof
from `--proof-out` to recheck the entry offline with `logkeeper journal
verify-proof`.
