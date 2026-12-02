//! Seeded combined faults on the shipped keeper.
//!
//! Each seed draws two to four fault kinds and injects them together in one run of one
//! stream: message and keeper faults armed on several keepers at once, a writer crash or a
//! competing seal, and up to two permanent keeper losses. The run stays within the fault
//! budget of an ensemble of three committing on two: a second permanent loss comes only
//! after the stream was reconfigured off the first and its records again had three good
//! copies. Transient faults may take out two keepers at once, which only stalls the stream
//! until they heal.

use std::{collections::BTreeMap, env, time::Duration};

use journal_contract::{
    JournalError,
    conformance::history::{Op, Value},
    reference::Limits as ContractLimits,
};

use super::{
    E1, E2, History, NEW, OLD, READER, STREAM, STREAM_GENESIS,
    network::{Coverage, Damage, ENSEMBLE, Fault, LEARNER, Network, SPARE, random, sleep},
    payload, position, writer,
};
use crate::stream::{
    keeper::Limits,
    wire::*,
    writer::{Reconfiguration, Writer},
};

/// Room for every record a run appends, so that no append is refused as full.
const LIMITS: ContractLimits = ContractLimits {
    max_record_bytes: 96,
    stream_quota_bytes: 2048,
    max_append_bytes: usize::MAX,
};
const ZONES: [&str; 3] = ["a", "b", "c"];
const DEFAULT_SEEDS: u64 = 48;
/// One seed in this many runs a damaged frame with a message fault, a writer fault and a
/// torn tail together.
const PINNED: u64 = 8;

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// Armed on one keeper and fired by the next append it receives.
    Transient(Fault),
    /// The first writer crashes during one of its appends.
    WriterCrash,
    /// A second writer seals while the first appends, fencing it.
    CompetingSeal,
    DamageSynced,
    DiskLoss,
}

const KINDS: [Kind; 13] = [
    Kind::Transient(Fault::RequestLoss),
    Kind::Transient(Fault::ReplyLoss),
    Kind::Transient(Fault::Duplicate),
    Kind::Transient(Fault::Delay(35)),
    Kind::Transient(Fault::Partition),
    Kind::Transient(Fault::CrashBefore),
    Kind::Transient(Fault::LoseUnsynced),
    Kind::Transient(Fault::Tear),
    Kind::Transient(Fault::CrashAfterSync),
    Kind::WriterCrash,
    Kind::CompetingSeal,
    Kind::DamageSynced,
    Kind::DiskLoss,
];

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Transient(fault) => fault.name(),
            Self::WriterCrash => "writer crash",
            Self::CompetingSeal => "fenced append",
            Self::DamageSynced => Fault::DamageSynced.name(),
            Self::DiskLoss => "disk loss",
        }
    }

    fn permanent(self) -> bool {
        matches!(self, Self::DamageSynced | Self::DiskLoss)
    }
}

/// Two to four distinct kinds. Every `PINNED`th seed draws a damaged frame, a message
/// fault, a writer fault and a torn tail; another in every `PINNED` loses two keepers for
/// good, one to a damaged frame and one to a lost disk, beside one other kind.
fn draw(seed: u64, rng: &mut u64) -> Vec<Kind> {
    let mut pick = |choices: [Kind; 2]| choices[(random(rng) % 2) as usize];
    if seed % PINNED == 0 {
        return vec![
            Kind::DamageSynced,
            pick([
                Kind::Transient(Fault::RequestLoss),
                Kind::Transient(Fault::Delay(35)),
            ]),
            pick([Kind::WriterCrash, Kind::CompetingSeal]),
            pick([
                Kind::Transient(Fault::Tear),
                Kind::Transient(Fault::LoseUnsynced),
            ]),
        ];
    }
    if seed % PINNED == PINNED / 2 {
        let mut kinds = vec![Kind::DamageSynced, Kind::DiskLoss];
        if random(rng) % 2 == 0 {
            kinds.reverse();
        }
        kinds.push(KINDS[(random(rng) % (KINDS.len() as u64 - 2)) as usize]);
        return kinds;
    }
    draw_any(rng)
}

