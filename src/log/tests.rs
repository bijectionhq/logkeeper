use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use logkeeper_contract::{
    BatchSeal, Birth, CellId, DbId, DbRef, FenceCertificate, Head, Lsn, Next, NoRoots, NodeId,
    PoolId, Predecessor, Record, RecoveryBound, Refusal, RootFetch, Sealed, SegmentRef,
    SignedFenced, Signer, Unknown, UnknownCause, Versioned, WriteError, Writer,
};
use logkeeper_proto::{SegReply, SegRequest};
use logkeeper_testkit::conformance::{LogHarness, run_equivocation};
use logkeeper_testkit::{MemoryKeepers, MemorySegmentKeys};

use super::{KeeperSet, Log, LogConfig};
use crate::{KeeperPort, MemoryRegisters};

const Q: Duration = Duration::from_secs(1);
const SIGNER_SEED: [u8; 32] = [115; 32];

struct World {
    keepers: MemoryKeepers,
    registers: Arc<MemoryRegisters>,
    keys: Arc<MemorySegmentKeys>,
}

fn cell() -> CellId {
    CellId::new("cell").unwrap()
}
fn pool() -> PoolId {
    PoolId::new("pool").unwrap()
}
fn key(n: u8) -> [u8; 32] {
    [n; 32]
}
fn signer() -> Arc<Signer> {
    Arc::new(Signer::from_seed(&SIGNER_SEED))
}

impl World {
    fn new() -> Self {
        Self {
            keepers: MemoryKeepers::new(6, 3, 1000).in_cell(cell()).unwrap(),
            registers: Arc::new(MemoryRegisters::new()),
            keys: Arc::new(MemorySegmentKeys::new()),
        }
    }

    fn log(&self, n: u8) -> Log {
        self.node(n)
    }

    fn handle(&self, n: u8, pool: PoolId, roots: Arc<dyn RootFetch>) -> Log {
        self.handle_in(n, pool, logkeeper_contract::DomainId::new("domain").unwrap(), roots)
    }

    /// Node `n`'s log in `pool`, its certificate naming storage domain `domain`.
    fn handle_in(
        &self,
        n: u8,
        pool: PoolId,
        domain: logkeeper_contract::DomainId,
        roots: Arc<dyn RootFetch>,
    ) -> Log {
        let mut config = LogConfig::new(Q);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        config.fresh_deadline = Q * 3;
        let mut log = Log::new(
            self.keepers.port_in(
                key(n),
                NodeId(u128::from(n)),
                cell(),
                Some(domain.clone()),
                pool.clone(),
            ),
            self.registers.clone(),
            self.keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            domain,
            pool,
            config,
            self.keepers.identities(),
            roots,
        )
        .unwrap();
        log.test_signer_seed = (n == 1).then_some(SIGNER_SEED);
        log
    }

    fn assert_none_above(&self, segment: &SegmentRef, end: Lsn) {
        for keeper in members(segment) {
            assert!(self.keepers.state(keeper, segment.id).unwrap().accepted <= end);
        }
    }
}

impl LogHarness for World {
    type Log = Log;

    fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> Log {
        self.handle(n, pool(), roots)
    }
    fn node_in(&self, n: u8, pool: PoolId) -> Log {
        self.handle(n, pool, Arc::new(NoRoots))
    }
    fn outsider(&self) -> Log {
        self.handle(0xee, PoolId::new("elsewhere").unwrap(), Arc::new(NoRoots))
    }
    fn stranger(&self) -> Log {
        self.handle_in(
            0xef,
            PoolId::new("strangers").unwrap(),
            logkeeper_contract::DomainId::new("other-domain").unwrap(),
            Arc::new(NoRoots),
        )
    }
    fn db(&self, n: u128) -> DbRef {
        DbRef {
            cell: cell(),
            pool: pool(),
            db: DbId(n),
        }
    }
    fn quiet(&self) -> Duration {
        Q
    }
    fn key(&self, n: u8) -> [u8; 32] {
        key(n)
    }
    fn verifier(&self) -> Arc<dyn logkeeper_contract::IdentityVerifier> {
        self.keepers.identities()
    }
}

fn rec(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes), [0; 32])
}

fn hot(head: &Versioned<Head>) -> SegmentRef {
    let Head::Hot { genesis, .. } = &head.value else {
        panic!("expected a hot head");
    };
    SegmentRef::new(genesis.clone())
}

