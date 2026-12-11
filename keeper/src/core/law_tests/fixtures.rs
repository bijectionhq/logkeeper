use logkeeper_contract::Zone;
use logkeeper_contract::{
    BatchSeal, CellId, Checkpoint, DbId, DbRef, KeeperId, LOG_FORMAT, Lsn, Member, NodeId, PoolId,
    Predecessor, Record, SegmentGenesis, SegmentRef, Signer, chain_base, root_digest,
};

use super::super::{Caller, TestWriter};

pub(super) struct Gen(u64);

impl Gen {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub(super) fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub(super) fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

pub(super) const QUIET: u64 = 100;
pub(super) const EXPIRY: u64 = QUIET * 60;

pub(super) fn caller(key: u8) -> Caller {
    Caller {
        key: [key; 32],
        node: logkeeper_contract::NodeId(1),
        scope: logkeeper_contract::Scope {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        },
        domain: Some(logkeeper_contract::DomainId::new("domain").unwrap()),
    }
}

fn root_at(through: u64, masking_base: u64) -> Predecessor {
    if through == 0 {
        return Predecessor::Empty;
    }
    let prev_signer = Signer::from_seed(&[7; 32]);
    let prev_genesis = SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(1),
        },
        writer: [7; 32],
        writer_node: NodeId(7),
        segment_key: prev_signer.public_key(),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: ["a", "b", "c"]
            .iter()
            .zip(1..)
            .map(|(zone, k)| Member {
                keeper: KeeperId(k),
                zone: Zone::new(*zone).unwrap(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce: 7,
    };
    let prev_ref = SegmentRef::new(prev_genesis);
    let chain = chain_base(prev_ref.id);
    // One batch from the predecessor's base (HEADS-v1 `previous_last`, `previous`).
    let seal = BatchSeal::sign_batch(
        &prev_signer,
        prev_ref.id,
        Lsn(through),
        Lsn(0),
        chain_base(prev_ref.id),
        chain,
        [0; 32],
        Lsn(through),
    );
    let cp = Checkpoint::committed(
        &prev_ref,
        Lsn(through),
        chain,
        root_digest(b"root"),
        Lsn(masking_base),
        seal,
    );
    Predecessor::Checkpoint(Box::new(cp))
}

pub(super) fn genesis(base: u64, masking_base: u64, nonce: u128) -> SegmentGenesis {
    SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(1),
        },
        writer: [1; 32],
        writer_node: NodeId(1),
        segment_key: TestWriter::key(1),
        base: Lsn(base),
        predecessor: root_at(base - 1, masking_base),
        members: ["a", "b", "c"]
            .iter()
            .zip(1..)
            .map(|(zone, k)| Member {
                keeper: KeeperId(k),
                zone: Zone::new(*zone).unwrap(),
            })
            .collect(),
        masking_base: Lsn(masking_base),
        nonce,
    }
}

/// `record` changed the way a malicious caller might: its masking bit
/// flipped alone (the bit then disagrees with the sealed bytes' leading
/// byte), flipped together with that byte (the leaf no longer meets the
/// writer's seal), or other bytes.
pub(super) fn tamper(g: &mut Gen, record: &Record) -> Record {
    let mut record = record.clone();
    match g.below(3) {
        0 => record.masking = !record.masking,
        1 => {
            let mut bytes = record.bytes.to_vec();
            bytes[0] ^= 1;
            record = Record::sealed(bytes, [0; 32]).expect("a 0 or 1 leading byte");
        }
        _ => record = logkeeper_testkit::sealed_fixture(record.masking, b"forged"),
    }
    record
}
