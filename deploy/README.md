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
| `drill` | Verifies sampled archive slices against their segment genesis. Read-only: it never claims, extends or releases |

Replicas run without election: every act is safe to duplicate, and custody
and drill work is partitioned among the running tasks. The operator
bootstraps each journal once.

Nothing here decides who writes a log. Authority is the log's own tenure:
a node holds a database because the keepers admitted its `Writer` claim,
after the previous holder's `release` or after the genesis `q_W` of quiet
(SPEC P1, OD-SP5). On database logs the reconciler makes only `Custody`
claims, which never append data and whose extends keep both scopes.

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

Verify the index lists `linux/arm64` and `linux/amd64`. Use the top-level `Digest` from `imagetools inspect` for `image_digest` so each host can pull its variant. The container runs as UID and GID 10001 with the configuration at `/etc/logkeeper/keeper.json` and journal data at `/var/lib/logkeeper`. The configuration is described in the [operator guide](../docs/operator-guide.md#configure-a-keeper).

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
- **RTDB processes** get their certificates from their cell's issuance
  function, an AWS Lambda behind an IAM-authenticated function URL that
  signs with the cell's AWS Private CA (short-lived mode, `T_cert` = 24 h,
  renewed every 8 h over the same key; SPEC P6, OD-SP13). The function maps
  the caller's ECS task role to the certificate's scope: a pool role
  (`node`, `worker`) is `rtdb.<cell>.<pool>.<role>`, a cell-wide role
  (`ingress`, `reconcile`) is `rtdb.<cell>.<role>` and carries the reserved
  pool `urn:logkeeper:pool:*`. RTDB deploys the CA and the function
  (`aws/terraform/rtdb-cluster/multi_identity.tf` in RTDB), not this module.
  Keepers trust the cell CA and admit node certificates by the
  `writer_scope` and `reader_scope` in each segment's genesis; there are no
  allowlists and no per-database credentials. Only `node` and `worker`
  certificates open keeper handles; RTDB runs no steward of its own.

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

**Archive retention.** Keepers forget archived records after `H_arch`
(`[archive] horizon_secs`, default 7 days, refused below one hour), and
forget an ended log's archive once its `End` is older than `H_arch`. The
archive serves repair, change feeds and `Durability::Archived`; it is not a
restore path. RTDB's point-in-time restore is an as-of fork over the current
root within the database's history window (SPEC §5.9), so `H_arch` is not
tied to that window. RTDB seals every journal entry under the database's own
key generation, so erasure leaves archived records unreadable whatever
`H_arch` is (SPEC §7).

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
| Keeper up | `logkeeper_up` (the engine answers) and the scrape's `up`. |
| Copies hosted | `logkeeper_segments_hosted` per keeper, against the reconciler's `segments_high` and `segments_low`. |
| Forgotten leaves | `logkeeper_leaves_forgotten`: leaves dropped behind the archive across hosted segments. |
| `Full` refusals | By stream on the writer; check the reported floor and the consumer's trim progress. |
| Keepers lost, draining, overloaded | `logkeeper_roster_keepers_{lost,draining,overloaded,launching}`, `logkeeper_roster_live_segments`. |
| Custody | `logkeeper_custody_extends_total`, `..._held_total` (left to live holders), `..._unreachable_total` (no majority: page), `..._degraded_total` (zone cap unsatisfiable), `..._failed_total`, `logkeeper_custody_sweeps_active`. |
| Deploy | `logkeeper_deploy_keepers_behind`. |
| Drills | `logkeeper_drill_{verified,corrupt,unavailable}_total`. The drill only reads the archive; the custody path is exercised by the keeper-loss and custody-move drills preview cells run on a schedule (SPEC §5.11). |
| Budgets | `logkeeper_reconcile_{acts,throttled,failed}_total{class}`. |
| Archive | Unarchived bytes per keeper; a long object-storage outage bounds commits through RTDB's unflushed budget. |

The keeper exports only the three keeper series above today. The keeper
rules in `logkeeper-alerts.yml` that read WAL, disk, quota, corruption and
certification series (`LogkeeperFsyncSlow` to `LogkeeperCertificationLagging`)
name series the endgame keeper does not export yet, so they never fire;
watch device latency and free space from the host until they return.

## Qualify fsync

Before a production rollout, qualify the default `i8g.large` on arm64 and every alternative instance type you intend to operate. Record the CPU architecture, instance type and AZ, NVMe model and firmware, AMI and kernel, XFS mount options, and the release index and platform manifest digests. Verify that `findmnt --mountpoint /mnt/logkeeper` shows XFS and that the source is the single `Amazon EC2 NVMe Instance Storage` device reported by `lsblk`. Keep normal filesystem flush semantics and verify that the keeper replies only after the covering sync succeeds. Measure the sync latency distribution at expected load, including segment rotation, reclaim and near-capacity conditions.

Run a crash-and-recovery test with an independent observer that durably records each acknowledged append. Exercise process kill, abrupt host reset on the same disk, and torn writes around record and segment boundaries. After every recovery reconcile acknowledged records, their bytes and the reported floor with the observer. A graceful shutdown or a throughput benchmark cannot qualify power-loss behavior. Use AWS's documented persistence behavior as part of the evidence and obtain a failure-injection test or platform evidence covering device flush and abrupt power loss. Record any untested condition with the qualification result.

Apply the [storage qualification matrix](../verification/target-journal.md#151-storage-premises-and-deployment-qualification)
at its named file sync, directory sync, and rename cut points. Capture the
keeper's directory listing and compare every selected file against the
observer before allowing background cleanup to run.

As a negative control, run the same fault and recovery check on each stack with a keeper test build that replies before sync. Inject a fault after an acknowledgement and before persistence and require the acknowledged-record reconciliation to fail. Test whole-disk loss separately with the replacement procedure, including refusal to count the new UUID before sync. Retain fault settings, the acknowledgement trace, recovery results and the failing control with the qualification record. [EC2 NVMe instance store](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ssd-instance-store.html)
