#![cfg(feature = "stream")]

use journal_history::{KeeperId, Signer};
use logkeeper::stream::journal::{sign_possession, verify_possession};

#[test]
fn enrollment_possession_binds_the_keeper_and_key() {
    let keeper = KeeperId(1);
    let signer = Signer::from_seed(&[1; 32]);
    let key = signer.public_key();
    let signature = sign_possession(keeper, &signer);
    assert!(verify_possession(keeper, &key, &signature));
    assert!(!verify_possession(KeeperId(2), &key, &signature));
    assert!(!verify_possession(
        keeper,
        &Signer::from_seed(&[2; 32]).public_key(),
        &signature,
    ));
    assert!(!verify_possession(
        keeper,
        &key,
        &signer.sign(&[&b"logkeeper/committed\0"[..], &keeper.0.to_be_bytes(), &key].concat()),
    ));
}

mod kernel_bootstrap {
    use std::{collections::BTreeMap, sync::Mutex, time::Duration};

    use journal_contract::BoxFuture;
    use journal_history::{
        JournalId, KeeperId, Signer, StreamId,
        kernel::{CellId, IdentityId, NodeId, Params, PoolId, Q_CELL_MS, Scope},
    };
    use logkeeper::stream::{
        journal::kernel,
        kwire::{KReply, KRequest, Reply, Request, Transport, TransportError},
    };

    fn scope() -> Scope {
        Scope {
            cell: CellId::new("cell".to_owned()).unwrap(),
            pool: PoolId::new("pool".to_owned()).unwrap(),
        }
    }

    struct Bootstrap {
        enrollments: BTreeMap<KeeperId, Reply>,
        joins: Mutex<Vec<(KeeperId, StreamId)>>,
    }

    impl Transport for Bootstrap {
        fn identity_id(&self) -> IdentityId {
            [1; 32]
        }

        fn node_id(&self) -> NodeId {
            NodeId(1)
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            Box::pin(async move {
                match request {
                    Request::Enrollment => self
                        .enrollments
                        .get(&keeper)
                        .cloned()
                        .ok_or(TransportError::Unreachable),
                    Request::Kernel {
                        stream,
                        kernel:
                            KRequest::Join { genesis },
                        certified: None,
                    } => {
                        assert_eq!(genesis.stream_id().unwrap(), stream);
                        assert!(
                            genesis
                                .members
                                .iter()
                                .any(|(member, _)| member.keeper == keeper)
                        );
                        self.joins.lock().unwrap().push((keeper, stream));
                        Ok(Reply::kernel(KReply::Joined))
                    }
                    _ => panic!("unexpected bootstrap request"),
                }
            })
        }
    }

    const PARAMS: Params = Params {
        n: 5,
        quiet_ms: Q_CELL_MS,
        quota_bytes: 4096,
        max_record_bytes: 1024,
        max_batch_bytes: 2048,
    };

    fn bootstrap() -> Bootstrap {
        let enrollments = (1..=5)
            .zip(["a", "a", "b", "b", "c"])
            .map(|(id, zone)| {
                let keeper = KeeperId(id);
                let signer = Signer::from_seed(&[id as u8; 32]);
                (
                    keeper,
                    kernel::enrollment(keeper, &signer, None, zone).unwrap(),
                )
            })
            .collect();
        Bootstrap {
            enrollments,
            joins: Mutex::default(),
        }
    }

    #[tokio::test]
    async fn journal_init_uses_five_possession_checked_keepers() {
        let transport = bootstrap();
        let keepers: Vec<_> = transport.enrollments.keys().copied().collect();
        let anchor = kernel::init(
            &transport,
            &keepers,
            JournalId(1),
            PARAMS,
            scope(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(anchor.genesis().params, PARAMS);
        let joins = transport.joins.into_inner().unwrap();
        assert_eq!(
            joins,
            keepers
                .iter()
                .map(|&keeper| (keeper, anchor.stream()))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn journal_init_refuses_a_bad_possession_before_any_join() {
        let mut transport = bootstrap();
        let Some(Reply::Enrollment { possession, .. }) =
            transport.enrollments.get_mut(&KeeperId(3))
        else {
            panic!("missing enrollment");
        };
        possession[0] ^= 1;
        let keepers: Vec<_> = transport.enrollments.keys().copied().collect();
        let error = kernel::init(
            &transport,
            &keepers,
            JournalId(1),
            PARAMS,
            scope(),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(transport.joins.into_inner().unwrap().is_empty());
    }
}
