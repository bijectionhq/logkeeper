//! HEADS-v1 (`docs/endgame/HEADS-v1.md`): the writer seals of a segment form
//! a hash chain (`previous_last`, `previous`), and the seal reads
//! (`latest_seal`, `seals_after`, `seal_holding`, `committed_seal_holding`,
//! `heads`) answer from it.

use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    BatchSeal, DbRef, FetchedRoot, Heads, Lsn, Maintenance, Predecessor, HeadReads, SegmentReads, Refusal,
    RecoveryBound, RootBasis, SegmentRef, WriteError, chain_base, root_digest,
};

use super::support::{LogHarness, Roots, hot, hot_seal, hot_with, record, resealed};
use crate::{FaultLog, LogCall};

fn verified(segment: &SegmentRef, seal: &BatchSeal) -> bool {
    seal.verifies_batch(&segment.genesis.header())
}

/// The fields a re-signature keeps (everything but `commit` and the signature).
fn batch(seal: &BatchSeal) -> (Lsn, Lsn, [u8; 32], [u8; 32]) {
    (seal.last, seal.previous_last, seal.previous, seal.chain)
}

pub async fn recovery_is_bounded_by_the_held_seal<H: LogHarness>(harness: &H, forge: impl FnOnce(&SegmentRef)) {
    let log = harness.node(1);
    let reader = FaultLog::new(harness.node(2));
    let db = harness.db(421);
    let (_, writer, segment, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    forge(&segment);
    let error = writer.append(Lsn(2), vec![record(b"b"), record(b"c")]).await.unwrap_err();
    let WriteError::Definite(Refusal::Equivocated { held: Some(held), sent }) = error else {
        panic!("expected a definite equivocation with evidence, got {error:?}");
    };
    assert!(held.equivocates(&sent));
    reader.inject(LogCall::Read, Refusal::Unreachable.into());
    assert_eq!(reader.recovery_bound(&segment, &held).await, Err(Refusal::Unreachable));
    assert_eq!(
        reader.recovery_bound(&segment, &held).await,
        Ok(RecoveryBound { through: Lsn(3), seal: *held }),
    );
    assert_eq!(reader.recovery_bound(&segment, &sent).await, Err(Refusal::Corrupted));

    // The quorum also holds the earlier split batch. Selecting that seal
    // must stop there even though the next record is already held.
    let earlier = reader.seal_holding(&segment, Lsn(2)).await.unwrap();
    assert!(held.links_onto(&earlier));
    assert_eq!(
        reader.recovery_bound(&segment, &earlier).await,
        Ok(RecoveryBound { through: Lsn(2), seal: earlier }),
    );
}

/// `latest_seal` until it reaches `last` (a lagging member or a commit index
/// not yet beaconed may answer an earlier committed batch first; never a
/// later one).
async fn latest_at<L: HeadReads + SegmentReads + ?Sized>(log: &L, db: &DbRef, segment: &SegmentRef, last: Lsn) -> BatchSeal {
    for _ in 0..1_000 {
        let seal = log.latest_seal(segment).await.unwrap();
        if let Some(seal) = seal {
            assert!(seal.last <= last, "latest_seal past the last batch: {seal:?}");
            assert!(verified(segment, &seal));
            if seal.last == last {
                return seal;
            }
        }
        let _ = log.fresh(db).await;
    }
    panic!("latest_seal never reached {last:?}");
}

/// H3: `None` for an empty segment; then the seal of the last committed
/// batch, chained onto the one before it, from any node.
pub async fn latest_seal_on_empty_and_non_empty_segments<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let reader = harness.node(2);
    let db = harness.db(400);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, writer) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    assert_eq!(log.latest_seal(&segment).await, Ok(None));
    assert_eq!(reader.latest_seal(&segment).await, Ok(None));

    let first = writer
        .append(Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let one = latest_at(&reader, &db, &segment, Lsn(2)).await;
    assert_eq!(
        batch(&one),
        (Lsn(2), Lsn(0), chain_base(segment.id), first.chain)
    );
    assert!(one.span_valid(segment.genesis.base));

    let second = writer.append(Lsn(3), vec![record(b"c")]).await.unwrap();
    let two = latest_at(&log, &db, &segment, Lsn(3)).await;
    assert_eq!(batch(&two), (Lsn(3), Lsn(2), first.chain, second.chain));
    assert!(two.links_onto(&one));
    assert!(!one.equivocates(&two));
}

