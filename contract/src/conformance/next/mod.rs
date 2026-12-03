//! Conformance fixtures and histories for the next journal contract.

pub mod history;
#[cfg(feature = "serde")]
mod wire;

use super::{Schedule, expect, one, within};
use crate::{
    next::{
        CellId, Durability, Epoch, Genesis, GenesisSpec, Journal, JournalError::*, JournalId,
        KeyDigest, Limits, Lsn, Mode, NodeId, Placement, PoolId, Record, Result, Scope, StreamConfig,
        StreamId, Tenure,
    },
    spec::{Mut, Obs, Session, Value},
    timer::Sleep,
};
use bytes::Bytes;
use history::{Op, Recorder};
use std::{
    future::{Future, poll_fn, ready},
    pin::pin,
    sync::Arc,
    task::Poll,
    time::Duration,
};

/// Use these limits in each fixture's genesis so all size and quota probes are small.
pub const LIMITS: Limits = Limits {
    max_record_bytes: 8,
    max_append_bytes: 6,
    quota_bytes: 16,
};

/// The fixtures' `writer_scope`: the certificate scope of every writer.
pub fn fixture_scope() -> Scope {
    Scope {
        cell: CellId::new("cell").expect("valid cell"),
        pool: PoolId::new("pool").expect("valid pool"),
    }
}

/// The fixtures' `reader_scope`: it may read but never write.
pub fn fixture_reader_scope() -> Scope {
    Scope {
        cell: CellId::new("cell").expect("valid cell"),
        pool: PoolId::new("readers").expect("valid pool"),
    }
}

/// A fixture genesis on journal 1: writers in `fixture_scope`, readers in
/// `fixture_reader_scope`, the given nonce and limits.
pub fn fixture_genesis(nonce: u128, limits: Limits) -> Genesis {
    Genesis::new(
        JournalId(1),
        GenesisSpec {
            nonce,
            writer_scope: fixture_scope(),
            reader_scope: fixture_reader_scope(),
            quota_bytes: limits.quota_bytes,
            quiet_ms: crate::spec::REFERENCE_QUIET_MS,
            config: StreamConfig::default(),
            max_record_bytes: u32::try_from(limits.max_record_bytes).unwrap_or(u32::MAX),
            max_batch_bytes: u32::try_from(limits.max_append_bytes).unwrap_or(u32::MAX),
            durability: Durability::Quorum,
            fork: None,
        },
    )
}

/// A fixture node key; distinct indexes are distinct nodes.
pub fn fixture_key(index: usize) -> KeyDigest {
    let mut key = [0; 32];
    key[..8].copy_from_slice(&(index as u64).to_be_bytes());
    key
}

/// A fixture node id; distinct indexes are distinct nodes, and node `index`
/// holds key `fixture_key(index)`.
pub fn fixture_node(index: usize) -> NodeId {
    NodeId(index as u128 + 1)
}

/// Three writers in `fixture_scope` with keys `fixture_key(0..3)` and nodes
/// `fixture_node(0..3)`, a fresh handle from writer 0's key and node, and a
/// node in `fixture_reader_scope` (key `fixture_key(3)`, node
/// `fixture_node(3)`) exposed through a Journal handle to probe authorization.
pub struct Clients {
    pub writers: [Arc<dyn Journal>; 3],
    pub restart: Arc<dyn Journal>,
    pub unauthorized: Arc<dyn Journal>,
}

impl Clients {
    fn writer(&self, index: usize) -> &dyn Journal {
        &*self.writers[index]
    }

    async fn create(&self, genesis: &impl Fn(u128) -> Genesis, nonce: u128) -> StreamId {
        let genesis = genesis(nonce);
        let id = genesis.stream_id();
        expect(
            "genesis address",
            self.writer(0).create(genesis).await,
            Ok(id),
        );
        id
    }
}

