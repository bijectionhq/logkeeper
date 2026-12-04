# Logkeeper simulation and fault injection

Run the current tests from the repository root.

- The randomized keeper laws drive `Segments` directly. They mix appends,
  retries, fences, repairs, trims, beacons, drops and expiry, then check replay.
  See [`keeper/src/core/law_tests.rs`](../../keeper/src/core/law_tests.rs).
- The seeded chaos campaign exercises the client with fault-injecting keepers,
  registers and key home. The harness also has individual seed regressions.
  See [`tests/chaos_log.rs`](../../tests/chaos_log.rs) and the
  [campaign results](../../docs/endgame/MEASUREMENTS.md#fault-injection-chaos-campaign-testschaos_logrs).
- The conformance suite runs against both the client and the reference log.
  `logkeeper_testkit::MemoryLogWorld` models quorum loss and other faults. The
  `FaultLog` decorator injects a typed `WriteError` at a selected `LogCall`.
  See [`testkit/src/`](../../testkit/src/).

```sh
cargo test --locked -p logkeeper-keeper keeper_laws_hold_over_random_runs
LOGKEEPER_CHAOS_SEEDS=1000 cargo test --locked --features key-home --test chaos_log
cargo test --locked -p logkeeper --all-features --test log the_log_conforms_to_the_contract
cargo test --locked -p logkeeper-testkit the_reference_log_conforms
```

[Study 119](../119-stream-journal/README.md) covers the earlier rev-3 journal
model. The retired Rust scheduler and controls are recorded in the
[pre-cutover guide](https://github.com/bijectionhq/logkeeper/blob/d2a04b274b53a0eda5890597c9f2364bb955283e/verification/simulation/README.md).
