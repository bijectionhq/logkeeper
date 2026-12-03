//! Independent disk witnesses for the scheduled recovery quorums.

use bytes::Bytes;
use journal_history::Leaf;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Network, STREAM};
use crate::stream::wire::{Epoch, KeeperId, Lsn, StreamId};

use std::{future::pending, sync::Arc, time::Duration};

use crate::stream::{
    kwire::{KReply, KRequest, Reply, Request, Transport, TransportError},
    testing::next::Cluster,
    writer::session::{NetworkAuthority, Writer},
};
use journal_contract::BoxFuture;
use journal_history::{
    attest::Authority,
    kernel::{Entry, IdentityId},
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Converged,
    Unrecoverable,
    Timeout,
}

#[derive(Debug, Serialize)]
pub(super) struct Witness {
    /// Members of the current ensemble whose media independently reopened.
    pub members: Vec<u128>,
    /// The expected acknowledged records and exact physical holders.
    pub records: Vec<Record>,
}

#[derive(Debug, Serialize)]
pub(super) struct Record {
    position: u64,
    payload_sha256: String,
    holders: Vec<u128>,
}

impl Witness {
    pub(super) fn observe(network: &Network, voters: &[KeeperId], acked: &[(Lsn, Bytes)]) -> Self {
        let positions: Vec<_> = acked.iter().map(|(at, _)| *at).collect();
        let mut witness = Self {
            members: Vec::new(),
            records: acked
                .iter()
                .map(|(position, bytes)| Record {
                    position: position.0,
                    payload_sha256: format!("{:x}", Sha256::digest(bytes)),
                    holders: Vec::new(),
                })
                .collect(),
        };
        for &keeper in voters {
            assert!(
                !witness.members.contains(&keeper.0),
                "duplicate authority in the witness"
            );
            let Some(leaves) = network.audit_offline(keeper, *STREAM, &positions).unwrap() else {
                continue;
            };
            witness.members.push(keeper.0);
            for (record, leaf) in witness.records.iter_mut().zip(leaves) {
                if let Some(leaf) = leaf {
                    assert!(
                        record.matches(&leaf),
                        "offline audit found another record: {record:?}, {leaf:?}"
                    );
                    record.holders.push(keeper.0);
                }
            }
        }
        witness
    }

    pub(super) fn recoverable(&self) -> bool {
        self.members.len() >= journal_history::CERTIFICATE_SIGNERS
            && self.records.iter().all(|record| !record.holders.is_empty())
    }

    pub(super) fn restored(&self) -> bool {
        self.members.len() >= journal_history::CERTIFICATE_SIGNERS
            && self
                .records
                .iter()
                .all(|record| record.holders.len() >= journal_history::CERTIFICATE_SIGNERS)
    }

    pub(super) fn lost_acknowledged_record(&self) -> bool {
        self.records.iter().any(|record| record.holders.is_empty())
    }
}

impl Record {
    fn matches(&self, leaf: &Leaf) -> bool {
        leaf.stream == *STREAM
            && leaf.at.0 == self.position
            && leaf.valid()
            && self.payload_sha256
                == leaf
                    .payload_sha256
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
    }
}

#[test]
fn a_mutated_offline_leaf_cannot_satisfy_an_acknowledged_record() {
    let payload_sha256: [u8; 32] = Sha256::digest(b"acknowledged").into();
    let record = Record {
        position: 4,
        payload_sha256: format!("{:x}", Sha256::digest(b"acknowledged")),
        holders: vec![1],
    };
    let leaf = Leaf {
        stream: *STREAM,
        at: Lsn(4),
        writer_epoch: Epoch(1),
        payload_sha256,
        timing: None,
    };
    assert!(record.matches(&leaf));
    let different = Leaf {
        payload_sha256: Sha256::digest(b"different").into(),
        ..leaf
    };
    assert!(!record.matches(&different));
    assert!(!record.matches(&Leaf { at: Lsn(5), ..leaf }));
}

