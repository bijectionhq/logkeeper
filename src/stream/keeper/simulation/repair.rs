//! Seeded keeper loss with automatic repair racing a live writer on the shipped keeper
//! (`writer-driven-endgame.md`, section 5.6).
//!
//! Each seed loses one keeper's disk, then runs the repairer against a parked stream and
//! an active stream while the active writer keeps appending and taking the stream back
//! whenever it is fenced. The repairer acts on a stream only once its holders report it
//! idle, so it can seal a writer that was merely quiet. A survivor can drop out during
//! repair (a second loss) and a repair pass can be cut off mid-replacement (a repairer
//! crash). In one seed in four, a spare also holds a learner copy of both streams that no
//! change will ever admit: the repairer must discard it. The final state must be the
//! replacement ensemble on every member, with every acknowledged record durable and the
//! active stream's history linearizable.

use std::{
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use journal_contract::{
    BoxFuture, JournalError,
    conformance::history::{Op, Value},
};

use super::network::{ENSEMBLE, LEARNER, Network, SPARE, sleep};
use super::{
    E1, History, LIMITS, NEW, OLD, READER, STREAM, STREAM_GENESIS, network::random, payload,
    position, writer,
};
use crate::stream::{
    keeper::Limits,
    repair::{Outcome, Repairer},
    wire::*,
    writer::Writer,
};

static PARKED_GENESIS: LazyLock<Genesis> = LazyLock::new(|| test_genesis(2, ENSEMBLE));
static PARKED: LazyLock<StreamId> = LazyLock::new(|| PARKED_GENESIS.stream_id());
static REPAIRER: Identity = Identity::from_static("urn:logkeeper:client:repair");
/// How long every holder must report a stream idle before the repairer acts.
/// The live writer pauses for longer than this between some of its appends.
const IDLE_AFTER: Duration = Duration::from_millis(20);

/// Fails every call after its budget, as if the repairer process died there.
struct Crashing {
    inner: Arc<dyn Transport>,
    budget: AtomicUsize,
}

impl Transport for Crashing {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        if self
            .budget
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            self.inner.call(keeper, request)
        } else {
            Box::pin(async { Err(TransportError::Unreachable) })
        }
    }
}

/// Records each seal of the history's stream in the history before sending it.
struct Recording {
    inner: Arc<dyn Transport>,
    history: Arc<History>,
}

impl Recording {
    fn record(&self, request: &Request) {
        match request {
            Request::Seal { stream, epoch, .. } if *stream == *STREAM => {
                self.history.external_seal(&REPAIRER, *epoch)
            }
            Request::Envelope(requests) => requests.iter().for_each(|request| self.record(request)),
            _ => {}
        }
    }
}

impl Transport for Recording {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        self.record(&request);
        self.inner.call(keeper, request)
    }
}

