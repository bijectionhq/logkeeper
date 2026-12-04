# Operator guide

This guide covers running a Logkeeper journal: configuring a keeper, bootstrapping a
journal, running the reconciler, changing the roster by hand, watching the metrics and
deploying on AWS. The design is [`docs/endgame/SPEC.md`](endgame/SPEC.md) (revision 3); the
consumer API is [`docs/endgame/CONTRACT.md`](endgame/CONTRACT.md). Run `logkeeper --help`
for the exact command lines.

A **journal** is a roster of keepers in one cell (or, for the region anchor journal, in
region scope) and the virtual logs placed on it. A log is a chain of sealed segments. Each
segment lives on a small fixed ensemble: three voters, one per zone, for a data journal;
five voters, 2/2/1, for the region anchor journal. The writer's session extends a log onto
a new segment when a keeper is lost, retiring or overloaded; no ensemble is reconfigured in
place.

Who writes a log is decided by the keepers alone. A node holds a database because the
keepers admitted its `Writer` claim, either after the previous holder's `release` or after
the genesis `q_W` of quiet. There is no lease, guard or placer. You run keepers, two or
more reconciler replicas per journal, and, once per journal, `journal init`. Nothing in
normal operation needs an operator.

## Build

```sh
cargo build --locked --release -p logkeeper-server --bin logkeeper   # the keeper binary, target/release/logkeeper
```

Use Rust 1.94.1 or newer. The images are built as in [`deploy/README.md`](../deploy/README.md#build-the-image).

## Configure a keeper

`logkeeper keeper --config FILE` reads one JSON file. Unknown fields are refused.

```json
{ "keeper": "UUID", "zone": "eu-north-1a", "journal": "<32 hex digits>",
  "listen": "0.0.0.0:5448", "metrics_listen": "127.0.0.1:9448",
  "identity": "/var/lib/logkeeper/identity", "data": "/var/lib/logkeeper/data",
  "certificate": "PATH", "private_key": "PATH", "ca": "PATH",
  "history_keys": ["/var/lib/logkeeper/identity/history-0000.pk8"],
  "reserve_bytes": 10737418240, "sync_mode": "full", "q_cell_ms": 10000,
  "archive": { "bucket": "logkeeper-archive-REGION", "horizon_secs": 604800 },
  "stamp": { "max_error_ms": 1000, "margin_ms": 5 } }
```

- `keeper` must equal the certificate's `urn:logkeeper:node` UUID, and the certificate's
  pool must be the reserved pool `keepers`. The keeper refuses to start otherwise.
- `journal` is the journal whose roster enrolled this keeper. Its steward may raise the
  keeper's create floor and request forgetting.
- `certificate`, `private_key` and `ca` are the keeper's mutual TLS 1.3 identity (ALPN
  `logkeeper/kernel/2`). Every caller presents a certificate with
  `urn:logkeeper:{node,cell,pool}` URI SANs and nothing more: a certificate names who is
  speaking, never what it may do (a leftover `urn:logkeeper:role` SAN is ignored). A keeper
  closes any connection whose certificate names another cell.
  Keepers admit a caller by the scopes in each segment's genesis, never by an allowlist:
  - `node`: `Writer` claims inside the genesis `writer_scope`, and reads inside
    `writer_scope ∪ reader_scope`. After a claim, writer requests are accepted only from the
    key the tenure recorded.
  - `steward`: `Custody` claims on segments whose genesis is in its cell, under which it may
    extend onto new members with both scopes, the journal, the parameters and the durability
    unchanged, and release. It never appends data. For its own journal it also writes roster
    records, raises create floors and requests forgetting.
  - `repairer` and `keeper`: reads of history for repair and archive confirmation.
- `identity` holds `store_id` and the history keys; `data` holds the WAL, checkpoints and
  leaf ledgers. On fresh mounts the keeper enrolls itself; afterwards it reopens and refuses
  to serve when the two `store_id` values are missing or differ. Never copy a `store_id`
  onto a blank disk or restore an earlier disk snapshot: an old identity would vote after
  forgetting its promises. A lost disk is a new keeper with a new UUID.
- `history_keys` are Ed25519 PKCS#8 DER files, newest last. The keeper signs what it commits
  with the newest. A key equal to the TLS key is refused.
- `reserve_bytes`: when admitting records would leave less free space than this, the
  keeper answers `Busy` (callers see `Unavailable`) and still admits record-free requests,
  such as claims and trims, so a successor can still claim and trim. Physical reclamation
  follows the trim floor in the background, so free space can lag it.
