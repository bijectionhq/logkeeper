//! Independent disk witnesses for the scheduled recovery quorums.

use bytes::Bytes;
use journal_history::Leaf;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Network, STREAM};
use crate::stream::wire::{Epoch, KeeperId, Lsn};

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