/// Runs C1–C7 and the directed and seeded checks using the reference clock.
pub async fn run(clients: Clients, genesis: impl Fn(u128) -> Genesis) {
    run_with_clock(clients, genesis, Sleep::new, |_| ready(Ok(()))).await;
}

/// Runs conformance with the fixture's clock and a ballot-preserving move hook.
/// In-memory and file reference fixtures can supply a no-op move.
pub async fn run_with_clock<Timer, Move>(
    clients: Clients,
    genesis: impl Fn(u128) -> Genesis,
    sleep: impl Fn(Duration) -> Timer,
    move_stream: impl Fn(StreamId) -> Move,
) where
    Timer: Future<Output = ()>,
    Move: Future<Output = Result<()>>,
{
    within(
        "next directed checks deadline",
        Duration::from_secs(90),
        &sleep,
        async {
            c1_activation_race(&clients, &genesis).await;
            c2_commissioning_race(&clients, &genesis).await;
            c3_claim_after_release(&clients, &genesis).await;
            c4_reclaim_after_unavailable(&clients, &genesis).await;
            c5_handoff_exactness(&clients, &genesis).await;
            c6_lossless_cut(&clients, &genesis, &sleep).await;
            c7_move_during_append(&clients, &genesis, &move_stream).await;
            access(&clients, &genesis).await;
            size_and_quota(&clients, &genesis).await;
            masking(&clients, &genesis, &move_stream).await;
        },
    )
    .await;

    // Each history runs several quorum rounds. Give each seed the same bound as the directed checks.
    for seed in 0..24 {
        within(
            &format!("next seeded history {seed}"),
            Duration::from_secs(90),
            &sleep,
            seeded(&clients, &genesis, seed),
        )
        .await;
    }
}

async fn together<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut a_out, mut b_out) = (None, None);
    poll_fn(|cx| {
        if a_out.is_none()
            && let Poll::Ready(value) = a.as_mut().poll(cx)
        {
            a_out = Some(value);
        }
        if b_out.is_none()
            && let Poll::Ready(value) = b.as_mut().poll(cx)
        {
            b_out = Some(value);
        }
        if a_out.is_some() && b_out.is_some() {
            Poll::Ready((a_out.take().unwrap(), b_out.take().unwrap()))
        } else {
            Poll::Pending
        }
    })
    .await
}

async fn c1_activation_race(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let stream = clients.create(genesis, 1).await;
    let attempt = |index, epoch, record| async move {
        let writer = clients.writer(index);
        writer.claim(stream, epoch, Tenure::Writer).await?;
        writer.append(stream, epoch, Lsn(1), one(record)).await
    };
    let (a, b) = together(attempt(0, Epoch(1), b"a"), attempt(1, Epoch(2), b"b")).await;
    let page = clients
        .writer(2)
        .read(stream, Lsn(1), 2, Duration::from_secs(2))
        .await
        .unwrap();
    let [(Lsn(1), committed)] = page.records.as_slice() else {
        panic!("C1 activation must commit exactly one first record: {page:?}");
    };
    assert!(matches!(committed.as_ref(), b"a" | b"b"));
    for (outcome, submitted) in [(a, b"a"), (b, b"b")] {
        let won = committed.as_ref() == submitted;
        match outcome {
            Ok(Lsn(1)) => assert!(
                won,
                "C1 acknowledged bytes differ from the committed record"
            ),
            // A claim over the other's unreleased tenure is refused Active.
            Err(Fenced { .. } | Conflict { .. } | Active { .. }) => {
                assert!(!won, "C1 definitely refused bytes were committed");
            }
            // A claim that sent Accept before the other promise can lose its reply.
            Err(Unavailable) => {}
            other => panic!("C1 activation race: {other:?}"),
        }
    }
}