pub async fn plaintext_commitments_verify_without_the_data_key<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let reader = harness.node(2);
    let db = harness.db(422);
    let commits = [[1; 32], [2; 32], [3; 32]];
    let records = [
        logkeeper_contract::Record::plain(Bytes::from_static(b"fork"), commits[0]),
        logkeeper_contract::Record::masking(Bytes::from_static(b"frame"), commits[1]),
        logkeeper_contract::Record::plain(Bytes::from_static(b"header"), commits[2]),
    ];
    let (_, writer, segment, _) = hot_with(&log, &db, records.to_vec()).await;
    let seal = writer.committed_seal_holding(Lsn(2)).unwrap();
    latest_at(&reader, &db, &segment, Lsn(3)).await;
    let batch = reader.plain_batch(&segment, Lsn(2)).await.unwrap();
    assert!(batch.seal.reseals(&seal));
    assert_eq!(batch.commits, commits);
    let header = segment.genesis.header();
    for (index, commit) in commits.iter().enumerate() {
        let at = Lsn(index as u64 + 1);
        let path = batch.path(at).unwrap();
        assert_eq!(path.index, index as u64);
        assert!(seal.verifies_plain_commitment(&header, at, commit, &path));
        let other_pos = Lsn(at.0 % 3 + 1);
        assert!(!seal.verifies_plain_commitment(&header, other_pos, commit, &path));
        assert!(!seal.verifies_plain_commitment(&header, at, &[99; 32], &path));
        let mut wrong_index = path.clone();
        wrong_index.index = other_pos.0 - 1;
        assert!(!seal.verifies_plain_commitment(&header, at, commit, &wrong_index));
        let mut wrong_root = seal;
        wrong_root.plain_root[0] ^= 1;
        assert!(!wrong_root.verifies_plain_commitment(&header, at, commit, &path));
    }
    assert!(batch.path(Lsn(0)).is_none());
    assert!(batch.path(Lsn(4)).is_none());
    let page = reader.read(&segment, Lsn(2), 1).await.unwrap();
    assert_eq!(page.records, vec![(Lsn(2), records[1].clone())]);
}

