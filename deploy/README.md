# Logkeeper deployment: one cell's keepers (IDEAL §0)

The Terraform module `terraform/logkeeper-cluster` deploys one cell's keepers
in the caller's VPC: one Auto Scaling group per availability zone over at
least three zones, keepers on EC2 NVMe instance store, each with its own
CA-issued TLS identity. There is no roster, reconciler, or archive:
each keeper advertises itself under `hint/<cell>/` in the cell's registers
bucket, and a node picks a new segment's members from those hints, the first
keeper of each of three zones by rendezvous hash. A stale hint costs a failed
genesis and a retry, never safety. Keepers store ciphertext only and hold no
keys or key-home IAM grants ([segment key contract](../docs/endgame/CONTRACT.md#3-per-segment-data-keys)).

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

The [Keeper image workflow](../.github/workflows/keeper-image.yml) runs the
same image checks on native Linux release binaries built for both architectures.
It can be called from release CI or dispatched for the selected revision.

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

```hcl
module "keepers" {
  source                    = "./deploy/terraform/logkeeper-cluster"
  name                      = "cell-a-keepers"
  cell                      = "cell-a"
  vpc_id                    = var.vpc_id
  private_subnet_ids        = var.keeper_subnets      # one per AZ, at least three
  keepers_per_zone          = 2
  client_security_group_ids = [var.node_sg]
  trusted_prefix_list_ids   = [var.cell_ipv6_prefix_list] # optional, IPv6 only
  peer_ipv6_cidrs           = []                          # optional, IPv6 only
  ami_id                    = var.al2023_ami
  image_repository_name     = "logkeeper"
  image_digest              = var.keeper_digest
  pki = {
    ca_arn            = var.cell_ca_arn
    signing_algorithm = "SHA256WITHRSA"
    ca_certificate    = var.cell_ca_pem
    validity_days     = 7
  }
  timings               = { quiet_ms = module.cell.keepers.q_ms,
                            segment_expiry_secs = module.cell.keepers.segment_expiry_secs }
  registers_bucket_name = module.cell.registers.bucket_name
}
```

Member networking is IPv6 only (R128). Every keeper subnet needs an IPv6
CIDR block; each keeper's interface takes one IPv6 address, binds `[::]:5448`
IPv6-only and advertises only that address. A subnet's IPv4 block is the
member's local NAT/NAT64 block, the same in every member, and is never
advertised or admitted, so the module does not check it. Ingress on 5448
comes from `client_security_group_ids` (same-VPC nodes),
`trusted_prefix_list_ids` (IPv6 managed prefix lists, one rule each; an
IPv4 list is refused) and `peer_ipv6_cidrs` (IPv6 CIDR blocks, one rule
each); there is no IPv4 ingress rule and the module adds no routes. HTTPS
egress allows `::/0` and `0.0.0.0/0`; the IPv4 rule carries only AWS
service-endpoint traffic through the local NAT/NAT64 block, never member
traffic.

What the module creates:

| File | Resources |
| --- | --- |
| `main.tf` | Keeper security group, the versioned launch template with the image digest, and one Auto Scaling group per zone |
| `identity.tf` | Keeper role and instance profile: certificate issuance from the cell CA, image pull, SSM sessions, its own instance tags, and `hint/<cell>/*` in the registers bucket |
| `outputs.tf` | Keeper role, security group, groups, image reference, registers bucket and prefix, timings, CA |

### Registers grants

| Prefix | Keeper | Node of `<pool>` | Control |
| --- | --- | --- | --- |
| `hint/<cell>/` | list, get, put, delete | list, get | |
| `head/<pool>/` | | get every pool's; create its own; swap its own and those of every pool of its storage domain (R88) | |
| `name/<pool>/` | | get, create, swap its own | |
| `member/<pool>/` | | get, create, swap, delete its own | |
| `due/<pool>/` | | get, create, delete its own | |
| `route/<cell>/` | | get | get, create, swap |
| `named/`, `retry/`, `due/<cell>/retry/` (RTDB control records) | | | as RTDB |

"Create" is `PutObject` with `If-None-Match: *`, "swap" is `PutObject` with
`If-Match`.

The RTDB cell owns these grants (`rtdb iam-policy`, `rtdb-deploy`'s
`iam.rs`); this module creates only the keeper role. Under R88 a node of pool
`q` may swap `head/<p>/` for every pool `p` bound to the same storage domain,
so it can end another pool's head as `Moved` to `q` (a live takeover),
`Terminal` or `Lost`. It never creates there, and it gets nothing for pools
of another domain. Keepers and the client still refuse every verb across
domains, and fence certificates and record seals still have to verify, so a
domain peer can end a head but cannot forge its history.

Node certificates of a data pool must carry `urn:logkeeper:domain:<d>`
beside `node`, `cell` and `pool`. RTDB's issuance stamps it from the pool's
create-only domain binding (`PoolDomain`) and refuses a pool with none; a
data-pool certificate without it is refused at the handshake. Keeper and
control certificates carry no domain SAN. This module issues keeper
certificates only.

## The keeper config

`keeper.sh` (the host's `logkeeper-keeper`) writes `/run/logkeeper/keeper.json`
at every start from `/etc/logkeeper/deployment.json` and the keeper's UUID,
zone and address. It is the keeper's JSON `Config`, which refuses
unknown fields:

| Field | Value |
| --- | --- |
| `keeper` | The UUID minted at first boot, also in the certificate |
| `listen`, `metrics_listen` | `[::]:5448` (one IPv6-only socket, `IPV6_V6ONLY` on), `[::1]:9448` (host networking). Both must be IPv6: an IPv4 address, `0.0.0.0` included, or an IPv4-mapped one is refused at startup (R128) |
| `data` | `/var/lib/logkeeper/data`: the keeper's WAL (under `segments/`) on the instance store |
| `zone` | The instance's availability zone |
| `certificate`, `private_key`, `ca` | The keeper's CA-issued identity and the cell CA. Fence replies are signed with this identity; there is no fence key |
| `quiet_ms`, `segment_expiry_secs`, `capacity` | From `timings` |
| `hints` | `cell`, `bucket` (`s3://<registers bucket>`), `advertise` (a list of 1 to 16 literal `[ipv6]:port` endpoints the keeper is reachable at; this module renders `["[<IPv6>]:5448"]` from the interface's IPv6 address, and a keeper without one does not start. An IPv4, IPv4-mapped or host-name entry is refused), `ttl_secs` (`timings.hint_ttl_secs`) |

The runtime always uses full durability. `in_flight_memory_mib` configures a
shared request and reply budget across all connections. Identity reloads
start at the certificate renewal point.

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
  member there fence at a surviving quorum and self-seal onto fresh members.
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

Publish the new `image_digest` and apply. Each Auto Scaling group points to
the new launch template version. A keeper runs the digest from the template
it was launched with, including after a restart. Replace one keeper at a
time with `aws autoscaling terminate-instance-in-auto-scaling-group
--no-should-decrement-desired-capacity`. Wait for the replacement's endpoint
and hint before proceeding. Each replacement has a fresh identity and WAL.

Compare the `LogkeeperRunning` instance tags with the module's `keeper_image`
output to see which keepers have started the selected digest.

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
`http://[::1]:9448/metrics`. Scrape on the keeper host, or configure a TLS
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
    - targets: ["[::1]:9448"]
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

Apply the power-cut qualification procedure below
at its named file sync, directory sync, and rename cut points. Capture the
keeper's directory listing and compare every selected file against the
observer before allowing background cleanup to run.

As a negative control, run the same fault and recovery check on each stack with a keeper test build that replies before sync. Inject a fault after an acknowledgement and before persistence and require the acknowledged-record reconciliation to fail. Test whole-disk loss separately with the replacement procedure, including refusal to count the new UUID before sync. Retain fault settings, the acknowledgement trace, recovery results and the failing control with the qualification record. [EC2 NVMe instance store](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ssd-instance-store.html)