/// Two to four distinct kinds of any sort.
fn draw_any(rng: &mut u64) -> Vec<Kind> {
    let count = 2 + (random(rng) % 3) as usize;
    let mut order: Vec<usize> = (0..KINDS.len()).collect();
    for index in 0..count {
        let other = index + (random(rng) % (order.len() - index) as u64) as usize;
        order.swap(index, other);
    }
    order[..count].iter().map(|&index| KINDS[index]).collect()
}

/// When a transient fault is armed: before any loss, in the window after the `n`th
/// permanent loss and before its repair, or after every repair.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    Loss(usize),
    After,
}

/// How a run of appends ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Done,
    Fenced,
    Crashed,
    /// The outcome of an append stayed unknown, or it was refused for another reason.
    Gave,
}

struct Run {
    seed: u64,
    rng: u64,
    network: std::sync::Arc<Network>,
    history: History,
    ensemble: [KeeperId; 3],
    reader: Writer,
    /// The second writer's epoch. Only it seals after the first writer's `E1`.
    epoch: Epoch,
    /// The head of the newest successful seal.
    sealed: Lsn,
    /// Which drawn kinds took effect.
    fired: Vec<&'static str>,
}

impl Run {
    fn acknowledged_end(&self) -> Lsn {
        self.history
            .acknowledged()
            .into_iter()
            .map(|(at, _)| at)
            .max()
            .unwrap_or(Lsn(0))
    }

    /// Arm `faults` on distinct keepers of `keepers`.
    fn arm(&mut self, faults: &[Fault], keepers: &[KeeperId]) {
        let mut free = keepers.to_vec();
        for &fault in faults {
            let keeper = free.remove((random(&mut self.rng) % free.len() as u64) as usize);
            self.network.arm(keeper, fault);
        }
    }

    /// End every transient fault and restart each member of the ensemble that is not lost,
    /// replaying its WAL and cutting any torn tail.
    async fn heal(&self) {
        sleep(70).await;
        self.network.heal();
        self.network.restart(&self.ensemble);
        self.network.hit("keeper restart");
    }

    /// Every acknowledged record has at least `copies` copies on `keepers`.
    fn durable(&self, keepers: &[KeeperId], copies: usize, committed: bool, what: &str) {
        let seed = self.seed;
        for (at, bytes) in self.history.acknowledged() {
            let held = self.network.copies(keepers, *STREAM, at, &bytes, committed);
            assert!(
                held >= copies,
                "durability: acknowledged record {at:?} has {held} copies on {keepers:?}, \
                 fewer than {copies}, {what} (seed {seed})"
            );
        }
    }

    /// Append records tagged from `tag` at `next`, retrying a position whose outcome is
    /// unknown once. `crash` names the append, and the delay, at which the writer crashes.
    async fn appends(
        &self,
        writer: &Writer,
        identity: &Identity,
        epoch: Epoch,
        next: &mut Lsn,
        tags: std::ops::Range<u8>,
        crash: Option<(u8, u64)>,
    ) -> Ended {
        for tag in tags {
            let record = payload(self.seed, tag);
            let mut attempts = 0;
            loop {
                let op = Op::Append(epoch, *next, vec![record.clone()]);
                let result = match crash {
                    Some((at, after)) if at == tag => {
                        match self.history.crash_during(writer, identity, op, after).await {
                            Some(result) => result,
                            None => return Ended::Crashed,
                        }
                    }
                    _ => self.history.call(writer, identity, op).await,
                };
                match result {
                    Ok(Value::Position(at)) => {
                        assert_eq!(at, *next, "append acknowledged another LSN (seed {})", self.seed);
                        *next = Lsn(next.0 + 1);
                        break;
                    }
                    Err(JournalError::Fenced { .. }) => return Ended::Fenced,
                    Err(JournalError::Unavailable) if attempts == 0 => {
                        attempts += 1;
                        sleep(20).await;
                    }
                    _ => return Ended::Gave,
                }
            }
        }
        Ended::Done
    }