async fn c2_commissioning_race(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let stream = clients.create(genesis, 2).await;
    let ((a, b), c) = together(
        together(
            clients
                .writer(0)
                .claim(stream, Epoch(1), Tenure::Writer),
            clients
                .writer(1)
                .claim(stream, Epoch(1), Tenure::Writer),
        ),
        clients
            .writer(2)
            .claim(stream, Epoch(1), Tenure::Writer),
    )
    .await;
    let outcomes = [a, b, c];
    let winners: Vec<_> = outcomes
        .iter()
        .enumerate()
        .filter_map(|(index, outcome)| match outcome {
            Ok(Lsn(0)) => Some(index),
            Err(Fenced { .. } | Unavailable) => None,
            result => panic!("C2 commissioning race: {result:?}"),
        })
        .collect();
    assert!(winners.len() <= 1, "C2 commissioning race: {winners:?}");
    // If the equal epoch promises split across voters, a higher epoch recovers.
    let (index, epoch) = if let Some(index) = winners.first() {
        (*index, Epoch(1))
    } else {
        expect(
            "C2 recovery",
            clients
                .writer(0)
                .claim(stream, Epoch(2), Tenure::Writer)
                .await,
            Ok(Lsn(0)),
        );
        (0, Epoch(2))
    };
    expect(
        "C2 commissioned writer",
        clients
            .writer(index)
            .append(stream, epoch, Lsn(1), one(b"c"))
            .await,
        Ok(Lsn(1)),
    );
    for (index, outcome) in outcomes.iter().enumerate() {
        if *outcome == Err(Unavailable) {
            let view = clients
                .writer(index)
                .head(stream, Mode::Acknowledged)
                .await
                .unwrap();
            assert!(view.head >= Lsn(1), "C2 commissioning race: {view:?}");
        }
    }
}

async fn c3_claim_after_release(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let stream = clients.create(genesis, 3).await;
    let (writer, competitor) = (clients.writer(0), clients.writer(1));
    expect(
        "C3 initial claim",
        writer.claim(stream, Epoch(1), Tenure::Writer).await,
        Ok(Lsn(0)),
    );
    expect(
        "C3 release",
        writer.release(stream, Epoch(1), None).await,
        Ok(()),
    );
    expect(
        "C3 claim after release",
        competitor.claim(stream, Epoch(4), Tenure::Writer).await,
        Ok(Lsn(0)),
    );
    let Err(Fenced { current, tenure }) = writer.claim(stream, Epoch(2), Tenure::Writer).await
    else {
        panic!("C3 claim did not fence the older request");
    };
    expect(
        "C3 witnessed fencing epoch",
        (current, tenure),
        (Epoch(4), Tenure::Writer),
    );
    expect(
        "C3 addressed release",
        competitor.release(stream, current, Some(fixture_node(0))).await,
        Ok(()),
    );
    expect(
        "C3 next epoch",
        writer
            .claim(stream, Epoch(current.0 + 1), Tenure::Writer)
            .await,
        Ok(Lsn(0)),
    );
}

async fn c4_reclaim_after_unavailable(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let genesis = genesis(4);
    let stream = genesis.stream_id();
    let scope = genesis.spec().writer_scope.clone();
    let session = |index| session_in(index, &scope);
    let writer = clients.writer(0);
    let recorder = Recorder::default();
    let call = |op: Op| {
        recorder.call(
            stream,
            session(0),
            Tenure::Writer,
            op.clone(),
            op.call(writer, stream),
        )
    };
    expect(
        "recorded creation",
        recorder.create(writer, session(0), genesis).await,
        Ok(Value::Stream(stream)),
    );
    for (op, expected) in [
        (
            Mut::Claim(Epoch(1), Tenure::Writer),
            Value::Position(Lsn(0)),
        ),
        (
            Mut::Append(Epoch(1), Lsn(1), one(b"c")),
            Value::Position(Lsn(1)),
        ),
    ] {
        expect("C4 setup", call(op.into()).await, Ok(expected));
    }
    let lost = Mut::Claim(Epoch(1), Tenure::Writer).into();
    recorder
        .call(stream, session(0), Tenure::Writer, lost, async {
            let _ = writer
                .claim(stream, Epoch(1), Tenure::Writer)
                .await;
            Err(Unavailable)
        })
        .await
        .unwrap_err();
    expect(
        "C4 re-claim after Unavailable",
        call(Mut::Claim(Epoch(1), Tenure::Writer).into()).await,
        Ok(Value::Position(Lsn(1))),
    );
    let view = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert!(view.mine, "C4 re-claim fenced its own session");
    recorder.check("C4 lost reply");
}

