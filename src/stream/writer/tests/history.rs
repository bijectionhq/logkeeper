//! History serving and salvage against durable keepers
//! (`writer-driven-endgame.md`, sections 4.7, 9 and 10.2): every `History`
//! method, proofs across a reconfiguration and a key rotation, lying keepers,
//! and salvage from a lone survivor.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use bytes::Bytes;
use journal_contract::{BoxFuture, Epoch, Identity, Journal, JournalError, Lsn, StreamId};
use journal_history::{
    Archive, Authority, Certificate, CertifiedLink, History, KeeperRef, Link, LinkKind, Member,
    Signer, Statement, sign_round,
};
use parking_lot::Mutex;
use sha2::{Digest as _, Sha256};
use tempfile::{TempDir, tempdir};

use crate::stream::{
    keeper::{self, Keeper, Limits, test_history, test_signer},
    wire::{
        Certified, Entry, KeeperId, LinkIndex, Reply, Request, Transport, TransportError,
        records_entries, test_anchor, test_genesis, test_member,
    },
    writer::Writer,
};

static CLIENT: LazyLock<Identity> =
    LazyLock::new(|| Identity::from_static("urn:logkeeper:client:history"));

const IDS: [KeeperId; 4] = [KeeperId(1), KeeperId(2), KeeperId(3), KeeperId(4)];
const E1: Epoch = Epoch(1);

/// Durable keepers behind a transport that can take keepers down and make
/// keepers lie about their leaves, paths and consistency roots.
struct Fleet {
    keepers: HashMap<KeeperId, Keeper>,
    down: Mutex<HashSet<KeeperId>>,
    lying: Mutex<HashSet<KeeperId>>,
    _directories: Vec<TempDir>,
}

impl Fleet {
    fn new(history: impl Fn(KeeperId) -> keeper::History) -> Arc<Self> {
        let directories: Vec<TempDir> = IDS.iter().map(|_| tempdir().unwrap()).collect();
        let keepers = IDS
            .iter()
            .zip(&directories)
            .map(|(&id, dir)| {
                let keeper = Keeper::open(dir.path(), id, Limits::default(), history(id)).unwrap();
                (id, keeper)
            })
            .collect();
        Arc::new(Self {
            keepers,
            down: Mutex::default(),
            lying: Mutex::default(),
            _directories: directories,
        })
    }

    fn down(&self, keeper: KeeperId) {
        self.down.lock().insert(keeper);
    }

    fn lie(&self, keepers: &[KeeperId]) {
        *self.lying.lock() = keepers.iter().copied().collect();
    }

    async fn send(&self, keeper: KeeperId, request: Request) -> Reply {
        self.call(keeper, request).await.unwrap()
    }

    /// The certified head `keeper` stored for `stream`, by size.
    async fn stored(&self, keeper: KeeperId, stream: StreamId) -> Option<u64> {
        match self
            .send(
                keeper,
                Request::Check {
                    stream,
                    epoch: Epoch(0),
                },
            )
            .await
        {
            Reply::Checked(view) => view
                .certified
                .as_ref()
                .and_then(|head| head.statement.head())
                .map(|head| head.size),
            _ => None,
        }
    }

    /// Wait until every keeper in `keepers` stored a certified head at `size`.
    async fn stores(&self, keepers: &[KeeperId], stream: StreamId, size: u64) {
        for _ in 0..1000 {
            let mut all = true;
            for &keeper in keepers {
                all &= self.stored(keeper, stream).await == Some(size);
            }
            if all {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the keepers never stored a certified head at {size}");
    }
}

impl Transport for Fleet {
    fn identity(&self) -> &Identity {
        &CLIENT
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            if self.down.lock().contains(&keeper) {
                return Err(TransportError::Unreachable);
            }
            let reply = self
                .keepers
                .get(&keeper)
                .ok_or(TransportError::Unreachable)?
                .call(&CLIENT, request)
                .await?;
            if !self.lying.lock().contains(&keeper) {
                return Ok(reply);
            }
            Ok(match reply {
                Reply::Leaves { mut leaves } => {
                    if let Some(leaf) = leaves.last_mut() {
                        leaf.payload_sha256[0] ^= 1;
                    }
                    Reply::Leaves { leaves }
                }
                Reply::Path { mut leaf, path } => {
                    leaf.payload_sha256[0] ^= 1;
                    Reply::Path { leaf, path }
                }
                Reply::Consistency { mut root, path } => {
                    root[0] ^= 1;
                    Reply::Consistency { root, path }
                }
                reply => reply,
            })
        })
    }
}