    /// Reads that race the appends of a phase.
    async fn observe(&self) {
        self.history.call(&self.reader, &READER, Op::Head).await.ok();
        self.history
            .call(&self.reader, &READER, Op::Read(Lsn(1), 16))
            .await
            .ok();
    }

    /// The second writer seals at a higher epoch until it holds the stream. Every seal
    /// head covers the records acknowledged before it and never falls below an earlier one.
    async fn seal(&mut self, writer: &Writer) -> Lsn {
        let seed = self.seed;
        for _ in 0..8 {
            self.epoch = Epoch(self.epoch.0 + 1);
            let floor = self.acknowledged_end();
            match self
                .history
                .call(writer, &NEW, Op::Seal(self.epoch))
                .await
            {
                Ok(Value::Position(head)) => {
                    self.sealed_at(head, floor);
                    return head;
                }
                Err(JournalError::Fenced { current }) => self.epoch = current,
                _ => {
                    self.heal().await;
                    sleep(50).await;
                }
            }
        }
        panic!("liveness: the writer never sealed the healed stream (seed {seed})");
    }

    fn sealed_at(&mut self, head: Lsn, floor: Lsn) {
        let seed = self.seed;
        assert!(
            head >= floor,
            "seal head {head:?} lost acknowledged record {floor:?} (seed {seed})"
        );
        assert!(
            head >= self.sealed,
            "seal head {head:?} fell below the earlier seal head {:?} (seed {seed})",
            self.sealed
        );
        self.sealed = head;
    }

    /// Lose a member of the ensemble for good, by `kind`, with `faults` armed on the
    /// survivors while the writer appends from `next`; then seal, reconfigure onto `spare`
    /// and append. Returns the next position.
    async fn lose(
        &mut self,
        writer: &Writer,
        mut next: Lsn,
        kind: Kind,
        spare: KeeperId,
        faults: &[Fault],
        tag: u8,
    ) -> Lsn {
        let seed = self.seed;
        // Every member runs: the previous phase healed. A clean append leaves a record in
        // the WAL of at least two members, whatever earlier checkpoints moved out of it.
        self.network.heal();
        let fresh = next;
        assert_eq!(
            self.appends(writer, &NEW, self.epoch, &mut next, tag..tag + 1, None)
                .await,
            Ended::Done,
            "liveness: the healed stream refused an append at {fresh:?} (seed {seed})"
        );
        let target = match kind {
            Kind::DamageSynced => {
                // Damage a WAL frame of an acknowledged record on a member that holds one.
                self.network.settle_checkpoints();
                let candidates: Vec<_> = self
                    .history
                    .acknowledged()
                    .into_iter()
                    .flat_map(|(_, record)| self.ensemble.map(|keeper| (keeper, record.clone())))
                    .filter(|(keeper, record)| self.network.wal_holds(*keeper, record))
                    .collect();
                let (target, record) =
                    candidates[(random(&mut self.rng) % candidates.len() as u64) as usize].clone();
                // The header in one block of `PINNED` seeds of three, so that both outcomes meet
                // the pinned combinations; the body otherwise.
                let header = seed / PINNED % 3 == 1;
                match self.network.damage_synced(
                    target,
                    &record,
                    random(&mut self.rng),
                    header,
                    &READER,
                ) {
                    Damage::Refused => {}
                    Damage::Quarantined(streams) => {
                        assert!(!header, "a keeper reopened after damage to a frame header (seed {seed})");
                        assert_eq!(
                            streams,
                            std::collections::HashSet::from([*STREAM]),
                            "a keeper that reopens after damage to a synced WAL frame must quarantine its stream (seed {seed})"
                        );
                        for (at, bytes) in self.history.acknowledged() {
                            assert_eq!(
                                self.network.copies(&[target], *STREAM, at, &bytes, false),
                                0,
                                "durability: a quarantined copy must not serve {at:?} (seed {seed})"
                            );
                        }
                    }
                }
                target
            }
            Kind::DiskLoss => {
                let target = self.ensemble[(random(&mut self.rng) % 3) as usize];
                self.network.lose_disk(target);
                target
            }
            _ => unreachable!("only a damaged frame or a disk loss loses a keeper"),
        };
        let slot = self.ensemble.iter().position(|&id| id == target).unwrap();
        let survivors: Vec<_> = self.ensemble.into_iter().filter(|&id| id != target).collect();
        self.durable(&survivors, 1, false, "after a permanent loss");
        self.network.enroll(spare, ZONES[slot]);

        // The writer appends on the two survivors while the window's faults fire.
        if !faults.is_empty() {
            self.network.hit("transient fault in a loss window");
        }
        self.arm(faults, &survivors);
        tokio::join!(
            self.appends(writer, &NEW, self.epoch, &mut next, tag + 1..tag + 3, None),
            self.observe(),
        );
        self.heal().await;
        self.durable(&survivors, 1, false, "before the repair");

        let head = self.seal(writer).await;
        let mut replaced = false;
        for _ in 0..8 {
            match writer.reconfigure_lost(*STREAM, target).await {
                Ok(Reconfiguration::Reconfigured) => {
                    replaced = true;
                    break;
                }
                Ok(other) => panic!("seed {seed}: replacing {target:?} ended {other:?}"),
                Err(_) => {
                    self.heal().await;
                    sleep(50).await;
                }
            }
        }
        assert!(replaced, "liveness: {target:?} was never replaced (seed {seed})");
        self.network.hit("keeper reconfiguration");
        self.ensemble[slot] = spare;
        assert_eq!(
            self.network.ensemble(survivors[0], *STREAM),
            Some(self.ensemble),
            "the survivors govern another ensemble (seed {seed})"
        );
        self.reader = super::writer(&self.network, &READER, self.ensemble);
        self.durable(&self.ensemble, 3, false, "after the repair");

        // The repaired stream accepts the next record.
        let mut next = Lsn(head.0 + 1);
        let at = next;
        assert_eq!(
            self.appends(writer, &NEW, self.epoch, &mut next, tag + 3..tag + 4, None)
                .await,
            Ended::Done,
            "liveness: the repaired stream refused an append at {at:?} (seed {seed})"
        );
        next
    }
}