async fn c5_handoff_exactness(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let stream = clients.create(genesis, 5).await;
    let (writer, next) = (clients.writer(0), clients.writer(1));
    expect(
        "C5 initial claim",
        writer
            .claim(stream, Epoch(1), Tenure::Writer)
            .await,
        Ok(Lsn(0)),
    );
    expect(
        "C5 staged write",
        writer.append(stream, Epoch(1), Lsn(1), one(b"c")).await,
        Ok(Lsn(1)),
    );
    expect(
        "C5 addressed release",
        writer.release(stream, Epoch(1), Some(fixture_node(1))).await,
        Ok(()),
    );
    expect(
        "C5 handoff exactness",
        next.claim(stream, Epoch(2), Tenure::Writer).await,
        Ok(Lsn(1)),
    );
    expect(
        "C5 staged restore",
        next.read(stream, Lsn(1), 2, Duration::from_secs(2))
            .await
            .unwrap()
            .records,
        vec![(Lsn(1), Bytes::from_static(b"c"))],
    );
    expect(
        "same bytes at a different epoch conflict",
        next.append(stream, Epoch(2), Lsn(1), one(b"c")).await,
        Err(Conflict { head: Lsn(1) }),
    );
}

async fn c6_lossless_cut<Timer: Future<Output = ()>>(
    clients: &Clients,
    genesis: &impl Fn(u128) -> Genesis,
    sleep: &impl Fn(Duration) -> Timer,
) {
    let stream = clients.create(genesis, 6).await;
    let (writer, next) = (clients.writer(0), clients.writer(1));
    expect(
        "C6 initial claim",
        writer
            .claim(stream, Epoch(1), Tenure::Writer)
            .await,
        Ok(Lsn(0)),
    );
    expect(
        "lossless end",
        writer.end(stream, Epoch(1), Lsn(1), false).await,
        Err(Conflict { head: Lsn(0) }),
    );
    expect(
        "C6 write after refused cut",
        writer.append(stream, Epoch(1), Lsn(1), one(b"c")).await,
        Ok(Lsn(1)),
    );
    expect(
        "trim stays below the head",
        writer.trim(stream, Epoch(1), Lsn(2)).await,
        Err(Conflict { head: Lsn(1) }),
    );
    expect("C6 end", writer.end(stream, Epoch(1), Lsn(1), false).await, Ok(()));
    expect(
        "C6 idempotent end",
        writer.end(stream, Epoch(1), Lsn(1), false).await,
        Ok(()),
    );
    expect(
        "lossless end",
        writer.append(stream, Epoch(1), Lsn(2), one(b"c")).await,
        Err(Ended { size: Lsn(1) }),
    );
    expect(
        "abandon",
        next.create(genesis(6)).await,
        Err(Ended { size: Lsn(1) }),
    );
    expect(
        "C6 claim after end",
        next.claim(stream, Epoch(2), Tenure::Writer).await,
        Err(Ended { size: Lsn(1) }),
    );
    let observed = next.head(stream, Mode::Linearizable).await.unwrap();
    assert!(observed.ended, "C6 ended view");
    expect(
        "C6 trim after end",
        writer.trim(stream, Epoch(1), Lsn(1)).await,
        Ok(()),
    );
    let page = within(
        "ended read does not wait",
        Duration::from_secs(2),
        sleep,
        next.read(stream, Lsn(2), 1, Duration::from_secs(30)),
    )
    .await
    .unwrap();
    assert!(
        page.ended && page.records.is_empty(),
        "C6 terminal page: {page:?}"
    );
}

