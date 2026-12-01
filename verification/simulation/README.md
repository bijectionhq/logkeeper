# Stream journal simulation

## Shared in-process effect scheduler

The `testing` feature exposes `stream::testing::dst::{Scheduler, Io, Quiescence}` for an embedded caller.
Install `Quiescence` on the builder for a seeded, paused, current-thread Tokio runtime.
Construct the `Scheduler` inside that runtime with the same `Quiescence`.
Pass its `Io` to `Cluster::scheduled` and to the caller's own adapters, then drive the workload from that scheduler.
The scheduler collects each ready set after runnable tasks settle. Virtual time can advance when there are no ready effects.
The trace carries the complete ready set, selected effect, outcome, and virtual tick at every decision.
Replay supplies those decisions to the same workload and rejects the first differing ready set, tick, or premature end.

The scheduled cluster runs the production keeper admission and writer paths on the caller's executor.
Its gates cover keeper lifecycle, request and reply delivery, batch admission, payload reads, WAL data writes and syncs, durable-end publication, and checkpoint publication and WAL retirement.
The keeper uses temporary files, exercises production replay on cold open, and models failures between those named effects.
The durable-end publication has separate effects for the marker write, marker
sync, rename, and directory sync. A simulated crash before directory sync
discards the pending rename and restores the previous durable frontier. The
WAL tail cut retains a deterministic proper prefix of the unsynced round.
Use `stream::testing::dst::tests` for the cross-owner queue replay and a real quorum recovery across a lost WAL publication.

Run the test in the Logkeeper worktree with the same seed count as CI.

```sh
LOGKEEPER_SIM_SEEDS=10000 \
  ~/code/codesign-agents/guarded-cargo.py logkeeper test --locked --workspace --all-features -- --show-output
```

The default run exercises seeds 0 through 43. Set `LOGKEEPER_SIM_FIRST_SEED`
and `LOGKEEPER_SIM_SEEDS` to replay a range. The test prints the fault counts
and includes the seed in a failing history or recovery assertion.

Run the stream campaign with `LOGKEEPER_SIM_RECOVERABLE_CORE=1` to isolate
one member for the entire convergence phase. The test checks the surviving
pair for each acknowledged record before attempting recovery, then verifies
that the surviving pair serves the original records and durably commits a
probe append. Both recovery milestones must be reached for every seed.

```sh
LOGKEEPER_SIM_RECOVERABLE_CORE=1 LOGKEEPER_SIM_SEEDS=240 \
  LOGKEEPER_SIM_FAILURE_ARTIFACTS=/tmp/logkeeper-dst-failures \
  cargo test --locked --features testing --lib \
    stream::keeper::simulation::seeded_stream_journal -- --exact --nocapture
```

The campaign emits one `DST_RESULT` summary on success. A failing seed prints
its replay configuration. With `LOGKEEPER_SIM_FAILURE_ARTIFACTS` set, it
also writes the run manifest, first failure, keeper trace and packet schedule to a fresh
directory under that path. Replay with `LOGKEEPER_SIM_FIRST_SEED` set to the
failing seed, `LOGKEEPER_SIM_SEEDS=1`, and the same core mode and test build.
`LOGKEEPER_SIM_DECISION_TRACE` writes the packet schedule for successful seeds
to the given path. Use it with `LOGKEEPER_SIM_PUBLICATION_TRACE` to compare
both the packet decisions and keeper effects across replays. The keeper trace
retains the existing format consumed by the Lean checker.

### Saved effects and bounded recovery

Capture a surgical seed or range with `LOGKEEPER_SIM_SCHEDULE_OUT=<directory>`.
Each successful seed writes a new `<seed>.json` with its workload seed,
core mode, ordered stable event IDs and virtual ticks. The tape carries the
encoded request digest and size, delivery and reply choices, WAL outcomes
and durable round sizes, explicit idle advances, and phase controls. The
recording mode derives packet timing and WAL cuts from separate streams.

