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