async fn seed_run(seed: u64) -> Vec<&'static str> {
    let mut rng = seed;
    let mut hits = Vec::new();
    let target = ENSEMBLE[(seed % 3) as usize];
    let survivors: Vec<_> = ENSEMBLE.into_iter().filter(|&id| id != target).collect();
    let next = ENSEMBLE.map(|id| if id == target { LEARNER } else { id });
    let zones = ["a", "b", "c"];
    let network = Network::new(
        seed,
        Limits {
            max_record_bytes: LIMITS.max_record_bytes as u32,
            stream_quota_bytes: LIMITS.stream_quota_bytes,
            round_bytes_per_stream: 112,
            ..Limits::default()
        },
    );
    // The spare enrolls in the zone of the keeper the seed loses.
    network.enroll(LEARNER, zones[(seed % 3) as usize]);
    // One seed in four leaves a learner copy behind on a spare that no change
    // admits: its zone is a survivor's, so no replacement ever takes it.
    let orphan = seed % 4 == 1;
    let mut keepers = vec![ENSEMBLE[0], ENSEMBLE[1], ENSEMBLE[2], LEARNER];
    if orphan {
        network.enroll(SPARE, zones[((seed + 1) % 3) as usize]);
        keepers.push(SPARE);
    }
    let history = Arc::new(History::new(&network));

    // A parked stream: its writer commits and goes away.
    {
        let parked = writer(&network, &NEW, ENSEMBLE);
        use journal_contract::Journal;
        parked.create(PARKED_GENESIS.clone()).await.unwrap();
        sleep(18).await;
        parked.seal(*PARKED, E1).await.unwrap();
        for at in 1..=2 {
            parked
                .append(*PARKED, E1, Lsn(at), vec![payload(seed, at as u8)])
                .await
                .unwrap();
        }
    }
    let old = writer(&network, &OLD, ENSEMBLE);
    history
        .call(&old, &OLD, Op::Create(STREAM_GENESIS.clone()))
        .await
        .unwrap();
    sleep(18).await;
    if orphan {
        for genesis in [&*STREAM_GENESIS, &*PARKED_GENESIS] {
            let join = Request::Join {
                stream: genesis.stream_id(),
                authority: journal_history::Authority {
                    journal: Vec::new(),
                    genesis: genesis.clone(),
                    links: Vec::new(),
                },
            };
            assert_eq!(
                network.client(&OLD).call(SPARE, join).await.unwrap(),
                Reply::Joined
            );
        }
    }
    assert_eq!(
        position(history.call(&old, &OLD, Op::Seal(E1)).await),
        Lsn(0)
    );
    position(
        history
            .call(&old, &OLD, Op::Append(E1, Lsn(1), vec![payload(seed, 1)]))
            .await,
    );
    sleep(30).await;
    network.lose_disk(target);
    let crash = (random(&mut rng) % 40) as usize;
    let outage = random(&mut rng);
    let pause = random(&mut rng);

    // The live writer keeps appending and retakes the stream whenever it is fenced.
    let writing = async {
        let mut epoch = E1;
        let mut at = Lsn(2);
        let mut tag = 16u8;
        let mut raced = false;
        for _ in 0..24 {
            if at > Lsn(4) {
                break;
            }
            tag = tag.wrapping_add(1);
            match history
                .call(&old, &OLD, Op::Append(epoch, at, vec![payload(seed, tag)]))
                .await
            {
                Ok(_) => at = Lsn(at.0 + 1),
                Err(error) => {
                    let current = match error {
                        JournalError::Fenced { current } => {
                            raced = true;
                            current
                        }
                        _ => epoch,
                    };
                    sleep(10 + (pause >> (tag % 32)) % 30).await;
                    epoch = Epoch(current.0.max(epoch.0) + 1);
                    if let Ok(Value::Position(head)) =
                        history.call(&old, &OLD, Op::Seal(epoch)).await
                    {
                        at = Lsn(head.0 + 1);
                    }
                }
            }
        }
        raced
    };

    // The repairer's seals of the live stream enter the history as unacknowledged
    // seals, so the writer's `Fenced` replies name epochs the history knows.
    let repairer: Arc<dyn Transport> = Arc::new(Recording {
        inner: network.client(&REPAIRER),
        history: history.clone(),
    });
    let repairer_on = |transport: &Arc<dyn Transport>| {
        let writer = Writer::new_with_proposal(
            transport.clone(),
            keepers.clone(),
            test_anchor(),
            network.next_proposal(),
        )
        .unwrap();
        Repairer::new(transport.clone(), writer, keepers.clone(), IDLE_AFTER)
    };
    // Repair passes, the first cut off after a seeded number of calls.
    let repairing = async {
        sleep(outage % 40).await;
        let crashing = Crashing {
            inner: network.client(&REPAIRER),
            budget: AtomicUsize::new(crash),
        };
        let crashing: Arc<dyn Transport> = Arc::new(Recording {
            inner: Arc::new(crashing),
            history: history.clone(),
        });
        let first = repairer_on(&crashing).repair(target, &[]).await;
        if first
            .outcomes
            .iter()
            .any(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
        {
            hits.push("repairer crash");
        }
        let mut done = first.pending() == 0 && first.listed > 0;
        for _ in 0..12 {
            if done {
                break;
            }
            let report = repairer_on(&repairer).repair(target, &[]).await;
            done = report.pending() == 0;
            sleep(25).await;
        }
    };

    // A survivor drops out for a while during repair: a second loss.
    let second = survivors[(outage % 2) as usize];
    let losing = async {
        if outage % 3 == 0 {
            sleep(5 + outage % 50).await;
            network.isolate(Some(second));
            sleep(20 + (outage >> 8) % 80).await;
            network.isolate(None);
            true
        } else {
            false
        }
    };
    let (raced, _, isolated) = tokio::join!(writing, repairing, losing);
    if isolated {
        hits.push("second loss during repair");
    }
    if raced {
        hits.push("live writer fenced by repair");
    }
    network.isolate(None);
    // Converge: passes after the faults end must finish every stream.
    let converging = repairer_on(&repairer);
    let mut report = converging.repair(target, &[]).await;
    for _ in 0..4 {
        if report.pending() == 0 {
            break;
        }
        sleep(30).await;
        report = converging.repair(target, &[]).await;
    }
    assert_eq!(report.pending(), 0, "seed {seed}: {report:?}");
    hits.push("keeper loss repaired");
    if orphan {
        // The pass that finished the change, or an earlier one, dropped the
        // spare's copies and kept only the chain.
        for stream in [*STREAM, *PARKED] {
            assert!(
                network.departed(SPARE, stream),
                "seed {seed}: the orphan learner copy of {stream:?} stayed"
            );
        }
        hits.push("orphan learner discarded");
    }

    for stream in [*STREAM, *PARKED] {
        for keeper in next {
            let ensemble = network.ensemble(keeper, stream);
            assert_eq!(
                ensemble,
                Some(next),
                "seed {seed}: {keeper:?} holds {ensemble:?} for {stream:?}"
            );
        }
    }

    // A successor that only knows the old ensemble follows the move.
    let successor = writer(&network, &READER, ENSEMBLE);
    let end = position(
        history
            .call(&successor, &READER, Op::Seal(Epoch(1000)))
            .await,
    );
    assert!(
        history.acknowledged().iter().all(|(at, _)| *at <= end),
        "seed {seed}: seal head missed an acknowledged append"
    );
    for (at, bytes) in history.acknowledged() {
        assert!(
            network.copies(&next, *STREAM, at, &bytes, true) >= 2,
            "seed {seed}: acknowledged record {at:?} lost by repair"
        );
    }
    history
        .call(&successor, &READER, Op::Read(Lsn(1), 16))
        .await
        .unwrap();
    history.check(seed);
    {
        use journal_contract::Journal;
        assert_eq!(successor.seal(*PARKED, Epoch(1000)).await, Ok(Lsn(2)));
        let page = successor
            .read(*PARKED, Lsn(1), 8, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(
            page.records,
            [(Lsn(1), payload(seed, 1)), (Lsn(2), payload(seed, 2))],
            "seed {seed}: parked stream lost records"
        );
    }
    sleep(20).await;
    hits
}

#[test]
fn seeded_keeper_loss_repair() {
    let first = std::env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse().unwrap());
    let count: u64 =
        std::env::var("LOGKEEPER_SIM_SEEDS").map_or(48, |value| value.parse().unwrap());
    let mut coverage = std::collections::BTreeMap::<&str, usize>::new();
    for seed in first..first + count {
        // Repair passes that lose the race to the live writer wait out a
        // joiner's `RPC_TIMEOUT` before the next spare or pass.
        let hits = super::simulation_runtime(seed)
            .block_on(async { tokio::time::timeout(Duration::from_secs(600), seed_run(seed)).await })
            .unwrap_or_else(|_| panic!("executor did not quiesce in seed {seed}"));
        for hit in hits {
            *coverage.entry(hit).or_default() += 1;
        }
    }
    if first == 0 && count >= 24 {
        for event in [
            "keeper loss repaired",
            "repairer crash",
            "second loss during repair",
            "live writer fenced by repair",
            "orphan learner discarded",
        ] {
            assert!(
                coverage.contains_key(event),
                "missing repair coverage for {event}: {coverage:?}"
            );
        }
    }
    eprintln!("repair seeds {first}..{}: {coverage:?}", first + count);
}

