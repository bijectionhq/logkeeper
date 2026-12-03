use std::{future, time::Duration};

use bytes::Bytes;
use journal_contract::next::{Epoch, Guard, Journal, JournalError, Lsn, Mode, Reader, Tenure};
use journal_history::kernel::Ballot;
use tokio::sync::oneshot;

use crate::stream::{
    keeper::kernel::{KReply, KRequest},
    kwire::{Reply, Request},
    proposer::driver::RPC_TIMEOUT,
    testing::next::{Cluster, HARNESS_REPAIRER, HARNESS_WRITER, Options},
};

const PRINCIPAL: &str = "urn:logkeeper:client:kernel-session";
const FIRST: Epoch = Epoch(1);
const SECOND: Epoch = Epoch(2);

#[test]
fn a_successor_fences_an_unresolved_append_when_its_prefix_excludes_it() {
    use super::{Failure, ObservedView, access};

    let requested = Ballot {
        epoch: FIRST.0,
        identity: [0; 32],
        proposal: 1,
        tenure: Tenure::Writer,
    };
    let mut observed = ObservedView {
        cut: 3,
        head: Lsn(1),
        floor: Lsn(1),
        epoch: Some(SECOND.0),
        tenure: Some(Tenure::Writer),
        mine: false,
        ended: false,
        retained_bytes: 1,
    };
    let refusal = |observed: &ObservedView| {
        access::confirm_refusal(
            requested,
            Failure::Unavailable,
            None,
            Some(Lsn(2)),
            observed,
        )
    };
    assert_eq!(
        refusal(&observed),
        JournalError::Fenced {
            current: SECOND,
            tenure: Tenure::Writer
        }
    );
    observed.cut += 1;
    observed.head = Lsn(2);
    assert_eq!(refusal(&observed), JournalError::Unavailable);
}

