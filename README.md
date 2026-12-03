# Logkeeper

Logkeeper is a Rust journal of virtual logs: totally ordered, durable,
epoch-fenced sequences of opaque records.
Each segment has a fixed quorum chosen from its cell's keeper pool.
A head register records the current writer and segment, a cold root, or
the terminal end.
Sealing recovers the exact end and atomically installs the next head.
Consumers publish durable roots and set the trim boundary.

The design is [SPEC r4](docs/endgame/SPEC-r4-authority.md).
The [consumer contract](docs/endgame/CONTRACT.md) is implemented by
`journal-contract`.
[IMPLEMENTATION.md](docs/endgame/IMPLEMENTATION.md) maps the current code.

## Run locally

Use Rust 1.94.1 or newer.

```sh
cargo test --workspace --all-features
cargo run --features stream -- keeper --config keeper.json
```

Set `epoch_keys` in the keeper JSON to
`{"local_dev": "/path/to/keeper-epoch-keys"}` for local development.
Use a directory outside the keeper's `data` mount and retain both
directories when restarting the keeper.
The certificate must name the configured keeper UUID, its cell and pool,
and the keeper role.
For production epoch keys, build with `key-home` and use the domain's
`epoch_keys.key_home` configuration from the deployment module.

## Components

- `logkeeper keeper --config FILE` serves segment requests over mutual
  TLS 1.3 using ALPN `logkeeper/kernel/2`.
- `logkeeper retire` publishes evidence that a lost keeper's epoch
  obligations can be retired through a specified day.
- `logkeeper::stream::log::Log` implements
  `journal_contract::next::log::LogApi`.
  `NodeConfig` connects it to keepers and the head register store.
- `journal-history` verifies inclusion proofs for the log's records.
- `keyhome` supplies the keepers' epoch keys.

The keeper image and infrastructure module are in [deploy/](deploy/).
Proofs are in [verification/](verification/README.md).
Run `logkeeper --help` for the supported commands.

## Integration

Pin a commit of this repository and consume the `journal-contract`,
`journal-history` and `logkeeper` crates.

```toml
logkeeper = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>", features = ["stream"] }
```

The caller owns checkpoint publication and sets the safe trim boundary.
Logkeeper owns writer fencing, segment placement and acknowledgement of
committed positions.
