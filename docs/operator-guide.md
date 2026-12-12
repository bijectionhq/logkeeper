# Operator guide

Logkeeper runs one keeper pool per cell. Nodes choose a segment's three keepers
from distinct zones using self-published hints. The database's head register
selects its writer, and sealing fences the previous segment before installing a
successor. See the [specification](endgame/SPEC.md) and [consumer contract](endgame/CONTRACT.md).

## Build and configure

The keeper binary is `logkeeper` from the `logkeeper-server` package. Use the
[image build steps](../deploy/README.md#build-the-image) for a release.

`logkeeper keeper --config FILE` reads JSON and rejects unknown fields. Start
from the [example configuration](../deploy/tests/keeper.example.json). The
[deployment config reference](../deploy/README.md#the-keeper-config) lists the
fields the AWS module supplies.

- `keeper` must match the certificate's `urn:logkeeper:node` UUID. The
  certificate must name the reserved `keepers` pool and the cell this process
  serves. Callers present mutual TLS 1.3 identities over ALPN
  `logkeeper/kernel/3`. The connection is restricted to that cell, and the
  segment's genesis and writer key govern request authorization.
- `data` holds the segment WAL under `segments/` with full durability.
- `quiet_ms` is the minimum writer silence for a non-writer fence. Use the
  same value on the nodes. An empty segment can expire after
  `segment_expiry_secs`, which must be at least 60 times the quiet interval.
  A keeper at `capacity` can refuse new segments with `SegRefusal::Full`.
- Member networking is IPv6 only (R128). Every member reuses one local IPv4
  block, for NAT/NAT64 and IPv4-only AWS endpoints only, so a keeper never
  advertises, listens on or admits IPv4.
- `listen` is the segment wire's listener, an IPv6 address: `[::]:5448`
  binds one IPv6-only socket (`IPV6_V6ONLY` on). An IPv4 `listen`, `0.0.0.0`
  included, or an IPv4-mapped one is refused at startup (`AddressRefused`),
  and the keeper closes a peer arriving from an IPv4-mapped address before
  TLS. `metrics_listen` is IPv6 too (`[::1]:9448`).
- `hints` advertises the keeper's addresses and liveness under `hint/<cell>/`,
  in its leaf `hint/<cell>/<zone>/b<prefix>/` of its zone's bucket trie. The
  trie splits itself as keepers join (no leaf holds more than 64), so there
  is no bucket count to configure. Hosted keepers publish to the registers
  bucket, advertising `hints.advertise`: a list of 1 to 16 literal
  `[ipv6]:port` endpoints the keeper is reachable at, for example
  `["[fd00::17]:5448"]` (a single string is refused, and so is an IPv4,
  IPv4-mapped or host-name entry). Nodes try the addresses in order and
  never dial IPv4. For local development a `::1` listener can publish its
  own address to an absolute `hints.directory`.
- Owner-addressed pool feeds require `advance_directory` on the keepers,
  with the application pools and shared drift bound. The directory uses
  the same storage as `hints`. For Terraform pass `advance_directory.pools`
  and `advance_directory.drift_ms` to `logkeeper-cluster`. The module grants
  the keeper access to the named pools under
  `dir/<cell>/<pool>/`. Keepers also need mTLS connectivity to one another on
  their segment listeners.
- `draining: true` starts the keeper draining (see below).
- The keeper checks the certificate, private key and CA files at the renewal
  point. `identity_reload_ms` sets the retry interval after that point.
  Certificates are short-lived (at most 7 days): something outside the
  keeper renews them for the same key and replaces the files atomically
  (on AWS, `logkeeper-renew.service`). The keeper installs a renewal for new
  handshakes without a restart, never presents or signs with a certificate
  outside its validity window, and exports where it stands
  (`logkeeper_certificate_*`, SPEC §7.3).
- `metrics_listen` enables Prometheus text at `/metrics` over plain HTTP.
  The shipped launcher binds to loopback. A non-loopback listener requires
  `metrics_bearer_token_file`, a readable file containing one bearer token.
  When configured, clients must send `Authorization: Bearer <token>` for
  both GET and HEAD. Put remote scrapes behind TLS.
- The keeper shares an in-flight wire-byte budget across its connections.
  It defaults to a quarter of the smaller available Linux host or container
  memory limit, with a 16 MiB floor and a 256 MiB fallback when neither limit
  is available. Set `in_flight_memory_mib` to override the budget.
  Requests and replies each have half of it. An idle socket closes after 30 seconds.

Upgrade nodes and keepers together for transport format 3. Remove
`LOGKEEPER_CONNECTION_MEMORY_MIB` from the keeper environment before starting
the new binary. The keeper refuses that retired setting.

## Run and restart

Format 22 adds the storage domain to every segment genesis (R88) and
requires a coordinated RTDB and keeper upgrade, and data-pool node
certificates that name their domain (`urn:logkeeper:domain:<d>`). To recover
a legacy `segments.wal` or other pre-format-22 data, retain a copy of the
complete data directory and use the matching release to read and export the
application records. Import through format 22 writers into a fresh store.
Recreate feed cursors against the new store.

```sh
logkeeper keeper --config /etc/logkeeper/keeper.json
```

The process replays the WAL before serving. It shuts down on SIGINT or SIGTERM.
Bring a restarted keeper back into service before stopping a second member of
any segment ensemble. Follow the [keeper lifecycle](../deploy/README.md#keeper-lifecycle)
for disk loss and replacements.

## Drain a keeper

Drain a keeper before retiring it or replacing its host. A draining keeper:

- refuses every new segment's genesis with `SegRefusal::Draining`, a definite
  refusal: it records nothing, and the writer places the segment on another
  keeper of the zone;
- keeps serving the segments it already holds (appends, reads, fences and
  repairs) until their writers roll onto new segments, at the latest after
  `D_seg`;
- advertises `Draining` in its hint, so nodes stop choosing it at their next
  hint refresh. A node that still holds an older `Active` hint meets the
  refusal and retries elsewhere.

Enter draining in either way:

- set `"draining": true` in the configuration and restart the keeper, or
- send `SIGUSR1` to the running process (`kill -USR1 <pid>`). It logs
  `SIGUSR1: draining` once.

Draining is not persisted and has no off switch at run time: to take new
segments again, restart with `draining` unset. Watch
`logkeeper_segments_live` fall to zero (or wait `D_seg`) before stopping the
keeper, then follow the [keeper lifecycle](../deploy/README.md#keeper-lifecycle).

## Keeper loss and lost segments

A healthy quorum can fence a segment, recover its end, and let a node seal onto
new members. If a fence is sent and the quorum cannot be reached, the caller
sees `WriteError::Unknown` with cause `Keepers`. Restore quorum where possible.
Declared loss requires evidence of quorum loss and cuts history at the newest
durable checkpoint or birth basis. See [seal transitions](endgame/SPEC.md#4-head-register--lifecycle-seal).

## Metrics and alerts

`logkeeper_forwarding_failures_total` counts unsuccessful forwarding work by lane.
`logkeeper_keeper_lease_failures_total` counts failed lease renewals by refusal.

The keeper exports `logkeeper_up`, `logkeeper_segments_live`,
`logkeeper_witness_ahead_seconds` and `logkeeper_witness_stuck`. Follow the
[monitoring guide](../deploy/README.md#monitor) to scrape them and use the
[Prometheus rules](../deploy/prometheus/logkeeper-alerts.yml) and
[Grafana dashboard](../deploy/grafana/logkeeper.json).

## Develop locally

Use `logkeeper_testkit::MemoryLog` as the reference implementation and
`logkeeper_testkit::MemoryKeepers` and `MemoryPort` to drive the keeper state
machine in process. `FaultLog` injects typed outcomes at selected `LogCall`s.
See the [simulation guide](../verification/simulation/README.md).

## Deploy

The [Terraform module](../deploy/README.md#inputs) provisions a cell's keepers on
EC2 NVMe instance store, with one Auto Scaling group per zone and a CA-issued TLS
identity per keeper. Use the [release rollout](../deploy/README.md#roll-a-release)
and [certificate renewal](../deploy/README.md#renew-a-certificate) procedures.


## Cell infrastructure and verification status

The keeper module runs one Auto Scaling group per availability zone on NVMe
instance-store hosts. The cell supplies the CA, keeper image and registers
bucket. The keeper role needs access to its scoped registers and image
credentials. The data and key buckets and multi-Region KMS keys belong to
RTDB. Keeper processes hold a CA-issued identity and ciphertext.

Keep runtime, infrastructure and formal dependencies at the same Logkeeper
revision for a composed release. [The implementation map](endgame/IMPLEMENTATION.md)
names the current owners and the [formal inventory](../verification/formal-inventory.md)
records the verification status for each model.