async fn c7_move_during_append<Move: Future<Output = Result<()>>>(
    clients: &Clients,
    genesis: &impl Fn(u128) -> Genesis,
    move_stream: &impl Fn(StreamId) -> Move,
) {
    let (plain, moving) = (
        clients.create(genesis, 7).await,
        clients.create(genesis, 8).await,
    );
    let writer = clients.writer(0);
    for stream in [plain, moving] {
        expect(
            "C7 initial claim",
            writer
                .claim(stream, Epoch(1), Tenure::Writer)
                .await,
            Ok(Lsn(0)),
        );
        expect(
            "C7 seed",
            writer.append(stream, Epoch(1), Lsn(1), one(b"a")).await,
            Ok(Lsn(1)),
        );
    }
    let append = |stream| {
        writer.append(
            stream,
            Epoch(1),
            Lsn(2),
            vec![Record::plain(&b"b"[..]), Record::plain(&b"c"[..])],
        )
    };
    let expected = append(plain).await;
    expect("C7 baseline append", expected.clone(), Ok(Lsn(3)));
    let (observed, movement) = together(append(moving), move_stream(moving)).await;
    expect("C7 move", movement, Ok(()));
    expect("C7 move preserves the append result", observed, expected);
    for stream in [plain, moving] {
        let page = writer
            .read(stream, Lsn(3), 1, Duration::from_secs(2))
            .await
            .unwrap();
        expect(
            "C7 move preserves the committed tail",
            page.records,
            vec![(Lsn(3), Bytes::from_static(b"c"))],
        );
    }
    // A caller-driven placement change continues the virtual log in place.
    // The fixture keeps the journal and scopes, so any deployment can serve it.
    let root = genesis(8);
    let to = Placement {
        journal: root.journal(),
        writer_scope: root.spec().writer_scope.clone(),
        reader_scope: root.spec().reader_scope.clone(),
    };
    expect(
        "C7 extend returns the boundary",
        writer.extend(moving, Epoch(1), to).await,
        Ok(Lsn(3)),
    );
    expect(
        "C7 extend keeps positions",
        writer.append(moving, Epoch(1), Lsn(4), one(b"d")).await,
        Ok(Lsn(4)),
    );
}

async fn access(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let stream = clients.create(genesis, 9).await;
    let (writer, restart, reader) = (clients.writer(0), &*clients.restart, &*clients.unauthorized);
    expect(
        "same session claim",
        writer
            .claim(stream, Epoch(1), Tenure::Writer)
            .await,
        Ok(Lsn(0)),
    );
    expect(
        "restarted session is fenced",
        restart
            .claim(stream, Epoch(1), Tenure::Writer)
            .await,
        Err(Fenced {
            current: Epoch(1),
            tenure: Tenure::Writer,
        }),
    );
    expect(
        "reader cannot mutate",
        reader.create(genesis(9)).await,
        Err(Unauthorized),
    );
    expect(
        "reader cannot mutate",
        reader
            .claim(stream, Epoch(2), Tenure::Writer)
            .await,
        Err(Unauthorized),
    );
    expect(
        "reader cannot mutate",
        reader.append(stream, Epoch(1), Lsn(1), one(b"r")).await,
        Err(Unauthorized),
    );
    expect(
        "reader cannot mutate",
        reader.trim(stream, Epoch(1), Lsn(0)).await,
        Err(Unauthorized),
    );
    expect(
        "reader cannot mutate",
        reader.end(stream, Epoch(1), Lsn(0), false).await,
        Err(Unauthorized),
    );
    expect(
        "reader cannot extend",
        reader
            .extend(
                stream,
                Epoch(1),
                Placement {
                    journal: genesis(9).journal(),
                    writer_scope: genesis(9).spec().reader_scope.clone(),
                    reader_scope: genesis(9).spec().reader_scope.clone(),
                },
            )
            .await,
        Err(Unauthorized),
    );
    let v = reader.head(stream, Mode::Linearizable).await.unwrap();
    let mine = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert!(
        v.writer.is_some() && v.writer == mine.writer,
        "tenure key: {v:?} {mine:?}"
    );
    let v = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert!(v.mine, "writer confirmation: {v:?}");
    expect(
        "release before handoff",
        writer.release(stream, Epoch(1), None).await,
        Ok(()),
    );
    expect(
        "handoff",
        restart
            .claim(stream, Epoch(2), Tenure::Writer)
            .await,
        Ok(Lsn(0)),
    );
    let v = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert!(!v.mine, "writer confirmation: {v:?}");
}