```sh
LOGKEEPER_SIM_FIRST_SEED=22 LOGKEEPER_SIM_SEEDS=1 LOGKEEPER_SIM_RECOVERABLE_CORE=1 \
  LOGKEEPER_SIM_SCHEDULE_OUT=/tmp/keeper-saved \
  LOGKEEPER_SIM_EVENT_TRACE=/tmp/keeper-recorded.jsonl \
  cargo test --locked --features testing --lib \
    stream::keeper::simulation::seeded_stream_journal -- --exact --nocapture

LOGKEEPER_SIM_SCHEDULE_IN=/tmp/keeper-saved/22.json \
  LOGKEEPER_SIM_EVENT_TRACE=/tmp/keeper-replayed.jsonl \
  LOGKEEPER_SIM_FAILURE_ARTIFACTS=/tmp/keeper-replay-failures \
  cargo test --locked --features testing --lib \
    stream::keeper::simulation::seeded_stream_journal -- --exact --nocapture
```

The second run consumes the saved decisions and gates packet effects in their
recorded order. It executes the original workload and checks its actual
request bytes, virtual ticks, and WAL outcomes against the input. Preserve the
source revision and test build with the tape. A divergence retains the complete
input, first differing event and a prefix through that event. Keep the original
and check the prefix by rerunning it against the same first divergence.
`DST_WORK` counts simulated sends, deliveries, replies, encoded request bytes
and synchronous durable WAL rounds and bytes. Checkpoint I/O and elapsed real
time are outside these counters.

Run `stream::repair::tests::retained::checkpoint_and_retained_tail_have_exact_cluster_recovery_evidence`
with `--exact --nocapture` for the two small checkpoint cases. They cold-open
intact local media, then lose one voter and damage exact packed records on the
survivors. The positive case verifies exact original inclusions after peer
restore, replacement, and reopen, and proves an append extends the old signed
cut. The negative case loses both copies of the receipt and requires refusal.
`LOGKEEPER_SIM_RETENTION_ARTIFACTS=<directory>` saves the per-case milestones.
The receipt counts only witnessed stages. The opaque receipt record here models
the bytes owned by Journal. The Flight integration covers receipt interpretation
and return through RTDB and Bijection.

### Portable reduced-core recovery record

Use `LOGKEEPER_SIM_RECOVERY_RECORD_DIR=<new directory>` with the same exact
retained-snapshot test to emit `logkeeper-recovery-record`. Its `record.json`
names the original certified cut, the governing roster and the protected
checkpoint, receipt and retained tail. Both observations use the same cut,
eligible keeper IDs and surviving inventory except the single receipt copy
removed in the refusal case. Recovery repairs the remaining checkpoint in both
cases. The refusal case cannot restore or read the receipt.

The record links the public `anchor.bin`, original and recovered inclusion proofs,
and exact synthetic payload bytes returned by each eligible keeper. Authenticate
an inclusion with `logkeeper journal verify-proof --anchor anchor.bin --proof FILE
--cut 4` and independently compare the response's leaf and payload digests, cut
root and certified ensemble. The original signed ensemble is at the head's
`cut_authority_link`. Recovery evidence names the actual reachable subset and
keeps the original and recovered certificates available for separate verification.
The append bridge contains both canonical signed cuts and the consistency path.
Run `logkeeper journal verify-consistency --anchor anchor.bin --proof FILE` to
check its signatures, stream identity and Merkle extension. The output names
both positions and roots so a consumer can bind it to the retained cut and the
claimed new append.

### Editable recovery workloads

The semantic reducer works on named workload and fault steps. A deletion makes a
new execution through the shipped writer and keeper rather than editing the
packet tape. It keeps a deletion only if the rerun reports the same first failing
invariant and stable operation IDs, original signed leaf and cut, and physically
audited surviving keeper media. The saved schedule schema supports up to 64
steps. The pass tests individual deletions until none preserve the same failure.