/// Runs one seed; returns the network's coverage and the names of the drawn kinds that
/// took effect.
async fn seed_run(seed: u64) -> (Coverage, Vec<&'static str>) {
    let mut rng = seed;
    let kinds = draw(seed, &mut rng);
    run_kinds(seed, rng, kinds).await
}

/// Runs `kinds` in seed `seed`, drawing the rest of its choices from `rng`.
async fn run_kinds(
    seed: u64,
    mut rng: u64,
    kinds: Vec<Kind>,
) -> (Coverage, Vec<&'static str>) {
    let permanent: Vec<Kind> = kinds.iter().copied().filter(|kind| kind.permanent()).collect();
    let mut phases = vec![(Phase::Before, 3)];
    phases.extend((0..permanent.len()).map(|loss| (Phase::Loss(loss), 2)));
    phases.push((Phase::After, 3));
    let mut armed: Vec<(Phase, Fault)> = Vec::new();
    for kind in &kinds {
        if let Kind::Transient(fault) = kind {
            let open: Vec<Phase> = phases
                .iter()
                .filter(|(phase, room)| armed.iter().filter(|(p, _)| p == phase).count() < *room)
                .map(|(phase, _)| *phase)
                .collect();
            armed.push((open[(random(&mut rng) % open.len() as u64) as usize], *fault));
        }
    }
    let faults = |phase: Phase| -> Vec<Fault> {
        armed
            .iter()
            .filter(|(p, _)| *p == phase)
            .map(|(_, fault)| *fault)
            .collect()
    };
    let crashing = kinds.iter().any(|kind| matches!(kind, Kind::WriterCrash));
    let competing = kinds.iter().any(|kind| matches!(kind, Kind::CompetingSeal));

    let network = Network::new(
        seed,
        Limits {
            max_record_bytes: LIMITS.max_record_bytes as u32,
            stream_quota_bytes: LIMITS.stream_quota_bytes,
            round_bytes_per_stream: 112,
            ..Limits::default()
        },
    );
    let mut run = Run {
        seed,
        rng: random(&mut rng),
        history: History::with_limits(&network, LIMITS),
        reader: writer(&network, &READER, ENSEMBLE),
        network,
        ensemble: ENSEMBLE,
        epoch: E1,
        sealed: Lsn(0),
        fired: Vec::new(),
    };
    let old = writer(&run.network, &OLD, ENSEMBLE);
    let new = writer(&run.network, &NEW, ENSEMBLE);

    run.history
        .call(&old, &OLD, Op::Create(STREAM_GENESIS.clone()))
        .await
        .unwrap();
    sleep(18).await;
    assert_eq!(
        position(run.history.call(&old, &OLD, Op::Seal(E1)).await),
        Lsn(0)
    );
    sleep(30).await;
    let mut next = Lsn(1);
    assert_eq!(
        run.appends(&old, &OLD, E1, &mut next, 1..2, None).await,
        Ended::Done
    );

    // Before any loss: the first writer appends under the armed faults, may crash, and
    // may be fenced by a competing seal.
    run.arm(&faults(Phase::Before), &ENSEMBLE);
    let crash = crashing.then(|| (2 + (random(&mut run.rng) % 3) as u8, 1 + random(&mut run.rng) % 40));
    let race = random(&mut run.rng) % 40;
    let (ended, (), raced) = tokio::join!(
        run.appends(&old, &OLD, E1, &mut next, 2..5, crash),
        run.observe(),
        async {
            if !competing {
                return None;
            }
            sleep(race).await;
            let floor = run.acknowledged_end();
            Some((run.history.call(&new, &NEW, Op::Seal(E2)).await, floor))
        },
    );
    run.epoch = if competing { E2 } else { E1 };
    if let Some((Ok(Value::Position(head)), floor)) = raced {
        run.sealed_at(head, floor);
    }
    match ended {
        Ended::Crashed => run.fired.push(Kind::WriterCrash.name()),
        Ended::Fenced if competing => run.fired.push(Kind::CompetingSeal.name()),
        _ => {}
    }
    run.heal().await;
    run.durable(&ENSEMBLE, 2, false, "after the first faults healed");

    // The second writer takes the stream over. A first writer that did not crash is fenced.
    let head = run.seal(&new).await;
    let mut next = Lsn(head.0 + 1);
    if ended != Ended::Crashed {
        let op = Op::Append(E1, Lsn(head.0 + 1), vec![payload(seed, 9)]);
        let stale = run.history.call(&old, &OLD, op).await;
        assert!(
            matches!(stale, Err(JournalError::Fenced { .. } | JournalError::Unavailable)),
            "a fenced writer's append returned {stale:?} (seed {seed})"
        );
    }
    drop(old);

    for (loss, kind) in permanent.iter().enumerate() {
        let spare = [LEARNER, SPARE][loss];
        next = run.lose(&new, next, *kind, spare, &faults(Phase::Loss(loss)), 16 * (loss as u8 + 1))
            .await;
        run.fired.push(kind.name());
    }
    if permanent.len() == 2 {
        run.network.hit("two permanent losses repaired");
    }

    // After every repair: the writer appends on the final ensemble under the last faults.
    let ensemble = run.ensemble;
    run.arm(&faults(Phase::After), &ensemble);
    let epoch = run.epoch;
    tokio::join!(
        run.appends(&new, &NEW, epoch, &mut next, 48..50, None),
        run.observe(),
    );
    run.heal().await;
    run.durable(&run.ensemble, 2, false, "after the last faults healed");

    // The healed stream seals over every acknowledged record, serves them, and accepts the
    // next record at the position after the seal head.
    let end = run.seal(&new).await;
    run.history
        .call(&run.reader, &READER, Op::Read(Lsn(1), 32))
        .await
        .unwrap();
    run.durable(&run.ensemble, 2, true, "after the final seal");
    let at = Lsn(end.0 + 1);
    let (written, ()) = tokio::join!(
        run.history
            .call(&new, &NEW, Op::Append(run.epoch, at, vec![payload(seed, 60)])),
        async {
            run.history.call(&run.reader, &READER, Op::Head).await.ok();
        },
    );
    assert_eq!(
        position(written),
        at,
        "liveness: the healed stream must append at {at:?} (seed {seed})"
    );
    run.history.check(seed);
    sleep(20).await;

    let coverage = run.network.coverage();
    for kind in &kinds {
        if let Kind::Transient(fault) = kind
            && coverage.contains_key(fault.name())
        {
            run.fired.push(fault.name());
        }
    }
    run.fired.sort_unstable();
    (coverage, run.fired)
}

