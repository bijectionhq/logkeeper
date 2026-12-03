# Logkeeper deployment: one keeper pool per journal

The module deploys one journal's keeper pool in the caller's VPC: one Auto
Scaling group per availability zone over at least three zones, keepers on
EC2 NVMe instance store, a Cloud Map service under the region's
`keepers.<region>.internal` namespace, the journal's Logkeeper reconciler on
ECS (`logkeeper reconcile`, two or more replicas), and (once per region) the
archive bucket. A region runs one module instance per
cell data journal and one for the region anchor journal.

| Journal kind (`journal.kind`) | Voters per segment | Most per zone | Streams |
| --- | ---: | ---: | --- |
| `data` (a cell's application journal) | 3 | 1 | database logs of the cell |
| `anchor` (the region anchor journal) | 5 | 2 | none: signed time only |

The module exports this as `placement` (and both kinds as
`placement_profiles`). Logkeeper fills in each segment's ensemble from the
roster; RTDB never chooses keepers.

Nothing in normal operation needs an operator. The reconciler (SPEC §5.11,
OD-SP10) runs four classes, each with its own token bucket:

| Class | What it does |
| --- | --- |
| `roster` | Enrolls new keepers, retires and drains leaving ones, replaces lost ones, sets each zone's desired count, and snapshots the journal's roster |
| `custody` | Under its steward certificate: `claim(Custody)` → `extend` onto healthy keepers with both scopes unchanged → `release`, for every log that names a lost, retired or overloaded keeper |
| `deploy` | Rolls the keeper binary in place, one keeper at a time |
| `drill` | Verifies sampled archive slices, and runs seal-and-extend drills on idle, released logs |

Replicas run without election: every act is safe to duplicate, and custody
and drill work is partitioned among the running tasks. The operator
bootstraps each journal once.

## Build the image

Build the release with Rust's `aarch64-unknown-linux-musl` and `x86_64-unknown-linux-musl` targets, a musl C toolchain for each target, and the approved guarded Cargo entry point. For a cross-build, configure Cargo's linker and the C compiler that builds `ring` for each target. The example assumes the cross-compilers are in `PATH`.

```sh
export GUARDED_CARGO=/path/to/guarded-cargo.py
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-musl-gcc
export CC_aarch64_unknown_linux_musl="$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=x86_64-linux-musl-gcc
export CC_x86_64_unknown_linux_musl="$CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER"
source_checkout=$PWD
deploy/build-binaries.sh "$source_checkout"
deploy/tests/image.sh "$source_checkout/target/keeper-image"
```

For an RTDB release, set `source_checkout` to a clean Logkeeper checkout at the exact revision in RTDB's Cargo lock.
Run the packaging scripts from the checkout containing this recipe.
The build embeds the clean source revision in both binaries and stages them under `target/keeper-image/` in the selected source checkout.
Each platform image executes the staged binary during assembly and requires its compiled revision to match the OCI label.
The image test also compares the revision reported by each packaged executable with its image label.
Use a Docker image store with multi-platform support and build runners that can execute both architectures, using emulation if needed. [Docker multi-platform builds](https://docs.docker.com/build/building/multi-platform/)

Build the reconcile image from the same context, with `deploy/reconcile/fleet.sh`, `deploy/reconcile/entrypoint.sh` and `deploy/terraform/logkeeper-cluster/pki.sh` copied into it, and pin its digest in `reconciler.image`:

```sh
cp deploy/reconcile/fleet.sh deploy/reconcile/entrypoint.sh deploy/terraform/logkeeper-cluster/pki.sh "$context"
docker buildx build --platform linux/arm64,linux/amd64 \
  --build-arg "LOGKEEPER_REVISION=$(cat "$context/revision")" \
  -f deploy/reconcile/Dockerfile -t "$RECONCILE_IMAGE" --push "$context"
```

After both variants pass, set `RELEASE_IMAGE` to the tagged image in Logkeeper's private ECR repository in the module's region and account, and authenticate Docker to that registry.

```sh
context=$source_checkout/target/keeper-image
docker buildx build --platform linux/arm64,linux/amd64 \
  --build-arg "LOGKEEPER_REVISION=$(cat "$context/revision")" \
  -f deploy/Dockerfile -t "$RELEASE_IMAGE" --push "$context"
docker buildx imagetools inspect "$RELEASE_IMAGE"
```

Verify the index lists `linux/arm64` and `linux/amd64`. Use the top-level `Digest` from `imagetools inspect` for `image_digest` so each host can pull its variant. The container runs as UID and GID 10001 with the configuration at `/etc/logkeeper/keeper.json` and journal data at `/var/lib/logkeeper`. The configuration uses the JSON schema in [the stream journal spec](../verification/target-journal.md#121-configuration).

## Identities

Certificates name a node, its cell and pool, and its role, never a database:
`urn:logkeeper:node:<uuid>`, `urn:logkeeper:cell:<cell>`,
`urn:logkeeper:pool:<pool>`, `urn:logkeeper:role:<node|steward|repairer|keeper>`,
and for the `steward` role `urn:logkeeper:journal:<032x>`.

- **Keepers** mint their UUID, TLS key and Ed25519 history key on their
  instance store at first boot, issue their own certificate from the region's
  Private CA (template `EndEntityCertificate/V1`: they serve and call each
  other), and tag their instance `LogkeeperId=<uuid>`. Keys never leave the
  disk. A lost disk is a new keeper.
- **The reconciler** issues itself a `steward` certificate (OD-SP11) for its
  cell, the keeper pool and its journal at every start
  (`deploy/reconcile/entrypoint.sh`). Keepers admit it for `Custody` claims
  on the cell's segments, whose extends must keep both scopes; for `Writer`
  claims on the journal's own log (roster records and snapshots); and for
  `RaiseCreateFloor` and `Forget`. It never appends data or changes a scope:
  a compromised steward can fence parked logs of its cell, nothing more.
- **Nodes and workers** get certificates from their cell's issuer (SPEC §10),
  outside this module. Keepers admit them by the `writer_scope` and
  `reader_scope` in each segment's genesis; there are no allowlists.

**Archive bucket access.** Only keepers write the archive bucket. A log's
root object (`archive/<log>/root/<attempt>`) is written create-only by the
keepers of its first segment when they answer `Create`, through their own
archive store, not by the creating node (IMPLEMENTATION §8.7). RTDB nodes
therefore need no write permission on the archive bucket, for `create` or
anything else. Read access (`s3:GetObject` and `s3:ListBucket` on
`archive/*`) is optional: it lets a node start walks from hint and root
objects and serve `Durability::Archived` appends. Without it `create`
still works, walks start from the session cache and the anchors, and
`Durability::Archived` appends are refused `Unavailable`. Keepers that run
the archive driver (`[archive]`) need `PutObject` with `If-None-Match: *`
on `archive/*`; a keeper without it joins first segments without writing
their root, so a cell's keepers should agree on it.

## Inputs

```hcl
module "data_journal" {
  source            = "./deploy/terraform/logkeeper-cluster"
  name              = "cell-a-data"
  journal           = { id = "<32 hex digits>", kind = "data" }
  cell              = "cell-a"
  vpc_id            = var.vpc_id
  private_subnet_ids = var.keeper_subnets        # one per AZ, at least three
  keepers_per_zone  = { min = 3, max = 64 }       # min must exceed the zone cap
  discovery         = { namespace_id = aws_service_discovery_private_dns_namespace.keepers.id,
                        namespace_name = "keepers.${var.region}.internal" }
  client_security_group_ids = [var.node_sg, var.reconcile_sg]
  ami_id            = var.al2023_ami
  image_repository_name = "logkeeper"
  image_digest      = var.keeper_digest
  pki               = var.region_pki
  archive_bucket    = { name = "logkeeper-archive-${var.region}", create = false }
  reconciler        = { cluster_arn = var.ecs_cluster, subnet_ids = var.reconcile_subnets,
                        security_group_ids = [var.reconcile_sg], image = var.reconcile_image }
}
```

## Initialize a journal

Once the groups have launched their first keepers (the launch hooks hold them
in `Pending:Wait` until the reconciler completes them), bootstrap the
journal with an operator role that has `journal_init.initializer_policy_arn`:

```sh
terraform output -json journal_init > journal-init.json
deploy/init-journal.sh journal-init.json ca.pem ./journal-bootstrap
terraform apply -refresh-only
```

The script picks `voters` keepers that published their identity, spread one
per zone before any zone gets a second and never more than the cap (1/1/1 or
2/2/1), registers them in discovery and runs `logkeeper journal init` with a
`steward` certificate. It publishes the anchor to SSM, and for the anchor
journal into the region's anchor set (`/logkeeper/<region>/anchors/<journal>`).
Keep the bootstrap directory until the anchor is published; rerunning with
it resumes.

## Keeper lifecycle

The reconciler (`logkeeper reconcile`) observes, plans and acts every
`tick_secs` and on every lifecycle notice. Its `roster` class:

- **Launch.** Registers the keeper's address under its UUID, checks its
  possession of its keys, appends `Enroll` and completes the launch hook. A
  failed possession check abandons the launch. New segments find the keeper
  through placement; nothing moves to it.
- **Scale-out and scale-in.** Sets each zone's desired count from the zone's
  live segments per keeper (`segments_target`), within `keepers_per_zone`.
  To shrink, it retires the least-loaded keeper of the zone; one drain per
  zone at a time. It is the only decider of the keeper count.
- **Drain.** Appends `Retire` and raises the keeper's `create_floor` past it;
  the `custody` class extends every log that names the keeper onto healthy
  keepers, behind live segments at the custody budget. Live holders extend
  their own logs. Once every copy on the keeper is gone or forgotten, it
  deregisters and terminates the instance. Every keeper is protected from
  scale-in, so nothing else terminates an undrained keeper.
- **Loss.** A keeper silent for `silent_after_secs` is retired, swept the same
  way and its instance replaced by a new identity. Each surviving keeper
  enumerates its own copies that name the lost one; parked logs are released,
  so the steward's claim is granted at once. Data acknowledged on the lost
  keeper's segments survives on the other members and, below the archive
  cut, in the archive.
- **Breach.** A keeper above `segments_high` live segments sheds idle
  segments down to `segments_low`. A hot segment under a live writer cannot
  be claimed: the reconciler marks it `Shed` on the overloaded keeper and the
  writer's own placement watch extends it away (`Due::Overloaded`).
- **Roster snapshot.** Every `snapshot_every` roster records, it appends the
  folded roster as a `Snapshot` record to the journal's own log. The log
  stays one segment (AR5 proves rosters from the anchor's certified log).
  Nothing is trimmed.

## Roll a keeper release

Publish a new image digest and apply. Only the SSM parameter
`keeper_image_parameter` changes: the launch template, and so every instance,
stays as it is. The reconciler's `deploy` class then rolls the pool in place:

1. It waits until every serving keeper runs what it is pinned to and has
   answered for `deploy_settle_secs`.
2. It picks the first keeper behind the target, zone by zone, whose live
   copies all have their other voters answering and enrolled, and writes its
   pin (`<pins path>/<instance id>`).
3. The host's `logkeeper-pin.timer` sees the pin, pulls the image and
   restarts the keeper process in place. Its identity, keys and data are on
   the instance store and survive the restart. The host tags the instance
   `LogkeeperRunning=<image>`.
4. Once the keeper has answered for `deploy_settle_secs`, the next one.

At most one keeper restarts at a time. New instances boot on the target. A
lost or silent keeper holds the rollout until the roster class replaces it.

## Drills

Each `drill_period_secs`, the `drill` class samples `drill_per_round`
segments across the pool (the replicas split them). For each it verifies the
archived leaves, terminal and a sample of records against the segment's
genesis (`logkeeper_drill_corrupt_total` pages). The drill is read-only
(SPEC §5.11): it never claims, extends or releases.

## Monitor

Scrape each keeper's `metrics_listen` as `job="logkeeper"` and each
reconciler replica (port 9548) as `job="logkeeper-reconcile"`. Load
`deploy/prometheus/logkeeper-alerts.yml` and `deploy/grafana/logkeeper.json`.

| Signal | Check |
| --- | --- |
| Durable sync latency | p50, p95 and p99 per keeper and zone from the WAL group commit. Alert on deviations from the qualified baseline and on sync errors. |
| `Full` refusals | By stream on the writer; check the reported floor and the consumer's trim progress. |
| Keepers lost, draining, overloaded | `logkeeper_roster_keepers_{lost,draining,overloaded}`. |
| Custody | `logkeeper_custody_extends_total`, `..._held_total` (left to live holders), `..._unreachable_total` (no majority: page), `..._degraded_total` (zone cap unsatisfiable). |
| Deploy | `logkeeper_deploy_keepers_behind`. |
| Drills | `logkeeper_drill_{verified,corrupt,unavailable}_total` (archive) and `logkeeper_drill_{extends,skipped,failed}_total` (custody path). |
| Budgets | `logkeeper_reconcile_{acts,throttled,failed}_total{class}`. |
| Archive | Unarchived bytes per keeper; a long object-storage outage bounds commits through RTDB's unflushed budget. |

## Qualify fsync

Before a production rollout, qualify the default `i8g.large` on arm64 and every alternative instance type you intend to operate. Record the CPU architecture, instance type and AZ, NVMe model and firmware, AMI and kernel, XFS mount options, and the release index and platform manifest digests. Verify that `findmnt --mountpoint /mnt/logkeeper` shows XFS and that the source is the single `Amazon EC2 NVMe Instance Storage` device reported by `lsblk`. Keep normal filesystem flush semantics and verify that the keeper replies only after the covering sync succeeds. Measure the sync latency distribution at expected load, including segment rotation, reclaim and near-capacity conditions.

Run a crash-and-recovery test with an independent observer that durably records each acknowledged append. Exercise process kill, abrupt host reset on the same disk, and torn writes around record and segment boundaries. After every recovery reconcile acknowledged records, their bytes and the reported floor with the observer. A graceful shutdown or a throughput benchmark cannot qualify power-loss behavior. Use AWS's documented persistence behavior as part of the evidence and obtain a failure-injection test or platform evidence covering device flush and abrupt power loss. Record any untested condition with the qualification result.

Apply the [storage qualification matrix](../verification/target-journal.md#151-storage-premises-and-deployment-qualification)
at its named file sync, directory sync, and rename cut points. Capture the
keeper's directory listing and compare every selected file against the
observer before allowing background cleanup to run.

As a negative control, run the same fault and recovery check on each stack with a keeper test build that replies before sync. Inject a fault after an acknowledgement and before persistence and require the acknowledged-record reconciliation to fail. Test whole-disk loss separately with the replacement procedure, including refusal to count the new UUID before sync. Retain fault settings, the acknowledgement trace, recovery results and the failing control with the qualification record. [EC2 NVMe instance store](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ssd-instance-store.html)

## Timed original keeper mounts

A keeper that stages timed originals has a `clock` section in its
`keeper --config` file. Omitting it selects ordinary operation: the keeper
serves every other request and refuses `StageOriginal`. There is no trust
file. Verifiers take each keeper's attestation key from the stream chain, so
a keeper that stops signing needs no historical registry. Replace a signing
key by enrolling a new attestation key (`logkeeper journal enroll`).

The `clock` section has these fields, all required.

| Field | Installed value |
| --- | --- |
| `signer_pkcs8_file` | Absolute path to this keeper's separate Ed25519 PKCS#8 DER attestation key. It must match the attestation key that the keeper's roster entry carries. Mount read-only to the keeper UID or its private group. |
| `receiver_certificate_file` | Absolute path to the exact signed receiver certificate JSON envelope consumed by RTDB. |
| `receiver_issuer_key` | Pinned 32-byte Ed25519 public key array for the receiver certificate issuer. |
| `deployment`, `source` | The expected deployment and source UUIDs. The source UUID supplies the exact StreamId. |
| `cell`, `rtdb_image`, `service_scope` | The expected cell, RTDB image, and lowercase service-scope SHA-256 from the independent installation binding. |
| `clock_socket`, `clock_timeout_ms` | Absolute path to the private Unix clock socket, with no permissions for other users, and a request timeout from 1 through 1000 ms. |
| `clock_verification_key` | Pinned 32-byte Ed25519 public key array for the installed live clock evidence service. |

The clock service must authenticate each post-sync sample in the Unix
nanosecond scale covered by the receiver certificate. It must independently
match the authorized keeper, stream, receiver envelope digest, and signed
`evidenceSha256` against its mounted evidence. It samples after receiving the
challenge, supplies the conservative current clock error in that scale, and
withholds a reply when that error is unavailable. Only the clock service holds
this signing key. The receiver issuer, keeper signer, clock evidence key and
keeper TLS key are separate authorities.

A request is one binary exchange per Unix connection. All integers are
big-endian and digests are raw bytes. The request concatenates the ASCII
domain `logkeeper/stream/original-clock/v1` followed by a NUL, the 16-byte keeper
UUID, the original tuple below, the 32-byte certificate `evidenceSha256`, and a
fresh 32-byte nonce.

1. Source StreamId as 16 bytes.
2. Sealed writer epoch and LSN as two unsigned 64-bit integers.
3. Exact sealed payload SHA-256 as 32 bytes.
4. Exclusive journal cutoff in microseconds as a signed 64-bit integer.
5. Exact receiver envelope SHA-256 as 32 bytes.

The 80-byte reply contains the sampled Unix nanoseconds and the positive
current error in nanoseconds as two unsigned 64-bit integers, followed by the
64-byte Ed25519 signature over the complete request and those first 16 reply
bytes. The keeper adds the error, rounds the upper bound up to microseconds,
and requires it to precede both the original exclusive cutoff and the
certificate expiry. The error may be at most the signed certificate limit.

A quorum clock sample (`SampleClock`, target-journal section 6.4) uses the same
exchange with the domain `logkeeper/stream/quorum-clock/v1` followed by a NUL,
the 16-byte keeper UUID, the 16-byte source StreamId, the writer's 32-byte
challenge, the 32-byte certificate `evidenceSha256`, and a fresh 32-byte nonce.
The reply is unchanged. The keeper subtracts and adds the error, rounding the
lower bound down and the upper bound up to microseconds, and requires the upper
bound to precede the certificate expiry. A clock service that does not serve
this domain leaves the keeper refusing quorum clock samples while timed
originals continue to work.

The stock keeper launcher loads an operator-installed
`/etc/logkeeper/timed-original/keeper-profile.json` after the host has its
persistent keeper UUID. The file contains the exact `clock` object. It must
use `/run/logkeeper-timed-original/signer.der` and `receiver.json`, and
`/run/logkeeper-timed-clock/clock.sock`, as container paths under the private
profile and clock mounts; the launcher refuses any other path and adds the
object to the keeper configuration as `clock`. The clock service creates the
socket on the host and keeps its signing key outside both keeper mounts. Give
the keeper UID or group 10001 read access to the required files and access to
the socket. Both mounts are read-only. A host without a profile starts an
ordinary keeper. Keep signer and clock keys out of cloud-init, deployment JSON
and Terraform state.

Install the profile before restarting a keeper that should sign. Rotate the
keeper's roster entry after installing or changing its attestation key. A
stream picks up the new entry at its next extend. A client can query
`Writer::timed_original_capacity` for that stream once its staging keepers are
synced under the same writer. Keep funded capability disabled until both slots
supply live evidence for the exact receiver certificate and the paired RTDB route
is qualified.