fn client(fleet: &Arc<Fleet>) -> Writer {
    Writer::new(fleet.clone(), IDS, test_anchor()).unwrap()
}

fn payload(at: u64) -> Bytes {
    Bytes::from(format!("record {at}"))
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// A stream on keepers 1, 2 and 3, sealed at epoch 1 with records `1..=size`.
async fn written(fleet: &Arc<Fleet>, writer: &Writer, nonce: u128, size: u64) -> StreamId {
    let genesis = test_genesis(nonce, [IDS[0], IDS[1], IDS[2]]);
    let stream = genesis.stream_id();
    writer.create(genesis).await.unwrap();
    for _ in 0..1000 {
        let mut created = true;
        for &id in &IDS[..3] {
            created &= matches!(
                fleet
                    .send(
                        id,
                        Request::Check {
                            stream,
                            epoch: Epoch(0)
                        }
                    )
                    .await,
                Reply::Checked(_)
            );
        }
        if created {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(writer.seal(stream, E1).await, Ok(Lsn(0)));
    for at in 1..=size {
        assert_eq!(
            writer.append(stream, E1, Lsn(at), vec![payload(at)]).await,
            Ok(Lsn(at))
        );
    }
    stream
}

#[tokio::test]
async fn every_history_method_proves_against_the_anchor() {
    let fleet = Fleet::new(test_history);
    let writer = client(&fleet);
    let stream = written(&fleet, &writer, 1, 5).await;
    let anchor = test_anchor();

    let early = writer.cut(stream, Lsn(2)).await.unwrap();
    assert_eq!(early.verify(&anchor), Ok(()));
    assert_eq!((early.stream(), early.end()), (stream, Lsn(2)));
    let cut = writer.cut(stream, Lsn(5)).await.unwrap();
    assert_eq!(cut.verify(&anchor), Ok(()));
    assert_eq!(
        writer.cut(stream, Lsn(6)).await,
        Err(JournalError::Conflict { head: Lsn(5) })
    );

    // A client that never wrote the stream proves from the heads keepers stored.
    fleet.stores(&IDS[..3], stream, 5).await;
    let observer = client(&fleet);
    let seen = observer.cut(stream, Lsn(5)).await.unwrap();
    assert!(seen.same_prefix(&cut));
    let inclusion = observer.inclusion(stream, Lsn(3), Lsn(5)).await.unwrap();
    let leaf = inclusion.verify(&anchor).unwrap();
    assert_eq!(leaf.payload_sha256, digest(&payload(3)));
    assert_eq!(leaf.writer_epoch, E1);
    assert_eq!(
        observer.inclusion(stream, Lsn(6), Lsn(5)).await,
        Err(JournalError::Conflict { head: Lsn(5) })
    );

    let consistency = observer
        .consistency(early.clone(), seen.clone())
        .await
        .unwrap();
    assert_eq!(consistency.verify(&anchor), Ok(()));
    assert_eq!(
        observer.consistency(seen.clone(), early.clone()).await,
        Err(JournalError::Conflict { head: Lsn(2) })
    );
    let mut forged = early.clone();
    forged.root[0] ^= 1;
    assert_eq!(
        observer.consistency(forged, seen.clone()).await,
        Err(JournalError::Corrupted)
    );

    let archive = observer.archive(stream, Lsn(5)).await.unwrap();
    assert_eq!(archive.verify(&anchor), Ok(()));
    assert_eq!(archive.tree.size(), 5);
    assert_eq!(
        archive
            .inclusion(Lsn(4))
            .unwrap()
            .verify(&anchor)
            .map(|leaf| leaf.payload_sha256),
        Ok(digest(&payload(4)))
    );
    let mut framed = Vec::new();
    archive.write_to(&mut framed).unwrap();
    assert_eq!(Archive::read_from(&mut framed.as_slice()).unwrap(), archive);

    // Every member stored the head; salvage works while they are all up too.
    let survivors = observer.survivors(stream).await.unwrap();
    assert_eq!(survivors.len(), 3);
    for survivor in &survivors {
        assert_eq!(survivor.cut().verify(&anchor), Ok(()));
        assert_eq!(survivor.cut().end(), Lsn(5));
    }
    let page = observer
        .salvage_read(&survivors[0], Lsn(2), 2)
        .await
        .unwrap();
    assert_eq!(
        page.records,
        vec![(Lsn(2), payload(2)), (Lsn(3), payload(3))]
    );
    assert_eq!(page.head, Lsn(5));
    let salvaged = observer.salvage_archive(&survivors[0]).await.unwrap();
    assert_eq!(salvaged.verify(&anchor), Ok(()));
    assert!(salvaged.cut.same_prefix(&archive.cut));
}

#[tokio::test]
async fn lying_keepers_give_corrupted_proofs() {
    let fleet = Fleet::new(test_history);
    let writer = client(&fleet);
    let stream = written(&fleet, &writer, 2, 3).await;
    fleet.stores(&IDS[..3], stream, 3).await;
    let anchor = test_anchor();

    // One liar: the proof comes from an honest member.
    fleet.lie(&IDS[..1]);
    let observer = client(&fleet);
    assert_eq!(
        observer
            .archive(stream, Lsn(3))
            .await
            .map(|a| a.verify(&anchor)),
        Ok(Ok(()))
    );
    assert!(observer.inclusion(stream, Lsn(2), Lsn(3)).await.is_ok());

    // Every holder lies: nothing they serve verifies.
    fleet.lie(&IDS);
    let survivor = observer.survivors(stream).await.unwrap().remove(0);
    assert_eq!(
        observer.archive(stream, Lsn(3)).await.err(),
        Some(JournalError::Corrupted)
    );
    assert_eq!(
        observer.inclusion(stream, Lsn(2), Lsn(3)).await.err(),
        Some(JournalError::Corrupted)
    );
    assert_eq!(
        observer.cut(stream, Lsn(1)).await.err(),
        Some(JournalError::Corrupted),
        "a lying consistency root"
    );
    assert_eq!(
        observer.salvage_archive(&survivor).await.err(),
        Some(JournalError::Corrupted)
    );
    // A cut at a certified size needs nothing a keeper could lie about.
    assert!(observer.cut(stream, Lsn(3)).await.is_ok());
}

#[tokio::test]
async fn a_lone_survivor_serves_salvage_after_two_keepers_are_lost() {
    let fleet = Fleet::new(test_history);
    let writer = client(&fleet);
    let stream = written(&fleet, &writer, 3, 4).await;
    fleet.stores(&IDS[2..3], stream, 4).await;
    fleet.down(IDS[0]);
    fleet.down(IDS[1]);
    drop(writer);

    let rescuer = client(&fleet);
    let survivors = rescuer.survivors(stream).await.unwrap();
    assert_eq!(survivors.len(), 1);
    let survivor = &survivors[0];
    assert_eq!(survivor.keeper(), KeeperRef::new(IDS[2]));
    assert_eq!(survivor.cut().end(), Lsn(4));
    assert_eq!(survivor.cut().verify(&test_anchor()), Ok(()));

    let page = rescuer.salvage_read(survivor, Lsn(1), 100).await.unwrap();
    assert_eq!(page.head, Lsn(4));
    assert_eq!(
        page.records,
        (1..=4).map(|at| (Lsn(at), payload(at))).collect::<Vec<_>>()
    );
    let archive = rescuer.salvage_archive(survivor).await.unwrap();
    // The framed archive verifies offline against the anchor alone, and each
    // salvaged record matches its leaf.
    let mut framed = Vec::new();
    archive.write_to(&mut framed).unwrap();
    let archive = Archive::read_from(&mut framed.as_slice()).unwrap();
    assert_eq!(archive.verify(&test_anchor()), Ok(()));
    for (at, record) in &page.records {
        let leaf = archive.tree.leaf(*at).unwrap().unwrap();
        assert_eq!(leaf.payload_sha256, digest(record));
    }
}

#[tokio::test]
async fn a_head_share_certifies_only_the_published_prefix() {
    let fleet = Fleet::new(test_history);
    let writer = client(&fleet);
    let stream = written(&fleet, &writer, 18, 1).await;
    let keeper = IDS[0];
    let append = fleet
        .send(
            keeper,
            Request::Append {
                stream,
                epoch: E1,
                at: Lsn(2),
                entries: records_entries(vec![payload(2)]),
                head: Lsn(1),
                chain_head: LinkIndex(1),
                certified: None,
            },
        )
        .await;
    assert!(matches!(append, Reply::Appended { tail: Lsn(2), .. }));
    let Reply::HeadShare(certificate) = fleet.send(keeper, Request::HeadShare { stream }).await
    else {
        panic!("the keeper has a published head");
    };
    assert_eq!(certificate.statement.head().unwrap().size, 1);
    let [share] = certificate.shares.as_slice() else {
        panic!("one share from one keeper");
    };
    assert_eq!(share.keeper, keeper);
    assert_eq!(
        share.verify(&certificate.statement, &test_member(keeper).key),
        Ok(())
    );
}

#[tokio::test]
async fn a_salvage_read_and_archive_keep_the_discovered_cut_after_a_new_certificate() {
    let fleet = Fleet::new(test_history);
    let writer = client(&fleet);
    let stream = written(&fleet, &writer, 17, 2).await;
    fleet.stores(&IDS[..3], stream, 2).await;
    let observer = client(&fleet);
    let survivor = observer.survivors(stream).await.unwrap().remove(0);

    let first = observer.salvage_read(&survivor, Lsn(1), 1).await.unwrap();
    assert_eq!(
        (first.head, first.records),
        (Lsn(2), vec![(Lsn(1), payload(1))])
    );
    assert_eq!(
        writer.append(stream, E1, Lsn(3), vec![payload(3)]).await,
        Ok(Lsn(3))
    );
    fleet.stores(&IDS[..3], stream, 3).await;
    assert_eq!(
        observer.survivors(stream).await.unwrap()[0].cut().end(),
        Lsn(3)
    );

    let second = observer.salvage_read(&survivor, Lsn(2), 100).await.unwrap();
    assert_eq!(
        (second.head, second.records),
        (Lsn(2), vec![(Lsn(2), payload(2))])
    );
    let archive = observer.salvage_archive(&survivor).await.unwrap();
    assert!(archive.cut.same_prefix(survivor.cut()));
    assert_eq!(archive.tree.size(), 2);
    assert_eq!(archive.verify(&test_anchor()), Ok(()));
}

#[tokio::test]
async fn a_salvage_cut_is_within_one_certify_interval_of_the_last_commit() {
    const INTERVAL: Duration = Duration::from_millis(250);
    let fleet = Fleet::new(test_history);
    let writer = client(&fleet).with_certify_interval(INTERVAL);
    let stream = written(&fleet, &writer, 4, 3).await;
    let committed = Instant::now();
    // The trailing piggyback brings every member the head of the last commit.
    fleet.stores(&IDS[..3], stream, 3).await;
    let elapsed = committed.elapsed();
    assert!(
        elapsed < INTERVAL * 2,
        "the last commit took {elapsed:?} to reach the survivors' certified heads"
    );
    fleet.down(IDS[0]);
    fleet.down(IDS[1]);
    let survivors = client(&fleet).survivors(stream).await.unwrap();
    assert_eq!(survivors.len(), 1);
    assert_eq!(
        survivors[0].cut().end(),
        Lsn(3),
        "the salvage cut reaches the last commit"
    );
}

/// A raw proposer over the durable keepers, for the chain changes no writer
/// makes yet (P6): it appends and publishes entries, and assembles certified
/// heads from the shares the publications return.
struct Proposer {
    fleet: Arc<Fleet>,
    stream: StreamId,
    tail: u64,
    head: u64,
    chain_head: u64,
    links: Vec<Link>,
}

impl Proposer {
    async fn send_all(&self, keepers: &[KeeperId], request: Request) -> Vec<Reply> {
        let mut replies = Vec::new();
        for &keeper in keepers {
            replies.push(self.fleet.send(keeper, request.clone()).await);
        }
        replies
    }

    fn previous(&self) -> [u8; 32] {
        match self.links.last() {
            Some(link) => link.digest(),
            None => digest(test_genesis(5, [IDS[0], IDS[1], IDS[2]]).as_bytes()),
        }
    }

    fn link(&self, kind: LinkKind) -> Link {
        Link {
            stream: self.stream,
            index: LinkIndex(self.links.len() as u64 + 1),
            previous: self.previous(),
            epoch: E1,
            at: Lsn(self.tail),
            kind,
        }
    }

    async fn append(&mut self, keepers: &[KeeperId], entries: Vec<Entry>) {
        let records: u64 = entries
            .iter()
            .map(|entry| match entry {
                Entry::Records(records) => records.len() as u64,
                _ => 0,
            })
            .sum();
        for entry in &entries {
            if let Entry::Link(link) = entry {
                self.links.push(link.clone());
            }
        }
        let request = Request::Append {
            stream: self.stream,
            epoch: E1,
            at: Lsn(self.tail + 1),
            entries,
            head: Lsn(self.head),
            chain_head: LinkIndex(self.chain_head),
            certified: None,
        };
        for reply in self.send_all(keepers, request).await {
            assert!(matches!(reply, Reply::Appended { .. }), "{reply:?}");
        }
        self.tail += records;
    }

    /// Publish the tail and every link, and piggyback the head certificate
    /// that two of `keepers`' publication shares make.
    async fn publish(&mut self, keepers: &[KeeperId]) {
        self.head = self.tail;
        self.chain_head = self.links.len() as u64;
        let request = Request::Append {
            stream: self.stream,
            epoch: E1,
            at: Lsn(self.tail + 1),
            entries: Vec::new(),
            head: Lsn(self.head),
            chain_head: LinkIndex(self.chain_head),
            certified: None,
        };
        let mut statement = None;
        let mut shares = Vec::new();
        for reply in self.send_all(keepers, request.clone()).await {
            let Reply::Appended { shares: signed, .. } = reply else {
                panic!("a publication was refused: {reply:?}");
            };
            for certificate in signed {
                if let Statement::Head(head) = &certificate.statement
                    && head.size == self.head
                {
                    statement = Some(certificate.statement.clone());
                    shares.extend(certificate.shares);
                }
            }
        }
        shares.truncate(2);
        let head = Certificate {
            statement: statement.expect("the publication signs its head"),
            shares,
        };
        let mut piggyback = request;
        if let Request::Append { certified, .. } = &mut piggyback {
            *certified = Some(Certified {
                head,
                links: Vec::new(),
            });
        }
        for reply in self.send_all(keepers, piggyback).await {
            assert!(matches!(reply, Reply::Appended { .. }), "{reply:?}");
        }
    }
}

/// An admission of `member` after `previous`, signed with `signer`.
fn admission(previous: [u8; 32], member: Member, signer: &Signer) -> journal_history::Share {
    sign_round(
        signer,
        member.keeper,
        &[Statement::Admission { previous, member }],
    )
    .remove(0)
}

/// Proofs cross a reconfiguration that brings keeper 4 in for keeper 3, and a
/// key rotation of keeper 1, with no rule beyond the chain's: heads under
/// each link verify with that link's ensemble and keys, and consistency and
/// inclusion proofs span all three. Every link carries only the shares the
/// keepers kept when they committed it.
#[tokio::test]
async fn proofs_cross_a_reconfiguration_and_a_key_rotation() {
    let rotated = Signer::from_seed(&[9; 32]);
    let fleet = Fleet::new(|id| {
        let mut signers = vec![test_signer(id)];
        if id == IDS[0] {
            signers.push(Signer::from_seed(&[9; 32]));
        }
        keeper::History::new(signers, None).unwrap()
    });
    let genesis = test_genesis(5, [IDS[0], IDS[1], IDS[2]]);
    let stream = genesis.stream_id();
    let ensemble = [IDS[0], IDS[1], IDS[2]];
    for &id in &ensemble {
        assert_eq!(
            fleet
                .send(
                    id,
                    Request::Create {
                        genesis: genesis.clone(),
                        roster: Vec::new(),
                    }
                )
                .await,
            Reply::Created
        );
    }
    let seal = |chain_head: u64| Request::Seal {
        stream,
        epoch: E1,
        proposal: 7,
        chain_head: LinkIndex(chain_head),
        certified: None,
    };
    let sync = |entries: Vec<Entry>, head: u64, chain_head: u64| Request::Sync {
        stream,
        epoch: E1,
        floor: Lsn(1),
        bookmark: None,
        replay: None,
        from: Lsn(1),
        entries,
        leaves: Vec::new(),
        head: Lsn(head),
        chain_head: LinkIndex(chain_head),
        complete: true,
        certified: None,
    };
    for &id in &ensemble {
        assert!(matches!(
            fleet.send(id, seal(0)).await,
            Reply::Sealed { .. }
        ));
        assert!(matches!(
            fleet.send(id, sync(Vec::new(), 0, 0)).await,
            Reply::Synced { .. }
        ));
    }
    let mut proposer = Proposer {
        fleet: fleet.clone(),
        stream,
        tail: 0,
        head: 0,
        chain_head: 0,
        links: Vec::new(),
    };
    let records = |from: u64, to: u64| Entry::Records((from..=to).map(payload).collect());
    let identity = CLIENT.clone();
    let first = proposer.link(LinkKind::Seal {
        proposal: 7,
        identity,
    });
    proposer
        .append(&ensemble, vec![Entry::Link(first.clone()), records(1, 2)])
        .await;
    proposer.publish(&ensemble).await;
    let observer = client(&fleet);
    let anchor = test_anchor();
    let before = observer.cut(stream, Lsn(2)).await.unwrap();
    assert_eq!(before.head.statement.head().unwrap().link, LinkIndex(1));

    // Keeper 4 joins as a learner, catches up and admits itself; the
    // reconfiguration puts it in keeper 3's slot.
    let joiner = test_member(IDS[3]);
    let authority = Authority {
        journal: Vec::new(),
        genesis: genesis.clone(),
        links: vec![certified(&fleet, stream, 1).await],
    };
    assert_eq!(
        fleet
            .send(IDS[3], Request::Join { stream, authority })
            .await,
        Reply::Joined
    );
    assert!(matches!(
        fleet.send(IDS[3], seal(1)).await,
        Reply::Sealed { .. }
    ));
    assert!(matches!(
        fleet
            .send(
                IDS[3],
                sync(vec![Entry::Link(first.clone()), records(1, 2)], 2, 1)
            )
            .await,
        Reply::Synced {
            admission: Some(_),
            ..
        }
    ));
    let moved = proposer.link(LinkKind::Reconfigure {
        slot: 2,
        member: joiner,
        admission: admission(first.digest(), joiner, &test_signer(IDS[3])),
    });
    let all = [IDS[0], IDS[1], IDS[2], IDS[3]];
    proposer
        .append(&all, vec![Entry::Link(moved.clone())])
        .await;
    let after = [IDS[0], IDS[1], IDS[3]];
    proposer.append(&after, vec![records(3, 4)]).await;
    proposer.publish(&after).await;
    let middle = observer.cut(stream, Lsn(4)).await.unwrap();
    assert_eq!(middle.head.statement.head().unwrap().link, LinkIndex(2));

    // Keeper 1 rotates its key: a reconfiguration that keeps the keeper.
    let renewed = Member {
        key: rotated.public_key(),
        ..test_member(IDS[0])
    };
    let rotation = proposer.link(LinkKind::Reconfigure {
        slot: 0,
        member: renewed,
        admission: admission(moved.digest(), renewed, &rotated),
    });
    proposer
        .append(&after, vec![Entry::Link(rotation), records(5, 5)])
        .await;
    proposer.publish(&after).await;
    let later = observer.cut(stream, Lsn(5)).await.unwrap();
    let head = later.head.statement.head().unwrap();
    assert_eq!(head.link, LinkIndex(3));
    let chain = later.verified(&anchor).unwrap();
    assert_eq!(
        chain.checkpoint().ensemble,
        [renewed, test_member(IDS[1]), joiner]
    );

    for cut in [&before, &middle, &later] {
        assert_eq!(cut.verify(&anchor), Ok(()));
    }
    for (earlier, cut) in [(&before, &middle), (&middle, &later), (&before, &later)] {
        let proof = observer
            .consistency(earlier.clone(), cut.clone())
            .await
            .unwrap();
        assert_eq!(proof.verify(&anchor), Ok(()));
    }
    let inclusion = observer.inclusion(stream, Lsn(1), Lsn(5)).await.unwrap();
    assert_eq!(
        inclusion.verify(&anchor).map(|leaf| leaf.payload_sha256),
        Ok(digest(&payload(1)))
    );
    let archive = observer.archive(stream, Lsn(5)).await.unwrap();
    assert_eq!(archive.verify(&anchor), Ok(()));
    // The joiner holds the whole history, so it alone serves a verified archive.
    let survivors = observer.survivors(stream).await.unwrap();
    let joined = survivors
        .iter()
        .find(|survivor| survivor.keeper() == KeeperRef::new(IDS[3]))
        .expect("the joiner stored the head");
    let salvaged = observer.salvage_archive(joined).await.unwrap();
    assert!(salvaged.cut.same_prefix(&archive.cut));
}

/// Link `index` of `stream` with the shares two members kept for it.
async fn certified(fleet: &Fleet, stream: StreamId, index: u64) -> CertifiedLink {
    let mut merged: Option<CertifiedLink> = None;
    for &id in &IDS[..3] {
        let Reply::Chain { links, .. } = fleet
            .send(
                id,
                Request::Chain {
                    stream,
                    from: LinkIndex(0),
                },
            )
            .await
        else {
            continue;
        };
        let link = links[index as usize - 1].clone();
        match &mut merged {
            Some(held) => held.shares.extend(link.shares),
            None => merged = Some(link),
        }
    }
    let mut link = merged.unwrap();
    link.shares.truncate(2);
    link
}