pub(super) mod takeover {
    use bytes::Bytes;
    use journal_history::{
        JournalId, KeeperId, LinkIndex, Lsn, Signer, StreamId,
        kernel::{Ballot, Entry, Genesis, Guard, Link, LinkKind, Member, Params, Tenure},
    };

    use crate::stream::{
        keeper::kernel::{
            self, Ctx, Delta, IdentityClass, JoinRole, KReply, KRequest, Life, Record,
        },
        placement::kernel::destination,
        repair::decide::{
            Decision, Due, MemberStatus, Observation, Probe, ProbeView, SealResult, decide,
        },
    };

    pub(in crate::stream::keeper::simulation) const QUIET: u64 = 10_000;
    const LANE: u64 = 3_000;

    pub(in crate::stream::keeper::simulation) fn ballot(
        epoch: u64,
        id: u8,
        tenure: Tenure,
    ) -> Ballot {
        Ballot {
            epoch,
            identity: [id; 32],
            proposal: u128::from(id),
            tenure,
        }
    }

    pub(in crate::stream::keeper::simulation) fn genesis() -> Genesis {
        Genesis {
            journal: JournalId(1),
            creator: [1; 32],
            nonce: 15,
            roster_at: Lsn(0),
            params: Params {
                n: 3,
                quiet_ms: QUIET,
                quota_bytes: 4096,
                max_record_bytes: 256,
                max_batch_bytes: 1024,
            },
            members: (1u8..=3)
                .map(|i| {
                    (
                        Member {
                            keeper: KeeperId(u128::from(i)),
                            key: Signer::from_seed(&[i; 32]).public_key(),
                        },
                        i.to_string(),
                    )
                })
                .collect(),
        }
    }