/// CONTRACT §5a: `last_masking` is reported with the head in both modes, by
/// any caller, and survives a move, a trim and a writer change.
async fn masking<Move: Future<Output = Result<()>>>(
    clients: &Clients,
    genesis: &impl Fn(u128) -> Genesis,
    move_stream: &impl Fn(StreamId) -> Move,
) {
    let stream = clients.create(genesis, 11).await;
    let (writer, next, reader) = (clients.writer(0), clients.writer(1), clients.writer(2));
    let reported = |check: &'static str, expected: Lsn| async move {
        for (caller, mode) in [
            (writer, Mode::Linearizable),
            (next, Mode::Linearizable),
            (reader, Mode::Acknowledged),
        ] {
            let view = caller.head(stream, mode).await.unwrap();
            expect(check, (view.head >= view.last_masking, view.last_masking), (true, expected));
        }
    };
    expect(
        "masking claim",
        writer.claim(stream, Epoch(1), Tenure::Writer).await,
        Ok(Lsn(0)),
    );
    reported("no masking record", Lsn(0)).await;
    let batch = vec![
        Record::plain(&b"a"[..]),
        Record::masking(&b"b"[..]),
        Record::plain(&b"c"[..]),
    ];
    expect(
        "masking batch",
        writer.append(stream, Epoch(1), Lsn(1), batch).await,
        Ok(Lsn(3)),
    );
    reported("masking record below the head", Lsn(2)).await;
    expect("masking move", move_stream(stream).await, Ok(()));
    reported("masking across a move", Lsn(2)).await;
    expect(
        "masking trim",
        writer.trim(stream, Epoch(1), Lsn(3)).await,
        Ok(()),
    );
    reported("masking across a trim", Lsn(2)).await;
    expect(
        "masking release",
        writer.release(stream, Epoch(1), None).await,
        Ok(()),
    );
    expect(
        "masking writer change",
        next.claim(stream, Epoch(2), Tenure::Writer).await,
        Ok(Lsn(3)),
    );
    reported("masking across a writer change", Lsn(2)).await;
    expect(
        "masking plain append",
        next.append(stream, Epoch(2), Lsn(4), one(b"d")).await,
        Ok(Lsn(4)),
    );
    reported("masking after a plain record", Lsn(2)).await;
    expect(
        "masking second record",
        next.append(stream, Epoch(2), Lsn(5), vec![Record::masking(&b"e"[..])])
            .await,
        Ok(Lsn(5)),
    );
    reported("masking at the head", Lsn(5)).await;
}

