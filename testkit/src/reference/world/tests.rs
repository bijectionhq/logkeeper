//! `MemoryLogWorld::retained_bytes`: what a database's log holds, by segment.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use logkeeper_contract::{
    Birth, CellId, ColdImage, Cut, DbId, DbRef, FetchedRoot, Head, Heads, Lsn, Maintenance, Next, NodeId,
    PoolId, Record, RootFetch, SegmentRef, root_digest,
};

use crate::test_support::block_on;
use crate::{MemoryLog, MemoryLogWorld};

fn db() -> DbRef {
    DbRef {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("pool").unwrap(),
        db: DbId(1),
    }
}

fn record(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes), [0; 32])
}

/// The root objects a drop's covering checkpoint names.
#[derive(Clone, Default)]
struct Roots(Arc<Mutex<Vec<FetchedRoot>>>);

impl RootFetch for Roots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|root| root.db == *db && root_digest(&root.bytes) == *digest)
            .cloned()
    }
}

fn retained(world: &Arc<Mutex<MemoryLogWorld>>) -> u64 {
    world.lock().unwrap().retained_bytes(&db())
}

/// The sealed bytes `segment` holds, summed from its records.
fn held(world: &Arc<Mutex<MemoryLogWorld>>, segment: &SegmentRef) -> u64 {
    world.lock().unwrap().segments[&segment.id]
        .records
        .iter()
        .map(|record| record.len() as u64)
        .sum()
}

#[test]
fn retained_bytes_count_the_open_segment_and_fall_by_each_dropped_segment() {
    block_on(async {
        let world = MemoryLog::world(Duration::from_secs(60));
        let roots = Roots::default();
        let log = MemoryLog::handle(
            &world,
            [1; 32],
            NodeId(1),
            CellId::new("cell").unwrap(),
            PoolId::new("pool").unwrap(),
            Arc::new(roots.clone()),
        );
        let cold = Heads::birth(&log, &db(), Birth::empty(db().db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        assert_eq!(retained(&world), 0, "a Cold birth holds no segment");

        let (first, first_writer) = Heads::seal(&log, &db(), cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap()
            .into_parts();
        let first_writer = first_writer.expect("a Hot seal installs a writer");
        let s1 = first_writer.segment().clone();
        assert_eq!(retained(&world), 0, "a new open segment holds no bytes");

        // The open segment counts: each append grows the sum by exactly the sealed bytes it added.
        first_writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        let after_one = retained(&world);
        assert!(after_one > 0);
        assert_eq!(after_one, held(&world, &s1));
        first_writer
            .send(Lsn(2), vec![record(b"bb"), record(b"ccc")])
            .unwrap()
            .await
            .unwrap();
        let s1_bytes = retained(&world);
        assert!(s1_bytes > after_one);
        assert_eq!(s1_bytes, held(&world, &s1));

        // Sealing onto s2 fences s1 and keeps its bytes; s2 starts empty.
        let (second, second_writer) = Heads::seal(&log, &db(), first.version, Next::Hot { checkpoint: None })
            .await
            .unwrap()
            .into_parts();
        let second_writer = second_writer.expect("a Hot seal installs a writer");
        let s2 = second_writer.segment().clone();
        assert_ne!(s1.id, s2.id);
        assert_eq!(retained(&world), s1_bytes);
        let appended = second_writer.send(Lsn(4), vec![record(b"dddd")]).unwrap().await.unwrap();
        let s2_bytes = held(&world, &s2);
        assert!(s2_bytes > 0);
        assert_eq!(retained(&world), s1_bytes + s2_bytes);

        // Park through E(s2) = 4: its checkpoint covers both segments.
        let root = Bytes::from_static(b"r@4");
        let parked = Heads::seal(
            &log,
            &db(),
            second.version,
            Next::Park {
                root: root.clone(),
                through: Lsn(4),
                chain: appended.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
        let Head::Cold(ColdImage {
            basis,
            cut: Cut { through, chain, .. },
            ..
        }) = &parked.value
        else {
            panic!("a park installs a Cold head, not {parked:?}");
        };
        roots.0.lock().unwrap().push(FetchedRoot {
            bytes: root,
            db: db(),
            through: *through,
            chain: *chain,
            basis: basis.clone(),
        });
        let coverage = parked
            .value
            .checkpoint()
            .expect("a parked head carries its checkpoint")
            .clone();
        assert_eq!(retained(&world), s1_bytes + s2_bytes, "a park drops nothing");

        // Each drop lowers the sum by exactly the dropped segment's bytes; a repeated drop changes nothing.
        assert_eq!(Maintenance::drop_segment(&log, &s1, &coverage).await, Ok(()));
        assert_eq!(retained(&world), s2_bytes);
        assert_eq!(Maintenance::drop_segment(&log, &s1, &coverage).await, Ok(()));
        assert_eq!(retained(&world), s2_bytes);
        assert_eq!(Maintenance::drop_segment(&log, &s2, &coverage).await, Ok(()));
        assert_eq!(retained(&world), 0);

        // Another database's segments never count.
        let other = DbRef { db: DbId(2), ..db() };
        assert_eq!(world.lock().unwrap().retained_bytes(&other), 0);
    });
}