    pub(in crate::stream::keeper::simulation) struct Copy {
        pub(in crate::stream::keeper::simulation) life: Life,
        pub(in crate::stream::keeper::simulation) log: Vec<Entry<Record<Bytes>>>,
        id: u8,
        pub(in crate::stream::keeper::simulation) key: [u8; 32],
        pub(in crate::stream::keeper::simulation) touched: u64,
    }

    impl Copy {
        pub(in crate::stream::keeper::simulation) fn empty(id: u8) -> Self {
            Self {
                life: Life::Absent,
                log: Vec::new(),
                id,
                key: Signer::from_seed(&[id; 32]).public_key(),
                touched: 0,
            }
        }

        pub(in crate::stream::keeper::simulation) fn writer_copy(
            id: u8,
            writer: Ballot,
            now: u64,
        ) -> Self {
            let mut copy = Self::empty(id);
            assert_eq!(
                copy.step(
                    now,
                    writer,
                    KRequest::Join {
                        genesis: genesis(),
                        role: JoinRole::Create,
                    }
                ),
                KReply::Joined
            );
            assert!(matches!(
                copy.step(
                    now,
                    writer,
                    KRequest::Promise {
                        b: writer,
                        guard: Guard::None
                    }
                ),
                KReply::Promised { .. }
            ));
            assert_eq!(
                copy.step(
                    now,
                    writer,
                    KRequest::Accept {
                        b: writer,
                        start: 0,
                        entries: vec![seal(writer, Lsn(0))],
                        cut: 1,
                        floor: Lsn(1),
                    }
                ),
                KReply::Accepted { len: 1 }
            );
            copy
        }

        pub(in crate::stream::keeper::simulation) fn step(
            &mut self,
            now: u64,
            caller: Ballot,
            request: KRequest<Bytes>,
        ) -> KReply<Bytes> {
            self.step_with_idle(now, now - self.touched, caller, request)
        }

        fn step_with_idle(
            &mut self,
            now: u64,
            idle_ms: u64,
            caller: Ballot,
            request: KRequest<Bytes>,
        ) -> KReply<Bytes> {
            let ctx = Ctx {
                identity: caller.identity,
                class: match caller.tenure {
                    Tenure::Writer => IdentityClass::Writer,
                    Tenure::Custody => IdentityClass::Repairer,
                },
                keeper: KeeperId(u128::from(self.id)),
                key: self.key,
                idle_ms,
                below_reserve: false,
            };
            let (delta, reply, activity) =
                kernel::step(&self.life, self.log.as_slice(), request, ctx);
            match delta {
                Delta::None => {}
                Delta::Join(sigma) => self.life = Life::Live(sigma),
                Delta::Promise(ballot) => self.sigma().promised = Some(ballot),
                Delta::Accept {
                    start,
                    entries,
                    synced,
                    cut,
                    floor,
                } => {
                    self.log.truncate(start as usize);
                    self.log.extend(entries);
                    let sigma = self.sigma();
                    sigma.synced = synced;
                    sigma.cut = cut;
                    sigma.floor = floor;
                }
                Delta::Trim { floor } => self.sigma().floor = floor,
                Delta::Depart { chain, .. } => self.life = Life::Departed(chain),
            }
            if activity {
                self.touched = now;
            }
            reply
        }

        fn promise(&mut self, now: u64, b: Ballot) -> KReply<Bytes> {
            self.step(
                now,
                b,
                KRequest::Promise {
                    b,
                    guard: Guard::None,
                },
            )
        }

        fn sigma(&mut self) -> &mut kernel::Sigma {
            match &mut self.life {
                Life::Live(sigma) => sigma,
                _ => panic!("a live transition requires a live copy"),
            }
        }

