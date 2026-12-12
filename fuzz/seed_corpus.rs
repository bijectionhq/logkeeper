//! Writes seeds from the encoders to the corresponding fuzz corpora.
use logkeeper_contract::Zone;
use std::{fs, io, path::Path};

use logkeeper_contract::{
    BATCH_SEAL_BYTES, BatchSeal, KeeperId, Lsn, SegmentId, Signer, chain_base,
};
use logkeeper_proto::{
    BucketMembers, BucketSummary, HintState, KeeperHint, SegRefusal, SegReply, wire,
};

fn write_seeds(target: &str, seeds: impl IntoIterator<Item = Vec<u8>>) -> io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("corpus")
        .join(target);
    fs::create_dir_all(&dir)?;
    for (i, seed) in seeds.into_iter().enumerate() {
        fs::write(dir.join(format!("seed-{i:03}")), seed)?;
    }
    Ok(())
}

fn write_hint_seeds() -> io::Result<()> {
    let active = KeeperHint::of(
        KeeperId(1),
        Zone::new("a").unwrap(),
        ["[fd00::a]:1234", "[fd00::b]:1234"],
        HintState::Active,
        5_000,
        10,
    )
    .with_load(2, 12);
    let draining = KeeperHint::of(
        KeeperId(2),
        Zone::new("a").unwrap(),
        ["[fd00::c]:1234"],
        HintState::Draining,
        5_000,
        0,
    )
    .with_load(12, 12);

    let encoded = active.bytes().unwrap();
    // Truncated trailers are refusal corpus seeds.
    let no_state = encoded[..encoded.len() - 1].to_vec();
    let no_trailer = encoded[..encoded.len() - 17].to_vec();
    write_seeds(
        "keeper_hint",
        [encoded, draining.bytes().unwrap(), no_state, no_trailer],
    )?;

    let empty = BucketSummary::Leaf(BucketMembers::default());
    let leaf = BucketSummary::Leaf(BucketMembers {
        hints: vec![active, draining],
    });
    let split = BucketSummary::Split { depth: 0 };
    write_seeds(
        "bucket_summary",
        [
            empty.bytes().unwrap(),
            leaf.bytes().unwrap(),
            split.bytes().unwrap(),
        ],
    )
}

fn seal_bytes(seals: &[BatchSeal]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(BATCH_SEAL_BYTES * seals.len());
    for seal in seals {
        seal.put(&mut bytes);
    }
    bytes
}

fn write_seal_seeds() -> io::Result<()> {
    let signer = Signer::from_seed(&[7; 32]);
    let segment = SegmentId(1);
    let base = chain_base(segment);
    let empty = BatchSeal::sign_batch(
        &signer,
        segment,
        Lsn(0),
        Lsn(0),
        base,
        base,
        logkeeper_contract::EMPTY_PLAIN_ROOT,
        Lsn(0),
    );
    let first = BatchSeal::sign_batch(
        &signer,
        segment,
        Lsn(2),
        Lsn(0),
        base,
        [1; 32],
        logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(0)),
        Lsn(2),
    );
    let second = BatchSeal::sign_batch(
        &signer,
        segment,
        Lsn(4),
        first.last,
        first.chain,
        [2; 32],
        logkeeper_testkit::fixture_plain_root(Lsn(4), first.last),
        Lsn(4),
    );
    let fork = BatchSeal::sign_batch(
        &signer,
        segment,
        second.last,
        first.last,
        first.chain,
        [3; 32],
        second.plain_root,
        Lsn(4),
    );
    write_seeds(
        "batch_seal",
        [
            seal_bytes(&[empty]),
            seal_bytes(&[first]),
            seal_bytes(&[first, second]),
            seal_bytes(&[second, fork]),
        ],
    )?;

    let refusals = [
        SegRefusal::Draining,
        SegRefusal::Equivocated { held: None },
        SegRefusal::Equivocated { held: Some(second) },
        SegRefusal::PlainRootMismatch { seal: second },
    ];
    write_seeds(
        "seg_refusal",
        refusals.map(|refusal| wire::encode_reply(&SegReply::Refused(refusal))),
    )
}

fn main() -> io::Result<()> {
    write_seeds("segment_request", logkeeper_testkit::fuzzing::seeds())?;
    write_hint_seeds()?;
    write_seal_seeds()
}
