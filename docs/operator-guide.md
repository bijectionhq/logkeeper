# Operator guide

This guide covers running a Logkeeper journal: configuring keepers and the repairer,
starting a journal, replacing keepers, watching the metrics, inspecting a stopped keeper,
developing against a local cluster and deploying on AWS. The specification is
[`verification/target-journal.md`](../verification/target-journal.md). The exact command lines
are in `logkeeper --help`.

A **journal** is a set of streams over a roster of keepers. Each stream lives on three
keepers, normally one per zone, and its writer (RTDB) drives every change. You run keepers,
one repairer, and, once per journal, `journal init`.

## Kernel keeper operations

For clusters running the kernel release, the Logkeeper journal and RTDB root and activation
streams each have five voters, with at most two per failure domain. Application streams have
three voters, with one per failure domain. Use the [kernel deployment profile](../deploy/README.md#kernel-deployment-profile)
to bootstrap a new journal.

### Store enrollment and replacement

Enrollment records the same `store_id` in the identity directory and the data directory.
Keep the two directories bound to the same enrolled keeper UUID. The keeper refuses to
serve if the data directory is empty for an enrolled identity or if the two `store_id`
values are missing or differ. After a startup refusal, restore access to the original
matched store as last used or replace the keeper. Copying an old `store_id` onto a blank
disk or restoring an earlier disk snapshot would let an old identity vote after
forgetting its durable promises.

After disk loss, preserve the old keeper UUID in the incident record. Provision a replacement
with a new keeper UUID, history key and `store_id`, then enroll it and repair affected
ensembles from surviving members. Confirm that a five-member ensemble has at least three
available voters and a three-member ensemble at least two. The replacement becomes a voter
only after durable learner catch-up and a committed `Reconfigure` link.

Use a unique, permanent path for each configured history key. To rotate a key, install it
at a new path and enroll it. The keeper destroys an unreferenced private key and retains a
durable public-key record so it can finish retirement after restart. Keep retired paths
reserved for that record.

### Full sync and free-space reserve

Use the production build and a storage stack that passed the
[power-cut qualification](../deploy/README.md#qualify-fsync). The kernel production keeper
uses Full sync and requires the filesystem and device to honor it. A mount that refuses
the required sync cannot serve.

Size the disk so `reserve_bytes` remains free under normal peak load. If admitting an
accept that adds records would leave less than the reserve, the keeper replies `Busy`.
The caller sees `Unavailable`. The keeper continues to admit record-free requests,
including promises, link-only accepts, publication, trim and loss records. This lets a
successor seal and trim after a writer failure. Check trim progress and filesystem
headroom when `Busy` rises. Trim makes the floor durable before it replies. Physical
reclamation follows in the background, so free space can lag the floor.

### I/O failure and Gone copies

A storage I/O error at runtime stops service and exits the process with status 74. Use a
supervisor with restart backoff and alert on repeated exits. On restart, the keeper checks
store identity and replays the published WAL before serving. Inspect the first I/O error
and the device and filesystem logs before returning a flapping keeper to service.

When WAL recovery, reads or scrub detect stream data that cannot be rebuilt locally,
the keeper durably records `Lose`. The copy becomes `Gone`, answers as missing, and appears as
`Lost` in keeper listings. Other streams on that keeper can still serve. Treat the affected
copy as a lost voter and track loss and replacement progress even if the keeper is up.
With a surviving majority, repair only the affected stream copy. After majority loss, freeze
the affected stream and use verified salvage on a surviving copy to start a successor.
Only salvage pages that verify against the certified leaves. Report the suffix beyond the
largest verified cut as lost.

## Build

```sh
cargo build --locked --release --features stream          # keeper, repair, journal, inspect, verify, forget
cargo build --locked --release --features testing         # adds `logkeeper dev`
```

Use Rust 1.94.1 or newer. The image build is in [`deploy/README.md`](../deploy/README.md).

## Configure a keeper

`logkeeper keeper --config FILE` reads one JSON file.

```json
{ "keeper": "UUID", "zone": "eu-north-1a",
  "listen": "0.0.0.0:5448", "metrics_listen": "127.0.0.1:9448", "data": "/var/lib/logkeeper",
  "tls": { "certificate": "PATH", "private_key": "PATH", "ca": "PATH" },
  "history": { "keys": ["/etc/logkeeper/history-0000.pk8"] },
  "clients": ["urn:logkeeper:client:NAME"], "writers": ["urn:logkeeper:client:NAME"],
  "limits": { "stream_quota_bytes": 8589934592, "max_record_bytes": 33554432,
              "round_bytes_per_stream": 4194304, "round_requests": 64 } }
```

- `keeper` is the UUID in the certificate's URI SAN `urn:logkeeper:keeper:UUID`. The keeper
  refuses to start when they differ.
- `tls` is mutual TLS 1.3. Clients present a certificate whose URI SAN is `urn:logkeeper:client:NAME`.
  A name in `clients` may read, and a name in `writers` may also create, seal, append, trim
  and delete. RTDB and the repairer need both.
- `history.keys` are Ed25519 PKCS#8 files (DER). The last is the keeper's newest key, and the
  keeper signs everything it commits with it. Keep older keys while any chain still names them.
  A key equal to the TLS key or the attestation key is refused. Keep these files beside the
  journal: a keeper that loses its disk is a new keeper, with a new UUID and key.
- `data` holds the WAL, the packs, the index and the per-stream ledgers. Put it on a local
  disk that honors `fsync`. Qualify the filesystem first ([qualification](../deploy/README.md#qualify-fsync)).
- `limits` bound a stream's bytes, a record, the WAL bytes one stream may take in a round, and
  the requests in a round.
- `sync_mode` is `"full"` (default) or `"fsync"`. Only `"full"` survives power loss on macOS.
- `clock` mounts the timed-original clock on a keeper that stages originals. See
  [timed original keeper mounts](../deploy/README.md#timed-original-keeper-mounts). Leave it out
  otherwise.
  For a shared keeper, set `clock.receiver_certificates_directory` to an absolute, protected directory and publish each issuer-signed certificate as `<application-stream-uuid>.json`.
  Keep `clock.cell`, `clock.rtdb_image`, and the independent issuer and clock keys at the keeper.
  The shared form uses the deployment, source and service scope in each signed certificate.
  Replace certificates atomically and provision the private clock service to answer the corresponding evidence scopes.
- `metrics_listen` serves Prometheus text at `/metrics` over plain HTTP. Bind loopback and
  scrape it with a node-local agent.
- `scrub` sets the background scrub of acknowledged data, on by default:
  `{ "enabled": true, "bytes_per_second": 33554432, "interval_secs": 86400 }`. A pass reads
  every packed record against its checksum and its ledger leaf, then every closed WAL segment
  frame by frame, at most `bytes_per_second` (which must be positive). The next pass starts
  `interval_secs` after the previous one started, or at once if a pass took longer. The first
  starts a minute after the keeper opens. It changes no data: replies, voting and availability
  do not change. It marks each damaged committed record for the repairer to restore
  ([damaged records](#damaged-records)). Set `"enabled": false` to turn it off.

## Run

```sh
logkeeper keeper --config /etc/logkeeper/keeper.json
```

The process serves until SIGINT or SIGTERM. A restart replays the WAL suffix after the last
checkpoint before it serves, and it signs its committed links again if it restarted before
a checkpoint. When restarting keepers on the same release, bring each keeper back into
service before stopping a second keeper of any ensemble.

## Start a journal

Run once per journal, after the three bootstrap keepers serve.

```sh
logkeeper journal init --url URL --tls DIR --out anchor
```

- `URL` has exactly three endpoints in the form `logkeeper+tls://HOST:PORT,HOST:PORT,HOST:PORT`.
  Each address can be prefixed by `UUID@`. Init authenticates the UUID from the keeper's certificate.
- `DIR` holds a writer's `certificate.pem`, `private-key.pem` and `ca.pem`.
- Init asks each keeper for its zone, newest history key, attestation key and proof of possession.
  The keepers must report distinct zones. Init creates the journal stream and writes a new
  **anchor** file. Every proof verifies against that original anchor and a stream ID.
- The command prints the initial named URL. Distribute it alongside the anchor. Future URL
  updates add routes under the same anchor.

Add or remove roster keepers afterwards, with the repairer's configuration:

```sh
logkeeper journal enroll --config repair-staged.json --keeper UUID --zone EXPECTED_ZONE
logkeeper journal enroll --config repair.json --keeper UUID   # replacement or key rotation
logkeeper journal retire --config repair.json --keeper UUID
```

For capacity, stage the candidate's route in every writer, reader and repairer before running
enrollment. The staged repair configuration must name the full certified roster and the
candidate, with a unique address for each keeper. The `--zone` form confirms the candidate's
authenticated identity and zone, and prints the configured URL after verifying the admission
against the anchor. See the [AWS capacity workflow and N-1 limits](../deploy/README.md#add-keeper-capacity).

To rotate a history key, add the new key file last in `history.keys`, restart the keeper and
run `journal enroll` for it. Writers move each stream onto the new key. When the keeper's
`logkeeper_history_keys{state="unreferenced"}` is nonzero for the old key, remove it from the
configuration.

### Redistributing healthy streams

After the staged route is installed and the keeper is enrolled, its UUID is eligible for healthy moves.
An application can call `Writer::rebalance(stream, epoch, loads, max_copy_records)` from the writer that owns the open epoch.
Supply fresh counts of current ensemble assignments by keeper, including zero for each empty keeper.
The writer picks a single move with the largest qualifying load gap of at least two replicas, preserving three distinct zones and any staging slot's installed attestation capability.
All three current members must confirm the writer's promise before it starts a copy.
The journal stream and voters already removed in this epoch are ineligible.

The call uses certified learner catch-up and returns whether it moved a replica.
The copy limit counts positions from the start of the stream, including trimmed positions whose proof leaves travel with the copy.
The writer drops the learner lane if appends push the assigned tail past the limit or catch-up takes more than five seconds.
Each writer and its clones run at most one healthy move at a time.
Refresh counts between calls so subsequent moves reflect the new placement.
Departed copies can remain on disk after the move.

## Repair

A live writer replaces a lost keeper in its own streams, after 5 s without an answer. The
repairer handles streams with no live writer.

```json
{ "tls": { "certificate": "PATH", "private_key": "PATH", "ca": "PATH" },
  "journal_url": "logkeeper+tls://UUID@HOST:PORT,...", "anchor": "PATH",
  "lane_timeout_secs": 5, "idle_after_secs": 60, "probe_secs": 1, "repair_concurrency": 8,
  "metrics_listen": "127.0.0.1:9449" }
```

The certificate must be in every keeper's `writers` and `clients`. The URL names every roster
keeper, spares included. Run one repairer.

```sh
logkeeper repair --config repair.json                  # probe loop
logkeeper repair --config repair.json --lost UUID      # one pass for a declared keeper
```

The loop probes every keeper, declares one lost after `lane_timeout_secs` without a reply, and
repairs its streams on every pass until none names it.
`repair_concurrency` bounds simultaneous keeper listing requests during discovery and simultaneous stream jobs during repair, and defaults to 8.
For each stream that a majority of its ensemble reports idle for `idle_after_secs`, with no keeper that answers reporting it active, the repairer seals
the stream above every promise, copies it to a spare chosen from the roster, and appends the
`Reconfigure` link once the spare holds the whole history. It leaves an active stream to its
writer. It then discards the departed copy and
orphan learners.
`--lost` runs one pass and fails when a discovered stream still needs work or a keeper listing could not be completed.
The daemon logs incomplete listings and exports their count as `logkeeper_repair_incomplete_listings`.

An outcome is one of: `reconfigured`, `discarded stale copies`, `no spare` (add a roster
keeper in a zone with free capacity), `stream lost` (below), or `repair failed`, which a later
pass retries. Replacing a keeper after a disk loss: start the replacement (it takes a new
UUID), `journal enroll` it, run `repair --lost OLD`, then `journal retire OLD`.

### Damaged records

The probe loop also restores the committed records a keeper's scrub found damaged.
On every probe it asks each reachable keeper which records it found damaged.
For each one it verifies the record's leaf against the anchor, reads the record from another member and checks it against that leaf, then sends it to the damaged keeper.
The keeper accepts the copy only if it has the leaf its own ledger holds for that position, and answers once a checkpoint has made it durable.
A refused or unreachable copy changes nothing, and the next probe tries again.
The loop logs `restored damaged records count=N`, and each record it cannot restore once, as `damaged record not restored keeper=… stream=… lsn=…` with the reason.
It cannot restore a timed original, or a record no other member still holds.
A restart forgets which records were damaged until the next scrub pass finds them again.

### Lost streams

A stream that loses two of its three members is lost. Logkeeper does not recover it from a
minority and never reuses its ID. Writers get `Unavailable`, `logkeeper_streams_lost` rises and
`LogkeeperStreamLost` pages. A survivor holds the newest certified head a writer sent it,
and serves its records, leaves and chain through that head. RTDB salvages into a successor
stream, then you reclaim the survivor copy with `keeper forget` below.

### Closing for a destination

A client moving custody can permanently close a stream for a destination identified by an application-supplied digest.
The certified chain retains the digest alongside the final head and retained floor, so a client can verify the destination after the closing writer exits.
A retry naming the same digest returns the original close, and a request naming a different digest conflicts.
Upgrade keepers and proof readers before issuing destination-bound closes.
Earlier versions continue to read ordinary close links and refuse the new link encoding.

## Metrics and alerts

Keeper series at `/metrics`:

| Series | Meaning |
| --- | --- |
| `logkeeper_wal_round_seconds` | WAL round latency, sync and signature included |
| `logkeeper_mutation_before_wal_seconds` | Time from submission to the keeper queue to the mutation's first WAL write, including queue backpressure, admission and decisions |
| `logkeeper_payload_reads_outstanding`, `logkeeper_payload_read_charged_bytes` | Payload slots and byte charges held through read execution and reply delivery |
| `logkeeper_wal_uncheckpointed_bytes`, `..._limit_bytes` | WAL awaiting a checkpoint, and the limit that stops admission |
| `logkeeper_disk_free_bytes`, `logkeeper_disk_total_bytes` | The data directory's file system |
| `logkeeper_requests_total{kind,outcome}` | Requests by kind and outcome |
| `logkeeper_streams{role}` | Streams held, by `member`, `learner`, `departed`, `deleted` and `lost` |
| `logkeeper_stream_quota_used_ratio_max` | Fullest stream quota |
| `logkeeper_ledger_incomplete_streams` | Streams whose ledger lacks leaves |
| `logkeeper_certified_lag_records_max` | The most a stream's head leads its stored certified head |
| `logkeeper_corrupt_total` | Corruption detected on read, replay or scrub |
| `logkeeper_damaged_records` | Committed records the scrub found damaged that the repairer has not restored yet |
| `logkeeper_repaired_records_total` | Damaged records the keeper rewrote durably from a copy whose leaf matched its ledger |
| `logkeeper_scrub_findings_total{kind}` | Damage the scrub found: a `pack` record failing its checksum, a record whose `leaf` differs from the ledger, a damaged `ledger` leaf or frontier, or a closed `wal` segment that recovery would refuse (a damaged frame header, or a length that differs from its durable end) or whose damaged frame body would quarantine a stream. Each also counts in `logkeeper_corrupt_total` |
| `logkeeper_scrub_bytes_total`, `logkeeper_scrub_passes_total` | Bytes the scrub checked, and its completed passes |
| `logkeeper_scrub_last_pass_timestamp_seconds` | When the last scrub pass completed, 0 before the first. `time() - logkeeper_scrub_last_pass_timestamp_seconds > 2 * interval_secs` means the scrub stalled or is off |
| `logkeeper_history_keys{state}` | Keys that are `newest`, `referenced` by a chain or `unreferenced` |

Compare the p99 of `logkeeper_mutation_before_wal_seconds` with the p99 of `logkeeper_wal_round_seconds` on the same keeper.
A rise in the first metric with a steady WAL histogram places the delay before the first WAL write.
Check the payload gauges and `logkeeper_requests_total{kind=~"read|recover",outcome="busy"}` for read admission pressure.
Commit, takeover, and background operations reserve separate request and byte budgets on the keeper.
Use the `kind` label on `logkeeper_requests_total{outcome="busy"}` to see which operations reach their admission limits.
Read and Recover also reserve separate payload slots and bytes through reply delivery.
The first histogram counts each mutation that reaches its first WAL write, and the second counts rounds that finish writing, syncing and signing.

The repairer exports `logkeeper_repair_keepers_lost`, `logkeeper_streams_degraded`,
`logkeeper_streams_lost`, `logkeeper_repair_pending` and
`logkeeper_reconfigurations_total{outcome}`. Scrape it as `job="logkeeper-repair"`.

[`deploy/prometheus/logkeeper-alerts.yml`](../deploy/prometheus/logkeeper-alerts.yml) holds the
alerts, and `logkeeper-alerts.test.yml` the `promtool test rules` cases. [`deploy/grafana/logkeeper.json`](../deploy/grafana/logkeeper.json)
is the dashboard.

| Alert | Do |
| --- | --- |
| `LogkeeperKeeperDown` | Restart it. Check the disk. Repair starts itself after `lane_timeout_secs`. |
| `LogkeeperFsyncSlow` | The device is slow. Check it before it stalls admission. |
| `LogkeeperNotAccepting` | Checkpoints lag the WAL. The keeper asks writers to retry. Check the disk. |
| `LogkeeperDiskHeadroomLow`, `Critical` | Grow the disk or have the consumer trim. |
| `LogkeeperStreamNearQuota` | Have the consumer trim. A full stream refuses appends with `Full`. |
| `LogkeeperCorruption` | If `logkeeper_scrub_findings_total` rose, the log names the stream, LSN and file of each finding. A `pack` or `leaf` finding marks the record, and the repairer restores it from a peer: once `logkeeper_damaged_records` is back to 0 and `logkeeper_repaired_records_total` rose, a finding that was repaired needs no keeper replacement. A record that stays in `logkeeper_damaged_records`, a `ledger` or `wal` finding, or corruption found outside the scrub still needs one: stop the keeper, run `keeper verify`, and replace it if it fails, while its peers still hold good copies and before a restart refuses to open or quarantines a stream, or reads fall back. |
| `LogkeeperStreamsDegraded` | A stream has two copies. Check `logkeeper_repair_pending` and spare capacity. |
| `LogkeeperStreamLost` | Page. Follow [lost streams](#lost-streams). |
| `LogkeeperRepairStuck` | Streams wait on a writer that never repairs them. Check the repairer's log. |
| `LogkeeperCertificationLagging` | Writers do not piggyback heads. A loss now would lose more than intended. |

## Inspect, verify and forget

These read a keeper's data directory directly. They take its directory lock, so they refuse a
running keeper: stop it first. Each takes the keeper's configuration file.

```sh
logkeeper keeper inspect --config keeper.json [--stream UUID] [--json]
logkeeper keeper verify  --config keeper.json [--json]
logkeeper keeper forget  --config keeper.json --stream UUID
```

- `inspect` lists the streams with their view, role and chain tip. For one stream it prints its
  chain, view, ledger and certified head.
- `verify` checks WAL, pack and index checksums, each ledger root against its certified head
  and the chain certificates. It exits nonzero when any check fails.
- `forget` drops a lost stream's records and leaves on a stopped survivor and keeps the chain.
  It refuses a copy that is already departed or deleted. Use it after the consumer has
  salvaged the stream.

## Develop locally

```sh
logkeeper dev --dir /tmp/lk [--keepers 3] [--principal urn:logkeeper:client:NAME]...
```

Needs a build with feature `testing`. It starts loopback keepers with a generated CA, runs
`journal init`, writes `url`, `anchor` and `clients/NAME/{certificate.pem,private-key.pem,ca.pem}`
under `DIR`, and prints the journal URL. A second run reuses them. The default principal is
`urn:logkeeper:client:dev`. Stop it with SIGINT. In Rust tests use
`logkeeper::stream::testing::Cluster` (`start`, or `in_memory` for a socketless cluster), which
adds faults, a timed clock and `FaultJournal`.

## Deploy

The AWS module runs the three bootstrap keepers and optional capacity on EC2 NVMe instance
store, with private DNS, AWS Private CA identities and a digest-pinned image.
The full procedure is in the [deployment guide](../deploy/README.md).

1. Build and push the image (`deploy/build-binaries.sh`, `deploy/tests/image.sh`).
2. Instantiate the module and apply. The keepers mint their UUID and history key on first boot,
   so Terraform cannot name them, and the module outputs the unnamed `keeper_endpoints`.
3. Issue a writer identity with `deploy/issue-client.sh`.
4. Run `deploy/init-journal.sh journal-init.json TLS_DIR BOOTSTRAP_DIRECTORY`. It runs
   `logkeeper journal init`, saves its result and publishes the named URL and anchor to SSM.
5. `terraform apply -refresh-only`. The module then outputs `journal_url` and `anchor`
   (base64). Hand consumers those two and a client certificate, private key and CA.
6. Wire the alerts and the dashboard, and run the repairer with a writer identity.

To replace a keeper after a disk loss, replace only its instance, then follow the
[repair](#repair) steps. See [release replacement](../deploy/README.md#replace-a-release)
for bringing up a new software release.