        fn probe(&mut self, now: u64, caller: Ballot) -> Probe {
            let reply = self.step(
                now,
                caller,
                KRequest::Observe {
                    b: None,
                    after_link: LinkIndex(0),
                },
            );
            let KReply::Observed {
                promised, idle_ms, ..
            } = reply
            else {
                panic!("unexpected probe reply {reply:?}");
            };
            Probe {
                member: true,
                view: Some(ProbeView {
                    promised_epoch: promised.map(|b| b.epoch),
                    idle_ms,
                }),
            }
        }

        pub(in crate::stream::keeper::simulation) fn append(&mut self, now: u64, writer: Ballot) {
            let start = self.log.len() as u64;
            assert_eq!(
                self.step(
                    now,
                    writer,
                    KRequest::Accept {
                        b: writer,
                        start,
                        entries: vec![Entry::Record(Record::Payload(Bytes::from_static(
                            b"record"
                        )))],
                        cut: start + 1,
                        floor: Lsn(1),
                    }
                ),
                KReply::Accepted { len: start + 1 }
            );
        }

        fn confirm(&mut self, now: u64, writer: Ballot) {
            assert!(matches!(
                self.step(
                    now,
                    writer,
                    KRequest::Observe {
                        b: Some(writer),
                        after_link: LinkIndex(0),
                    }
                ),
                KReply::Observed { .. }
            ));
        }
    }

    pub(in crate::stream::keeper::simulation) fn seal(
        ballot: Ballot,
        at: Lsn,
    ) -> Entry<Record<Bytes>> {
        Entry::Link(Link {
            epoch: ballot.epoch,
            at,
            kind: LinkKind::Seal {
                proposal: ballot.proposal,
                tenure: ballot.tenure,
            },
        })
    }

    fn impaired(copies: &mut [Copy; 2], now: u64, observer: Ballot) -> Observation<KeeperId> {
        Observation {
            status: vec![
                MemberStatus::Healthy,
                MemberStatus::Healthy,
                MemberStatus::NotFound,
            ],
            probes: copies
                .iter_mut()
                .map(|copy| copy.probe(now, observer))
                .collect(),
            destination: Some(KeeperId(4)),
            discard: Vec::new(),
            quiet_ms: QUIET,
        }
    }