```sh
LOGKEEPER_SIM_SEMANTIC_ARTIFACTS=/tmp/logkeeper-recovery-reduction \
  cargo test --locked --features testing --lib \
    stream::keeper::simulation::semantic::reduce_unrelated_work_and_fault_intervals_without_losing_the_first_failure \
    -- --exact --nocapture
```

This records the original and smaller input, their observations and how many
candidates ran. Use `LOGKEEPER_SIM_SEMANTIC_IN=<file>` with either this test to
reduce another saved failure or the exact `stream::keeper::simulation::semantic::replay_semantic_recovery_schedule`
test to replay it. A replay of the saved deliberate receipt corruption exits
nonzero after writing `observation.json` to `LOGKEEPER_SIM_SEMANTIC_ARTIFACTS`.
Use a fresh output directory for each invocation. The original, reduced and
unmutated cases all execute the certified append with a lost reply and the
successor's real seal and proof read. The fixture separately distinguishes a
missing prerequisite and a deadline missed after an independently witnessed
recovery core.

`stream::repair::tests::pressure::bounded_reply_direction_serves_foreground_and_eligible_repair`
adds pressure to one shared keeper-to-client direction after real keeper
execution. It holds a repair probe and a foreground read, checks the saturated
lane drops a third reply, and verifies three foreground appends still commit
while repair is held. After releasing repair it checks the exact surviving leaf
under the original certified cut and that the pipe returns all capacity. The
receipt reports the reached decisions, observed service gaps, and actual encoded
repair Sync requests and bytes. Only the test's selected reply direction has
this queue limit. The observed wall-clock gaps are retained as measurements,
while the occupied slots, rejected reply, completed work and repair bounds are
assertions.

`seeded_stream_journal` runs one stream on three keepers (ensemble slots 1 to 3) with two
writer identities plus an observer. Each seed picks a fault profile by its remainder modulo
12. In order, the profiles cover request loss, reply loss, duplication, delay, partition,
crash before write, loss of an unsynced write, a torn write, crash after sync, a damaged
synced WAL frame, a disk loss with a reconfiguration onto a spare, and normal delivery.
The damaged-frame profile acknowledges two records on the target and one other keeper, flips a
seed-chosen bit in a synced frame carrying one of them (alternately the earlier record, whose
frame later valid frames follow, and the later one), within the fragment header (stream, flags
and header check) in one such seed of three and in the body otherwise, and restarts the target.
Header damage must make the target refuse to open rather than reopen with a shorter history, and it
is then lost like a lost disk. Body damage must reopen the target with the stream quarantined: it
holds no copy of the stream and answers a seal for it with `NotFound`. Either way the stream is
reconfigured onto the spare as in the disk-loss profile. Packet delivery and
response delays are independently jittered in every profile. The loss profiles discard packets and the
duplication profile delivers a second copy after the original response. The stream ends with
a `Delete` link and a re-create attempt. A competing seal runs in a subset of
the schedules.

`seeded_reconfiguration` (`keeper/simulation/reconfigure.rs`) loses one member's disk, enrolls
spares and runs one of nine scenarios against a live writer: a change under load with
batches crossing the link, a joiner lost during catch-up or after its admission, a writer crash
with a pending link, a repairer racing the live writer, a stale proposer, a second loss, a key
rotation and a lane timeout. `seeded_keeper_loss_repair` (`keeper/simulation/repair.rs`) drives
the repairer, including the discard of an orphan learner. Every acknowledged record must stay
durable on two members of the final ensemble, and a successor that knows only the first
ensemble must find the stream and read it back.

`seeded_combined_faults` (`keeper/simulation/combined.rs`) injects several faults in one seed.
Each seed draws two to four distinct kinds from the table below; every eighth seed (seed 0 modulo 8)
draws a damaged synced frame, request loss or delay, a writer crash or competing seal, and a torn
or lost unsynced write together, and every eighth seed from seed 4 loses two members' copies for good, one to
a damaged frame and one to a lost disk, beside one other kind.

