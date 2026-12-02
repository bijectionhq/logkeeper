# Logkeeper stream journal deployment

The module bootstraps three keepers in the caller's VPC, with one keeper per AZ, and can provision up to six additional keepers across those AZs. The journal lives on EC2 NVMe instance store. Route 53 gives each slot a stable private DNS name. Give Bijection the current named route URL, the original journal anchor and its client certificate, private key and CA bundle.

The initial URL names the three bootstrap keepers by the UUIDs in their certificates.

```text
logkeeper+tls://6f1c…@keeper-1.journal.example.internal:5448,0b8e…@keeper-2.journal.example.internal:5448,d27a…@keeper-3.journal.example.internal:5448
```

Each keeper mints its UUID and Ed25519 history key on first boot. After Terraform provisions the bootstrap slots, [`deploy/init-journal.sh`](#initialize-the-journal) runs `logkeeper journal init` against their three unnamed endpoints. Init learns the UUIDs over mTLS and reads each keeper's zone and proof of possession of its history key. The three members form the journal genesis and anchor every subsequent proof. The script publishes the initial URL and anchor to SSM. Terraform exposes both as `journal_url` and `anchor` after publication and refresh. Manage subsequent endpoint additions through the named route configuration used by the journal clients.

## Kernel deployment profile

Use this profile for a new cluster running the kernel release. Bootstrap a fresh journal and pin its anchor in RTDB. Use empty keeper stores initialized by kernel enrollment for the new cluster.

Set these inputs on the Terraform module alongside the private subnets, image digest and credentials:

```hcl
kernel_control_streams = true
additional_keepers    = { "4" = 1, "5" = 2 }
```

Slots 1–5 form the journal genesis. Slots 4 and 5 must go to different AZs. The five voters occupy the three AZs in a 2/2/1 distribution, with a majority of three after any single AZ loss. Slots 6–9, if present, are capacity keepers and can be enrolled after bootstrap.

| Stream class | Members | Maximum per AZ |
| --- | ---: | ---: |
| Logkeeper journal | 5 | 2 |
| RTDB root and activation control streams | 5 each | 2 |
| RTDB application streams | 3 each | 1 |

Export `kernel_journal_init` and `kernel_stream_placement` from the module as root outputs. The former contains exactly the five bootstrap endpoints and the SSM parameter names. Use the latter to configure the corresponding RTDB stream creations.

After all five keepers are serving, use the kernel release's `logkeeper` CLI and a bootstrap writer credential:

```sh
terraform output -json kernel_journal_init > kernel-journal-init.json
AWS_PROFILE=logkeeper-initializer \
  deploy/init-kernel-journal.sh kernel-journal-init.json ./operator-credentials ./journal-bootstrap
terraform apply -refresh-only
```

Use the initializer policy supplied in `kernel_journal_init`. Keep the bootstrap directory on durable storage. If publication stops after the anchor is written to SSM, rerun with the same directory to publish the saved named URL. Hand RTDB the published `journal_url`, original decoded `anchor`, and its client credentials. See [kernel keeper operations](../docs/operator-guide.md#kernel-keeper-operations) for enrollment, storage qualification and recovery.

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

After both variants pass, set `RELEASE_IMAGE` to the tagged image in Logkeeper's private ECR repository in the module's region and account, and authenticate Docker to that registry.

```sh
context=$source_checkout/target/keeper-image
docker buildx build --platform linux/arm64,linux/amd64 \
  --build-arg "LOGKEEPER_REVISION=$(cat "$context/revision")" \
  -f deploy/Dockerfile -t "$RELEASE_IMAGE" --push "$context"
docker buildx imagetools inspect "$RELEASE_IMAGE"
```

Verify the index lists `linux/arm64` and `linux/amd64`. Use the top-level `Digest` from `imagetools inspect` for `image_digest` so each host can pull its variant. The container runs as UID and GID 10001 with the configuration at `/etc/logkeeper/keeper.json` and journal data at `/var/lib/logkeeper`. The configuration uses the JSON schema in [the stream journal spec](../verification/target-journal.md#121-configuration).

## Bootstrap

1. Select three routed private subnets in a DNS-enabled VPC with three distinct AZ IDs. The journal clients and the repairer must resolve the private zone and reach TCP 5448 from the allowed security groups. Provide HTTPS egress to the AL2023 package repositories, ECR and its layer storage, SSM and its session channels, Secrets Manager and AWS Private CA. Use Session Manager for systemd and storage checks. Grant session access only to journal operators.
2. Select a qualified Amazon Linux 2023 AMI with cloud-init and SSM Agent 3.3.40.0 or newer. The default `i8g.large` uses arm64 Graviton4 and has one 468 GB third-generation Nitro NVMe SSD. Its two vCPUs, 16 GiB of memory and disk capacity match the former default's sizing. AWS lists I8g in Stockholm (`eu-north-1`). Confirm the chosen size is offered in all three selected AZs. For an x86_64 deployment, explicitly set a qualified single-NVMe Nitro type such as `i4i.large` and supply a matching x86_64 AMI. The Terraform runner needs `ec2:DescribeImages` to check the AMI architecture. Complete [storage qualification](#qualify-fsync) before admitting production writes. [AWS I8g specifications](https://aws.amazon.com/ec2/instance-types/i8g/) · [AWS I4i specifications](https://aws.amazon.com/ec2/instance-types/i4i/) · [Stockholm availability](https://aws.amazon.com/about-aws/whats-new/2025/11/amazon-ec2-i8g-instances-additional-aws-regions/) · [AWS Session Manager message endpoints](https://docs.aws.amazon.com/systems-manager/latest/userguide/systems-manager-setting-up-messageAPIs.html)
3. Use an active AWS Private CA dedicated to this journal in the module's region. Supply its CA ARN, a matching signing algorithm such as `SHA256WITHRSA` for an RSA CA, and the PEM trust bundle containing its root. If the issuer is subordinate, test the full chain on both TLS peers. The keeper role can issue server-auth leaves and the client issuer role can issue client-auth leaves. Both templates take their SANs from the CSR. Control access to both issuing roles and keep the issuing CA dedicated to this cluster. [AWS Private CA certificate templates](https://docs.aws.amazon.com/privateca/latest/userguide/template-definitions.html)
4. Instantiate the module from a Terraform root. Fix the subnet order at bootstrap. Supply one image digest for the cluster, the client and writer names, and the byte limits. List an identity in both sets when it needs reads and mutations. Review the plan before provisioning. An example module call follows.

```hcl
module "logkeeper" {
  source                    = "./deploy/terraform/logkeeper-cluster"
  name                      = "production-journal"
  vpc_id                    = var.vpc_id
  private_subnet_ids        = var.private_subnet_ids
  client_security_group_ids = var.journal_client_security_group_ids
  ami_id                    = var.qualified_arm64_ami_id
  dns_zone_name             = "journal.example.internal"
  image_repository_name     = "logkeeper"
  image_digest              = var.image_digest
  client_names              = ["rtdb", "repair"]
  writer_names              = ["rtdb", "repair"]
  pki                       = var.journal_pki
  limits = {
    stream_quota_bytes     = 8589934592
    max_record_bytes       = 33554432
    round_bytes_per_stream = 4194304
    round_requests         = 64
  }
}
```

5. Check `journalctl -u logkeeper.service` on all three keepers. Record each endpoint's keeper UUID, AZ and mount source in the operator inventory. Verify that `findmnt /mnt/logkeeper` reports XFS on the local NVMe device and that the certificate has the endpoint DNS SAN and `urn:logkeeper:keeper:UUID` URI SAN. Verify three distinct authenticated IDs from the client network. Run a disposable stream through create, seal, append, head and read before giving a consumer the production URL.
6. Export the module's `journal_url`, `anchor`, `journal_init`, `capacity_keepers`, `ca_certificate` and `client_issuance` as root outputs for the operator. Attach the issued `issuer_policy_arn` to a trusted issuance role and use its AWS CLI profile with the script. The operator needs Bash, AWS CLI v2, jq and OpenSSL.

```sh
terraform output -json client_issuance > client-issuance.json
AWS_PROFILE=logkeeper-issuer deploy/issue-client.sh client-issuance.json rtdb ./rtdb-credentials
```

7. [Initialize the journal](#initialize-the-journal), then give consumers `journal_url` and the decoded `anchor`.

## Initialize the journal

Run this once per journal, after the three keepers serve. The operator needs a writer identity from `writer_names`, issued with `deploy/issue-client.sh`, the `logkeeper` binary, network access to TCP 5448 on the keeper endpoints (for example from a host in a client security group, or through Session Manager port forwarding with matching names), and a principal with the module's `journal_init.initializer_policy_arn` attached.

```sh
terraform output -json journal_init > journal-init.json
AWS_PROFILE=logkeeper-operator LOGKEEPER=/path/to/logkeeper \
  deploy/init-journal.sh journal-init.json ./operator-credentials ./journal-bootstrap
terraform apply -refresh-only
terraform output -raw journal_url
terraform output -raw anchor | base64 --decode > anchor
```

Run bootstrap with one operator and a new directory on durable storage. Keep its `anchor` and `url` files together. If SSM publication is interrupted, rerun with the same directory to finish writing the saved values. The script rejects a mismatched existing value or an attempt to initialize again from a new directory after publication starts. If the local files are incomplete, recover the original result before proceeding. `deploy/tests/init-journal.sh` exercises the publication path offline.

The issuer puts the private key into that client's Secrets Manager secret and hands the same key to the client from the new private output directory. Deliver `certificate.pem`, `private-key.pem` and `ca.pem` through the client's credential channel, then remove the temporary issuer copy. The resource policy restricts secret reads to keeper roles and normal service roles have no grant to retrieve escrowed client keys. The issuer and consumer receive no read grant. To rotate a client, issue into a new directory and switch the consumer before the old certificate expires. For emergency removal, close that identity at every keeper and terminate existing sessions. Treat certificate revocation enforcement as a release gate if operations depend on it.

## Replace a keeper after disk loss

Local NVMe survives an EC2 reboot. EC2 stop, hibernation, termination and disk loss erase or discard it. The service reads the keeper UUID, certificate and history key from the NVMe alongside the WAL. On a blank volume it creates a new UUID, certificate and history key and stores the TLS private key as a new secret version. The history key never leaves the instance store: a keeper that loses its disk is a new keeper with a new key, enrolled in the roster before it can serve a stream. On a retained volume it selects the exact version by the UUID already on disk. The service starts only after the new on-disk identity has been synced. Keep the identity directory and journal together. [EC2 instance-store persistence](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instance-store-lifetime.html)

1. Identify the lost keeper UUID and affected streams. Confirm the two surviving keepers are healthy and suspend other keeper changes.
2. Replace only the failed EC2 instance. In a reviewed Terraform plan, force replacement of `module.logkeeper.aws_instance.keeper["N"]` and include its Route 53 record. Target `module.logkeeper.aws_route53_record.keeper["N"]` when a broader pending change would otherwise touch other instances. Keep the secret container, endpoint name and AZ in place. Verify the replacement's local mount and that its TLS URI presents a new UUID after DNS converges.
3. Enroll the replacement with `logkeeper journal enroll --config REPAIR.json --keeper NEW_UUID`, which appends an `Enroll` link to the journal chain. Then run `logkeeper repair --config REPAIR.json --lost OLD_UUID`, or let the repairer daemon declare the old keeper lost after `lane_timeout_secs`. A live writer already replaces a lost member in each of its own streams. The repairer handles the idle streams: it seals each one, copies it to a spare as a learner while no one counts the learner toward quorum, and appends the `Reconfigure` link only once the learner holds the whole history. DNS discovery alone confers no vote on an existing stream. Then `logkeeper journal retire --config REPAIR.json --keeper OLD_UUID`.
4. Watch `logkeeper_streams_degraded`, `logkeeper_repair_pending` and `logkeeper_streams_lost`. Check that each repaired ensemble contains the new ID and serves the committed prefix. Keep the survivors in service throughout. A second loss before repair completes loses the stream: it is not recovered from a minority, and RTDB salvages it from a survivor into a successor stream (see the [operator guide](../docs/operator-guide.md#lost-streams)). Stop the rollout if any affected stream is degraded or lost.

## Add keeper capacity

The module supports three fixed bootstrap slots and up to two additional keepers per AZ, for at most nine keepers. Keep the three subnet inputs in their original order. Use `additional_keepers` to map each new slot number to a bootstrap subnet slot. For example, `additional_keepers = { "4" = 1, "5" = 2, "6" = 3 }` adds one keeper in each AZ. Each slot has its own DNS name, IAM role and key secret. Reboots retain the disk identity, and a replacement on a blank disk requires a new UUID and enrollment.

1. Review an additive plan for the new slots and the policy update that covers their roles. Reject changes to existing instances, endpoint records, bootstrap inputs or trust parameters. Check that each new keeper serves from the local NVMe and that its instance, AZ, DNS, keeper UUID and image agree with the inventory. `terraform output -json capacity_keepers` gives each new slot's `endpoint`, `zone` and `availability_zone_id`. Read its UUID on the instance from `/mnt/logkeeper/keeper/id` through Session Manager. Install and check the timed-original profile before enrolling a keeper intended for staging.
2. Append the candidate's `UUID@HOST:PORT` to the **current** named URL. Start from the existing repair configuration and keep the original `anchor` and TLS credentials. Roll the staged URL out to every writer, reader and repairer and confirm each has reopened its transport with the new route. The named URL supplies addresses. The signed journal roster controls selection for new streams, repair and healthy moves. Finish the route rollout before enrollment because new stream placement can use the member as soon as it is enrolled.
3. Enroll exactly one keeper at a time. Use the configured zone from the Terraform output. The command checks mTLS identities for the staged routes and the candidate's enrollment proof and zone. It checks the full roster against the pinned anchor and prints the staged URL only after certifying the exact addition. It accepts an identical retry of a committed enrollment without changing keys or adding another enrollment link.

   ```sh
   jq --arg id "$KEEPER_UUID" --arg endpoint "$KEEPER_ENDPOINT" \
     '.journal_url += "," + $id + "@" + $endpoint' repair.json > repair-staged.json
   # Roll out the URL in repair-staged.json before running this command.
   logkeeper journal enroll --config repair-staged.json --keeper "$KEEPER_UUID" --zone "$KEEPER_ZONE"
   ```

4. Record the certified URL as the current routing configuration. Keep the bootstrap URL and anchor in SSM as the genesis record. Begin with one healthy move at a time across the journal and refresh ensemble assignment counts after each move. Choose `max_copy_records` from catch-up qualification with representative records and trim history so the copy fits the existing five-second deadline at peak load. A keeper becomes a voter for an existing stream after durable learner catch-up and a certified `Reconfigure` link. [Healthy-stream redistribution](../docs/operator-guide.md#redistributing-healthy-streams).
5. If enrollment may have committed, leave the route installed and retry the same configuration. Once enrolled, removal requires moving or repairing all affected ensembles, including the journal ensemble if it uses that keeper, and certifying retirement before dropping the route or deleting the slot. Treat disk loss separately using the replacement workflow.

### N-1 headroom

Keep one replica per stream in each of the three AZs. For each AZ separately, budget peak replica demand against the qualified capacity of the keepers that would survive loss of any one keeper in that AZ. Include live writes, retained bytes, WAL and checkpoint space, learner copy and reclaim work, and departed copies that still occupy disk. Check CPU, I/O, network and disk against the qualified limits, and check that the post-loss assignments fit on individual keepers. Spare CPU or disk in the other two AZs cannot restore three distinct replicas within this topology.

With `k` equal-capacity keepers in an AZ and qualified per-keeper capacity `C` for a resource, the aggregate ceiling before placement skew and other reserves is `(k − 1) × C`. That gives zero same-AZ rebuild capacity at bootstrap, at most half of installed capacity with two keepers per AZ and at most two-thirds with three. These are sizing bounds. Qualify the workload at peak with one keeper absent and while copying a learner before raising admission. A whole AZ outage leaves the surviving two replicas of a healthy ensemble able to form a quorum. Restoring three distinct replicas requires a usable keeper in the missing AZ.

Pause growth and healthy moves if any stream degrades, if a keeper fails storage or TLS checks, if survivor budgets are exhausted, or if append and sync latency exceed the qualified baseline. Resume when the roster, route inventory, stream placements and headroom agree. Use the existing failure-repair workflow during a failure.

## Replace a release

Use the replacement procedure for each instance-type, AMI or subnet replacement within the same release.

The keeper launcher reads the immutable image reference from its launch configuration. Install a new release as a fresh cluster with one image digest for all keepers.
The current release uses the `logkeeper-stream-v3` handshake and `LKKEEP05` keeper storage.
Initialize a new journal and configure its clients with the matching release, journal URL and trust anchor. Replace only the development data belonging to that journal.

Changes to bootstrap data, including the allowlists and limits, replace the affected EC2 instances. Stage them by targeting a single DNS record and its instance per operation, using the replacement procedure between operations. Review the plan for exactly one instance replacement before proceeding. For certificate renewal, restart each healthy keeper in turn during the last 30 days of its 90-day certificate and verify that the UUID is unchanged and the new expiry has advanced.

## Monitor

Collect the keeper's release-specific telemetry and service logs. Qualify the following signals in a disposable cluster before wiring production alerts.

| Signal | Check |
| --- | --- |
| Durable sync latency | Track p50, p95 and p99 per keeper and AZ from the WAL group-commit sync through completion. Alert on deviations from the qualified baseline and on sync errors. |
| Round size | Track bytes, records and streams per WAL sync round along with per-stream bytes. Investigate sustained round-cap saturation or an increasing queue. |
| `Full` refusals | Count by stream on the writer, alert on sustained refusals, and check the reported floor and the consumer's trim progress. |
| NVMe and keeper health | Track available journal space, filesystem and device errors, restarts, certificate expiry and mTLS failures. |
| Replacement progress | Track learner backlog and time to promotion. Page if only one member of any ensemble is usable or if a stream stops progressing with two survivors. |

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

Install the profile before restarting a keeper that should sign. Enroll the
keeper after installing or changing its attestation key. The application stream
must then install that roster entry through reconfiguration. A client can query
`Writer::timed_original_capacity` for that stream once its staging keepers are
synced under the same writer. Keep funded capability disabled until both slots
supply live evidence for the exact receiver certificate and the paired RTDB route
is qualified.


### Peer verification for publication repair

Configure `publication_peers` on each keeper that should accept publication repair.
Set `url` to the named `logkeeper+tls://` routes of the possible publishing keepers.
Set `tls` to a separate client credential with read access on those peers.
The receiving keeper fetches the published statement over its own authenticated connection.
Provision the routes and credentials before enabling repair and update the routes when changing membership.
A keeper with omitted configuration continues to serve the ordinary journal protocol.

For the Terraform deployment, set `publication_repair_enabled = true` to allow TCP
5448 within the keeper security group. Create a client name in `client_names`
with read access and provision its credential using the existing client PKI.
On each participating host, install `keeper-profile.json` under
`/etc/logkeeper/publication-peers` with one `url` field containing the named journal
URL. Install `certificate.pem`, `private-key.pem` and `ca.pem` beside it with read
access for the keeper container user. The launcher mounts that directory read-only.
Keep the client private key outside Terraform state and cloud-init. Restart each
keeper after updating its profile or credentials.