#[tokio::test]
async fn a_writer_seal_fences_an_append_with_an_unreachable_old_voter() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(127))
        .await
        .unwrap();
    let old = cluster.journal(PRINCIPAL).unwrap();
    let successor = cluster.journal(HARNESS_WRITER).unwrap();
    let stream = old.create(cluster.genesis(127)).await.unwrap();
    let [first, _, third] = cluster.keepers()[..] else {
        panic!("expected three voters");
    };

    // The first keeper installed the old ballot. The successor publishes
    // without it, then the old append cannot get a reply from that keeper.
    cluster.partition(PRINCIPAL, third);
    assert_eq!(old.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    cluster.heal();
    successor.verified_chain(stream).await.unwrap();
    cluster.partition(HARNESS_WRITER, first);
    assert_eq!(
        successor.seal(stream, SECOND, Guard::None).await,
        Ok(Lsn(0))
    );
    cluster.partition(PRINCIPAL, first);
    assert_eq!(
        old.append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"x")])
            .await,
        Err(JournalError::Fenced {
            current: SECOND,
            tenure: Tenure::Writer
        })
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn create_checks_that_every_join_refused_before_returning_unauthorized() {
    use std::sync::Arc;

    use journal_contract::next::BoxFuture;
    use journal_history::{KeeperId, kernel::IdentityId};

    use super::Writer;
    use crate::stream::{
        keeper::kernel::JoinRole,
        kwire::{Refusal, Transport, TransportError},
    };

    struct JoinAccess {
        inner: Arc<dyn Transport>,
        allowed: Option<KeeperId>,
    }

    impl Transport for JoinAccess {
        fn identity_id(&self) -> IdentityId {
            self.inner.identity_id()
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            if self.allowed != Some(keeper)
                && matches!(
                    &request,
                    Request::Kernel {
                        kernel: KRequest::Join {
                            role: JoinRole::Create,
                            ..
                        },
                        ..
                    }
                )
            {
                return Box::pin(async { Ok(Reply::Refused(Refusal::Unauthorized)) });
            }
            self.inner.call(keeper, request)
        }
    }

    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(128))
        .await
        .unwrap();
    let keepers = cluster.keepers();
    for (nonce, allowed, error) in [
        (1, None, JournalError::Unauthorized),
        (2, Some(keepers[0]), JournalError::Unavailable),
    ] {
        let writer = Writer::from_keepers(
            Arc::new(JoinAccess {
                inner: cluster.transport(PRINCIPAL).unwrap(),
                allowed,
            }),
            Arc::new(cluster.anchor().clone()),
            keepers.clone(),
        );
        assert_eq!(writer.create(cluster.genesis(nonce)).await, Err(error));
    }
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_mutation_refusal_confirms_the_latest_published_seal() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(123))
        .await
        .unwrap();
    let stale = cluster.journal(PRINCIPAL).unwrap();
    let active = cluster.journal(PRINCIPAL).unwrap();
    let stream = stale.create(cluster.genesis(123)).await.unwrap();
    let next = Bytes::from_static(b"next");
    assert_eq!(stale.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        stale
            .append(stream, FIRST, Lsn(2), vec![next.clone()])
            .await,
        Err(JournalError::Conflict { head: Lsn(0) })
    );
    assert_eq!(active.seal(stream, SECOND, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        active
            .append(stream, SECOND, Lsn(1), vec![Bytes::from_static(b"first")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        stale.append(stream, FIRST, Lsn(2), vec![next]).await,
        Err(JournalError::Fenced {
            current: SECOND,
            tenure: Tenure::Writer
        })
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unpublished_promise_cannot_supply_a_mutation_fence() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(124))
        .await
        .unwrap();
    let active = cluster.journal(PRINCIPAL).unwrap();
    let fresh = cluster.journal(PRINCIPAL).unwrap();
    let stream = active.create(cluster.genesis(124)).await.unwrap();
    assert_eq!(active.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));

    let transport = cluster.transport(PRINCIPAL).unwrap();
    let promised = Ballot {
        epoch: SECOND.0 + 1,
        identity: transport.identity_id(),
        proposal: 124,
        tenure: Tenure::Writer,
    };
    for keeper in cluster.keepers() {
        let request = Request::kernel(
            stream,
            KRequest::Promise {
                b: promised,
                guard: Guard::None,
            },
        );
        assert!(matches!(
            transport.call(keeper, request).await,
            Ok(Reply::Kernel {
                kernel: KReply::Promised { .. },
                ..
            })
        ));
    }
    assert_eq!(
        fresh
            .append(
                stream,
                SECOND,
                Lsn(1),
                vec![Bytes::from_static(b"unsealed")]
            )
            .await,
        Err(JournalError::Unavailable)
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn dropping_the_last_clone_stops_pending_background_work() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let clone = writer.clone();
    let (start, started) = oneshot::channel();
    let (complete, mut completed) = oneshot::channel();
    writer.0.spawn(async move {
        start.send(()).unwrap();
        future::pending::<()>().await;
        let _ = complete.send(());
    });
    started.await.unwrap();
    drop(writer);
    assert_eq!(
        completed.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    drop(clone);
    assert!(matches!(
        tokio::time::timeout(RPC_TIMEOUT, completed).await,
        Ok(Err(_))
    ));
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_clone_republishes_its_seal_and_a_fresh_handle_is_fenced() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let clone = writer.clone();
    let stream = writer.create(cluster.genesis(11)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"one")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(clone.seal(stream, FIRST, Guard::None).await, Ok(Lsn(1)));
    let own = clone.head(stream, Mode::Linearizable).await.unwrap();
    assert!(own.mine);
    assert_eq!(own.retained_bytes, Some(3));
    assert!(!writer.head(stream, Mode::Acknowledged).await.unwrap().mine);

    let restarted = cluster.journal(PRINCIPAL).unwrap();
    assert_eq!(
        restarted.seal(stream, FIRST, Guard::None).await,
        Err(JournalError::Fenced {
            current: FIRST,
            tenure: Tenure::Writer
        })
    );
    assert!(
        !restarted
            .head(stream, Mode::Linearizable)
            .await
            .unwrap()
            .mine
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn head_attributes_a_published_seal_without_a_local_holder() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(125))
        .await
        .unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(125)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));

    // The local holder can be missing while its seal is already published.
    let state = writer.stream(stream);
    drop(state.holder.write().take().unwrap());
    let view = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert_eq!(view.epoch, Some(FIRST));
    assert!(view.mine);
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn head_attribution_cannot_regress_the_confirmed_floor() {
    use std::{collections::HashMap, sync::Arc};

    use journal_contract::next::BoxFuture;
    use journal_history::{KeeperId, LinkIndex, kernel::IdentityId};

    use super::{NetworkAuthority, Writer};
    use crate::stream::kwire::{Transport, TransportError};

    struct StaleAttribution {
        inner: Arc<dyn Transport>,
        stream: journal_contract::next::StreamId,
        ballot: Ballot,
        replies: HashMap<(KeeperId, LinkIndex), Reply>,
    }

    impl Transport for StaleAttribution {
        fn identity_id(&self) -> IdentityId {
            self.inner.identity_id()
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            if let Request::Kernel {
                stream,
                kernel:
                    KRequest::Observe {
                        b: Some(ballot),
                        after_link,
                    },
                ..
            } = &request
                && *stream == self.stream
                && *ballot == self.ballot
                && let Some(reply) = self.replies.get(&(keeper, *after_link))
            {
                return Box::pin(async { Ok(reply.clone()) });
            }
            self.inner.call(keeper, request)
        }
    }

    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(129))
        .await
        .unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(129)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"x")])
            .await,
        Ok(Lsn(1))
    );

    let keepers = cluster.keepers();
    let ballot = writer.ballot(FIRST, Tenure::Writer);
    let inner = cluster.transport(PRINCIPAL).unwrap();
    // The attribution round can start at genesis or at the certified Seal.
    let replies = tokio::time::timeout(RPC_TIMEOUT, async {
        let mut replies = HashMap::new();
        for &keeper in &keepers {
            for after_link in [LinkIndex(0), LinkIndex(1)] {
                let request = Request::kernel(
                    stream,
                    KRequest::Observe {
                        b: Some(ballot),
                        after_link,
                    },
                );
                loop {
                    let reply = inner.call(keeper, request.clone()).await.unwrap();
                    if matches!(
                        &reply,
                        Reply::Kernel {
                            kernel: KReply::Observed {
                                cut: 2,
                                floor: Lsn(1),
                                ..
                            },
                            ..
                        }
                    ) {
                        replies.insert((keeper, after_link), reply);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
        replies
    })
    .await
    .expect("all voters should publish the record before the trim");
    assert_eq!(writer.trim(stream, FIRST, Lsn(1)).await, Ok(()));
    assert_eq!(
        writer.head(stream, Mode::Linearizable).await.unwrap().floor,
        Lsn(2)
    );

    let anchor = Arc::new(cluster.anchor().clone());
    let transport = Arc::new(StaleAttribution {
        inner,
        stream,
        ballot,
        replies,
    });
    let proofs = Arc::new(NetworkAuthority::new(
        anchor.clone(),
        transport,
        move || keepers.clone(),
    ));
    let reader = Writer::with_proposal(proofs.clone(), anchor, proofs, ballot.proposal);
    assert_eq!(
        reader.head(stream, Mode::Linearizable).await,
        Err(JournalError::Unavailable)
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn head_reports_custody_without_attributing_a_writer_session() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).seed(126))
        .await
        .unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let custodian = cluster.journal(HARNESS_REPAIRER).unwrap();
    let stream = writer.create(cluster.genesis(126)).await.unwrap();
    assert_eq!(
        custodian
            .seal_with_tenure(stream, FIRST, Tenure::Custody, Guard::None)
            .await,
        Ok(Lsn(0))
    );
    let view = custodian.head(stream, Mode::Linearizable).await.unwrap();
    assert_eq!(view.tenure, Some(Tenure::Custody));
    assert!(!view.mine);
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_owned_takeover_does_not_reopen_the_previous_ballot() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(12)).await.unwrap();
    let one = Bytes::from_static(b"one");
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![one.clone()])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(writer.seal(stream, SECOND, Guard::None).await, Ok(Lsn(1)));
    let fenced = JournalError::Fenced {
        current: SECOND,
        tenure: Tenure::Writer,
    };
    assert_eq!(
        writer.seal(stream, FIRST, Guard::None).await,
        Err(fenced.clone())
    );
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(2), vec![Bytes::from_static(b"old")])
            .await,
        Err(fenced)
    );
    let two = Bytes::from_static(b"two");
    assert_eq!(
        writer
            .append(stream, SECOND, Lsn(2), vec![two.clone()])
            .await,
        Ok(Lsn(2))
    );
    assert_eq!(
        writer
            .read(stream, Lsn(1), 2, Duration::ZERO)
            .await
            .unwrap()
            .records,
        vec![(Lsn(1), one), (Lsn(2), two)]
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn quiet_writer_seal_can_retry_the_same_ballot_without_a_guard() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(14)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"active")])
            .await,
        Ok(Lsn(1))
    );
    let candidate = cluster.journal(PRINCIPAL).unwrap();
    let quiet_ms = cluster.params().quiet_ms * 2;
    let guard = Guard::Quiet { ms: quiet_ms };
    assert_eq!(
        candidate.seal(stream, SECOND, guard).await,
        Err(JournalError::Active { quiet_ms }),
    );
    assert!(writer.head(stream, Mode::Linearizable).await.unwrap().mine);
    assert_eq!(
        candidate.seal(stream, SECOND, Guard::None).await,
        Ok(Lsn(1))
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn retired_ensemble_activity_cannot_refuse_a_guarded_writer() {
    use std::{collections::HashMap, sync::Arc};

    use journal_contract::next::{BoxFuture, StreamId};
    use journal_history::{KeeperId, LinkIndex, kernel::IdentityId};

    use super::{NetworkAuthority, Writer};
    use crate::stream::kwire::{Transport, TransportError};

    struct RetiredActivity {
        inner: Arc<dyn Transport>,
        stream: StreamId,
        request: KRequest<Bytes>,
        replies: HashMap<KeeperId, Reply>,
    }

    impl Transport for RetiredActivity {
        fn identity_id(&self) -> IdentityId {
            self.inner.identity_id()
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            if let Request::Kernel { stream, kernel, .. } = &request
                && *stream == self.stream
                && *kernel == self.request
                && let Some(reply) = self.replies.get(&keeper)
            {
                return Box::pin(async { Ok(reply.clone()) });
            }
            self.inner.call(keeper, request)
        }
    }

    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).spares(1).seed(131))
        .await
        .unwrap();
    let old = cluster.journal(PRINCIPAL).unwrap();
    let newer = cluster.journal(HARNESS_WRITER).unwrap();
    let stream = old.create(cluster.genesis(131)).await.unwrap();
    assert_eq!(old.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    let inner = cluster.transport(PRINCIPAL).unwrap();
    let original = old.ballot(FIRST, Tenure::Writer);
    let requested = Ballot {
        epoch: SECOND.0,
        proposal: 131,
        ..original
    };
    let quiet_ms = cluster.params().quiet_ms;
    let guard = Guard::Quiet { ms: quiet_ms };
    let promise = KRequest::Promise {
        b: requested,
        guard,
    };
    let mut replies = HashMap::new();
    for keeper in cluster.keepers() {
        let observe = Request::kernel(
            stream,
            KRequest::Observe {
                b: Some(original),
                after_link: LinkIndex(0),
            },
        );
        tokio::time::timeout(RPC_TIMEOUT, async {
            loop {
                let reply = inner.call(keeper, observe.clone()).await.unwrap();
                if matches!(reply, Reply::Kernel { kernel: KReply::Observed { promised: Some(ballot), .. }, .. } if ballot == original) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("the old ballot reaches each voter before capturing its refusal");
        let reply = inner
            .call(keeper, Request::kernel(stream, promise.clone()))
            .await
            .unwrap();
        assert!(
            matches!(reply, Reply::Kernel { kernel: KReply::Active { quiet_ms: duration }, .. } if duration == quiet_ms)
        );
        replies.insert(keeper, reply);
    }

    let routes = cluster.ids();
    let anchor = Arc::new(cluster.anchor().clone());
    let transport = Arc::new(RetiredActivity {
        inner,
        stream,
        request: promise,
        replies,
    });
    let proofs = Arc::new(NetworkAuthority::new(
        anchor.clone(),
        transport,
        move || routes.clone(),
    ));
    let stale = Writer::with_proposal(proofs.clone(), anchor, proofs, requested.proposal);
    let original_chain = stale.verified_chain(stream).await.unwrap();
    let [spare] = cluster.spares()[..] else {
        panic!("expected a spare")
    };
    let roster = original_chain.roster_end();
    let replacement = original_chain
        .roster_at(roster)
        .unwrap()
        .find(|entry| entry.member.keeper == spare)
        .unwrap();
    let slot = original_chain
        .ensemble()
        .iter()
        .position(|(_, zone)| *zone == replacement.zone)
        .expect("the spare replaces the voter in its zone");
    old.move_slot(
        stream,
        slot,
        (replacement.member, replacement.zone.clone()),
        roster,
    )
    .await
    .unwrap();
    tokio::time::timeout(RPC_TIMEOUT * 2, async {
        loop {
            if newer.verified_chain(stream).await.is_ok_and(|chain| {
                chain
                    .ensemble()
                    .iter()
                    .any(|(member, _)| member.keeper == spare)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the moved ensemble should become verified");
    let third = Epoch(3);
    assert_eq!(newer.seal(stream, third, Guard::None).await, Ok(Lsn(0)));

    assert_eq!(
        stale.seal(stream, SECOND, guard).await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        stale.head(stream, Mode::Linearizable).await.unwrap().epoch,
        Some(third)
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_live_watch_replaces_a_silent_member_without_another_seal() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).spares(1).seed(15))
        .await
        .unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(15)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    let lost = cluster.keepers()[0];
    let spare = cluster.spares()[0];
    cluster.stop(lost).await.unwrap();

    tokio::time::timeout(RPC_TIMEOUT * 5, async {
        loop {
            if writer.verified_chain(stream).await.is_ok_and(|chain| {
                chain
                    .ensemble()
                    .iter()
                    .any(|(member, _)| member.keeper == spare)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the live writer should restore its ensemble");

    let view = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert!(view.mine);
    assert_eq!(view.epoch, Some(FIRST));
    assert_eq!(
        writer
            .append(
                stream,
                FIRST,
                Lsn(1),
                vec![Bytes::from_static(b"after move")]
            )
            .await,
        Ok(Lsn(1))
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn end_keeps_the_final_size_across_seal_and_trim() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let genesis = cluster.genesis(13);
    let stream = writer.create(genesis.clone()).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"final")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(writer.end(stream, FIRST, Lsn(1)).await, Ok(()));

    let successor = cluster.journal(PRINCIPAL).unwrap();
    assert_eq!(
        successor.create(genesis).await,
        Err(JournalError::Ended { size: Lsn(1) })
    );
    assert_eq!(
        successor.seal(stream, SECOND, Guard::None).await,
        Ok(Lsn(1))
    );
    let sealed = successor.head(stream, Mode::Linearizable).await.unwrap();
    assert!(sealed.ended);
    assert_eq!(sealed.head, Lsn(1));

    assert_eq!(successor.trim(stream, SECOND, Lsn(1)).await, Ok(()));
    let view = successor.head(stream, Mode::Linearizable).await.unwrap();
    assert!(view.ended);
    assert_eq!((view.head, view.floor), (Lsn(1), Lsn(2)));
    let page = successor
        .read(stream, Lsn(2), 1, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(page.ended);
    assert!(page.records.is_empty());
    cluster.shutdown().await.unwrap();
}