#[test]
fn seeded_combined_faults() {
    let first = env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse::<u64>().unwrap());
    // A combined seed costs several ordinary seeds, so CI can run fewer of them.
    let count = env::var("LOGKEEPER_SIM_COMBINED_SEEDS")
        .or_else(|_| env::var("LOGKEEPER_SIM_SEEDS"))
        .map_or(DEFAULT_SEEDS, |value| value.parse::<u64>().unwrap());
    assert!(count > 0);
    let last = first.checked_add(count).expect("simulation seed range overflows");
    let mut coverage = Coverage::new();
    let mut combinations = BTreeMap::<String, usize>::new();
    let mut pairs = BTreeMap::<(&str, &str), usize>::new();
    let mut kinds = BTreeMap::<&str, usize>::new();
    for seed in first..last {
        let (observed, fired) = super::simulation_runtime(seed)
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(300), seed_run(seed)).await
            })
            .unwrap_or_else(|_| panic!("executor did not quiesce in seed {seed}"));
        for (event, count) in observed {
            *coverage.entry(event).or_default() += count;
        }
        let has = |names: &[&str]| names.iter().any(|name| fired.contains(name));
        let damaged = has(&[Fault::DamageSynced.name()]);
        let message = has(&["request loss", "reply loss", "duplication", "delay"]);
        let writer_fault = has(&["writer crash", "fenced append"]);
        let torn = has(&["torn WAL write", "lost unsynced write"]);
        for (hit, event) in [
            (damaged && message, "combined: damaged frame with a message fault"),
            (damaged && writer_fault, "combined: damaged frame with a writer crash or fence"),
            (damaged && torn, "combined: damaged frame with a torn tail"),
            (
                damaged && message && writer_fault && torn,
                "combined: damaged frame, message fault, writer fault and torn tail",
            ),
            (fired.len() >= 3, "combined: three or more kinds fired"),
        ] {
            if hit {
                *coverage.entry(event).or_default() += 1;
            }
        }
        for name in &fired {
            *kinds.entry(name).or_default() += 1;
        }
        for (index, a) in fired.iter().enumerate() {
            for b in &fired[index + 1..] {
                *pairs.entry((a, b)).or_default() += 1;
            }
        }
        *combinations.entry(fired.join(" + ")).or_default() += 1;
    }
    if first == 0 && count >= DEFAULT_SEEDS {
        for kind in KINDS.map(Kind::name) {
            assert!(kinds.contains_key(kind), "no seed fired {kind}: {kinds:?}");
        }
        for event in [
            "damaged WAL refused",
            "damaged stream quarantined",
            "keeper reconfiguration",
            "two permanent losses repaired",
            "transient fault in a loss window",
            "combined: damaged frame with a message fault",
            "combined: damaged frame with a writer crash or fence",
            "combined: damaged frame with a torn tail",
            "combined: damaged frame, message fault, writer fault and torn tail",
            "combined: three or more kinds fired",
        ] {
            assert!(
                coverage.contains_key(event),
                "missing combined coverage for {event}: {coverage:?}"
            );
        }
    }
    eprintln!(
        "combined fault seeds {first}..{last}: {} combinations fired; kinds {kinds:?}; pairs {pairs:?}; {coverage:?}",
        combinations.len()
    );
    eprintln!(
        "DST_RESULT {{\"schema_version\":1,\"suite\":\"logkeeper-combined\",\"status\":\"passed\",\"seed_first\":{first},\"seed_count\":{count}}}"
    );
}