#[test]
fn losing_the_only_two_durable_voters_cannot_publish_a_recovery() {
    use super::{
        E1, E2, History, NEW, OLD, SEED_BUDGET, STREAM_GENESIS,
        network::{ENSEMBLE, sleep},
        payload, simulation_runtime, stream_network, writer,
    };
    use journal_contract::{JournalError, conformance::history::Op};

    let seed = 120;
    let status = simulation_runtime(seed).block_on(async {
        tokio::time::timeout(SEED_BUDGET, async {
            let network = stream_network(seed);
            let history = History::new(&network);
            let original = writer(&network, &OLD, ENSEMBLE);
            let successor = writer(&network, &NEW, ENSEMBLE);
            history
                .call(&original, &OLD, Op::Create(STREAM_GENESIS.clone()))
                .await
                .unwrap();
            sleep(25).await;
            history.call(&original, &OLD, Op::Seal(E1)).await.unwrap();
            sleep(25).await;
            network.isolate(Some(ENSEMBLE[2]));
            assert!(
                history
                    .call(
                        &original,
                        &OLD,
                        Op::Append(E1, Lsn(1), vec![payload(seed, 1)])
                    )
                    .await
                    .is_ok()
            );
            sleep(30).await;
            let before = Witness::observe(&network, &ENSEMBLE, &history.acknowledged());
            assert!(
                before.restored(),
                "the boundary starts with an acknowledged quorum: {before:?}"
            );
            network.lose_disk(ENSEMBLE[0]);
            network.lose_disk(ENSEMBLE[1]);
            network.isolate(None);
            let after = Witness::observe(&network, &ENSEMBLE, &history.acknowledged());
            assert!(
                !after.recoverable() && after.lost_acknowledged_record(),
                "the boundary must witness loss: {after:?}"
            );
            assert!(matches!(
                history.call(&successor, &NEW, Op::Seal(E2)).await,
                Err(JournalError::Unavailable | JournalError::Corrupted)
            ));
            assert!(matches!(
                history
                    .call(
                        &successor,
                        &NEW,
                        Op::Append(E2, Lsn(1), vec![payload(seed, 2)])
                    )
                    .await,
                Err(JournalError::Unavailable
                    | JournalError::Corrupted
                    | JournalError::Fenced { .. })
            ));
            history.check(seed);
            Outcome::Unrecoverable
        })
        .await
        .unwrap_or(Outcome::Timeout)
    });
    assert_eq!(status, Outcome::Unrecoverable);
}

async fn next_ballot_and_tail(
    transport: &dyn crate::stream::kwire::Transport,
    keeper: KeeperId,
    stream: crate::stream::wire::StreamId,
) -> (journal_history::kernel::Ballot, u64, u64, Lsn) {
    use crate::stream::kwire::{KReply, KRequest, Reply, Request};
    let observed = transport
        .call(
            keeper,
            Request::kernel(
                stream,
                KRequest::Observe {
                    b: None,
                    after_link: journal_history::LinkIndex(0),
                },
            ),
        )
        .await
        .unwrap();
    let Reply::Kernel {
        kernel:
            KReply::Observed {
                promised: Some(ballot),
                len,
                cut,
                floor,
                ..
            },
        ..
    } = observed
    else {
        panic!("keeper did not report its ballot and tail: {observed:?}");
    };
    (ballot, len, cut, floor)
}