/// H4, H6, H8, H9: the seals after a position, ascending and linked, paged
/// by `max`; the exact seal at a cut agrees with `committed_seal`,
/// `committed_seal_holding` and `seal_holding`; a seal whose `previous` is
/// changed no longer verifies and equivocates with the original; after a
/// trim, positions below the base are `Trimmed` and the rest still served.
pub async fn seals_after_pages_links_and_refuses_trimmed<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let reader = harness.node(2);
    let db = harness.db(401);
    // Batches (0, 2], (2, 3], (3, 5].
    let (_, writer, segment, a2) = hot_with(&log, &db, vec![record(b"a"), record(b"b")]).await;
    let a3 = writer.append(Lsn(3), vec![record(b"c")]).await.unwrap();
    let a5 = writer
        .append(Lsn(4), vec![record(b"d"), record(b"e")])
        .await
        .unwrap();
    latest_at(&log, &db, &segment, Lsn(5)).await;

    let all = reader.seals_after(&segment, Lsn(0), 10).await.unwrap();
    assert_eq!(
        all.iter().map(batch).collect::<Vec<_>>(),
        vec![
            (Lsn(2), Lsn(0), chain_base(segment.id), a2.chain),
            (Lsn(3), Lsn(2), a2.chain, a3.chain),
            (Lsn(5), Lsn(3), a3.chain, a5.chain),
        ]
    );
    for (i, seal) in all.iter().enumerate() {
        assert!(verified(&segment, seal));
        if i > 0 {
            assert!(seal.links_onto(&all[i - 1]));
        }
        for other in &all {
            assert!(!seal.equivocates(other), "honest seals never equivocate");
        }
    }
    // Paging: `max`, then from the last seal's `last`.
    let page1 = reader.seals_after(&segment, Lsn(0), 2).await.unwrap();
    assert_eq!(page1.iter().map(|s| s.last).collect::<Vec<_>>(), vec![Lsn(2), Lsn(3)]);
    let page2 = reader.seals_after(&segment, page1[1].last, 2).await.unwrap();
    assert_eq!(page2.iter().map(|s| s.last).collect::<Vec<_>>(), vec![Lsn(5)]);
    assert!(page2[0].links_onto(&page1[1]));
    assert_eq!(reader.seals_after(&segment, Lsn(5), 10).await, Ok(Vec::new()));
    assert_eq!(reader.seals_after(&segment, Lsn(0), 0).await, Ok(Vec::new()));
    // From inside a batch: the batch holding the next position.
    let inside = reader.seals_after(&segment, Lsn(3), 1).await.unwrap();
    assert_eq!(inside[0].last, Lsn(5));

    // H6: the exact seal at T = 3 from every source agrees.
    let served = reader.seals_after(&segment, Lsn(2), 1).await.unwrap()[0];
    let captured = writer.committed_seal(Lsn(3)).unwrap();
    assert_eq!(batch(&served), batch(&captured));
    assert_eq!(batch(&writer.committed_seal_holding(Lsn(3)).unwrap()), batch(&captured));
    assert_eq!(batch(&reader.seal_holding(&segment, Lsn(3)).await.unwrap()), batch(&captured));
    // H8, H9: a position inside a batch gets that batch's seal.
    let holding = reader.seal_holding(&segment, Lsn(4)).await.unwrap();
    assert_eq!(batch(&holding), (Lsn(5), Lsn(3), a3.chain, a5.chain));
    assert!(holding.holds(Lsn(4)) && !holding.holds(Lsn(3)));
    assert_eq!(batch(&writer.committed_seal_holding(Lsn(4)).unwrap()), batch(&holding));
    assert_eq!(reader.seal_holding(&segment, Lsn(6)).await, Err(Refusal::NotFound));
    assert_eq!(writer.committed_seal_holding(Lsn(6)), Err(Refusal::NotFound));

    // A forged chain: another `previous` at 3 breaks the writer signature,
    // and the two seals of position 3 equivocate.
    let mut forged = captured;
    forged.previous = [9; 32];
    assert!(!verified(&segment, &forged));
    assert!(captured.equivocates(&forged));

    // Trim through 3: the base is 4.
    let root = Bytes::from_static(b"r@3");
    let cp = writer.checkpoint(Lsn(3), root_digest(&root), Lsn(0)).unwrap();
    roots.put(FetchedRoot {
        bytes: root,
        db: db.clone(),
        through: Lsn(3),
        chain: a3.chain,
        basis: RootBasis::Checkpoint(Box::new(cp.clone())),
    });
    log.trim(&segment, &cp).await.unwrap();
    assert_eq!(
        reader.seals_after(&segment, Lsn(2), 10).await,
        Err(Refusal::Trimmed { base: Lsn(4) })
    );
    assert_eq!(
        reader.seal_holding(&segment, Lsn(3)).await,
        Err(Refusal::Trimmed { base: Lsn(4) })
    );
    assert_eq!(
        reader.recovery_bound(&segment, &holding).await,
        Err(Refusal::Trimmed { base: Lsn(4) }),
    );
    let rest = reader.seals_after(&segment, Lsn(3), 10).await.unwrap();
    assert_eq!(rest.iter().map(batch).collect::<Vec<_>>(), vec![batch(&all[2])]);
    assert_eq!(batch(&reader.seal_holding(&segment, Lsn(5)).await.unwrap()), batch(&all[2]));
}

