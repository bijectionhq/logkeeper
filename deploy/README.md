# Logkeeper deployment: one cell's keepers (IDEAL §0)

The Terraform module `terraform/logkeeper-cluster` deploys one cell's keepers
in the caller's VPC: one Auto Scaling group per availability zone over at
least three zones, keepers on EC2 NVMe instance store, each with its own
CA-issued TLS identity. There is no roster, reconciler, or archive:
each keeper advertises itself under `hint/<cell>/` in the cell's registers
bucket, and a node picks a new segment's members from those hints, the first
keeper of each of three zones by rendezvous hash. A stale hint costs a failed
genesis and a retry, never safety. Keepers store ciphertext only and hold no
keys or key-home IAM grants (`IDEAL.md` §0.1).

The registers bucket is either RTDB's (rtdb-cluster `multi_registers.tf`,
the default) or created here (`create_registers`, standalone), with the same
prefixes, bucket policy and per-role grants.

## Decisions needed from the owner/operator

Nothing here has been planned or applied. Before anyone runs `terraform
plan` or `apply`, the owner decides:

1. **Account and region**: the AWS account and region of the cell, and the
   ECR repository (`image_repository_name`) keepers pull from.
2. **Cell and domain names**: `cell` (it becomes the keepers'
   `urn:logkeeper:cell:<cell>` and the `hint/<cell>/` prefix and must equal
   RTDB's `multi.cell`), the module `name`, and the storage domain the cell
   belongs to.
3. **Which module owns the registers bucket**: RTDB's rtdb-cluster module
   (pass `registers_bucket_name` from its `multi_logkeeper` output) or this
   one (`create_registers = true`, with `node_pools` and `role_trust`).
   Exactly one may own it.
4. **Operator principals**: the IAM roles allowed to operate keepers (SSM
   sessions and commands on keeper instances, setting the image parameter,
   terminating a keeper), and with `create_registers` the principals that
   may assume the control role (`role_trust.control_principals`).
5. **The cell CA**: its ARN, signing algorithm and trust bundle (`pki`), and
   the keeper certificate lifetime (`pki.validity_days`, 3 to 7 days,
   default 7). The cell CA runs in `SHORT_LIVED_CERTIFICATE` mode and
   issues at most 7 days. Each keeper host renews its keeper's certificate
   while it runs; no restart is needed (below).
6. **Timings**: `timings.quiet_ms` (must equal the nodes' `q`) and
   `timings.segment_expiry_secs` (must equal RTDB's
   `multi.logkeeper.segment_expiry_secs`).
7. **Apply sign-off**: who reviews the plan and signs off on the first
   apply, and on every later one that changes the registers bucket policy or
   IAM.

## Status

Keepers store ciphertext only (`IDEAL.md` §0.1): the keeper config has no key
section, and keepers require no key-home or KMS IAM permissions. Nodes encrypt
record payloads under per-segment keys `K_S` in `keyhome` before calling
keepers. Keepers hot-reload `certificate`, `private_key`, and `ca` on disk
automatically without restart (`IDEAL.md` §0.3 item 2).

## Build the image

Build the release with Rust's `aarch64-unknown-linux-musl` and
`x86_64-unknown-linux-musl` targets, a musl C toolchain for each target, and
the approved guarded Cargo entry point. For a cross-build, configure Cargo's
linker and the C compiler that builds `ring` for each target. The example
assumes the cross-compilers are in `PATH`.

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

For an RTDB release, set `source_checkout` to a clean Logkeeper checkout at
the exact revision in RTDB's Cargo lock. The binary is the `logkeeper-server`
package's `logkeeper` (`cargo build -p logkeeper-server --bin logkeeper`); the
`logkeeper` package is the client library only. The build embeds the clean source
revision in the `logkeeper` binary for both architectures and stages them
under `target/keeper-image/`. Each platform image runs the staged binary
during assembly and requires its compiled revision to match the OCI label;
the image test checks the same. Use a Docker image store with multi-platform
support. [Docker multi-platform builds](https://docs.docker.com/build/building/multi-platform/)

After both variants pass, set `RELEASE_IMAGE` to the tagged image in
Logkeeper's private ECR repository in the module's region and account:

```sh
context=$source_checkout/target/keeper-image
docker buildx build --platform linux/arm64,linux/amd64 \
  --build-arg "LOGKEEPER_REVISION=$(cat "$context/revision")" \
  -f deploy/Dockerfile -t "$RELEASE_IMAGE" --push "$context"
docker buildx imagetools inspect "$RELEASE_IMAGE"
```

Use the top-level `Digest` as `image_digest`. The container runs as UID and
GID 10001 with its config at `/etc/logkeeper/keeper.json` and its data at
`/var/lib/logkeeper`.

## Inputs

With RTDB's rtdb-cluster module owning the registers bucket:

```hcl
module "keepers" {
  source                    = "./deploy/terraform/logkeeper-cluster"
  name                      = "cell-a-keepers"
  cell                      = "cell-a"
  vpc_id                    = var.vpc_id
  private_subnet_ids        = var.keeper_subnets      # one per AZ, at least three
  keepers_per_zone          = 2
  client_security_group_ids = [var.node_sg]
  metrics_security_group_ids = [var.prometheus_sg]
  ami_id                    = var.al2023_ami
  image_repository_name     = "logkeeper"
  image_digest              = var.keeper_digest
  pki = {
    ca_arn            = var.cell_ca_arn
    signing_algorithm = "SHA256WITHRSA"
    ca_certificate    = var.cell_ca_pem
    validity_days     = 7
  }
  timings               = { quiet_ms = module.rtdb.multi_logkeeper.q_ms,
                            segment_expiry_secs = module.rtdb.multi_logkeeper.segment_expiry_secs }
  registers_bucket_name = module.rtdb.multi_logkeeper.registers_bucket_name
}
```

Standalone, the module creates the registers bucket and its roles instead:

```hcl
  create_registers = true
  node_pools       = ["p1", "p2"]                       # one node role per pool
  role_trust       = { control_principals = [var.control_operator_role] }
```

What the module creates:

| File | Resources |
| --- | --- |
| `main.tf` | Keeper security group, the image parameter, the launch template (user data: `keeper.sh`, `pki.sh`, `logkeeper.service`, `logkeeper-renew.service`, the CA and `deployment.json`), one Auto Scaling group per zone |
| `identity.tf` | Keeper role and instance profile: certificate issuance from the cell CA, image pull, SSM sessions, its own instance tags, and `hint/<cell>/*` in the registers bucket |
| `registers.tf` | With `create_registers`: the registers bucket (SSE-S3, owner-enforced, no public access) and its policy: TLS only, and no `PutObject` under `head/`, `name/`, `route/`, `due/`, `named/` or `retry/` without `If-None-Match` or `If-Match` |
| `roles.tf` | With `create_registers`: one node role per pool and the control role, with RTDB's register grants |
| `outputs.tf` | Keeper role, security group, groups, image parameter, registers bucket and prefix, roles, timings, CA |

### Registers grants

| Prefix | Keeper | Node of `<pool>` | Control |
| --- | --- | --- | --- |
| `hint/<cell>/` | list, get, put, delete | list, get | |
| `head/<pool>/` | | get every pool's; create, swap its own | |
| `name/<pool>/` | | get, create, swap its own | |
| `member/<pool>/` | | get, create, swap, delete its own | |
| `due/<pool>/` | | get, create, delete its own | |
| `route/<cell>/` | | get | get, create, swap |
| `named/`, `retry/`, `due/<cell>/retry/` (RTDB control records) | | | as RTDB |

"Create" is `PutObject` with `If-None-Match: *`, "swap" is `PutObject` with
`If-Match`.

## The keeper config

`keeper.sh` (the host's `logkeeper-keeper`) writes `/run/logkeeper/keeper.json`
at every start from `/etc/logkeeper/deployment.json` and the keeper's UUID,
zone and address. It is the keeper's `transport::Config`, which refuses
unknown fields:

| Field | Value |
| --- | --- |
| `keeper` | The UUID minted at first boot, also in the certificate |
| `listen`, `metrics_listen` | `0.0.0.0:5448`, `127.0.0.1:9448` (host networking) |
| `data` | `/var/lib/logkeeper/data`: the keeper's WAL (under `segments/`) on the instance store |
| `zone` | The instance's availability zone |
| `certificate`, `private_key`, `ca` | The keeper's CA-issued identity and the cell CA. Fence replies are signed with this identity; there is no fence key |
| `quiet_ms`, `segment_expiry_secs`, `capacity` | From `timings` |
| `hints` | `cell`, `bucket` (`s3://<registers bucket>`), `advertise` (`<private IP>:5448`), `ttl_secs` (`timings.hint_ttl_secs`) |

`sync_mode` is left at its default (`full`) and `identity_reload_ms` defaults
to `1000` ms. Keepers take no key-home configuration.

`deploy/tests/keeper-config.sh` renders the config from the example
deployment `deploy/tests/keeper-deployment.json` and compares it with
`deploy/tests/keeper.example.json`, which `cargo test -p logkeeper-server
--test deploy_config` parses with the keeper's `Config`. Change all three
together (`keeper-config.sh --update` rewrites the example).
`deploy/tests/certificate-renewal.sh` checks the host renewer's schedule.

## Keeper lifecycle

- **Launch.** At first boot the host formats the instance store, mints the
  keeper's UUID and TLS key there, has the cell CA issue its certificate
  (`urn:logkeeper:node:<uuid>`, `cell:<cell>`, `pool:keepers`; no role
  SAN), tags the instance `LogkeeperId=<uuid>` and starts the
  keeper. The keeper publishes its hint before it stores any record, and
  nodes place new segments on it from then on.
- **Loss.** A failed instance is replaced by its group. The replacement is a
  new keeper: new disk, new UUID, new key. Writers whose segments had a
  member there self-seal onto fresh members (SPEC r4 §3.3).
- **Restart.** `systemctl restart logkeeper` (or a reboot) keeps the
  identity and the data: they are on the instance store. Restart keepers of
  a cell one at a time, waiting until the restarted one answers scrapes
  again (and so republishes its hint) before the next.
- **Shrink.** Every keeper is protected from scale-in. To remove one, lower
  `keepers_per_zone` and terminate the chosen instance with
  `aws autoscaling terminate-instance-in-auto-scaling-group
  --should-decrement-desired-capacity`, one at a time; its writers
  self-seal elsewhere as for a loss.

## Roll a release

Publish the new image digest as `image_digest` and apply. Only the SSM
parameter `keeper_image_parameter` changes; no instance is replaced and no
keeper restarts. Each keeper runs the new image from its next start: restart
the keepers one at a time as above, for example with SSM Run Command:

```sh
aws ssm send-command --instance-ids "$instance" \
  --document-name AWS-RunShellScript --parameters 'commands=["systemctl restart logkeeper"]'
```

The host tags each instance `LogkeeperRunning=<image>`, so the instances still
behind are those whose tag differs from the parameter.

## Renew a certificate

Renewal is automatic and needs no restart (SPEC §7.3). The cell CA issues
keeper certificates of at most 7 days (`pki.validity_days`).

- **The host renews.** `logkeeper-renew.service` (`logkeeper-keeper renew`)
  runs beside the keeper. At a point drawn between two thirds and three
  quarters of the certificate's lifetime, it has the cell CA re-issue the
  certificate for the keeper's existing key, using the instance role. The
  point is seeded by the certificate, so it is stable across restarts of the
  service and spread across keepers. It writes the certificate atomically,
  first to the instance store and then to `/run/logkeeper`. A failed attempt
  is retried after 1 minute, doubling up to 30 minutes, with up to half of
  each delay added at random. For a 7-day certificate, renewal starts
  between 112 h and 126 h and has 42 to 56 h of retries before expiry.
  `journalctl -u logkeeper-renew` shows the next renewal point and every
  failure.
- **The keeper reloads.** The keeper checks `certificate`, `private_key` and
  `ca` every `identity_reload_ms` (default 1000 ms). It installs a renewal
  for new mTLS handshakes and for the fence replies it signs from then on;
  established connections carry on. Previously signed `FenceCertificate`s
  keep verifying against the cell CA: a reply is judged by the keeper it
  names and its signing time. The keeper refuses a reload that changes the
  key, ends before the current certificate, or is not valid now, and keeps
  the current certificate.
- **A start never calls the CA** for an existing identity, so a keeper
  restarted during a CA outage still serves its valid certificate. Only a
  first boot issues a certificate before serving.
- **When renewal keeps failing,** the keeper keeps serving until the
  certificate expires: a CA outage is ridden out for the certificate's
  remaining lifetime (EG2). At five sixths of the lifetime it reports
  `Expiring` (`logkeeper_certificate_expiring`, page). Once the certificate
  expires, the keeper refuses every handshake and signs nothing
  (`logkeeper_certificate_invalid`), but keeps running, and the next
  renewal restores it. To force an attempt, run
  `systemctl restart logkeeper-renew`; never restart the keeper for it.

## Monitor

Each Terraform-managed keeper serves Prometheus text at
`http://127.0.0.1:9448/metrics`. Scrape on the keeper host, or configure a TLS
proxy for a central scraper. A keeper configured to bind outside loopback
requires `metrics_bearer_token_file`. The keeper exports the following series.

| Series | Meaning |
| --- | --- |
| `logkeeper_up` | 1 while the keeper answers |
| `logkeeper_segments_live` | Live segments the keeper holds, against `timings.capacity` |
| `logkeeper_witness_ahead_seconds` | How far the keeper's last signed witness time is ahead of its wall clock |
| `logkeeper_witness_stuck` | 1 while that is more than `MAX_WITNESS_STEP` (10 min): the keeper keeps signing a future time (alert `LogkeeperWitnessStuckAhead`) |
| `logkeeper_certificate_remaining_seconds` | Seconds until the keeper's certificate expires |
| `logkeeper_certificate_lifetime_seconds` | The certificate's whole lifetime |
| `logkeeper_certificate_expiring` | 1 past five sixths of the lifetime without a renewal: renewal keeps failing |
| `logkeeper_certificate_invalid` | 1 while the certificate is outside its validity window: the keeper refuses every handshake and signs nothing |

For a node-local scraper, set `job="logkeeper"` and label the keeper's zone.

```yaml
- job_name: logkeeper
  static_configs:
    - targets: ["127.0.0.1:9448"]
      labels:
        zone: eu-west-1a
```

Load `deploy/prometheus/logkeeper-alerts.yml` (tested by
`promtool test rules deploy/prometheus/logkeeper-alerts.test.yml`) and
`deploy/grafana/logkeeper.json`:

| Alert | When |
| --- | --- |
| `LogkeeperKeeperDown` | A keeper does not answer scrapes for 2 minutes |
| `LogkeeperKeepersDownInSeveralZones` | Keepers are down in two or more zones: segments spanning them have no majority (page) |
| `LogkeeperNearCapacity` | A keeper holds more than 90 % of the default capacity (edit to yours) |
| `LogkeeperCertificateRenewalOverdue` | A keeper certificate is past three quarters of its lifetime: every scheduled renewal has failed so far |
| `LogkeeperCertificateExpiring` | A keeper certificate is past five sixths of its lifetime without a renewal (page) |
| `LogkeeperCertificateInvalid` | A keeper certificate is outside its validity window: the keeper refuses every handshake (page) |

Watch device latency and free space on the hosts: the keeper does not export
them.

## Qualify fsync

Before a production rollout, qualify the default `i8g.large` on arm64 and every alternative instance type you intend to operate. Record the CPU architecture, instance type and AZ, NVMe model and firmware, AMI and kernel, XFS mount options, and the release index and platform manifest digests. Verify that `findmnt --mountpoint /mnt/logkeeper` shows XFS and that the source is the single `Amazon EC2 NVMe Instance Storage` device reported by `lsblk`. Keep normal filesystem flush semantics and verify that the keeper replies only after the covering sync succeeds. Measure the sync latency distribution at expected load, including segment rotation, reclaim and near-capacity conditions.

Run a crash-and-recovery test with an independent observer that durably records each acknowledged append. Exercise process kill, abrupt host reset on the same disk, and torn writes around record and segment boundaries. After every recovery reconcile acknowledged records, their bytes and the reported floor with the observer. A graceful shutdown or a throughput benchmark cannot qualify power-loss behavior. Use AWS's documented persistence behavior as part of the evidence and obtain a failure-injection test or platform evidence covering device flush and abrupt power loss. Record any untested condition with the qualification result.

Apply the [storage qualification matrix](../verification/target-journal.md#151-storage-premises-and-deployment-qualification)
at its named file sync, directory sync, and rename cut points. Capture the
keeper's directory listing and compare every selected file against the
observer before allowing background cleanup to run.

As a negative control, run the same fault and recovery check on each stack with a keeper test build that replies before sync. Inject a fault after an acknowledgement and before persistence and require the acknowledged-record reconciliation to fail. Test whole-disk loss separately with the replacement procedure, including refusal to count the new UUID before sync. Retain fault settings, the acknowledgement trace, recovery results and the failing control with the qualification record. [EC2 NVMe instance store](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ssd-instance-store.html)
