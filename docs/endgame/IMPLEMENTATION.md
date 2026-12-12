# Logkeeper implementation map

[SPEC](SPEC.md) states the storage and lifecycle laws. [CONTRACT](CONTRACT.md)
describes the integration surface and formats. [Verification](../../verification/README.md)
lists the checks for those laws.

| Crate | Modules | Owning section |
| --- | --- | --- |
| `logkeeper-law` | `segment`, `acceptance`, `head`, `scale` | [Keeper laws](SPEC.md#22-keeper-state-machine--laws), [head lifecycle](SPEC.md#4-head-register--lifecycle-seal), [hints](SPEC.md#23-liveness-hints) |
| `logkeeper-contract` | `api`, `head`, `roles`, `error` | [Operations](CONTRACT.md#5-operations-role-traits-api-v1) |
| `logkeeper` | `seal_plan` | [Seal table and effects](SPEC.md#91-one-seal-table) |
| `logkeeper-contract` | `basis`, `checkpoint`, `verify` | [Checkpoint and root basis](SPEC.md#3-one-checkpoint-and-five-rootbasis-variants) |
| `logkeeper-contract` | `genesis`, `segment`, `plain`, `keys`, `codec` | [Data keys](SPEC.md#1-per-segment-data-keys-k_s--payload-sealing), [segment genesis](SPEC.md#21-segment-genesis--fixed-size-segmentheader), [batch seals](SPEC.md#10-heads-v1-built-unverified) |
| `logkeeper-contract` | `identity`, `sign` and its `fresh` | [Identity](SPEC.md#7-identity-signkind-and-hot-reload-idealmd-03-item-2) |
| `logkeeper-contract` | `advances`, `feed_key`, `range_transition` | [Pool change feed](SPEC.md#11-pool-change-feed) |
| `keyhome` | `home`, `bucket`, `error`, `segment` and its `logkeeper_keys`, `clock`, `leases`, `envelope`, `kms`, `files`, `aws_kms` | [Data keys and erasure](SPEC.md#1-per-segment-data-keys-k_s--payload-sealing) |
| `logkeeper-proto` | `segment`, `wire` and its `encode` and `decode` | [Format and wire versions](CONTRACT.md#8-format--wire-versions-hard-cutover) |
| `logkeeper-proto` | `objects`, `hint`, `hint_trie`, `presence`, `directory` with `view` and its `codec`, `view_chain`, and `view_lease` | [Hints](SPEC.md#23-liveness-hints), [pool change feed](SPEC.md#11-pool-change-feed) |
| `logkeeper-proto` | `owner` | [Pool change feed](SPEC.md#11-pool-change-feed), [wire versions](CONTRACT.md#8-format--wire-versions-hard-cutover) |
| `logkeeper-net` | `certificate`, `client`, `kwire`, `lifetime`, `port`, `s3_objects`, `segment`, `transport` and its `budget`, `client`, `crypto`, `discovery`, `identity`, `peer`, `pool`, `resolver`, `serve` and `verify` | [Identity and connections](SPEC.md#7-identity-signkind-and-hot-reload-idealmd-03-item-2), [format and wire versions](CONTRACT.md#8-format--wire-versions-hard-cutover) |
| `logkeeper` | `log::heads` and its `seal` and `take_over`, `log::genesis`, `log::local`, `register` | [Head authority and lifecycle](SPEC.md#4-head-register--lifecycle-seal) |
| `logkeeper` | `writer` and its `append`, `checkpoint`, `lanes` and `pipeline`, `log::segment_io` | [Batch seals](SPEC.md#10-heads-v1-built-unverified), [operations](CONTRACT.md#5-operations-role-traits-api-v1) |
| `logkeeper` | `log::reads`, `log::recovery_bound`, `log::maintenance` and its `fence`, `recovery`, `admission` | [Reader rule](SPEC.md#5-one-reader-rule-idealmd-03-item-1), [keeper laws](SPEC.md#22-keeper-state-machine--laws) |
| `logkeeper` | `hints`, `node`, `net` and its `s3`, `log::clock`, `log::advances`, `owner_feed` | [Hints](SPEC.md#23-liveness-hints), [keeper laws](SPEC.md#22-keeper-state-machine--laws), [pool change feed](SPEC.md#11-pool-change-feed) |
| `logkeeper-keeper` | `core` and its `append`, `apply`, `fence`, `genesis`, `live`, `read`, `retention`, and `trim`, plus `identity` and `witness` | [Keeper laws](SPEC.md#22-keeper-state-machine--laws) |
| `logkeeper-keeper` | `store` and its `advance_checkpoint`, `advance_error`, `change`, `checkpoint`, `commit`, `durability`, `format`, `wal` and `witness` | [Keeper laws](SPEC.md#22-keeper-state-machine--laws), [formats](CONTRACT.md#8-format--wire-versions-hard-cutover) |
| `logkeeper-keeper` | `advances` and its `index`, `outbox`, `shard`, and `owner` with `checkpoints`, `replay`, `retention`, `snapshot`, and `watermarks` | [Pool change feed](SPEC.md#11-pool-change-feed) |
| `logkeeper-keeper` | `store::source_lease`, `store::source_routes`, `store::source_wal`, `store::owner` and its `codec`, `domains`, `holds`, `incoming`, `traffic` and `views` | [Pool change feed](SPEC.md#11-pool-change-feed) |
| `logkeeper-server` | `config`, `main`, `serve`, `service`, `metrics`, `hints` and its `local` | [Operator guide](../operator-guide.md), [hints](SPEC.md#23-liveness-hints), [identity](SPEC.md#7-identity-signkind-and-hot-reload-idealmd-03-item-2) |
| `logkeeper-server` | `advance_forwarder`, `forwarding` with its `dispatch`, `pacing`, `routes` and `views`, `membership`, `range_policy` | [Pool change feed](SPEC.md#11-pool-change-feed) |
| `logkeeper-testkit` | `reference` and its `advances`, `clock`, `fault_state`, `faults`, `heads`, `hooks`, `maintenance`, `reads`, `world` and `writer`; `advance_feeds`, `counting`, `fault`, `fault_registers`, `fuzzing`, `identity`, `memory`, `memory_hints`, `segment_keys`, `test_support` | [Verification](../../verification/README.md), [pool change feed](SPEC.md#11-pool-change-feed) |
| `logkeeper-testkit` | `conformance::log_history`, `conformance::log` and its `advances`, `annex`, `checkpoint`, `drop`, `heads`, `live_move`, `reads`, `seals`, `split`, `support`, `terminal`, `witness` and `writer` | [Operations](CONTRACT.md#5-operations-role-traits-api-v1) |

The workspace crate roots assemble the listed production modules. The standalone
replay checker and fuzz targets follow the [verification guide](../../verification/README.md). Each inline or sibling test module
exercises its owning module's law.