- `sync_mode` is `full` (the default). Put `data` on a local disk that honours it, and
  qualify the stack first ([qualification](../deploy/README.md#qualify-fsync)).
- `q_cell_ms` is `Q_cell`, the cell constant below which a genesis's `q_W` is refused.
  `Q_cell ≥ Λ/(1−ρ)` is a deploy gate (SPEC P1, OD-SP5).
- `archive` runs the in-keeper archive driver: committed slices go to the region's archive
  bucket, and the keeper forgets what the archive holds. `bucket` defaults to
  `LOGKEEPER_ARCHIVE_BUCKET`. `horizon_secs` is `H_arch`, how long archived records are kept
  (default 7 days, refused below one hour). The archive serves repair, change feeds and
  `Durability::Archived`. It is not a restore path: RTDB restores by an as-of fork over its
  current root (SPEC §5.9).
- `stamp` bounds the realtime clock when the keeper signs a time challenge (`stamp`, law
  L1-T): it refuses when the clock's error bound exceeds `max_error_ms`, and adds `margin_ms`
  to the kernel's estimate.
- `metrics_listen` serves Prometheus text at `/metrics` over plain HTTP. Bind loopback and
  scrape it with a node-local agent.

## Run

```sh
logkeeper keeper --config /etc/logkeeper/keeper.json
```

The process serves until SIGINT or SIGTERM. A restart replays the WAL before it serves. A
storage I/O error at runtime exits the process with status 74: run it under a supervisor
with restart backoff, alert on repeated exits, and read the first I/O error and the device
logs before returning a flapping keeper to service. A copy whose data cannot be rebuilt
locally is recorded `Gone` and answers as missing; the reconciler treats it like a lost
member and extends the log away from it.

When restarting keepers by hand, bring each one back into service before stopping a second
keeper of any ensemble. In a deployed pool the reconciler's `deploy` class does this for you.

## Start a journal

Run once per journal, after its first keepers serve.

```sh
logkeeper journal init --journal HEX --voters N --keepers UUID@HOST:PORT,... \
  --certificate PEM --private-key PEM --ca PEM --out ANCHOR
```

`--voters` is 3 for a data journal and 5 for the region anchor journal. Pass that many
keepers, spread one per zone before any zone gets a second, and never more per zone than
the cap (1/1/1 or 2/2/1). The identity is a `steward` certificate for the journal. Init
bootstraps the journal's own log on those keepers and writes its **anchor**, which every
proof verifies against. On AWS, `deploy/init-journal.sh` picks the keepers, runs init and
publishes the anchor to SSM ([deployment guide](../deploy/README.md#initialize-a-journal)).

## The reconciler

`logkeeper reconcile --config FILE` runs the journal's reconciler under its steward
certificate (`urn:logkeeper:role:steward`, the cell, the keeper pool as its pool, and
`urn:logkeeper:journal:<032x>`). Run two or more replicas: they run without election, every
act is safe to duplicate, and custody and drill work is partitioned among them. It observes,
plans and acts every `tick_secs`, with one token bucket per class:

| Class | What it does |
| --- | --- |
| `roster` | Registers and enrolls new keepers and completes their launch hooks; retires lost and leaving keepers and raises their create floor; sets each zone's desired count from `segments_target` within `min_per_zone` and `max_per_zone`; sheds idle segments from a keeper above `segments_high` down to `segments_low`; appends a roster `Snapshot` every `snapshot_every` roster records |
| `custody` | For each log that names a lost, retired or overloaded keeper and has no live holder: `claim(Custody)` (granted at once when the tenure was released, otherwise after `q_W`), `extend` onto healthy keepers with both scopes unchanged, then `release` to nobody. A log under a live holder is left to it: the holder's own session extends it |
| `deploy` | Rolls the keeper binary in place, one keeper at a time, only when every copy on that keeper has its other voters answering |
| `drill` | Every `drill_period_secs`, verifies `drill_per_round` sampled segments' archived slices against their genesis. Read-only: it never claims, extends or releases |

The configuration (JSON) names the `journal`, `certificate`, `private_key`, the keeper
`discovery` domain (`<keeper uuid>.<domain>` resolves to a keeper), the `fleet` program
(`deploy/reconcile/fleet.sh`), `voters`, the roster watermarks above, `silent_after_secs`,
`custody_concurrency`, `resweep_secs`, `deploy_settle_secs`, the drill settings, `budgets`
per class and `metrics_listen`. On AWS the module writes it ([deployment
guide](../deploy/README.md#keeper-lifecycle)).

A compromised steward can fence parked logs of its cell. It cannot write data or change a
scope.

## Change the roster by hand

The `roster` class does this in a deployed pool. By hand, with a steward identity:

```sh
logkeeper journal kernel enroll --anchor ANCHOR --keeper UUID --certificate PEM --private-key PEM --ca PEM [--keepers UUID@HOST:PORT,...]
logkeeper journal kernel rotate --anchor ANCHOR --keeper UUID ...   # a new history key
logkeeper journal kernel retire --anchor ANCHOR --keeper UUID ...
logkeeper journal kernel end    --anchor ANCHOR --size N ...        # end the journal's own log
```

Each prints the roster position it committed. To rotate a history key, add the new key file
last in `history_keys`, restart the keeper and run `rotate`. Segments created or extended
after that use the new key; keep the old file while any chain still names it.

## Keeper loss and lost segments

A lost keeper needs no operator step. Live holders extend their own logs away from it; the
`custody` class extends parked and holderless logs; the `roster` class retires it and the
Auto Scaling group replaces the instance with a new identity. Data acknowledged on the lost
keeper's segments survives on the other members and, below the archive cut, in the archive.

A segment that loses its majority before it was archived or extended stops: its log refuses
until keepers return. Positions under the confirmed archive cut survive. Recovery is a
declared-loss salvage, an owner step: the owner declares the loss, and RTDB builds a
successor incarnation from the archived prefix with a `Lineage` record (SPEC §5.9).
Writes acknowledged after the declared cut are lost.

## Metrics and alerts

The keeper exports `logkeeper_up`, `logkeeper_segments_hosted` and
`logkeeper_leaves_forgotten`. The reconciler exports its roster, custody, deploy, drill and
budget series; the [deployment guide](../deploy/README.md#monitor) lists them with what to
check. [`deploy/prometheus/logkeeper-alerts.yml`](../deploy/prometheus/logkeeper-alerts.yml)
holds the alerts and `logkeeper-alerts.test.yml` their `promtool test rules` cases;
[`deploy/grafana/logkeeper.json`](../deploy/grafana/logkeeper.json) is the dashboard.

| Alert | Do |
| --- | --- |
| `LogkeeperKeeperDown` | Check the instance and its disk. The reconciler retires it after `silent_after_secs` and custody extends its logs away. |
| `LogkeeperKeeperLost` | Nothing, unless it persists: the roster class is replacing it. |
| `LogkeeperDrainStuck` | A retired keeper still holds live copies. Check `logkeeper_custody_held_total` (left to live holders) and the custody budget. |
| `LogkeeperSegmentsWithoutMajority` | Page. Some segment has no reachable majority. Restore the keepers if you can; otherwise follow [lost segments](#keeper-loss-and-lost-segments). |
| `LogkeeperPlacementDegraded` | No roster ensemble satisfies the zone cap. Add capacity in the short zone. |
| `LogkeeperKeeperOverloaded` | The roster class is shedding idle segments; hot segments move when their holders extend. Check `segments_high`. |
| `LogkeeperArchiveDrillCorrupt` | Page. Archived bytes do not verify. Keep the archive objects for analysis. |
| `LogkeeperKeeperDeployStuck` | A keeper is behind its pinned binary. Check its host's `logkeeper-pin.timer` and a lost keeper holding the rollout. |

The keeper rules for WAL, disk, quota, corruption and certification series read series the
endgame keeper does not export yet, so they never fire. Watch device latency and free space
from the host until they return.

## Develop locally

The in-process cluster, `logkeeper dev` and the timed-original clock were removed with the
writer and repairer paths they were built on. In Rust tests, `logkeeper::stream::testing`
(feature `testing`) has the deterministic I/O schedule (`dst`) and `FaultJournal`, which
scripts faults around any `journal_contract::Journal`, `Keepers` included. The reference
journals `MemoryJournal` and `FileJournal` in `journal-contract` model virtual logs without
keepers ([contract README](../contract/README.md)).

## Deploy

The AWS module runs one keeper pool per journal on EC2 NVMe instance store, with a Cloud Map
namespace, keeper identities from the region's Private CA, the journal's reconciler on ECS
and, once per region, the archive bucket. The procedure is in the [deployment
guide](../deploy/README.md):

1. Build and push the keeper and reconcile images.
2. Instantiate the module per journal (one per cell data journal, one for the region anchor
   journal) and apply. Keepers mint their UUID and keys on first boot.
3. Run `deploy/init-journal.sh` once per journal, then `terraform apply -refresh-only`.
4. Load the alerts and the dashboard.

New keeper releases roll out through the `deploy` class when you publish a new image digest
([roll a keeper release](../deploy/README.md#roll-a-keeper-release)). RTDB cells consume the
journal through their own module, which provisions the cell's CA and issuance function.