| Kind | Injection |
| --- | --- |
| Request loss, reply loss, duplication, delay, partition | Armed on one keeper, fired by the next append it receives |
| Crash before WAL write, lost unsynced write, torn WAL write, crash after WAL sync | Armed on one keeper; the keeper stays down until the phase heals |
| Writer crash | The first writer is dropped during one of its appends; the call is unavailable |
| Fenced append | A second writer seals while the first appends |
| Damaged synced WAL frame | A bit flips in a WAL frame of an acknowledged record, in its fragment header for seeds 8 to 15 modulo 24 and in its body otherwise; header damage must make the keeper refuse to open, and it is lost; body damage must quarantine the stream on the keeper, which then answers `NotFound` for it |
| Disk loss | A member's directory is removed |

Each transient fault is placed in a phase: before any loss (on distinct keepers of the first
ensemble), in the window after a permanent loss (on the two survivors), or after every repair (on
the final ensemble). Several keepers may be down at once, which only stalls the stream. Each phase
ends by healing: armed faults are dropped, partitions end, and every member that is not lost
restarts, replaying its WAL and cutting any torn tail. A permanent loss is followed by appends on
the survivors, a seal and a reconfiguration onto a spare (the learner, then the second spare). A
second permanent loss starts only once every acknowledged record has three copies on the repaired
ensemble, so the run never exceeds one lost member of three.

Every acknowledged record keeps two copies after each heal and three after each repair, every
seal head covers the records acknowledged before it and never falls below an earlier seal head,
and the history of the writers and an observer is checked for linearizability. After the last
heal the stream must seal, serve every record, and accept the next append at the position after
the seal head. The first writer's append after the takeover must be refused, and it is part of the
checked history, so its fence must name the newest completed seal. The run prints the
kinds that fired, every pair of fired kinds, and the number of distinct fired combinations, and with
the default 48 seeds it requires every kind and the pinned combinations. It runs the number of seeds
in `LOGKEEPER_SIM_COMBINED_SEEDS`, or `LOGKEEPER_SIM_SEEDS` when that is unset; CI runs 1,000, since
a combined seed costs about three ordinary ones.

Each seed gets a fresh current-thread Tokio executor with paused time and a
seeded runtime RNG. The repository Cargo configuration enables Tokio's
seeding API. Keep that configuration when replaying. The simulated network
also assigns repeatable proposal IDs before handing requests to the keeper's
shipped WAL engine. A
pre-sync crash retains a seed-selected byte prefix of the unsynced round or
loses the entire round. The surviving keeper files are then opened by the
shipped replay code. The simulation uses ordinary fsync and injects its own
media faults. The test inspects both the exact journal history and the
number of physical copies of acknowledged bytes, including coverage of the
published head at the reply. Async socket handling and file metadata crash
points are outside these bounded runs, and the combined run draws at most four fault kinds per seed.

Run the controls in the worktree. The runner builds an isolated test executable
and enables one mutation per invocation of the named test.

```sh
python3 verification/simulation/controls.py
```

Nine of the 43 controls (`send-unassigned-retry`, `decode-missing-seal-proposal`,
`charge-append-duplicate`, `sync-past-seed`, `append-gap`, `head-above-tail`, `learner-votes`,
`early-wal-reply` and `retry-fills-gaps`) name mutation sites that the
keeper and writer no longer contain, so the runner stops at the first of them until they are
re-pointed.

Each control changes one guard in a test build and requires the named
assertion to fail. Logs are under `verification/simulation/.results/`.
The [keeper I/O controls](../verus/stream_keeper/runtime-controls.py) cover
the shared WAL's group rounds, CRC, checkpoint and deployment authorization.
The [proof link](../link/README.md#stream-journal) and the Verus harnesses
cover the projections and the primitive guards.