async fn next_end_race(
    genesis: journal_contract::next::Genesis,
    writer: &dyn journal_contract::next::Journal,
    successor: &dyn journal_contract::next::Journal,
    seed: u64,
    limits: journal_contract::next::Limits,
) {
    use bytes::Bytes;
    use journal_contract::{
        next::{Guard, JournalError as Error, Mode},
        spec::{Mut, Obs, Value as NextValue},
    };

    let history = super::NextHistory::create(writer, genesis.clone()).await;
    assert_eq!(
        history
            .call(writer, 1, Mut::Seal(Epoch(1), Guard::None))
            .await,
        Ok(NextValue::Position(Lsn(0))),
    );
    let first = Bytes::copy_from_slice(&seed.to_le_bytes());
    let raced = Bytes::copy_from_slice(&(!seed).to_le_bytes());
    assert_eq!(
        history
            .call(
                writer,
                1,
                Mut::Append(Epoch(1), Lsn(1), vec![first.clone()])
            )
            .await,
        Ok(NextValue::Position(Lsn(1))),
    );
    let append = history.call(
        writer,
        1,
        Mut::Append(Epoch(1), Lsn(2), vec![raced.clone()]),
    );
    let end = history.call(writer, 1, Mut::End(Epoch(1), Lsn(1)));
    let seal = async {
        let result = history
            .call(successor, 2, Mut::Seal(Epoch(2), Guard::None))
            .await;
        if result.is_ok() {
            // Once the successor has sealed, unresolved calls from the old
            // holder may reach their response deadlines.
            super::advance_next_clock(std::time::Duration::from_secs(30)).await;
        }
        result
    };
    if seed % 2 == 0 {
        let _ = tokio::join!(append, end, seal);
    } else {
        let _ = tokio::join!(seal, end, append);
    }

    let final_size = match history
        .call(successor, 2, Mut::Seal(Epoch(2), Guard::None))
        .await
    {
        Ok(NextValue::Position(head)) => head,
        result => panic!("next end race could not settle the stream for seed {seed}: {result:?}"),
    };
    assert_eq!(
        history
            .call(successor, 2, Mut::End(Epoch(2), final_size))
            .await,
        Ok(NextValue::Unit),
    );
    assert_eq!(
        history
            .call(
                successor,
                2,
                Mut::Append(Epoch(2), Lsn(final_size.0 + 1), vec![raced.clone()])
            )
            .await,
        Err(Error::Ended { size: final_size }),
    );
    assert_eq!(
        history
            .calls
            .create(successor, super::next_session(2), genesis)
            .await,
        Err(Error::Ended { size: final_size }),
    );
    let Ok(NextValue::View(view)) = history
        .call(successor, 2, Obs::Head(Mode::Linearizable))
        .await
    else {
        panic!("next end race has no final view for seed {seed}");
    };
    assert!(view.ended && view.mine && view.head == final_size);
    let Ok(NextValue::Page(page)) = history.call(successor, 2, Obs::Read(Lsn(1), 2)).await else {
        panic!("ended stream has no committed page in seed {seed}");
    };
    assert!((1..=2).contains(&final_size.0));
    assert!(page.head <= final_size);
    assert!(!page.ended || page.head == final_size);
    let mut expected = vec![(Lsn(1), first)];
    if final_size == Lsn(2) {
        expected.push((Lsn(2), raced));
    }
    expected.truncate(page.head.0 as usize);
    assert_eq!(page.records, expected);
    history.check("end races append and seal", seed, limits);
}

#[test]
fn seeded_next_end_races_append_and_seal() {
    use super::{NEXT_LIMITS, NEXT_WRITERS, next_options, next_seeds};
    use crate::stream::testing::next::Cluster;

    next_seeds(|seed| async move {
        let mut cluster = Cluster::in_memory(next_options(seed)).await.unwrap();
        let writer = cluster.journal(NEXT_WRITERS[0]).unwrap();
        let successor = cluster.journal(NEXT_WRITERS[1]).unwrap();
        next_end_race(cluster.genesis(1), &writer, &successor, seed, NEXT_LIMITS).await;
        cluster.shutdown().await.unwrap();
    });
}