async fn size_and_quota(clients: &Clients, genesis: &impl Fn(u128) -> Genesis) {
    let stream = clients.create(genesis, 10).await;
    let writer = clients.writer(0);
    let epoch = Epoch(1);
    writer
        .claim(stream, epoch, Tenure::Writer)
        .await
        .unwrap();
    expect(
        "lone record",
        writer.append(stream, epoch, Lsn(1), one(b"12345678")).await,
        Ok(Lsn(1)),
    );
    expect(
        "retained view",
        writer
            .head(stream, Mode::Linearizable)
            .await
            .unwrap()
            .retained_bytes,
        Some(8),
    );
    let batch = vec![Record::plain(&b"1234"[..]), Record::plain(&b"5678"[..])];
    expect(
        "batch byte limit",
        writer.append(stream, epoch, Lsn(2), batch).await,
        Err(TooLarge {
            max: LIMITS.max_append_bytes,
        }),
    );
    expect(
        "full quota setup",
        writer.append(stream, epoch, Lsn(2), one(b"abcdefgh")).await,
        Ok(Lsn(2)),
    );
    expect(
        "full quota",
        writer.append(stream, epoch, Lsn(3), one(b"x")).await,
        Err(Full),
    );
    expect(
        "Full cannot commit a record",
        writer.head(stream, Mode::Linearizable).await.unwrap().head,
        Lsn(2),
    );
    expect(
        "trim frees quota",
        writer.trim(stream, epoch, Lsn(1)).await,
        Ok(()),
    );
    expect(
        "retained view",
        writer
            .head(stream, Mode::Linearizable)
            .await
            .unwrap()
            .retained_bytes,
        Some(8),
    );
    expect(
        "trim frees quota",
        writer.append(stream, epoch, Lsn(3), one(b"y")).await,
        Ok(Lsn(3)),
    );
    let ack = clients
        .writer(1)
        .head(stream, Mode::Acknowledged)
        .await
        .unwrap();
    assert!(
        ack.head >= Lsn(3) && !ack.mine,
        "cold head after writer loss: {ack:?}"
    );
}

/// The history label of writer `index`'s session in the fixture scope.
#[cfg(test)]
pub(crate) fn session(index: usize) -> Session {
    session_in(index, &fixture_scope())
}

/// The history label of writer `index`'s session: writers hold certificates
/// in the genesis's `writer_scope`. The key is a label: the checker requires
/// a Writer view to name a key but does not compare it with the label.
fn session_in(index: usize, scope: &Scope) -> Session {
    Session {
        proposal: index as u128 + 1,
        key: fixture_key(index),
        node: fixture_node(index),
        scope: scope.clone(),
        steward: false,
    }
}