async fn next_minority_append(
    history: &super::NextHistory,
    transport: &dyn crate::stream::kwire::Transport,
    keeper: KeeperId,
    payload: Bytes,
) {
    use crate::stream::kwire::{KReply, KRequest, Record, Reply, Request};
    use journal_contract::{
        next::{JournalError, Tenure},
        spec::Mut,
    };
    use journal_history::kernel::Entry;

    let invocation = history.calls.begin();
    let (b, len, cut, floor) = next_ballot_and_tail(transport, keeper, history.stream).await;
    assert_eq!(b.epoch, 1);
    let response = transport
        .call(
            keeper,
            Request::kernel(
                history.stream,
                KRequest::Accept {
                    b,
                    start: len,
                    entries: vec![Entry::Record(Record::Payload(payload.clone()))],
                    cut,
                    floor,
                },
            ),
        )
        .await
        .unwrap();
    assert!(
        matches!(response, Reply::Kernel { kernel: KReply::Accepted { len: tail }, .. } if tail == len + 1)
    );
    history.calls.finish(
        history.stream,
        invocation,
        super::next_session(1),
        Tenure::Writer,
        Mut::Append(Epoch(1), Lsn(1), vec![payload]).into(),
        Err(JournalError::Unavailable),
    );
}

async fn next_promises(
    history: &super::NextHistory,
    transport: &dyn crate::stream::kwire::Transport,
    keepers: &[KeeperId],
    epoch: Epoch,
) {
    use crate::stream::kwire::{KReply, KRequest, Reply, Request};
    use journal_contract::{
        next::{Guard, JournalError, Tenure},
        spec::Mut,
    };
    use journal_history::kernel::Ballot;

    let invocation = history.calls.begin();
    let proposal = u128::from(epoch.0);
    let b = Ballot {
        epoch: epoch.0,
        proposal,
        identity: transport.identity_id(),
        tenure: Tenure::Writer,
    };
    for &keeper in keepers {
        let reply = transport
            .call(
                keeper,
                Request::kernel(
                    history.stream,
                    KRequest::Promise {
                        b,
                        guard: Guard::None,
                    },
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            reply,
            Reply::Kernel {
                kernel: KReply::Promised { .. },
                ..
            }
        ));
    }
    history.calls.finish(
        history.stream,
        invocation,
        super::next_session(proposal),
        Tenure::Writer,
        Mut::Seal(epoch, Guard::None).into(),
        Err(JournalError::Unavailable),
    );
}