/// H1 across segments: a successor's first batch starts its own chain at
/// `chain_base(successor)` and `base - 1`; its predecessor link carries the
/// predecessor's seal at `E`, the one `seals_after` serves there; a
/// self-sealed predecessor's batch is still signed by
/// `committed_seal_holding` (`commit = E`).
pub async fn the_seal_chain_restarts_in_each_segment<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(402);
    let (_, first_w, first, a1) = hot_with(&log, &db, vec![record(b"a")]).await;
    latest_at(&log, &db, &first, Lsn(1)).await;
    let second_w = resealed(first_w.reseal(None).await);
    let second = hot(&log.head(&db).await.unwrap().unwrap());
    assert_eq!(second_w.segment(), &second);
    assert_eq!(second.genesis.base, Lsn(2));
    let Predecessor::Segment {
        end,
        chain,
        seal: Some(link),
        ..
    } = &second.genesis.predecessor
    else {
        panic!("a reseal links its predecessor with its seal at E");
    };
    assert_eq!((*end, *chain), (Lsn(1), a1.chain));
    assert_eq!(batch(link), (Lsn(1), Lsn(0), chain_base(first.id), a1.chain));
    assert!(verified(&first, link));
    let served = log.seals_after(&first, Lsn(0), 1).await.unwrap();
    assert_eq!(batch(&served[0]), batch(link));

    let a2 = second_w.append(Lsn(2), vec![record(b"b")]).await.unwrap();
    let own = latest_at(&log, &db, &second, Lsn(2)).await;
    assert_eq!(batch(&own), (Lsn(2), Lsn(1), chain_base(second.id), a2.chain));
    assert!(!own.verifies_batch(&first.genesis.header()), "each segment has its own key");

    // The predecessor's batch, re-signed by its own writer key at E.
    let held = second_w.committed_seal_holding(Lsn(1)).unwrap();
    assert_eq!(batch(&held), batch(link));
    assert_eq!(held.commit, Lsn(1));
    assert!(verified(&first, &held));
}

/// H9 and SEALREC-v1: once a segment is dropped, its seals are gone from
/// the keepers (`Punctured`).
pub async fn seal_holding_of_a_dropped_segment_is_punctured<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(404);
    let (_, first_w, first, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    let second_w = resealed(first_w.reseal(None).await);
    let a2 = second_w.append(Lsn(2), vec![record(b"b")]).await.unwrap();
    let held = log.seal_holding(&first, Lsn(1)).await.unwrap();
    assert_eq!(held.last, Lsn(1));
    let root = Bytes::from_static(b"r@2");
    let cp = second_w.checkpoint(Lsn(2), root_digest(&root), Lsn(0)).unwrap();
    roots.put(FetchedRoot {
        bytes: root,
        db: db.clone(),
        through: Lsn(2),
        chain: a2.chain,
        basis: RootBasis::Checkpoint(Box::new(cp.clone())),
    });
    assert_eq!(log.drop_segment(&first, &cp).await, Ok(()));
    assert_eq!(log.seal_holding(&first, Lsn(1)).await, Err(Refusal::Punctured));
    assert_eq!(log.seals_after(&first, Lsn(0), 1).await, Err(Refusal::Punctured));
    assert_eq!(log.recovery_bound(&first, &held).await, Err(Refusal::Punctured));
}

/// H5: `heads` answers each database in input order, `None` for an absent
/// one, as `head` does one by one; an empty input answers nothing.
pub async fn heads_answer_in_input_order<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let (a, b, absent) = (harness.db(405), harness.db(406), harness.db(407));
    let made_a = log.birth(&a, Birth::empty(a.db, Bytes::from_static(b"ra"))).await.unwrap();
    let cold_b = log.birth(&b, Birth::empty(b.db, Bytes::from_static(b"rb"))).await.unwrap();
    let (made_b, _writer) = hot_seal(&log, &b, cold_b.version).await;
    let answers = log.heads(&[b.clone(), absent.clone(), a.clone(), b.clone()]).await;
    assert_eq!(
        answers,
        vec![
            Ok(Some(made_b.clone())),
            Ok(None),
            Ok(Some(made_a.clone())),
            Ok(Some(made_b)),
        ]
    );
    for (db, answer) in [a, absent].iter().zip(log.heads(&[harness.db(405), harness.db(407)]).await) {
        assert_eq!(answer, log.head(db).await);
    }
    assert!(log.heads(&[]).await.is_empty());
    // More databases than the concurrency bound, in order.
    let many: Vec<DbRef> = (500..540).map(|n| harness.db(n)).collect();
    let answers = log.heads(&many).await;
    assert_eq!(answers.len(), many.len());
    assert!(answers.iter().all(|answer| answer == &Ok(None)));
}
