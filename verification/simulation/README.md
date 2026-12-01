# Stream journal simulation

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

`seeded_stream_journal` runs one stream on three keepers (ensemble slots 1 to 3) with two
writer identities plus an observer. Each seed picks a fault profile by its remainder modulo
12. In order, the profiles cover request loss, reply loss, duplication, delay, partition,
crash before write, loss of an unsynced write, a torn write, crash after sync, a damaged
synced WAL frame, a disk loss with a reconfiguration onto a spare, and normal delivery.
The damaged-frame profile acknowledges two records on the target and one other keeper, flips a
seed-chosen bit in a synced frame carrying one of them (alternately the earlier record, whose
frame later valid frames follow, and the later one), and restarts the target. The target must
refuse to open rather than reopen with a shorter history; it is then lost like a lost disk, and
the stream is reconfigured onto the spare as in the disk-loss profile. Packet delivery and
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
published head at the reply. Async socket handling, file metadata crash
points, and arbitrary combinations of faults are outside this bounded run.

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