#[tokio::test]
async fn control_nc_w1() {
    use super::{NEXT_LIMITS, NEXT_WRITERS, next_options};
    use crate::stream::testing::next::Cluster;
    use journal_contract::{
        next::{Guard, Journal, JournalError, Mode, Tenure},
        spec::{Mut, Obs, Value as NextValue},
    };

    let mut cluster = Cluster::in_memory(next_options(5)).await.unwrap();
    let writer = cluster.journal(NEXT_WRITERS[0]).unwrap();
    let candidate = cluster.journal(NEXT_WRITERS[2]).unwrap();
    let history = super::NextHistory::create(&writer, cluster.genesis(11)).await;
    assert_eq!(
        history
            .call(&writer, 1, Mut::Seal(Epoch(1), Guard::None))
            .await,
        Ok(NextValue::Position(Lsn(0))),
    );
    assert!(matches!(
        history
            .call(&candidate, 2, Obs::Head(Mode::Acknowledged))
            .await,
        Ok(NextValue::View(_))
    ));
    let [k1, k2, k3]: [KeeperId; 3] = cluster.keepers().try_into().unwrap();
    let challenger = cluster.transport(NEXT_WRITERS[1]).unwrap();
    next_promises(&history, &*challenger, &[k1], Epoch(3)).await;
    cluster.partition(NEXT_WRITERS[2], k2);
    cluster.partition(NEXT_WRITERS[2], k3);
    let invocation = history.calls.begin();
    let result = candidate.seal(history.stream, Epoch(2), Guard::None).await;
    let false_fence = Err(JournalError::Fenced {
        current: Epoch(3),
        tenure: Tenure::Writer,
    });
    let recorded = if std::env::var("LOGKEEPER_CONTRACT_WRITER_MUTANT").as_deref() == Ok("W1") {
        assert_eq!(result, false_fence);
        result
    } else {
        assert_eq!(result, Err(JournalError::Unavailable));
        false_fence
    };
    history.calls.finish(
        history.stream,
        invocation,
        super::next_session(2),
        Tenure::Writer,
        Mut::Seal(Epoch(2), Guard::None).into(),
        recorded.map(NextValue::Position),
    );
    cluster.heal();
    cluster.partition(NEXT_WRITERS[2], k1);
    // A later successful lower epoch rules out the earlier definite fence.
    assert_eq!(
        history
            .call(&candidate, 2, Mut::Seal(Epoch(2), Guard::None))
            .await,
        Ok(NextValue::Position(Lsn(0))),
    );
    history
        .calls
        .check_rejected("NC.W1 minority fence", NEXT_LIMITS);
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_nc_w2() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::{NEXT_LIMITS, NEXT_WRITERS, next_options};
    use crate::stream::{
        kwire::{KReply, KRequest, Reply, Request, Transport, TransportError},
        testing::next::Cluster,
        writer::session::Writer,
    };
    use journal_contract::{
        BoxFuture,
        next::{Guard, Mode, Reader, Tenure},
        spec::{Mut, Obs, Value as NextValue},
    };
    use journal_history::kernel::IdentityId;
    use tokio::sync::watch;

    struct FirstObservation {
        transport: Arc<dyn Transport>,
        first: KeeperId,
        armed: AtomicBool,
        answered: watch::Sender<bool>,
    }

    impl Transport for FirstObservation {
        fn identity_id(&self) -> IdentityId {
            self.transport.identity_id()
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            Box::pin(async move {
                let ordered = self.armed.load(Ordering::Relaxed)
                    && matches!(
                        &request,
                        Request::Kernel {
                            kernel: KRequest::Observe { b: Some(_), .. },
                            ..
                        }
                    );
                if ordered && keeper != self.first {
                    let mut answered = self.answered.subscribe();
                    answered.wait_for(|ready| *ready).await.unwrap();
                }
                let result = self.transport.call(keeper, request).await;
                if ordered && keeper == self.first {
                    assert!(matches!(
                        &result,
                        Ok(Reply::Kernel {
                            kernel: KReply::Observed { .. },
                            ..
                        })
                    ));
                    self.answered.send_replace(true);
                }
                result
            })
        }
    }

    let mut cluster = Cluster::in_memory(next_options(6)).await.unwrap();
    let [k1, _, _]: [KeeperId; 3] = cluster.keepers().try_into().unwrap();
    let network = Arc::new(FirstObservation {
        transport: cluster.transport(NEXT_WRITERS[0]).unwrap(),
        first: k1,
        armed: AtomicBool::new(false),
        answered: watch::channel(false).0,
    });
    let writer = Writer::from_keepers(
        network.clone(),
        Arc::new(cluster.anchor().clone()),
        cluster.keepers(),
    );
    let successor = cluster.journal(NEXT_WRITERS[2]).unwrap();
    let history = super::NextHistory::create(&writer, cluster.genesis(12)).await;
    assert_eq!(
        history
            .call(&writer, 1, Mut::Seal(Epoch(1), Guard::None))
            .await,
        Ok(NextValue::Position(Lsn(0))),
    );
    next_minority_append(&history, &*network, k1, Bytes::new()).await;
    let (_, accepted, chosen, _) = next_ballot_and_tail(&*network, k1, history.stream).await;
    assert_eq!(accepted, chosen + 1);
    // Keep the accepted tail outside the confirming ballot. Deliver its
    // sample before the other two keepers confirm the original prefix.
    let challenger = cluster.transport(NEXT_WRITERS[1]).unwrap();
    next_promises(&history, &*challenger, &[k1], Epoch(2)).await;
    network.armed.store(true, Ordering::Relaxed);

    let invocation = history.calls.begin();
    let mut view = writer
        .head(history.stream, Mode::Linearizable)
        .await
        .unwrap();
    network.armed.store(false, Ordering::Relaxed);
    if std::env::var("LOGKEEPER_CONTRACT_WRITER_MUTANT").as_deref() == Ok("W2") {
        assert_eq!(view.head, Lsn(1));
    } else {
        assert_eq!(view.head, Lsn(0));
        view.head = Lsn(accepted - chosen);
    }
    history.calls.finish(
        history.stream,
        invocation,
        super::next_session(1),
        Tenure::Writer,
        Obs::Head(Mode::Linearizable).into(),
        Ok(NextValue::View(view)),
    );

    cluster.heal();
    cluster.partition(NEXT_WRITERS[2], k1);
    assert_eq!(
        history
            .call(&successor, 3, Mut::Seal(Epoch(3), Guard::None))
            .await,
        Ok(NextValue::Position(Lsn(0))),
    );
    history
        .calls
        .check_rejected("NC.W2 unconfirmed local tail", NEXT_LIMITS);
    cluster.shutdown().await.unwrap();
}