    fn race(seed: u64, bypass_guard: bool) -> (usize, bool) {
        let writer = ballot(1, 1, Tenure::Writer);
        let custody = ballot(2, 2, Tenure::Custody);
        let mut copies = [
            Copy::writer_copy(1, writer, seed),
            Copy::writer_copy(2, writer, seed),
        ];
        let now = seed + QUIET;
        let obs = impaired(&mut copies, now, custody);
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal {
                epoch: custody.epoch
            }
        );
        let mut grants = 0;
        for copy in &mut copies {
            copy.append(now + 1, writer);
            let request = KRequest::Promise {
                b: custody,
                guard: Guard::None,
            };
            // NK5 makes the quiet test succeed even after the intervening append.
            let reply = if bypass_guard {
                copy.step_with_idle(now + 2, QUIET, custody, request)
            } else {
                copy.step(now + 2, custody, request)
            };
            match reply {
                KReply::Promised { .. } => grants += 1,
                KReply::Active { quiet_ms: QUIET } => copy.confirm(now + 3, writer),
                other => panic!("unexpected custody response {other:?}"),
            }
        }
        let last = if grants == copies.len() {
            SealResult::Sealed
        } else {
            SealResult::Active
        };
        let decision = decide(&obs, LANE, Some(last), true, 1);
        assert!(matches!(
            decision,
            Decision::Active | Decision::Reconfigure { .. }
        ));
        (grants, matches!(decision, Decision::Reconfigure { .. }))
    }

    #[test]
    fn writer_commit_after_probe_blocks_custody() {
        for seed in 0..256 {
            assert_eq!(race(seed, false), (0, false));
        }
    }

    #[test]
    fn control_nk5() {
        let (grants, moves) = race(17, true);
        assert_eq!(
            grants, 2,
            "dropping the guard lets custody fence the racing writer"
        );
        assert!(moves);
    }

    #[test]
    fn racing_writer_prevents_custodian_from_opening_a_second_epoch() {
        let w = ballot(1, 1, Tenure::Writer);
        let repair = ballot(2, 2, Tenure::Custody);
        let newer = ballot(3, 3, Tenure::Writer);
        let writer_quiet = QUIET / 2;
        let guard = Guard::Quiet { ms: writer_quiet };
        let mut copies = [Copy::writer_copy(1, w, 0), Copy::writer_copy(2, w, 0)];
        let obs = impaired(&mut copies, QUIET, repair);
        assert_eq!(
            decide(&obs, LANE, None, false, 2),
            Decision::Seal {
                epoch: repair.epoch
            }
        );
        let writer_activity_at = QUIET + 1;
        let writer_ready_at = writer_activity_at + writer_quiet;
        for copy in &mut copies {
            copy.confirm(writer_activity_at, w);
            assert_eq!(
                copy.step(
                    writer_ready_at - 1,
                    newer,
                    KRequest::Promise { b: newer, guard }
                ),
                KReply::Busy
            );
            assert!(matches!(
                copy.step(
                    writer_ready_at,
                    newer,
                    KRequest::Promise { b: newer, guard }
                ),
                KReply::Promised { .. }
            ));
            assert_eq!(
                copy.step(
                    writer_ready_at + 1,
                    repair,
                    KRequest::Promise {
                        b: repair,
                        guard: Guard::None
                    }
                ),
                KReply::Fenced {
                    promised: Some(newer)
                }
            );
        }
        let fenced = SealResult::Fenced { custody: false };
        assert_eq!(decide(&obs, LANE, Some(fenced), true, 2), Decision::Active);
    }

    #[test]
    fn two_custodians_are_separated_by_the_keeper_quiet_period() {
        let w = ballot(1, 1, Tenure::Writer);
        let first = ballot(2, 2, Tenure::Custody);
        let second = ballot(3, 3, Tenure::Custody);
        let mut copies = [Copy::writer_copy(1, w, 0), Copy::writer_copy(2, w, 0)];
        for copy in &mut copies {
            assert!(matches!(
                copy.step(
                    QUIET,
                    first,
                    KRequest::Promise {
                        b: first,
                        guard: Guard::None
                    }
                ),
                KReply::Promised { .. }
            ));
            assert_eq!(
                copy.step(
                    2 * QUIET - 1,
                    second,
                    KRequest::Promise {
                        b: second,
                        guard: Guard::None
                    }
                ),
                KReply::Active { quiet_ms: QUIET }
            );
            assert!(matches!(
                copy.step(
                    2 * QUIET,
                    second,
                    KRequest::Promise {
                        b: second,
                        guard: Guard::None
                    }
                ),
                KReply::Promised { .. }
            ));
        }
    }

    #[test]
    fn writer_commit_gap_sweep() {
        let w = ballot(1, 1, Tenure::Writer);
        let b = ballot(2, 2, Tenure::Custody);
        for gap in [QUIET / 4, QUIET / 2, 2 * QUIET] {
            let mut copies = [Copy::writer_copy(1, w, 0), Copy::writer_copy(2, w, 0)];
            let mut now = 0;
            while now < 2 * QUIET {
                now += gap;
                for copy in &mut copies {
                    let granted = matches!(
                        copy.step(
                            now,
                            b,
                            KRequest::Promise {
                                b,
                                guard: Guard::None
                            }
                        ),
                        KReply::Promised { .. }
                    );
                    assert_eq!(granted, gap >= QUIET);
                    if !granted {
                        copy.append(now, w);
                    }
                }
            }
        }
    }

    fn staged_restore(ignore_confirmation: bool) -> Option<u64> {
        let w = ballot(1, 1, Tenure::Writer);
        let b = ballot(2, 2, Tenure::Custody);
        let mut copies = [Copy::writer_copy(1, w, 0), Copy::writer_copy(2, w, 0)];
        for index in 1..=8 {
            let now = index * QUIET / 4;
            let mut grants = 0;
            for copy in &mut copies {
                match copy.promise(now, b) {
                    KReply::Promised { .. } => grants += 1,
                    KReply::Active { quiet_ms: QUIET } => {
                        let touched = copy.touched;
                        copy.confirm(now, w);
                        // NK8 suppresses the activity from the holder's Observe.
                        if ignore_confirmation {
                            copy.touched = touched;
                        }
                    }
                    other => panic!("unexpected custody response {other:?}"),
                }
                assert_eq!(copy.log.len(), 1);
            }
            assert!(grants == 0 || grants == copies.len());
            if grants == copies.len() {
                return Some(now);
            }
        }
        None
    }

    #[test]
    fn active_holder_confirmation_protects_the_writer_without_appending() {
        assert_eq!(staged_restore(false), None);
    }

    #[test]
    fn control_nk8() {
        assert_eq!(staged_restore(true), Some(QUIET));
    }

    #[test]
    fn loss_without_a_spare_keeps_the_authority_unchanged() {
        let w = ballot(1, 1, Tenure::Writer);
        let b = ballot(2, 2, Tenure::Custody);
        let mut copies = [Copy::writer_copy(1, w, 0), Copy::writer_copy(2, w, 0)];
        for pass in 1..=10 {
            let mut obs = impaired(&mut copies, QUIET * pass, b);
            obs.destination = None;
            assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Degraded);
        }
        assert!(copies.iter().all(|copy| copy.log.len() == 1));
    }

    fn quiet_copies() -> ([Copy; 2], Ballot) {
        let writer = ballot(1, 1, Tenure::Writer);
        (
            [
                Copy::writer_copy(1, writer, 0),
                Copy::writer_copy(2, writer, 0),
            ],
            ballot(2, 2, Tenure::Custody),
        )
    }

    #[test]
    fn control_nr1() {
        let (mut copies, custody) = quiet_copies();
        let mut obs = impaired(&mut copies, QUIET, custody);
        obs.destination = None;
        assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Degraded);
        // Model the preflight overlooking the missing spare until after Promise.
        obs.destination = Some(KeeperId(4));
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal {
                epoch: custody.epoch
            }
        );
        for copy in &mut copies {
            assert!(matches!(
                copy.promise(QUIET, custody),
                KReply::Promised { .. }
            ));
        }
    }

    #[test]
    fn control_nr2() {
        let (mut copies, custody) = quiet_copies();
        let obs = impaired(&mut copies, QUIET, custody);
        let Decision::Seal { epoch } = decide(&obs, LANE, None, false, 1) else {
            panic!("quiet majority can open custody");
        };
        assert_eq!(epoch, custody.epoch);
        let at_max = Ballot {
            epoch: epoch - 1,
            ..custody
        };
        for copy in &mut copies {
            assert!(
                matches!(copy.promise(QUIET, at_max), KReply::Fenced { .. }),
                "sealing at the observed maximum collides with the writer"
            );
        }
    }

    fn one_quiet_member() -> Observation<KeeperId> {
        let (mut copies, custody) = quiet_copies();
        let mut obs = impaired(&mut copies, QUIET, custody);
        obs.probes[1].view = None;
        obs
    }

    #[test]
    fn control_nr3() {
        let mut obs = one_quiet_member();
        assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Unknown);
        // Treat the missing reply as a quiet vote.
        obs.probes[1].view = Some(ProbeView {
            idle_ms: QUIET,
            promised_epoch: None,
        });
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal { epoch: 2 }
        );
    }

    #[test]
    fn control_nr4() {
        let (mut copies, custody) = quiet_copies();
        let mut obs = impaired(&mut copies, QUIET, custody);
        // A live learner is ahead of the observed ensemble and still active.
        obs.probes.push(Probe {
            member: false,
            view: Some(ProbeView {
                idle_ms: QUIET - 1,
                promised_epoch: Some(1),
            }),
        });
        assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Active);
        obs.probes.pop();
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal { epoch: 2 }
        );
    }

    #[test]
    fn control_nr5() {
        let (mut copies, custody) = quiet_copies();
        let obs = impaired(&mut copies, QUIET, custody);
        let newer = ballot(3, 3, Tenure::Writer);
        for copy in &mut copies {
            assert!(matches!(
                copy.promise(QUIET, newer),
                KReply::Promised { .. }
            ));
            assert!(matches!(
                copy.promise(QUIET, custody),
                KReply::Fenced { .. }
            ));
        }
        assert_eq!(
            decide(
                &obs,
                LANE,
                Some(SealResult::Fenced { custody: false }),
                true,
                1
            ),
            Decision::Active
        );
        // Opening a fresh decision from the stale observation issues another Promise.
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal {
                epoch: custody.epoch
            }
        );
    }

    #[test]
    fn control_nr6() {
        let (mut copies, custody) = quiet_copies();
        let obs = impaired(&mut copies, QUIET, custody);
        for copy in &mut copies {
            assert!(matches!(
                copy.promise(QUIET, custody),
                KReply::Promised { .. }
            ));
        }
        assert_eq!(
            decide(&obs, LANE, Some(SealResult::Unavailable), true, 1),
            Decision::RetrySame
        );
        let fresh = Ballot {
            proposal: custody.proposal + 1,
            ..custody
        };
        for copy in &mut copies {
            assert_eq!(
                copy.promise(QUIET + 1, fresh),
                KReply::Fenced {
                    promised: Some(custody)
                }
            );
            assert!(matches!(
                copy.promise(QUIET + 1, custody),
                KReply::Promised { .. }
            ));
        }
    }

    #[test]
    fn control_nr7() {
        let obs = one_quiet_member();
        assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Unknown);
        let n = obs.status.len();
        let quiet = obs
            .probes
            .iter()
            .filter(|probe| {
                probe.member && probe.view.is_some_and(|view| view.idle_ms >= obs.quiet_ms)
            })
            .count();
        assert_eq!((n, quiet), (3, 1));
        assert!(
            quiet >= n / 2,
            "the off-by-one quorum admits the lone witness"
        );
    }

    fn misclassifies_due_member(status: MemberStatus) {
        let (mut copies, custody) = quiet_copies();
        let mut obs = impaired(&mut copies, QUIET, custody);
        obs.status[2] = status;
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal { epoch: 2 }
        );
        obs.status[2] = MemberStatus::Healthy;
        assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Healthy);
    }

    #[test]
    fn control_nr8() {
        misclassifies_due_member(MemberStatus::NotFound);
    }

    #[test]
    fn control_nr9() {
        misclassifies_due_member(MemberStatus::Retired);
    }

    #[test]
    fn control_nr10() {
        let (mut copies, custody) = quiet_copies();
        let mut obs = impaired(&mut copies, QUIET, custody);
        let ensemble = genesis().members;
        let candidate = Member {
            keeper: KeeperId(4),
            key: [4; 32],
        };
        // The only spare would make two members share one domain in a three-member ensemble.
        let roster = [(candidate, &ensemble[0].1)];
        obs.destination = destination(roster, StreamId(1), &ensemble, Due::Lost(2), &[])
            .map(|(member, _)| member.keeper);
        assert_eq!(decide(&obs, LANE, None, false, 1), Decision::Degraded);
        obs.destination = Some(candidate.keeper);
        assert_eq!(
            decide(&obs, LANE, None, false, 1),
            Decision::Seal { epoch: 2 }
        );
    }

    #[test]
    fn restart_restarts_the_local_quiet_period() {
        let w = ballot(1, 1, Tenure::Writer);
        let b = ballot(2, 2, Tenure::Custody);
        let mut copy = Copy::writer_copy(1, w, 0);
        copy.append(1, w);
        // Replay restores only the durable copy. The restart starts a new
        // monotonic period at the current clock value.
        let now = 2 * QUIET;
        let stream = journal_history::StreamId(15);
        let activity = crate::stream::keeper::sigma::ActivityImage::recovered([stream], now);
        assert_eq!(activity.idle_ms(stream, now + QUIET), QUIET);
        let mut reopened = Copy {
            life: copy.life,
            log: copy.log,
            id: copy.id,
            key: copy.key,
            touched: now + 1 - activity.idle_ms(stream, now + 1),
        };
        assert_eq!(
            reopened.step(
                now + 1,
                b,
                KRequest::Promise {
                    b,
                    guard: Guard::None
                }
            ),
            KReply::Active { quiet_ms: QUIET }
        );
    }

    #[test]
    fn custody_cannot_append_trim_or_end() {
        let writer = ballot(1, 1, Tenure::Writer);
        let b = ballot(2, 9, Tenure::Custody);
        let mut copy = Copy::writer_copy(1, writer, 0);
        copy.append(1, writer);
        let now = QUIET + 1;
        assert!(matches!(
            copy.step(
                now,
                b,
                KRequest::Promise {
                    b,
                    guard: Guard::None
                }
            ),
            KReply::Promised { .. }
        ));
        assert_eq!(
            copy.step(
                now,
                b,
                KRequest::Accept {
                    b,
                    start: 2,
                    entries: vec![seal(b, Lsn(1))],
                    cut: 3,
                    floor: Lsn(1),
                }
            ),
            KReply::Accepted { len: 3 }
        );

        for entry in [
            Entry::Record(Record::Payload(Bytes::from_static(b"custody payload"))),
            Entry::Link(Link {
                epoch: b.epoch,
                at: Lsn(1),
                kind: LinkKind::End,
            }),
        ] {
            assert_eq!(
                copy.step(
                    now,
                    b,
                    KRequest::Accept {
                        b,
                        start: 3,
                        entries: vec![entry],
                        cut: 4,
                        floor: Lsn(1),
                    }
                ),
                KReply::InvalidLink
            );
        }
        assert_eq!(
            copy.step(now, b, KRequest::Trim { b, through: Lsn(1) }),
            KReply::Unauthorized
        );
        assert_eq!(copy.log.len(), 3);
    }
}