async fn round(
    clients: &Clients,
    recorder: &Recorder,
    stream: StreamId,
    scope: &Scope,
    operations: impl IntoIterator<Item = (usize, Op)>,
    schedule: &mut Schedule,
) -> Vec<Result<Value>> {
    let mut pending = Vec::new();
    for (client, op) in operations {
        let event = recorder.begin();
        let future = op.call(clients.writer(client), stream);
        pending.push((event, session_in(client, scope), op, future, None));
    }
    let mut order: Vec<_> = (0..pending.len()).collect();
    poll_fn(|cx| {
        schedule.shuffle(&mut order);
        for &index in &order {
            let (event, session, op, call, result) = &mut pending[index];
            if result.is_none()
                && let Poll::Ready(value) = call.as_mut().poll(cx)
            {
                recorder.finish(
                    stream,
                    *event,
                    session.clone(),
                    Tenure::Writer,
                    op.clone(),
                    value.clone(),
                );
                *result = Some(value);
            }
        }
        if pending.iter().all(|(_, _, _, _, result)| result.is_some()) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    pending
        .into_iter()
        .map(|(.., result)| result.unwrap())
        .collect()
}

async fn seeded(clients: &Clients, genesis: &impl Fn(u128) -> Genesis, seed: u64) {
    let genesis = genesis(100 + u128::from(seed));
    let stream = genesis.stream_id();
    let scope = genesis.spec().writer_scope.clone();
    let session = |index| session_in(index, &scope);
    let recorder = Recorder::default();
    let mut schedule = Schedule(seed);
    let mut owner = 0;
    let mut owner_epoch = Epoch(1);
    let mut head = Lsn(1);
    expect(
        "seeded creation",
        recorder
            .create(clients.writer(owner), session(owner), genesis)
            .await,
        Ok(Value::Stream(stream)),
    );
    for (op, expected) in [
        (
            Mut::Claim(Epoch(1), Tenure::Writer),
            Value::Position(Lsn(0)),
        ),
        (
            Mut::Append(Epoch(1), head, one(b"s")),
            Value::Position(head),
        ),
    ] {
        let op = Op::from(op);
        let result = recorder
            .call(
                stream,
                session(owner),
                Tenure::Writer,
                op.clone(),
                op.call(clients.writer(owner), stream),
            )
            .await;
        expect("seed setup", result, Ok(expected));
    }

    for phase in 1..=3 {
        let epoch = Epoch(phase + 1);
        let mut challengers = [(owner + 1) % 3, (owner + 2) % 3];
        schedule.shuffle(&mut challengers);
        let [first, second] = challengers;
        let old_owner = owner;
        // A planned handoff: the owner releases to nobody, then both
        // challengers race at once (CONTRACT §10). Repeating it is idempotent.
        let release = Op::from(Mut::Release(owner_epoch, None));
        let _ = recorder
            .call(
                stream,
                session(owner),
                Tenure::Writer,
                release.clone(),
                release.call(clients.writer(owner), stream),
            )
            .await;
        let results = round(
            clients,
            &recorder,
            stream,
            &scope,
            [
                (first, Mut::Claim(epoch, Tenure::Writer).into()),
                (second, Mut::Claim(epoch, Tenure::Writer).into()),
                (
                    owner,
                    Mut::Append(owner_epoch, Lsn(head.0 + 1), one(b"old")).into(),
                ),
                (first, Obs::Head(Mode::Linearizable).into()),
                (second, Obs::Read(head, 2).into()),
            ],
            &mut schedule,
        )
        .await;
        if let Some((index, size)) = results[..2].iter().enumerate().find_map(|(i, r)| {
            if let Ok(Value::Position(size)) = r {
                Some((i, *size))
            } else {
                None
            }
        }) {
            owner = challengers[index];
            owner_epoch = epoch;
            head = head.max(size);
            if let Ok(Value::Position(ack)) = results[2] {
                head = head.max(ack);
            }
        } else {
            // A split equal-epoch promise race leaves no winner. The checker
            // still records it, and the next phase tries a higher epoch.
            owner = old_owner;
            continue;
        }
        let next = Lsn(head.0 + 1);
        let count = (schedule.next() % 4 + 1) as usize;
        let batch: Vec<_> = (0..count)
            .map(|record| Record {
                bytes: Bytes::from(vec![seed as u8, phase as u8 + record as u8]),
                masking: schedule.next().is_multiple_of(3),
            })
            .collect();
        let retry = if schedule.next().is_multiple_of(2) {
            batch.clone()
        } else {
            one(b"d")
        };
        let observed = Lsn(1 + schedule.next() % head.0);
        let results = round(
            clients,
            &recorder,
            stream,
            &scope,
            [
                (owner, Mut::Append(epoch, next, batch).into()),
                (owner, Mut::Append(epoch, next, retry).into()),
                (owner, Mut::Trim(epoch, head).into()),
                ((owner + 1) % 3, Obs::Read(observed, 3).into()),
                ((owner + 2) % 3, Obs::Head(Mode::Acknowledged).into()),
            ],
            &mut schedule,
        )
        .await;
        for result in &results[..2] {
            if let Ok(Value::Position(ack)) = result {
                head = head.max(*ack);
            }
        }
    }
    round(
        clients,
        &recorder,
        stream,
        &scope,
        [
            (1, Obs::Head(Mode::Acknowledged).into()),
            (2, Obs::Read(head, 2).into()),
        ],
        &mut schedule,
    )
    .await;
    recorder.check(&format!("seeded next conformance ({seed})"));
}

#[cfg(test)]
mod tests;