#[derive(Clone, Copy)]
enum AcceptDelivery {
    Normal,
    CancelAfterAccept(KeeperId),
    LoseAcceptReplies,
    WitnessFence,
}

struct AcceptTransport {
    transport: Arc<dyn Transport>,
    delivery: AcceptDelivery,
    witness: watch::Sender<Option<KeeperId>>,
}

impl Transport for AcceptTransport {
    fn identity_id(&self) -> IdentityId {
        self.transport.identity_id()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let has_records = matches!(
                &request,
                Request::Kernel {
                    kernel: KRequest::Accept { entries, .. },
                    ..
                } if entries.iter().any(|entry| matches!(entry, Entry::Record(_)))
            );
            if !has_records || matches!(self.delivery, AcceptDelivery::Normal) {
                return self.transport.call(keeper, request).await;
            }
            // During cancellation only one keeper receives the records.
            if matches!(self.delivery, AcceptDelivery::CancelAfterAccept(first) if keeper != first)
            {
                return pending().await;
            }
            let reply = self.transport.call(keeper, request).await;
            let witnessed = match self.delivery {
                AcceptDelivery::WitnessFence => matches!(
                    reply,
                    Ok(Reply::Kernel {
                        kernel: KReply::Fenced { promised: Some(_) },
                        ..
                    })
                ),
                _ => matches!(
                    reply,
                    Ok(Reply::Kernel {
                        kernel: KReply::Accepted { .. },
                        ..
                    })
                ),
            };
            if !witnessed {
                return reply;
            }
            self.witness.send_replace(Some(keeper));
            match self.delivery {
                AcceptDelivery::CancelAfterAccept(_) => pending().await,
                AcceptDelivery::LoseAcceptReplies => Err(TransportError::TimedOut),
                _ => reply,
            }
        })
    }
}

fn next_writer_with_accept_delivery(
    cluster: &Cluster,
    delivery: AcceptDelivery,
) -> (Writer, watch::Receiver<Option<KeeperId>>) {
    let (witness, received) = watch::channel(None);
    let transport = Arc::new(AcceptTransport {
        transport: cluster.transport(super::NEXT_WRITERS[0]).unwrap(),
        delivery,
        witness,
    });
    let keepers = cluster.keepers();
    let anchor = Arc::new(cluster.anchor().clone());
    let proofs = Arc::new(NetworkAuthority::new(
        anchor.clone(),
        transport,
        move || keepers.clone(),
    ));
    let writer = Writer::with_proposal(
        proofs.clone(),
        anchor,
        proofs,
        super::next_session(1).proposal,
    );
    (writer, received)
}