fn members(segment: &SegmentRef) -> Vec<logkeeper_contract::KeeperId> {
    segment
        .genesis
        .members
        .iter()
        .map(|member| member.keeper)
        .collect()
}

async fn wake(log: &Log, db: &DbRef) -> (Versioned<Head>, Box<dyn Writer>) {
    let cold = log
        .birth(db, Birth::empty(db.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    let Sealed::Hot { head, writer } = log
        .seal(db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
    else {
        panic!("expected a hot seal");
    };
    (head, writer)
}

#[tokio::test(start_paused = true)]
async fn the_log_conforms_under_equivocation() {
    let world = World::new();
    run_equivocation(&world, |segment| {
        world
            .keepers
            .forge_appends(segment.id, signer(), &members(segment));
    })
    .await;
}

/// HEADS-v1, "Equivocation reaches the writer": one member holds the batch
/// under another key holder's seals and refuses the writer's seal
/// `Equivocated`, another accepts it, and the third never answers. No
/// quorum, and a member may hold the batch, so the outcome cannot be
/// definite: `Unknown(UnknownCause::Equivocated { held, sent })`, the
/// evidence verifying and equivocating with the sent seal. The writer is
/// compromised: its next append refuses `Fenced` before sending.
#[tokio::test(start_paused = true)]
async fn one_member_equivocating_and_one_accepting_is_unknown_equivocated() {
    let world = World::new();
    let db = world.db(940);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db).await;
    let segment = hot(&woke);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let m = members(&segment);
    let stolen = signer();
    world.keepers.forge_appends(segment.id, stolen, &[m[1]]);
    world.keepers.stop(m[2]);
    let error = async {
        w
            .send(Lsn(2), vec![rec(b"b"), rec(b"c")])?.await
    }.await
        .unwrap_err();
    let WriteError::Unknown(Unknown {
        cause: UnknownCause::Equivocated {
            held: Some(held),
            sent,
        },
    }) = &error
    else {
        panic!("expected Unknown(Equivocated {{ held: Some(_), .. }}), got {error:?}");
    };
    assert_eq!((sent.previous_last, sent.last), (Lsn(1), Lsn(3)));
    assert_eq!((held.previous_last, held.last), (Lsn(2), Lsn(3)));
    assert!(held.equivocates(sent));
    // The accepting member holds the batch: not "nothing appended".
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(3)
    );
    assert!(w.needs_reseal());
    world.keepers.restart(m[2]);
    assert_eq!(
        async { w.send(Lsn(4), vec![rec(b"d")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(3));
}

/// HEADS-v1, "Equivocation reaches the writer": every member holds the
/// batch under another key holder's seals, so every member refuses the
/// writer's seal and none stored anything of this call:
/// `Definite(Equivocated { held: Some(_), sent })`. Later appends refuse
/// `Fenced` before sending, whatever their position.
#[tokio::test(start_paused = true)]
async fn every_member_equivocating_is_definite_and_later_appends_refuse() {
    let world = World::new();
    let db = world.db(941);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db).await;
    let segment = hot(&woke);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let stolen = signer();
    world
        .keepers
        .forge_appends(segment.id, stolen, &members(&segment));
    let accepted = |keeper| {
        world
            .keepers
            .wal(keeper)
            .iter()
            .filter(|event| matches!(event, logkeeper_proto::Event::Accepted { .. }))
            .count()
    };
    let wal: Vec<_> = members(&segment).into_iter().map(accepted).collect();
    let error = async {
        w
            .send(Lsn(2), vec![rec(b"b"), rec(b"c")])?.await
    }.await
        .unwrap_err();
    let WriteError::Definite(Refusal::Equivocated {
        held: Some(held),
        sent,
    }) = &error
    else {
        panic!("expected Definite(Equivocated {{ held: Some(_), .. }}), got {error:?}");
    };
    assert!(held.equivocates(sent));
    // Each member stored only the impostor's two batches, nothing of the
    // writer's refused request.
    for (keeper, before) in members(&segment).into_iter().zip(wal) {
        assert_eq!(accepted(keeper), before + 2, "{keeper:?}");
    }
    assert!(w.needs_reseal());
    for at in [Lsn(4), Lsn(2)] {
        assert_eq!(
            async { w.send(at, vec![rec(b"d")])?.await }.await,
            Err(WriteError::Definite(Refusal::Fenced))
        );
    }
    world.assert_none_above(&segment, Lsn(3));
}

/// HEADS-v1, "Equivocation reaches the writer": a quorum acknowledges the
/// batch and one member answers `Equivocated`. The append landed, so it
/// succeeds, but the writer is compromised all the same: its next append
/// refuses `Fenced` before sending.
#[tokio::test(start_paused = true)]
async fn an_equivocation_beside_a_quorum_still_compromises_the_writer() {
    let world = World::new();
    let db = world.db(942);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db).await;
    let segment = hot(&woke);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let m = members(&segment);
    let stolen = signer();
    world.keepers.forge_appends(segment.id, stolen, &[m[2]]);
    assert_eq!(
        w.send(Lsn(2), vec![rec(b"b"), rec(b"c")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
    // The late `Equivocated` reply is handled after the quorum returned.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(w.needs_reseal());
    assert_eq!(
        async { w.send(Lsn(4), vec![rec(b"d")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(3));
}

#[tokio::test(start_paused = true)]
async fn recovery_bound_requires_a_matching_quorum() {
    let world = World::new();
    let db = world.db(943);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db).await;
    let segment = hot(&head);
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let m = members(&segment);
    let signer = signer();
    world.keepers.forge_appends(segment.id, signer, &m[..2]);

    let error = async {
        writer
            .send(Lsn(2), vec![rec(b"b"), rec(b"c")])?.await
    }.await
        .unwrap_err();
    let WriteError::Unknown(Unknown {
        cause: UnknownCause::Equivocated {
            held: Some(held),
            sent,
        },
    }) = error
    else {
        panic!("expected an unknown equivocation with evidence, got {error:?}");
    };
    let reader = world.log(2);
    assert_eq!(
        reader.recovery_bound(&segment, &held).await,
        Ok(RecoveryBound {
            through: Lsn(3),
            seal: *held
        }),
    );
    assert_eq!(
        reader.recovery_bound(&segment, &sent).await,
        Err(Refusal::Corrupted)
    );

    // Both remaining keepers answer and hold the position, but their split
    // and unsplit histories disagree. A single verified path is insufficient.
    world.keepers.stop(m[1]);
    assert_eq!(
        reader.recovery_bound(&segment, &held).await,
        Err(Refusal::Unreachable)
    );
}

#[tokio::test(start_paused = true)]
async fn recovery_bound_refuses_the_wrong_key_and_a_signed_bad_link() {
    let world = World::new();
    let db = world.db(944);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db).await;
    let segment = hot(&head);
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    writer.send(Lsn(2), vec![rec(b"b")]).unwrap().await.unwrap();
    let held = writer.committed_seal(Lsn(2)).unwrap();
    let signer = signer();
    let wrong_key = Signer::generate().unwrap();
    let wrong_signature = BatchSeal::sign_batch(
        &wrong_key,
        segment.id,
        held.last,
        held.previous_last,
        held.previous,
        held.chain,
        held.plain_root,
        held.commit,
    );
    let mut wrong_previous = held.previous;
    wrong_previous[0] ^= 1;
    let unlinked = BatchSeal::sign_batch(
        &signer,
        segment.id,
        held.last,
        held.previous_last,
        wrong_previous,
        held.chain,
        held.plain_root,
        held.commit,
    );
    assert!(unlinked.verifies_batch(&segment.genesis.header()));
    for seal in [wrong_signature, unlinked] {
        assert_eq!(
            log.recovery_bound(&segment, &seal).await,
            Err(Refusal::Corrupted)
        );
    }
    // A re-signature with a later commit names the same stored batch.
    assert_eq!(
        log.recovery_bound(&segment, &held).await,
        Ok(RecoveryBound {
            through: Lsn(2),
            seal: held
        }),
    );
}
#[tokio::test(start_paused = true)]
async fn a_successor_below_a_signed_commit_is_refused_by_the_new_writer() {
    let world = World::new();
    let db = world.db(41);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db).await;
    let segment = hot(&head);
    for (at, bytes) in [(1, b"a"), (2, b"b"), (3, b"c")] {
        w.send(Lsn(at), vec![rec(bytes)]).unwrap().await.unwrap();
    }
    // A beacon carries the signed commit index 3.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(w);
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let m = members(&segment);
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().commit,
        Lsn(3)
    );

    let sealer = world.log(2);
    let certificate = sealer.fence(&segment).await.unwrap();
    assert_eq!(certificate.end().map(|(end, _)| end), Some(Lsn(3)));
    assert_eq!(
        certificate
            .check(&segment, &*world.keepers.identities())
            .map(|(end, _, quorum)| (end, quorum)),
        Ok((Lsn(3), true))
    );
    let port = world.keepers.port(key(2), NodeId(2), cell(), pool());
    let Ok(SegReply::Records { seals, .. }) = port
        .call(
            m[0],
            SegRequest::Read {
                segment: segment.id,
                from: Lsn(1),
                max: 16,
            },
        )
        .await
    else {
        panic!("a read of the predecessor")
    };
    let seal_at = |p: u64| *seals.iter().find(|s| s.last == Lsn(p)).unwrap();
    let with_fence = |end: u64, seal: logkeeper_contract::BatchSeal, fence: FenceCertificate| {
        let mut genesis = hot(&head).genesis;
        genesis.base = Lsn(end + 1);
        genesis.nonce += 1;
        genesis.predecessor = Predecessor::Segment {
            id: segment.id,
            base: segment.genesis.base,
            end: Lsn(end),
            members: segment.genesis.members.clone(),
            chain: seal.chain,
            seal: Some(seal),
            fence,
            checkpoint: None,
        };
        genesis
    };
    let successor = |end: u64, seal| with_fence(end, seal, certificate.clone());
    // A buggy fencer's E = 1, below the certificate's max 3: refused.
    assert_eq!(
        sealer.admit(&successor(1, seal_at(1)), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // A forged keeper signature, or fewer than a quorum: refused.
    let mut forged = certificate.clone();
    let signature = &mut forged.replies[0].signature;
    let mut invalid = signature.signature().to_vec();
    invalid[0] ^= 1;
    *signature = logkeeper_contract::IdentitySignature::new(
        signature.chain().to_vec(),
        signature.scheme,
        invalid,
    )
    .unwrap();
    assert_eq!(
        sealer
            .admit(&with_fence(3, seal_at(3), forged), &segment)
            .await,
        Err(Refusal::InvalidFence)
    );
    // A reply signed by a key the cell CA never issued for that keeper.
    let mut impostor = certificate.clone();
    impostor.replies[0] = SignedFenced::sign(
        &logkeeper_testkit::TestIdentities::untrusted(impostor.replies[0].keeper, 9),
        segment.id,
        Lsn(3),
        seal_at(3).chain,
        impostor.replies[0].at_ms,
    )
    .unwrap();
    assert_eq!(
        sealer
            .admit(&with_fence(3, seal_at(3), impostor), &segment)
            .await,
        Err(Refusal::InvalidFence)
    );
    let mut minority = certificate.clone();
    minority.replies.truncate(1);
    assert_eq!(
        sealer
            .admit(&with_fence(3, seal_at(3), minority), &segment)
            .await,
        Err(Refusal::InvalidFence)
    );
    // Keepers that signed `accepted = 1` (they lost the tail): the
    // certificate admits E = 1, but the old writer signed commit 3.
    let lost_tail = FenceCertificate {
        replies: m[..2]
            .iter()
            .map(|k| {
                SignedFenced::sign(
                    &world.keepers.identities().issue(*k),
                    segment.id,
                    Lsn(1),
                    seal_at(1).chain,
                    1_000,
                )
                .unwrap()
            })
            .collect(),
    };
    assert_eq!(
        sealer
            .admit(&with_fence(1, seal_at(1), lost_tail), &segment)
            .await,
        Err(Refusal::Corrupted)
    );
    // E = 3 bound to the seal at 1: refused.
    let mut unbound = successor(3, seal_at(3));
    if let Predecessor::Segment { seal, .. } = &mut unbound.predecessor {
        *seal = Some(seal_at(1));
    }
    assert_eq!(
        sealer.admit(&unbound, &segment).await,
        Err(Refusal::Corrupted)
    );
    // The true end is admitted.
    assert_eq!(
        sealer.admit(&successor(3, seal_at(3)), &segment).await,
        Ok(())
    );
}
