# Preview-cell measurement plan: Logkeeper + RTDB Multi endgame

2026-12-03. Plan only: nothing here has run. It follows `SPEC.md` revision 3 (the governing text) and RTDB `dev/doc/control-plane-cutover.md` (the RTDB side as landed). Where they disagree, `SPEC.md` decides.

**What this is for.** `SPEC.md` leaves a set of values and triggers to measurement: the open-question defaults O1–O8, the custody window that gates the loglet (O4, OD-SP17), the timing laws of §7, and the controls named in §5.4, §5.5, §5.11 and §8. This file says, for each one, what to run on the first preview cell, what to read, and what number keeps or changes the default.

**What it is not.** `SPEC.md` limit 16 says counts, budgets and latencies are measured, never gates. Nothing here becomes a CI gate or a structural gate. The pass/fail thresholds below are operational acceptance for the preview cell. Together, they make up the exit criteria for production (section 6), which the owner decides on.

**Paths.** `SPEC` is `docs/endgame/SPEC.md`. `CUT` is RTDB `dev/doc/control-plane-cutover.md` (`/Users/sachaichbiah/code/rtdb-control/dev/doc/control-plane-cutover.md`). `ALERTS` is `deploy/prometheus/logkeeper-alerts.yml`. `RT` is `/Users/sachaichbiah/code/rtdb-control/rust`.

---

## 1. The preview cell under test

