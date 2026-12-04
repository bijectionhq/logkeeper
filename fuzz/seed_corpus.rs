//! Writes seeds from the encoders to the corresponding fuzz corpora.
use std::{fs, io, path::Path};

use logkeeper_contract::KeeperId;
use logkeeper_proto::{BucketMembers, BucketSummary, HintState, KeeperHint};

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
        "a",
        "keeper-a:1234",
        HintState::Active,
        5_000,
        10,
    )
    .with_load(2, 12);
    let draining = KeeperHint::of(
        KeeperId(2),
        "a",
        "keeper-b:1234",
        HintState::Draining,
        5_000,
        0,
    )
    .with_load(12, 12);

    let encoded = active.bytes();
    // Both shorter v6 layouts are accepted: without state, and without the
    // entire load/capacity/state trailer.
    let no_state = encoded[..encoded.len() - 1].to_vec();
    let no_trailer = encoded[..encoded.len() - 17].to_vec();
    write_seeds("hint_v6", [encoded, draining.bytes(), no_state, no_trailer])?;

    let empty = BucketSummary::Leaf(BucketMembers::default());
    let leaf = BucketSummary::Leaf(BucketMembers {
        hints: vec![active, draining],
    });
    let split = BucketSummary::Split { depth: 0 };
    write_seeds(
        "bucket_summary",
        [empty.bytes(), leaf.bytes(), split.bytes()],
    )
}

fn main() -> io::Result<()> {
    write_seeds("segment_request", logkeeper_testkit::fuzzing::seeds())?;
    write_hint_seeds()
}