async fn audit_next_batch_copies(
    cluster: &mut Cluster,
    writer: Writer,
    stream: StreamId,
    records: &[(Lsn, Bytes)],
    seed: u64,
) -> (Authority, Vec<KeeperId>) {
    let (_, authority) = writer.verified_authority(stream).await.unwrap();
    let keepers = cluster.keepers();
    let quorum = keepers.len() / 2 + 1;
    let end = records.last().expect("nonempty audited batch").0;
    let copies = tokio::time::timeout(Duration::from_secs(10), async {
        let mut copies = Vec::new();
        loop {
            for &keeper in &keepers {
                if !copies.contains(&keeper)
                    && cluster
                        .stored_cut(keeper, stream, &authority)
                        .await
                        .is_ok_and(|cut| cut.end() == end)
                {
                    copies.push(keeper);
                    if copies.len() == quorum {
                        return copies;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("seed {seed} did not certify the batch at {end:?} on a quorum"));

    // Let certificates arrive for the acknowledged cut, then drop the writer
    // before cold-opening any copy. A successor must not repair this witness.
    drop(writer);
    for &keeper in &copies {
        cluster.stop(keeper).await.unwrap();
        cluster.restart(keeper).await.unwrap();
        let page = cluster
            .salvage_read(
                keeper,
                stream,
                &authority,
                records[0].0,
                records.len() as u32,
            )
            .await
            .unwrap_or_else(|error| {
                panic!("seed {seed} could not reopen batch at {keeper:?}: {error}")
            });
        assert_eq!(page.end(), end, "seed {seed} on keeper {keeper:?}");
        assert_eq!(
            page.page().records,
            records,
            "seed {seed} on keeper {keeper:?}"
        );
    }
    eprintln!(
        "SIM_COVERAGE batch seed={seed} end={} copies={copies:?}",
        end.0
    );
    (authority, copies)
}

#[test]
fn seeded_next_batches_during_crash_and_reply_loss() {
    use super::{NEXT_LIMITS, NEXT_WRITERS, advance_next_clock, next_options, next_seeds};
    use journal_contract::{
        next::{Guard, JournalError, Mode, Tenure},
        spec::{Mut, Obs, Value as NextValue},
    };

    next_seeds(|seed| async move {
        let mut cluster = Cluster::in_memory(next_options(seed)).await.unwrap();
        let keepers = cluster.keepers();
        let delivery = match seed % 3 {
            0 => AcceptDelivery::Normal,
            1 => AcceptDelivery::CancelAfterAccept(keepers[(seed / 3) as usize % keepers.len()]),
            _ => AcceptDelivery::LoseAcceptReplies,
        };
        let (writer, mut first_accept) = next_writer_with_accept_delivery(&cluster, delivery);
        let history = super::NextHistory::create(&writer, cluster.genesis(8)).await;
        assert_eq!(
            history
                .call(&writer, 1, Mut::Seal(Epoch(1), Guard::None))
                .await,
            Ok(NextValue::Position(Lsn(0))),
        );

        let count = seed % 4 + 2;
        let records = (1..=count)
            .map(|index| (Lsn(index), Bytes::from(vec![seed as u8, index as u8])))
            .collect::<Vec<_>>();
        let append = Mut::Append(
            Epoch(1),
            Lsn(1),
            records.iter().map(|(_, bytes)| bytes.clone()).collect(),
        );
        match delivery {
            AcceptDelivery::Normal => {
                let result = history.call(&writer, 1, append).await;
                assert_eq!(result, Ok(NextValue::Position(Lsn(count))), "seed {seed}");
            }
            AcceptDelivery::CancelAfterAccept(keeper) => {
                let accepted = async {
                    first_accept
                        .wait_for(|received| *received == Some(keeper))
                        .await
                        .unwrap();
                };
                history.crash_during(&writer, 1, append, accepted).await;
            }
            AcceptDelivery::LoseAcceptReplies => {
                let lose_reply = async {
                    first_accept.wait_for(Option::is_some).await.unwrap();
                    // The client deadline can pass once a real reply went missing.
                    advance_next_clock(Duration::from_secs(30)).await;
                };
                let (result, ()) = tokio::join!(history.call(&writer, 1, append), lose_reply);
                assert_eq!(result, Err(JournalError::Unavailable), "seed {seed}");
            }
            AcceptDelivery::WitnessFence => unreachable!(),
        }
        if matches!(delivery, AcceptDelivery::Normal) {
            audit_next_batch_copies(&mut cluster, writer, history.stream, &records, seed).await;
        } else {
            drop(writer);
        }

        let restart = cluster.journal(NEXT_WRITERS[0]).unwrap();
        assert_eq!(
            history
                .call(&restart, 2, Mut::Seal(Epoch(1), Guard::None))
                .await,
            Err(JournalError::Fenced {
                current: Epoch(1),
                tenure: Tenure::Writer
            }),
        );
        let Ok(NextValue::Position(head)) = history
            .call(&restart, 2, Mut::Seal(Epoch(2), Guard::None))
            .await
        else {
            panic!("post-crash seal failed in seed {seed}");
        };
        assert!(head.0 <= count);
        if matches!(delivery, AcceptDelivery::Normal) {
            assert_eq!(head, Lsn(count), "acknowledged batch lost in seed {seed}");
        }
        let Ok(NextValue::View(view)) = history
            .call(&restart, 2, Obs::Head(Mode::Acknowledged))
            .await
        else {
            panic!("post-crash acknowledged view failed in seed {seed}");
        };
        assert_eq!(view.head, head);
        let Ok(NextValue::Page(page)) = history
            .call(&restart, 2, Obs::Read(Lsn(1), count as usize))
            .await
        else {
            panic!("post-crash committed page missing in seed {seed}");
        };
        assert_eq!(page.head, head);
        assert_eq!(
            page.records,
            records[..head.0 as usize],
            "wrong adopted prefix in seed {seed}"
        );
        history.check("batch crash and same-identity restart", seed, NEXT_LIMITS);
        cluster.shutdown().await.unwrap();
    });
}

#[test]
fn seeded_next_lone_survivor_recovers_certified_batch() {
    use super::{NEXT_LIMITS, NEXT_WRITERS, next_options, next_seeds};
    use journal_contract::{
        next::{Guard, JournalError, Mode},
        spec::{Mut, Obs, Value as NextValue},
    };

    next_seeds(|seed| async move {
        let mut cluster = Cluster::in_memory(next_options(seed)).await.unwrap();
        let writer = cluster.journal(NEXT_WRITERS[0]).unwrap();
        let history = super::NextHistory::create(&writer, cluster.genesis(14)).await;
        assert_eq!(
            history
                .call(&writer, 1, Mut::Seal(Epoch(1), Guard::None))
                .await,
            Ok(NextValue::Position(Lsn(0))),
        );
        let size = seed % 4 + 2;
        let records = (1..=size)
            .map(|index| (Lsn(index), Bytes::from(vec![seed as u8, index as u8])))
            .collect::<Vec<_>>();
        assert_eq!(
            history
                .call(
                    &writer,
                    1,
                    Mut::Append(
                        Epoch(1),
                        Lsn(1),
                        records.iter().map(|(_, bytes)| bytes.clone()).collect(),
                    ),
                )
                .await,
            Ok(NextValue::Position(Lsn(size))),
        );
        let successor = cluster.journal(NEXT_WRITERS[1]).unwrap();
        let Ok(NextValue::View(before)) = history
            .call(&successor, 2, Obs::Head(Mode::Acknowledged))
            .await
        else {
            panic!("seed {seed} could not confirm the batch before media loss");
        };
        assert_eq!(before.head, Lsn(size));
        let (authority, copies) =
            audit_next_batch_copies(&mut cluster, writer, history.stream, &records, seed).await;
        let survivor = copies[(seed % copies.len() as u64) as usize];
        let lost: Vec<_> = cluster
            .keepers()
            .into_iter()
            .filter(|keeper| *keeper != survivor)
            .collect();
        cluster.lose(&lost).await.unwrap();
        cluster.stop(survivor).await.unwrap();
        cluster.restart(survivor).await.unwrap();
        assert_eq!(
            history
                .call(&successor, 2, Obs::Head(Mode::Acknowledged))
                .await,
            Err(JournalError::Unavailable),
        );
        let page = cluster
            .salvage_read(survivor, history.stream, &authority, Lsn(1), size as u32)
            .await
            .unwrap();
        assert_eq!(page.end(), Lsn(size));
        assert_eq!(page.page().records, records);
        history.check("lone survivor certified prefix", seed, NEXT_LIMITS);
        eprintln!("SIM_COVERAGE lone-survivor seed={seed} keeper={survivor:?} end={size}");
        cluster.shutdown().await.unwrap();
    });
}

#[test]
fn seeded_next_forced_d5_adoption() {
    use super::{NEXT_LIMITS, NEXT_WRITERS, advance_next_clock, next_options, next_seeds};
    use journal_contract::{
        next::{Guard, JournalError, Mode, Tenure},
        spec::{Mut, Obs, Value as NextValue},
    };

    next_seeds(|seed| async move {
        let mut cluster = Cluster::in_memory(next_options(seed)).await.unwrap();
        let (writer, mut refused) =
            next_writer_with_accept_delivery(&cluster, AcceptDelivery::WitnessFence);
        let successor = cluster.journal(NEXT_WRITERS[2]).unwrap();
        let [k1, k2, k3]: [KeeperId; 3] = cluster.keepers().try_into().unwrap();
        let history = super::NextHistory::create(&writer, cluster.genesis(10)).await;
        assert_eq!(
            history
                .call(&writer, 1, Mut::Seal(Epoch(1), Guard::None))
                .await,
            Ok(NextValue::Position(Lsn(0))),
        );

        let payload = Bytes::copy_from_slice(&seed.to_le_bytes());
        let old_network = cluster.transport(NEXT_WRITERS[0]).unwrap();
        next_minority_append(&history, &*old_network, k1, payload.clone()).await;
        let interrupted = cluster.transport(NEXT_WRITERS[1]).unwrap();
        next_promises(&history, &*interrupted, &[k1, k2], Epoch(2)).await;

        cluster.partition(NEXT_WRITERS[0], k3);
        // The writer can send Accept before learning about the new promises.
        // In that case the caller may receive an uncertain outcome.
        let retry = {
            let retry = history.call(
                &writer,
                1,
                Mut::Append(Epoch(1), Lsn(1), vec![payload.clone()]),
            );
            tokio::pin!(retry);
            tokio::select! {
                result = &mut retry => result,
                witness = refused.wait_for(Option::is_some) => {
                    let keeper = (*witness.unwrap()).unwrap();
                    assert!(keeper == k1 || keeper == k2);
                    // The caller can give up once a real keeper has refused its Accept.
                    advance_next_clock(Duration::from_secs(30)).await;
                    retry.await
                }
            }
        };
        assert!(
            matches!(
                retry,
                Err(JournalError::Unavailable
                    | JournalError::Fenced {
                        current: Epoch(2),
                        tenure: Tenure::Writer
                    })
            ),
            "old writer retry in seed {seed}: {retry:?}",
        );

        cluster.partition(NEXT_WRITERS[2], k1);
        let Ok(NextValue::View(before)) = history
            .call(&successor, 3, Obs::Head(Mode::Acknowledged))
            .await
        else {
            panic!("D5 observer did not reach k2 and k3 in seed {seed}");
        };
        assert_eq!(before.head, Lsn(0));
        drop(writer);
        cluster.heal();

        cluster.partition(NEXT_WRITERS[2], k2);
        assert_eq!(
            history
                .call(&successor, 3, Mut::Seal(Epoch(3), Guard::None))
                .await,
            Ok(NextValue::Position(Lsn(1))),
        );
        let Ok(NextValue::Page(page)) = history.call(&successor, 3, Obs::Read(Lsn(1), 1)).await
        else {
            panic!("D5 adopted page is absent in seed {seed}");
        };
        assert_eq!(page.records, vec![(Lsn(1), payload)]);
        history.check("forced D5 minority adoption", seed, NEXT_LIMITS);
        cluster.shutdown().await.unwrap();
    });
}