**Topology.** One region, one cell, three zones, one pool, one storage domain (O3's default). The cell has:
- keepers: at least 2 per zone, so that a zone loss leaves a full roster for extends;
- nodes: at least 3 per zone, under ECS target tracking;
- workers: at least 1 per zone;
- ingress: 2 tasks;
- `logkeeper reconcile`: 2 replicas per cell and 2 in region scope;
- `rtdb reconcile`: 2 replicas;
- the managed services: one table, the primary and replica key buckets, a multi-Region KMS key, and the private CA with its issuance function.

The cell is rebuilt at the EG switch with no data carried over (OD-SP20).

**Load generator.** A separate ECS service outside the cell, in all three zones, that speaks pgwire through ingress. It produces three populations:
- *hot*: writing continuously;
- *warm*: written within `park_after`;
- *cold*: parked.

It records a client-side latency for every request, tagged with the database, the request kind and the zone. It also drives the admin requests `Release{d, to?}` and `Drain{node}`, and the lifecycle requests (`rtdb-multi lifecycle`). Client-side timings are the ground truth for every latency below; server metrics explain them.

**Fault injector.** One script per fault, run from an operator host with the owner's credentials. It records the injection time as a Prometheus annotation (`fault_injected{fault, target}` pushed to a Pushgateway), so every window below is measured from a scraped timestamp, not a wall-clock note. The faults:
- ECS `StopTask` (a node crash without `SIGTERM`: `docker kill` through ECS Exec);
- EC2 `TerminateInstances` (a keeper loss);
- a security-group swap that isolates one zone (a zone loss);
- AWS FIS `aws:network:disrupt-connectivity` for partial partitions;
- an IAM deny on `acm-pca:IssueCertificate` (a CA outage);
- an IAM deny on `kms:Decrypt` (a KMS outage);
- a table `UpdateTable` to a provisioned 1 WCU/1 RCU (table throttling).

**Configuration in force.** Record every value at the start of each run. Changing any of them starts a new run.

| Constant | Preview value | Source |
| --- | --- | --- |
| Λ (serving lease) | The cell's configured value, recorded | `SPEC` §7 |
| `Q_cell`, `q_W` | `Q_cell ≥ Λ/(1−ρ)`, at least `QUIET_MIN_MS = 10 s`; every genesis takes `q_W = Q_cell` | `SPEC` §7, P1 |
| `w_serve` | 10 s | RT `multi/src/agent.rs` `AgentOptions` |
| `reach_timeout` | 500 ms | same |
| `k`, failover share | 3, 20% of `activations_in_flight = 64` | O5; `AgentOptions` |
| `park_after` | 300 s | `AgentOptions` |
| `member_ttl` | 30 s | `AgentOptions` |
| Drain rate | 20 holdings/s; `stopTimeout = 90 s` | `AgentOptions`; `SPEC` §5.5 |
| `quarantine_TTL_max` | 600 s | `AgentOptions` |
| `flush_max_age` | 60 s | RT `server/src/multi.rs` |
| Collection grace | ≥ `4 × flush_max_age + 60 s` = 300 s; preview runs at the floor, 300 s | `SPEC` §7; RT `db/src/domain.rs:107` |
| Collection interval, job interval | 600 s (jittered 0.5–1.5×), 30 s | `CUT`, storage adoption pass |
| `T_cert`, renewal | 24 h, renewed at 8 h; alarm at `T_cert/3` | O1 |
| `COVER`, `TEND_EVERY` | 5 min, 60 s | `CUT`, erasure deadlines |
| `δ_e` | The product value, recorded. M6 also runs one compressed value (section 3, M6) | `SPEC` §7 |
| `H_arch` | 7 d (`[archive] horizon_secs`) | `SPEC` §7; `IMPLEMENTATION.md` §8.8 |
| `history_window` | 7 d by default, 1 d on the free tier, `W_max` = 35 d | O7 |
| `D_fork` | 8 | `SPEC` limit 18; `FORK_DEPTH` |
| Basis hold | 15 min (lifecycle arms within 12 min) | `CUT`, fork pins |
| `RosterPeers` reuse | 5 s | `CUT`, zone peer cache |

---

## 2. Instrumentation: what exists and what is missing

### 2.1 Existing series

**Keeper exporter** (`job="logkeeper"`, `metrics_listen`):
- `logkeeper_up`
- `logkeeper_segments_hosted`
- `logkeeper_leaves_forgotten`
- `logkeeper_history_keys_destroyed`

**Reconciler exporter** (`job="logkeeper-reconcile"`, `src/stream/repair/reconciler.rs`):
- `logkeeper_roster_keepers`, `_launching`, `_lost`, `_draining`, `_overloaded`, and `logkeeper_roster_live_segments`
- `logkeeper_custody_extends_total`, `_held_total`, `_failed_total`, `_unreachable_total`, `_degraded_total`, and `logkeeper_custody_sweeps_active`
- `logkeeper_deploy_keepers_behind`
- `logkeeper_drill_verified_total`, `_unavailable_total`, `_corrupt_total`
- `logkeeper_reconcile_acts_total`, `_failed_total`, `_throttled_total`

**RTDB node metrics** (`Node::metrics_provider`, OpenTelemetry names):
- `rtdb.erasure.forced_unreadable`
- `rtdb.cache.limit.bytes`
- `rtdb.cache.retained.bytes`
- the `rtdb.query.cache.*` family

**AWS (CloudWatch):**
- DynamoDB: `ConsumedReadCapacityUnits`, `ConsumedWriteCapacityUnits`, `ReadThrottleEvents`, `WriteThrottleEvents`, `ThrottledRequests`, `SuccessfulRequestLatency`, each per table and for the `due` index;
- S3: `GetRequests`, `PutRequests`, `4xxErrors`, `FirstByteLatency`, which need a request-metrics filter on the bucket (a gap until it is configured, see G16);
- KMS: `Decrypt` call counts;
- ACM PCA: `Success` and `Failure` on `IssueCertificate`;
- ECS: CPU and memory per service.

### 2.2 Gaps

Each gap names the series to add. A measurement that depends on a gap cannot pass until that gap lands. The run sheet (section 5) orders the work so that the gaps land first.

| Id | Gap | Proposed series | Needed by |
| --- | --- | --- | --- |
| G1 | **Alerts on series nothing exports.** `ALERTS` rules `LogkeeperFsyncSlow`, `LogkeeperNotAccepting`, `LogkeeperDiskHeadroom*`, `LogkeeperStreamNearQuota`, `LogkeeperCorruption` and `LogkeeperCertificationLagging` read `logkeeper_wal_round_seconds`, `logkeeper_wal_uncheckpointed_{bytes,limit_bytes}`, `logkeeper_disk_{free,total}_bytes`, `logkeeper_stream_quota_used_ratio_max`, `logkeeper_corrupt_total` (exported by the reconciler only) and `logkeeper_certified_lag_records_max`. The keeper exporter (`src/stream/transport.rs` `render_metrics`) emits none of them, so these alerts can never fire | Export them from the keeper, or delete the rules | All; M3, M12 |
| G2 | No RTDB scrape job or alert file. `deploy/prometheus` covers Logkeeper only | `job="rtdb-node"`, `"rtdb-worker"`, `"rtdb-ingress"`, `"rtdb-reconcile"`, with an OTel-to-Prometheus exporter on each | All RTDB rows |
| G3 | `activate` timing and outcomes | `rtdb_activate_seconds{kind=wake\|failover\|move, step=A5..A9}` histogram; `rtdb_activate_verdicts_total{verdict}`; `rtdb_claim_wait_seconds` (A7, time inside `claim`) | M1, M2, M4, M11 |
| G4 | Keeper claim admission | `logkeeper_claims_total{admitted_by=release\|quiet\|refused_active}` on each keeper; `logkeeper_quiet_wait_seconds` | M1, M4 |
| G5 | Handoff pause on the holder | `rtdb_release_seconds{cause=move\|drain\|park\|watchdog\|standing}` (view close → release acknowledged); `rtdb_drain_seconds`, `rtdb_drain_left_holdings` at exit | M4 |
| G6 | Certificates | `rtdb_cert_not_after_seconds` (per process), `rtdb_cert_renewals_total{outcome, stage=ca\|hook}`, `logkeeper_transport_chain_generation` (keeper client) | M5 |
| G7 | Erasure progress | `rtdb_erasure_receipt_seconds` (`ERASE` commit → receipt), `rtdb_erasure_pending{stage}`; `rtdb_obligation_arm_failed_total` (today only a log field in RT `db/src/multi/obligation_sink.rs:30`) | M6, M7 |
| G8 | Due-item lateness | `rtdb_due_fire_lateness_seconds{kind}` (fire time − `due_at`, on the reconciler); `rtdb_due_items{kind}` gauge from the index query; `rtdb_obligation_late_total{reason}` (an obligation found past its time at `tend` or install) | M7 |
| G9 | Read leases | `rtdb_read_lease_taken_total` (reads past `grace/2`), `rtdb_read_root_collected_total`, `rtdb_read_seconds` histogram by cut age | M8 |
| G10 | Storage by kind | `rtdb_domain_bytes{kind=current\|history\|forked\|tombstoned}` from the collector's pass; `rtdb_history_floor_age_seconds` per database (sampled) | M9 |
| G11 | Peer cache | `rtdb_read_tier_total{family, tier=disk\|peer\|s3}`, `rtdb_peer_cache_requests_total{side=ask\|serve, result=hit\|miss\|error\|timeout}`, `rtdb_peer_cache_seconds` | M10 |
| G12 | Holdings and memory | `rtdb_holdings{state=awake}`, `rtdb_holder_memory_bytes` (per holding, max and sum), `rtdb_memory_budget_bytes{used,limit}`, `rtdb_admission_refused_total{dim}` | M2, M12 |
| G13 | Custody window | `logkeeper_custody_window_seconds` (from the first `Retire` of a lost keeper to the last parked head back at three voters); `logkeeper_custody_pending_segments` | M3 |
| G14 | Archive read-through | `logkeeper_archive_reads_total{result}`, `logkeeper_archive_read_seconds`, `logkeeper_archive_verify_seconds` (`read_archive`, `IMPLEMENTATION.md` §8.8) | M13 |
| G15 | Drills | `rtdb_drill_total{result}` (RT reconciler's `drill` class) and a scheduled job metric for the keeper-loss and custody-move drills, `preview_drill_last_success_timestamp{drill}` | M14 |
| G16 | S3 request metrics | A CloudWatch request-metrics filter on the data bucket (prefix `data/<domain>/`) and the archive bucket. An owner step | M10, M13 |
| G17 | Table hot keys | CloudWatch Contributor Insights for DynamoDB on the table and the `due` index | M15 |
| G18 | Signed time | `logkeeper_stamp_seconds`, `logkeeper_stamp_refused_total` | M16 |

---

## 3. Measurements

Every measurement uses the same fields. Each **Question** names the decision it feeds and what happens to the default.

The **Pass** clause is phrased as the condition to keep the default. Anything else changes it, as the **Decision** clause says.

A run repeats until its percentiles are stable: the last two repetitions differ by less than 10% at p99. The repetition count is a minimum.

### M1. Failover and takeover latency (`q_W` vs Λ)

- **Question.** How long is a database unwritable after its holder dies, and how much of that is `q_W`? Feeds O6 (keep Λ), the `Q_cell` value and the `SPEC` §5.1 bound. The bound is `max(t₀ + q_W/(1−ρ), t₁) + T_event + T_seal + T_catchup` (`00-guarantees.md:141`).
- **Metric.**
  - *Client side:* the unwritable window per database, from the last acknowledged write before the fault to the first acknowledged write after it.
  - *Server side:* `rtdb_activate_seconds{kind="failover"}` split by step, `rtdb_claim_wait_seconds`, `logkeeper_claims_total{admitted_by="quiet"}` (G3, G4).
  - *Residue:* `T_failover − q_W/(1−ρ)` gives the non-`q_W` part.
  - *O6 sub-measure:* `head_lin` round latency from a node (`rtdb_head_lin_seconds`, part of G3) under the M12 read load. If every view-dependent read paid one keeper round, this is what it would cost.
- **Workload and fault.**
  - Hot population: 200 databases at 50 writes/s each, spread over all nodes.
  - (a) `StopTask` one node, no `SIGTERM`.
  - (b) A FIS partition of one node from the keepers only. The node stays reachable from ingress, so this exercises `w_serve`, the watchdog and the release.
  - (c) The same as (a) at `q_W` = 1×, 2× and 4× the floor, to fit the slope.
- **Pass.**
  - Every database recovers. No data loss: every acknowledged write is read back.
  - p99 unwritable window ≤ `q_W/(1−ρ) + 5 s`, and p50 ≤ `q_W + 3 s`.
  - Non-`q_W` residue at p99 ≤ 5 s, and independent of data size. Run (a) at 1 GiB and at 50 GiB per database: the residues differ by less than 1 s (FO1, "no term depends on data size").
  - In (b), the displaced holder's last Λ-dependent answer is at most Λ after the fence (T9). Check it with the client's read log: no read returns stale data after a newer write was acknowledged.
  - O6: keep Λ unless `head_lin` p99 ≤ 2 ms *and* the extra keeper load at peak reads keeps `logkeeper_wal_round_seconds` p99 under the 50 ms alert line (G1).
- **Decision.** If the residue fails, fix the step that `rtdb_activate_seconds{step}` blames before touching `q_W`. If the residue passes and p99 is dominated by `q_W`, `Q_cell` may drop to `Λ/(1−ρ)` (never below `QUIET_MIN_MS`).
- **Length and repetitions.** 30 kills for each of (a) and (b) at the default `q_W`, and 10 for each `q_W` value in (c). Space the kills at least 3 min apart so each failover is isolated.

### M2. Mass failover after a zone loss (O5, limit 7)

- **Question.** With no cell-wide wake limit, does node admission with `k = 3` and a 20% failover share bring every database of a lost zone back, without starving wakes or overloading keepers? Feeds O5 (`k`, the share) and D11 (delete the global wake limit only after FC-LOAD passes).
- **Metric.**
  - Time to recover 100% of the zone's holdings.
  - `rtdb_activate_verdicts_total{verdict="Overloaded"}` and `{verdict="HolderActive"}`.
  - Refusals after `k` candidates (clients refused).
  - `rtdb_admission_refused_total{dim="WakesInFlight"}` (G3, G12).
  - Keeper-side `LogkeeperKeeperOverloaded` and `logkeeper_wal_round_seconds` (G1).
  - Wake latency of cold databases in the surviving zones during the storm (M11's metric).
- **Workload and fault.** All three populations at the M12 target density. Isolate one zone with the security-group swap and hold it for 30 min.
- **Pass.**
  - All of the zone's awake databases are writable again within `q_W/(1−ρ) + 60 s`.
  - Refusals after `k` are under 0.1% of activations.
  - Cold-wake p99 in the surviving zones is no worse than 2× its M11 baseline.
  - No keeper stays above its high watermark for more than 5 min.
- **Decision.** If refusals after `k` exceed 0.1%, raise `k` to 4. If cold wakes starve, raise the share to 30%. If keepers overload, keep a global wake limit (D11) and record limit 7 as not yet met.
- **Length and repetitions.** 3 zone losses, one per zone, each followed by 30 min of recovery. Run on separate days.

### M3. Custody window and keeper-loss repair time (O4, OD-SP17 loglet trigger)

- **Question.** After a keeper or zone loss, how long until every parked head is back at three voters, as a function of parked heads per keeper? A second loss inside that window makes those heads unsealable until salvage (`SPEC` §5.11, limit 10). Feeds O4: the loglet stays deferred while the window meets its target at the planned fleet size.
- **Metric.**
  - `logkeeper_custody_window_seconds` and `logkeeper_custody_pending_segments` (G13). Until G13 lands, derive the window from `logkeeper_custody_extends_total` going flat after the `logkeeper_roster_keepers_lost` step, and check it by a census of `head_lin` on all parked logs.
  - `logkeeper_custody_failed_total`, `_unreachable_total`, `_degraded_total`, `logkeeper_reconcile_throttled_total{class="custody"}`.
  - Awake holders' own extend time, from the loss to a three-voter ensemble per awake segment, sampled by `head_lin`.
  - Live write p99 during custody (M1's client metric), to show that custody runs behind live segments.
- **Workload and fault.**
  - Parked heads per keeper at 1k, 10k, 50k and 100k, built by creating and parking databases. M12's parked density sets the top value.
  - (a) `TerminateInstances` on one keeper.
  - (b) A whole-zone keeper loss.
- **Pass.**
  - Window ≤ 15 min at the planned parked heads per keeper, for both (a) and (b). This is the proposed O4 target; the owner may set another.
  - The window grows at most linearly in parked heads. Fit a slope; R² ≥ 0.9.
  - Awake segments are back at three voters within 60 s.
  - Live write p99 is no more than 1.5× its baseline during custody.
  - `_failed_total` and `_unreachable_total` stay at 0 in (a).
- **Decision.**
  - If the window exceeds the target at the planned density, the loglet (W10) becomes required (OD-SP17). Raising the custody rate is an alternative only if live p99 holds.
  - Record the density at which the fitted line crosses the target: that is O4's parked-head count.
- **Length and repetitions.** 3 runs of (a) at each density, and 2 runs of (b) at the top density. Each run lasts until the census is clean plus 30 min.

### M4. Claim and release handoff pause (planned moves, drains, deploys)

- **Question.** How long is a database unwritable across a planned `release(to)`? Do drains fit in `stopTimeout = 90 s`? Feeds OD-SP12 (delete task protection only after FC-SCALE × deploy shows drains fit) and C-MIGRATION-16.
- **Metric.**
  - Client-side pause per database (as in M1).
  - `rtdb_release_seconds{cause}` and `rtdb_activate_seconds{kind="move"}` (G3, G5).
  - `logkeeper_claims_total{admitted_by="release"}` against `{admitted_by="quiet"}`. Any quiet admission during a planned move means the release missed a keeper of the promise quorum (G4).
  - `rtdb_drain_left_holdings` at exit.
  - Moves per database per deploy: count route epochs per incarnation across the deploy, from the table.
- **Workload and fault.** Hot and warm populations at M12 density.
  - (a) 1000 admin `Release{d, to}` at 5/s.
  - (b) `Drain{node}` on a node holding the per-node maximum.
  - (c) A full ECS rolling deploy of the node service at `minimumHealthyPercent = 100`, `maximumPercent = 150`.
- **Pass.**
  - Planned-move pause p99 ≤ 1 s and p50 ≤ 300 ms. No `q_W` term appears: no quiet admissions in (a).
  - In (b) and (c), every node's drain finishes within 75 s (15 s headroom under 90 s), and `rtdb_drain_left_holdings` is 0 at every exit.
  - In (c), mean moves per database per deploy ≤ 2.
- **Decision.**
  - If drains exceed 75 s, keep task protection, or raise the drain rate above 20/s if keepers allow it.
  - If a quiet admission shows up in (a), stop: it is the residual race of `SPEC` P1, and FC-LOAD must explain it.
- **Length and repetitions.** (a) 3 runs. (b) 10 drains. (c) 3 full deploys.

### M5. Certificate renewal in place under load (O1, O2)

- **Question.** Does renewal over the same key (I11) swap chains without any holder releasing, under load? How long can a cell serve through a CA outage? Feeds O1 (`T_cert` = 24 h, renewed at 8 h) and confirms O2 on AWS Private CA.
- **Metric.**
  - `rtdb_cert_renewals_total{outcome, stage}`, `rtdb_cert_not_after_seconds`, `logkeeper_transport_chain_generation` (G6).
  - `rtdb_release_seconds{cause="standing"}` must stay at 0 (G5).
  - Client error rate and p99 latency across each renewal.
  - ACM PCA `Success` and `Failure`.
- **Workload and fault.** Hot population at 50 writes/s per database, for at least one full renewal cycle on every process.
  - (a) Natural renewals with no fault.
  - (b) An IAM deny on `IssueCertificate` for 10 h, longer than `T_cert/3`, then restored.
  - (c) An outage held toward `T_cert`, on a disposable node subset only: does `Standing::Release` release holdings in order before expiry?
  - O2 check: inspect one issued certificate for the four URI SANs, the fixed key digest across two renewals, and the task-role mapping refusing a mis-shaped role name.
- **Pass.**
  - (a): zero holder releases caused by renewal, no client errors attributable to renewal, and latency p99 during the swap within 10% of baseline.
  - (b): the `T_cert/3` alarm fires and nothing else changes. Renewals resume within one `Policy.retry` after the deny is lifted.
  - (c): every holding releases before `not_after` with at least `release_lead` to spare, and none is fenced by expiry.
  - O2: all three checks hold.
- **Decision.** If (b) shows the alarm leaves under `T_cert/3` of reaction time in practice, raise `T_cert` (O1). If O2 fails, switch to the KMS-held CA key that the O2 default names.
- **Length and repetitions.** (a) 48 h, which covers 6 renewals per process. (b) 2 runs. (c) 1 run.

### M6. Erasure end-to-end within `δ_e`, including a parked database and fork descendants (O8)

- **Question.** From `ERASE` commit to receipt, does every path meet `δ_e`? The paths are: awake; parked at the deadline; with fork descendants through `erase_pull`, including a chain `P → C → G` with `C` dropped first (R-BREAK-1); and history inside the window (O7, limit 12). Does `destroy` reach both key buckets (O8)? `SPEC` §5.10 bounds a receipt with forks by `δ_e` plus one wake per descendant.
- **Metric.**
  - `rtdb_erasure_receipt_seconds`, `rtdb_erasure_pending{stage}`, `rtdb_obligation_arm_failed_total` (G7).
  - `rtdb.erasure.forced_unreadable` (exists).
  - `due#…#erasure_deadline` and `erase_pull` lateness (M7).
  - KMS `Decrypt` failures on the erased generation.
  - Primary and replica key-bucket objects for the generation: both must be tombstones.
  - *The verification `SPEC` §7 requires:* after `destroy_retired_generation`, every retained journal record of the incarnation under that `(inc, gen)` fails to decrypt. This covers archive leaves read back through `read_archive` and keeper copies.
- **Workload and fault.** 50 databases. On each, `ERASE` a known row set, then take one path per database:
  - (a) Stays awake.
  - (b) Parks immediately (`park_after` reached).
  - (c) Has three fork children, one of them parked.
  - (d) The chain `P → C → G` with `C` dropped before the erase.
  - (e) A fork at depth `D_fork = 8`.
  - (f) Crash the holder at a random point between commit and receipt.

  Run once at a **compressed** `δ_e` = 2 h (with `retired_generation_grace` and the destroy delay scaled to fit), and once at the product `δ_e`.
- **Pass.**
  - 100% of receipts before `δ_e`, in every path, at both settings.
  - Receipt p100 ≤ 0.5 × `δ_e` for (a) to (c).
  - The extra time for (c) to (e) is at most one wake per descendant, each within its M11 wake bound.
  - After every receipt: as-of reads at cuts before the erase return the rows as absent; every retained journal record under the old generation fails to decrypt; both key buckets hold a tombstone; `rtdb_obligation_arm_failed_total` = 0.
- **Decision.** Any miss blocks production (section 6). If (f) is the only miss and the cause is an unarmed obligation, the commit-time arm needs a stronger guarantee before launch (`CUT`, "Erasure deadlines after a crash").
- **Length and repetitions.** The compressed run 3 times, for 150 erasures in all. The product-`δ_e` run once, with all six paths.

### M7. Obligation wake-up lateness (must be 0)

- **Question.** Does every due obligation (`erasure_deadline`, `retirement_deadline`, `finish_rotation`, `wake_laggards`, `detach`, `erase_pull`, `dispose`, `destroy`, `lifecycle`) wake its database by its time? The tolerance is the `COVER` margin for crashes. The deadline itself has none. Confirms `COVER` = 5 min and `TEND_EVERY` = 60 s, and the claim that a crash delays an obligation by at most `COVER + q_W`.
- **Metric.**
  - `rtdb_due_fire_lateness_seconds{kind}` and `rtdb_obligation_late_total{reason}` (G8). The first is fire time minus `due_at`, measured at the reconciler.
  - `rtdb_obligation_arm_failed_total` (G7).
  - *Obligation lateness*, the number that must be 0: for each obligation, the time its holder ran it minus the obligation's own time (not the item's `due_at`, which is `COVER` early for serving holders).
  - CloudWatch `ThrottledRequests` on the `due` index.
- **Workload and fault.**
  - 10k databases carrying obligations due over 24 h: erasure deadlines, key retirements and fork detaches, spread uniformly, plus a burst of 1k due in the same minute.
  - Faults during the run:
    - (a) kill one `rtdb reconcile` replica;
    - (b) kill both replicas for 3 min (less than `COVER − TEND_EVERY`);
    - (c) holder crashes as in M6 (f);
    - (d) table throttling for 2 min.
- **Pass.**
  - Obligation lateness = 0 for every obligation, in every fault, with no exceptions.
  - The reconciler fires items with p99 lateness ≤ 30 s and p100 ≤ 120 s in steady state.
  - In (b), the backlog clears within 2 min of the reconcilers returning, still with obligation lateness 0, because `COVER` absorbs the gap.
  - In (c), the obligation runs by its time when the crash happens more than `q_W + 60 s` before it. When it happens closer than that, the obligation runs within `COVER + q_W`, and that case is reported separately as the stated bound.
- **Decision.** Any obligation lateness above 0 outside the (c) case blocks production. If the reconciler's p100 eats more than half of `COVER`, raise `COVER` or add replicas.
- **Length and repetitions.** 24 h steady state, plus each fault 3 times inside it.

### M8. Collection grace vs the long-read lease rate

- **Question.** At grace = 300 s (the floor for `flush_max_age` = 60 s), how many reads outlive `grace/2` and take a lease? Does any read refuse `root-collected`? Feeds the grace value. A larger grace keeps more garbage; a smaller one sends more reads to the ledger object, which the design keeps off the read path ("reads are protected by grace", `SPEC` P4).
- **Metric.**
  - `rtdb_read_lease_taken_total / reads`, `rtdb_read_root_collected_total`, and `rtdb_read_seconds` by cut age (G9).
  - Ledger object PUT rate (S3 request metrics on `ledger` keys, G16).
  - Garbage held by grace: `rtdb_domain_bytes{kind="tombstoned"}` (G10).
- **Workload and fault.** The read mix of M12 plus a long-query tail of analytical scans (1% of queries running 60–600 s), and change-feed consumers reading at old cuts. Repeat at grace = 300 s, 600 s and 1200 s.
- **Pass.**
  - Lease rate ≤ 1% of reads at 300 s.
  - `root-collected` = 0 at every grace.
  - Ledger PUTs ≤ 1/s per incarnation at peak.
  - Tombstoned bytes held by grace ≤ 2% of domain bytes.
- **Decision.** Keep 300 s if it passes. Otherwise take the smallest tested grace that passes and update the domain configuration. Any `root-collected` is a bug, not a tuning question: block.
- **Length and repetitions.** 6 h at each grace, 2 repetitions.

### M9. History-window storage overhead vs write rate (O7)

- **Question.** What does a 7-day window cost in stored bytes as a function of update rate and key churn? Is 1 day right for the free tier? Feeds O7's defaults and limit 12's cost statement.
- **Metric.**
  - Overhead = `rtdb_domain_bytes{kind="history"} / rtdb_domain_bytes{kind="current"}` per database (G10), with the history floor's age (`rtdb_history_floor_age_seconds`).
  - Compaction write amplification: worker bytes written over bytes ingested (worker metrics, G2).
  - As-of read p99 at cuts 1 h, 1 d and 7 d back.
- **Workload and fault.** Four synthetic profiles on databases with equal starting size (10 GiB):
  - append-only;
  - 10% of rows updated per day;
  - 100% updated per day;
  - a hot-key profile (1% of keys take 90% of updates).

  Each runs at windows of 1 d, 7 d and 35 d (`W_max`). Also widen 1 d to 7 d mid-run, and narrow 7 d to 1 d, to check that the floor stays monotone and narrowing applies at once.
- **Pass.**
  - Overhead at 7 d ≤ 1 + (updated fraction per day × 7) × 1.2. This is the analytic bound plus 20% for compaction slack.
  - Overhead stops growing once the window is full: the slope over the last 24 h is no more than 2% of the total per day.
  - After narrowing, bytes fall to the new bound within two compaction cycles. The floor never moves back.
  - As-of p99 at 7 d is ≤ 3× p99 at the head.
- **Decision.**
  - If 7 d exceeds the price model at the 100%-per-day profile, lower the default or price the window.
  - Set the free tier at the window whose overhead fits its quota.
- **Length and repetitions.** Every profile runs for the full window plus 2 days (9 days at 7 d, and 37 days for the 35 d point, which runs in the background alongside the other measurements). 1 repetition, because the run is long and deterministic. Repeat only if a pass is marginal.

### M10. Zone peer cache hit rate and S3 GET reduction

- **Question.** Does the zone peer cache (`rtdb_storage::peer_cache`, `RosterPeers`) cut S3 GETs for cold reads, wakes and compaction inputs enough to keep? Does it ever add tail latency? Feeds keeping `peerCache.enabled` on by default and its port and security-group cost.
- **Metric.**
  - `rtdb_read_tier_total{tier}` and `rtdb_peer_cache_requests_total{result}` (G11).
  - Hit rate = peer hits over disk misses.
  - S3 `GetRequests` on the data bucket (G16).
  - `rtdb_peer_cache_seconds` p99 against S3 `FirstByteLatency` p99.
- **Workload and fault.** The M12 mixed load, run twice: with `peerCache.enabled: true` on every node and worker, and with it off everywhere. During the on run:
  - (a) a rolling deploy, which resets cache warmth on Fargate (`CUT`, placement gap 2);
  - (b) kill a peer mid-transfer.
- **Pass.**
  - Peer hit rate ≥ 50% of disk misses in steady state.
  - S3 GETs on unit families drop by ≥ 40% against the off run.
  - A peer ask adds ≤ 5 ms at p99 over a direct S3 GET on a miss.
  - (b) causes no read errors: the fall-back to S3 works.
  - `RosterPeers` never blocks a read; check read p99 for a step at each 5 s refresh.
- **Decision.** Below 20% hit rate or under 15% GET reduction: turn it off by default (`peerCache.enabled: false`) and drop port 3003. In between, keep it, and rank `RosterWorkers` by `rank_id` (the gap `CUT` notes) before re-measuring.
- **Length and repetitions.** 6 h on and 6 h off, alternated, 2 pairs.

### M11. Scale-to-zero wake latency

- **Question.** How long does a request to a parked database take, end to end, with the claim granted at once after a release? Confirms the deletion of the limit at `SPEC:466`, and that wake depends on no placer, table write or CA.
- **Metric.**
  - Client time to the first result for a parked database.
  - `rtdb_activate_seconds{kind="wake", step}` (G3).
  - `logkeeper_claims_total{admitted_by="release"}` (G4).
  - KMS `Decrypt` latency, and P2 top-page GET latency.
- **Workload and fault.**
  - Wake 1000 parked databases, one at a time, at 1/s. Sizes are 100 MiB, 10 GiB and 100 GiB.
  - Then wake bursts of 100 and 1000 at once.
  - Variants:
    - (a) the table set to 1 RCU (throttled), with names cached at ingress;
    - (b) the CA denied;
    - (c) KMS slowed by a 200 ms FIS latency injection on the node's KMS endpoint.
- **Pass.**
  - Single wakes: p50 ≤ 300 ms and p99 ≤ 1 s, independent of size. The 100 GiB p99 is within 10% of the 100 MiB p99.
  - Bursts: p99 ≤ 3 s at 100, and ≤ 10 s at 1000, with no refusal after `k`.
  - (a) and (b) leave single-wake p99 unchanged. (c) adds at most the injected latency.
  - No quiet admissions: every wake is admitted by release.
- **Decision.** If p99 grows with size, the install or catch-up step is reading more than the top page and a two-record tail: a defect. If bursts fail, revisit `activations_in_flight` together with M2.
- **Length and repetitions.** 3 runs of each series.

### M12. Per-cell tenant density and the holder memory bound

- **Question.** How many awake holdings fit on one node under the memory budget? How many parked databases fit per keeper (quota, NVMe, M3's window)? Is the holder memory bound real, so that no holding exceeds its configured bound under load? Also checks the idle-cost claim (R-COMPLETENESS-19; `SPEC` §1): a parked database costs its bytes, one head segment on three keepers, and two table items.
- **Metric.**
  - `rtdb_holdings`, `rtdb_holder_memory_bytes` (max per holding and sum), `rtdb_memory_budget_bytes`, `rtdb_admission_refused_total{dim}` (G12).
  - ECS memory utilisation and OOM kills.
  - `logkeeper_segments_hosted`, the keeper disk and quota series (G1).
  - Table item count per parked database.
  - The cost per parked database per month, from the bill split by tag.
- **Workload and fault.**
  - Ramp awake holdings per node in steps of 100 until admission refuses. Each holding takes the M1 write load at 1/10 the rate, plus reads, including one adversarial query per 1000 holdings (large sort, large join) aimed at the bound.
  - Separately, ramp parked databases per keeper in steps of 10k up to the M3 density.
- **Pass.**
  - No OOM kill, ever.
  - The largest holding's memory stays ≤ its configured bound at all times.
  - Admission refuses with `Overloaded{memory}` before the process reaches 90% of its task memory.
  - The awake density at 70% memory is recorded as the target-tracking set point.
  - Parked: keeper NVMe use per parked head ≤ the quota assumption.
  - Idle cost per parked database matches `SPEC` §1 (one head segment on three keepers, one `name#` and one `route#` item), with no other per-database item.
- **Decision.** These densities set the node target-tracking metric and the planned fleet size that M3 judges O4 at. An OOM kill, or a holding over its bound, is a defect: block.
- **Length and repetitions.** Each ramp step holds 30 min, and the top step holds 6 h. 2 repetitions.

### M13. Archive read-through cost

- **Question.** What does a read below the keeper floor cost (`read_archive`: leaf verification, Merkle check, a records slice), and how often does it happen? It serves repair, change feeds and `Durability::Archived`, and it is not a PITR dependency (`IMPLEMENTATION.md` §8.8). Feeds `H_arch` (7 d) and whether to cache verified snapshots more widely.
- **Metric.**
  - `logkeeper_archive_reads_total`, `logkeeper_archive_read_seconds`, `logkeeper_archive_verify_seconds` (G14).
  - S3 GETs on the archive bucket (G16).
  - Change-feed catch-up throughput in records per second.
- **Workload and fault.** Change-feed consumers start at positions 1 h, 1 d and 6 d behind the head, on 100 databases, while writes continue. Also run one repair read across a segment boundary, since a page never spans two archived segments.
- **Pass.**
  - First-page p99 ≤ 500 ms.
  - Sustained catch-up ≥ 10× the database's write rate.
  - Archive GETs per 1000 records ≤ 5.
  - No `Unavailable` except under an injected S3 fault.
- **Decision.** If catch-up is under 10× the write rate, a consumer that falls behind never catches up. In that case, cache the last verified snapshot per segment in the node, or narrow `H_arch` for feed use. Neither changes erasure, because RTDB takes the ciphertext arm (`SPEC` §7).
- **Length and repetitions.** 3 runs per starting offset.

### M14. Drills: daily clean runs (`SPEC` §5.11)

- **Question.** Do the archive drill (LK `drill`), the restore drill (RT `drill`), and the scheduled keeper-loss and custody-move drills pass every day? `SPEC` §5.11: a production cell may not take traffic until its preview cell has a clean run of both the keeper-loss and the custody-move drill within the last week, and a failure pages.
- **Metric.**
  - `logkeeper_drill_verified_total`, `_corrupt_total`, `_unavailable_total` (exist; `LogkeeperArchiveDrillCorrupt` pages).
  - `rtdb_drill_total{result}` (G15).
  - `preview_drill_last_success_timestamp{drill="keeper_loss"|"custody_move"}` (G15), with a new alert if it is older than 26 h.
- **Workload and fault.**
  - Keeper loss: `TerminateInstances` on one keeper at a random hour, with M3's metrics.
  - Custody move: retire a keeper (`Retire`) holding at least 1k parked heads.
  - Restore: RT `drill` installs a sampled parked database on scratch.
  - Archive: LK `drill` samples an archived range.
- **Pass.**
  - Every drill succeeds every day. Corrupt = 0.
  - The keeper-loss drill meets M3's window.
  - The custody-move drill completes, and the ASG hook completes, within 1 h.
  - The restore drill reproduces the database's recorded digest at its cut.
- **Decision.** A single failure resets the 7-day clock and opens a defect. The production exit needs 7 consecutive clean days (section 6).
- **Length and repetitions.** Daily, for the whole preview period. At least 14 days before the first production cell.

### M15. Table hot-key behaviour

- **Question.** Do any of the table's partition keys exceed DynamoDB's per-partition limits (3000 RCU and 1000 WCU) at the planned density? Candidates:
  - `member#<pool>`: every member item of a pool shares one `pk`. Ingress reads it, and `RosterPeers` reads it every 5 s on every process.
  - `worker#<domain>`: the same shape.
  - `due` index shards: hash `<domain>#<bucket>`.
  - `name#` of a very popular database, read by every cold ingress.
  - `route#` writes during a mass failover.

  Feeds the due bucket count, the ingress and `RosterPeers` cache lifetimes, and whether `member#` needs sharding.
- **Metric.**
  - Contributor Insights top keys for reads, writes and throttles (G17).
  - `ReadThrottleEvents`, `WriteThrottleEvents`, `ThrottledRequests` on the table and the `due` index.
  - Ingress name-cache hit rate (part of G3).
- **Workload and fault.**
  - M12's top density, and M2's zone loss, which produces a route-write storm.
  - One database driven by 10k new client connections per second through cold ingress tasks: restart ingress to cold its caches.
  - M7's 1k-due burst.
  - Node count scaled to the planned maximum per pool.
- **Pass.**
  - Zero throttle events in steady state. Throttles during M2 last ≤ 60 s and delay no failover.
  - The top key stays ≤ 50% of the partition limit at peak.
  - Ingress name-cache hit rate ≥ 99% once warm.
- **Decision.**
  - If `member#<pool>` passes 50%, lengthen the `RosterPeers` and ingress reuse, or shard members by `pk = member#<pool>#<shard>` (a table schema change).
  - If a `due` shard passes 50%, raise the bucket count.
- **Length and repetitions.** 3 runs of each workload, 1 h each.

### M16. Signed time (`stamp`, L1-T; R-COMPLETENESS-17)

- **Question.** Is `stamp` latency and availability adequate when one anchor signer is lost? Timed originals refuse when anchor signers are lost (EG20.3).
- **Metric.** `logkeeper_stamp_seconds`, `logkeeper_stamp_refused_total` (G18).
- **Workload and fault.** The steady M12 load. Stop one, then two, anchor-journal keepers (of five, 2/2/1).
- **Pass.**
  - p99 ≤ 20 ms with all five signers.
  - With one signer lost, no refusals and p99 ≤ 50 ms.
  - With `f + 1` signers unreachable, refusals are typed and stop within 60 s of the signers' return.
- **Decision.** It feeds the region anchor journal's placement only. There is no default to change.
- **Length and repetitions.** 1 h per fault, 2 repetitions.

### M17. Reconciler duplicate acts (R9; R-COMPLETENESS-18)

- **Question.** With 2+ replicas and no election, are duplicate acts harmless and rare?
- **Metric.**
  - `logkeeper_reconcile_acts_total`, `_failed_total`, `_throttled_total` by class (exist).
  - Duplicate custody claims: claims refused `Active` on the steward side.
  - RT `due` fires per item.
- **Workload and fault.** M3 (a) with 2 and with 4 LK replicas. M7 with 2 and with 4 RT replicas.
- **Pass.**
  - No correctness change: M3 and M7 pass identically.
  - Duplicate work ≤ 10% of acts at 2 replicas.
- **Decision.** Set the replica counts. No default changes.
- **Length and repetitions.** It rides on M3 and M7.

### M18. Fork depth and disposal delay (limit 18, limit 15)

- **Question.** At `D_fork` = 8, how long do collection walks and a dropped parent's disposal take?
- **Metric.**
  - The duration of the collection pass on the root of a depth-8 chain.
  - The time from drop to the `dispose` item's `Gone`.
  - The count of `Remaining` re-arms.
- **Workload and fault.** Chains of depth 1, 4 and 8, with 3 children per level up to 100 descendants. Drop the root, then detach the leaves in random order.
- **Pass.**
  - The collection pass at depth 8 is ≤ 2× the pass at depth 1.
  - Disposal completes within (last detach + 2 × grace).
- **Decision.** If the walk cost is superlinear, lower `D_fork` to the deepest passing value.
- **Length and repetitions.** 3 runs per depth.

---

## 4. Map from open items to measurements

| Item | Default under test | Measurement | Changes if |
| --- | --- | --- | --- |
| O1 | `T_cert` = 24 h, renewed at 8 h | M5 | Reaction time at `T_cert/3` is short in practice |
| O2 | Private CA with fixed key and URI SANs | M5 (O2 check) | Any check fails → the KMS-held CA key |
| O3 | One domain per cell | Not measured (an isolation choice); M10 and M15 run in that shape | — |
| O4 | Loglet deferred until the custody window is measured | M3, M14 | The window exceeds 15 min at the planned density |
| O5 | `k = 3`, 20% failover share | M2, M11 | Refusals after `k` exceed 0.1%; cold wakes starve |
| O6 | Keep Λ | M1 (O6 sub-measure) | `head_lin` is cheap enough at peak |
| O7 | History window 7 d, 1 d free, `W_max` 35 d | M9, M6 (erasure in history) | The overhead exceeds the price model |
| O8 | Replica key bucket and multi-Region KMS key | M6 (both buckets tombstoned) | A destroy leaves a readable copy: block |
| Collection grace | 300 s floor | M8 | Lease rate above 1% |
| `COVER`, `TEND_EVERY` | 5 min, 60 s | M7 | The reconciler eats more than half of `COVER` |
| `H_arch` | 7 d | M13 | Catch-up is under 10× the write rate |
| OD-SP12 | Drop task protection | M4 | Drains exceed 75 s |
| D11 | Drop the global wake limit | M2 | Keepers overload in a zone storm |
| R-COMPLETENESS-17, 18, 19 (red-team items 17–19) | Signed time inside P1; duplicate-safe reconcilers; idle cost | M16, M17, M12 | — |
| Limit 18 | `D_fork` = 8 | M18 | The walk is superlinear |

---

## 5. Run sheet for the first preview cell

Run in this order. A step starts only when the steps before it have passed, or have been waived by the owner in writing. Each step names its gate to the next.

1. **Build and wiring.** The cell is rebuilt at the EG switch (OD-SP20). Then:
   - every process's `--identity-url` resolves;
   - `qualification()` passes on both key buckets (versioning off, no replication, SCP in place);
   - the deploy gate shows no `user_data_replace_on_change`.

   *Gate:* a smoke create, write, read, park, wake and drop on one database.
2. **Instrumentation.** Land G1, G2, G16 and G17 (exporters, scrape jobs, S3 request metrics, Contributor Insights), then G3–G15 and G18. Load the alert files with `promtool test rules`. *Gate:* every series named in section 3 is present on a scrape. G1's rules either fire in a promtool case against a real scrape or are deleted.
3. **Baseline.** 24 h of the M12 mixed load at 50% of the target density, with no faults. Record the baseline p50 and p99 of every client metric. M10's off half runs here. *Gate:* no errors, and no alerts other than expected ones.
4. **Single-fault latencies.** M11 (wake), then M1 (failover, including the `q_W` slope and the O6 sub-measure), then M4 (planned moves, drains, one rolling deploy). *Gate:* M1, M4 and M11 pass.
5. **Start the daily drills.** M14 begins on day 1 of this step and runs every day from then on.
6. **Density.** M12's awake and parked ramps. This fixes the planned density for M3 and the target-tracking set point. Update node scaling to the measured set point. *Gate:* no OOM kill, and the bound holds.
7. **Custody window.** M3 at every density up to M12's parked value, then the zone-loss variant. *Gate:* the O4 decision is recorded.
8. **Zone storm.** M2, together with M15's route-write storm, and M17 at 2 and 4 replicas. *Gate:* the O5 and D11 decisions are recorded.
9. **Obligations.** Start M7's 24 h run. Run M6's compressed erasure run three times inside it, with M18's fork chains feeding paths (d) and (e). *Gate:* obligation lateness = 0, and erasure receipts are 100% within `δ_e`.
10. **Certificates.** M5 (a) for 48 h, overlapping step 11, then (b), then (c) on a disposable subset, then the O2 check.
11. **Storage tuning.** M8 at the three grace values. M10's on half and the alternating pairs. M13. M16.
12. **Long runs, started in parallel at step 9 and left running:**
    - M9 at 1 d and 7 d (9 days);
    - M6 at the product `δ_e`;
    - M9 at 35 d, which may finish after the first production cell, because its result changes price, not safety.
13. **Review.** Write each measurement's result next to its threshold, with the decision it takes, in `DECISIONS.md` under a new "Measured" heading. Update `SPEC.md`'s O-defaults where a decision changed one.

---

## 6. Exit criteria for production

A production cell may take traffic only when all of these hold on its preview cell. Measurements are never CI gates (limit 16). This list is the owner's go/no-go, and each item is a recorded number.

**Hard blockers.** Any miss stops the launch:
1. **No safety observation in any run.** That means no lost acknowledged write, no stale read after a newer acknowledged write, and no `root-collected` refusal. It also means no read of erased data after a receipt, no readable copy of a destroyed generation in either key bucket, and no journal record under a destroyed `(inc, gen)` that decrypts.
2. **Erasure:** 100% of M6 receipts within `δ_e`, on every path, at both `δ_e` settings. That includes a parked database, fork descendants and the `P → C → G` chain.
3. **Obligations:** M7 obligation lateness = 0 over the full 24 h run and every fault, with crashes inside `q_W + 60 s` of a deadline reported against the `COVER + q_W` bound.
4. **Drills:** the keeper-loss and custody-move drills clean every day for the last 7 consecutive days (`SPEC` §5.11), and the archive and restore drills clean over the same days.
5. **Memory:** no OOM kill, and no holding over its bound in M12.
6. **Renewal:** zero holder releases caused by renewal in M5 (a), and the `T_cert/3` alarm proven in M5 (b).
7. **Instrumentation:** every gap G1–G18 closed, and every alert in `ALERTS` and the new RTDB rules backed by an exported series with a passing promtool case.

**Recorded decisions.** Each must be written down. A result that changes a default is acceptable as long as the change is applied before launch:

8. O4: the custody window at the planned parked density, and whether the loglet is required. If it is required, production waits for W10, or launches at a parked density cap below the crossing point.
9. O5: `k` and the failover share. D11: whether the global wake limit stays.
10. O6: Λ kept or removed.
11. O1 and O2: `T_cert` and the CA path.
12. O7: the history-window defaults and the free-tier value, from M9 at 1 d and 7 d.
13. The collection grace (M8), `COVER` (M7), task protection (M4), peer cache on or off (M10), `due` bucket count and `member#` sharding (M15), and `D_fork` (M18).

**Latency and capacity targets.** A miss needs an owner waiver naming the accepted number:

14. M1 failover p99 ≤ `q_W/(1−ρ) + 5 s`, with a residue independent of data size.
15. M4 planned-move pause p99 ≤ 1 s, and drains ≤ 75 s.
16. M11 wake p99 ≤ 1 s, independent of size.
17. M2 zone-loss recovery within `q_W/(1−ρ) + 60 s`, with refusals after `k` under 0.1%.
18. M10, M13 and M15 at their pass lines.
