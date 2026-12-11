//! The contract's log types against test identities: genesis, checkpoint,
//! head-record and reader rules. An integration test because the identities
//! come from the dev-only `logkeeper-testkit`, which depends on this crate.

use bytes::Bytes;
use logkeeper_contract::*;
use logkeeper_testkit::TestIdentities;

fn member(keeper: u128, zone: &str) -> Member {
    Member {
        keeper: KeeperId(keeper),
        zone: Zone::new(zone).unwrap(),
    }
}

fn ids() -> &'static TestIdentities {
    static IDS: std::sync::OnceLock<TestIdentities> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let ids = TestIdentities::new();
        for k in 1..=6 {
            ids.issue(KeeperId(k));
        }
        ids
    })
}

fn certificate(segment: SegmentId, replies: &[(u128, u64, Digest32)]) -> FenceCertificate {
    FenceCertificate {
        replies: replies
            .iter()
            .map(|&(k, accepted, chain)| {
                SignedFenced::sign(
                    &ids().issue(KeeperId(k)),
                    segment,
                    Lsn(accepted),
                    chain,
                    1_000,
                )
                .unwrap()
            })
            .collect(),
    }
}

struct MapRoots(std::collections::HashMap<(DbRef, [u8; 32]), FetchedRoot>);

impl RootFetch for MapRoots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0.get(&(db.clone(), *digest)).cloned()
    }
}

fn db() -> DbRef {
    DbRef {
        cell: CellId::new("c").unwrap(),
        pool: PoolId::new("p").unwrap(),
        db: DbId(7),
    }
}

fn genesis() -> SegmentGenesis {
    SegmentGenesis {
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: db(),
        writer: [1; 32],
        writer_node: NodeId(2),
        segment_key: [5; 32],
        base: Lsn(11),
        predecessor: Predecessor::Segment {
            id: SegmentId(9),
            base: Lsn(5),
            end: Lsn(10),
            members: vec![member(1, "a"), member(2, "b"), member(3, "c")],
            chain: [6; 32],
            seal: Some(BatchSeal {
                last: Lsn(10),
                previous_last: Lsn(7),
                previous: [4; 32],
                chain: [6; 32],
                plain_root: [0; 32],
                commit: Lsn(9),
                signature: Signature([7; 64]),
            }),
            fence: certificate(SegmentId(9), &[(1, 10, [6; 32]), (2, 9, [8; 32])]),
            checkpoint: None,
        },
        members: vec![member(4, "a"), member(5, "b"), member(6, "c")],
        masking_base: Lsn(3),
        nonce: 42,
    }
}

#[test]
fn genesis_round_trips_and_header_id_matches() {
    let g = genesis();
    assert!(g.well_formed());
    assert_eq!(SegmentGenesis::decode(&g.bytes()), Some(g.clone()));
    assert_eq!(g.id(), g.header().id());
    let mut other = g.clone();
    other.nonce = 43;
    assert_ne!(g.id(), other.id());
    // L8: unknown/old format numbers are refused by shape checks.
    for bad_format in [LOG_FORMAT - 1, LOG_FORMAT + 1, 0] {
        let mut bad = g.clone();
        bad.format = bad_format;
        assert!(!bad.header().well_formed(), "header format {bad_format}");
        assert!(!bad.well_formed(), "genesis format {bad_format}");
        assert_eq!(SegmentGenesis::decode(&bad.bytes()), None);
        assert_eq!(SegmentHeader::decode(&bad.header().bytes()), None);
    }
    assert!(SegmentRef::new(g).consistent());
}

#[test]
fn changing_any_genesis_field_changes_the_id() {
    let g = genesis();
    let id = g.id();
    type Change = fn(&mut SegmentGenesis);
    let changes: [(&str, Change); 14] = [
        ("feed key", |g| {
            g.feed_key = logkeeper_contract::FeedKey::new(Bytes::from_static(b"other")).unwrap()
        }),
        ("format", |g| g.format += 1),
        ("db.cell", |g| g.db.cell = CellId::new("d").unwrap()),
        ("db.pool", |g| g.db.pool = PoolId::new("q").unwrap()),
        ("db.db", |g| g.db.db = DbId(8)),
        ("writer", |g| g.writer[0] ^= 1),
        ("writer_node", |g| g.writer_node = NodeId(3)),
        ("segment_key", |g| g.segment_key[0] ^= 1),
        ("base", |g| g.base = Lsn(12)),
        ("predecessor", |g| {
            if let Predecessor::Segment { end, .. } = &mut g.predecessor {
                end.0 += 1;
            }
        }),
        ("members", |g| g.members[0].keeper = KeeperId(9)),
        ("member zone", |g| {
            g.members[0].zone = Zone::new("z").unwrap()
        }),
        ("masking_base", |g| g.masking_base = Lsn(4)),
        ("nonce", |g| g.nonce += 1),
    ];
    for (field, change) in changes {
        let mut other = g.clone();
        change(&mut other);
        assert_ne!(other, g, "{field}");
        assert_ne!(other.id(), id, "{field}");
    }
}

#[test]
fn a_batch_signature_binds_the_genesis_feed_key() {
    let signer = Signer::from_seed(&[7; 32]);
    let mut genesis = genesis();
    genesis.segment_key = signer.public_key();
    let segment = genesis.id();
    let seal = BatchSeal::sign_batch(
        &signer,
        segment,
        genesis.base,
        genesis.predecessor_end(),
        chain_base(segment),
        [1; 32],
        [0; 32],
        genesis.predecessor_end(),
    );
    assert!(seal.verifies_batch(&genesis.header()));
    genesis.feed_key = FeedKey::new(Bytes::from_static(b"another key")).unwrap();
    assert!(!seal.verifies_batch(&genesis.header()));
}

#[test]
fn checkpoint_verify_checks_signature_db_and_fetched_root() {
    let writer = Signer::from_seed(&[42; 32]);
    let mut g = genesis();
    g.segment_key = writer.public_key();
    let seg = SegmentRef::new(g);
    let chain = chain_fold_leaves(chain_base(seg.id), &[[1; 32], [2; 32]]);
    let root_bytes = Bytes::from_static(b"root@12");
    let root_dig = root_digest(&root_bytes);
    // Ordinary BatchSeal (`SignKind::Batch`) at `through` is valid Committed evidence.
    let seal = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(12),
        Lsn(10),
        chain_base(seg.id),
        chain,
        [0; 32],
        Lsn(12),
    );
    let cp = Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), seal);

    let mut roots = MapRoots(Default::default());
    assert_eq!(
        cp.verify(ids(), &roots),
        Err(CheckpointError::RootUnavailable)
    );

    roots.0.insert(
        (db(), root_dig),
        FetchedRoot {
            bytes: root_bytes.clone(),
            db: db(),
            through: Lsn(12),
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    assert!(cp.verify(ids(), &roots).is_ok());
    assert_eq!(
        RootBasis::Checkpoint(Box::new(cp.clone())).check(
            &db(),
            Lsn(12),
            &chain,
            Lsn(11),
            Some(&root_bytes),
            ids(),
            Some(&NoRoots)
        ),
        Err(Refusal::RootUnavailable)
    );

    // A SignKind::Checkpoint signature is refused on Committed BatchSeal evidence.
    let payload = BatchSeal::payload(
        seg.id,
        Lsn(12),
        Lsn(10),
        &chain_base(seg.id),
        &chain,
        &[0; 32],
        Lsn(12),
    );
    let wrong_kind_seal = BatchSeal {
        last: Lsn(12),
        previous_last: Lsn(10),
        previous: chain_base(seg.id),
        chain,
        plain_root: [0; 32],
        commit: Lsn(12),
        signature: Signature(writer.sign(SignKind::Checkpoint, &payload)),
    };
    let bad_kind = Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), wrong_kind_seal);
    assert_eq!(
        bad_kind.verify(ids(), &roots),
        Err(CheckpointError::BadSignature)
    );

    // Wrong db is refused.
    let mut wrong_db = cp.clone();
    wrong_db.db.db = DbId(99);
    assert_eq!(
        wrong_db.verify(ids(), &roots),
        Err(CheckpointError::WrongDb)
    );

    // Committed evidence refusals: BelowBase (Malformed), SealMismatch, Uncommitted.
    let below_seal = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(10),
        Lsn(10),
        chain_base(seg.id),
        chain,
        [0; 32],
        Lsn(10),
    );
    let below = Checkpoint::committed(&seg, Lsn(10), chain, root_dig, Lsn(10), below_seal);
    assert_eq!(
        below.verify_evidence(ids()),
        Err(CheckpointError::Malformed)
    );

    let wrong_last_seal = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(10),
        chain_base(seg.id),
        chain,
        [0; 32],
        Lsn(13),
    );
    let wrong_last =
        Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), wrong_last_seal);
    assert_eq!(
        wrong_last.verify_evidence(ids()),
        Err(CheckpointError::SealMismatch)
    );

    let mut wrong_chain = chain;
    wrong_chain[0] ^= 1;
    let wrong_chain_seal = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(12),
        Lsn(10),
        chain_base(seg.id),
        wrong_chain,
        [0; 32],
        Lsn(12),
    );
    let bad_chain =
        Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), wrong_chain_seal);
    assert_eq!(
        bad_chain.verify_evidence(ids()),
        Err(CheckpointError::SealMismatch)
    );

    let uncommitted_seal = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(12),
        Lsn(10),
        chain_base(seg.id),
        chain,
        [0; 32],
        Lsn(11),
    );
    let uncommitted =
        Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), uncommitted_seal);
    assert_eq!(
        uncommitted.verify_evidence(ids()),
        Err(CheckpointError::Uncommitted)
    );

    // RootMismatch refusals from `Checkpoint::verify`: digest, through, chain, db.
    let mut bad_root_bytes = MapRoots(Default::default());
    bad_root_bytes.0.insert(
        (db(), root_dig),
        FetchedRoot {
            bytes: Bytes::from_static(b"wrong-root-bytes"),
            db: db(),
            through: Lsn(12),
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    assert_eq!(
        cp.verify(ids(), &bad_root_bytes),
        Err(CheckpointError::RootMismatch)
    );

    let mut bad_root_through = MapRoots(Default::default());
    bad_root_through.0.insert(
        (db(), root_dig),
        FetchedRoot {
            bytes: root_bytes.clone(),
            db: db(),
            through: Lsn(11),
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    assert_eq!(
        cp.verify(ids(), &bad_root_through),
        Err(CheckpointError::RootMismatch)
    );

    let mut bad_root_chain = MapRoots(Default::default());
    bad_root_chain.0.insert(
        (db(), root_dig),
        FetchedRoot {
            bytes: root_bytes.clone(),
            db: db(),
            through: Lsn(12),
            chain: wrong_chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    assert_eq!(
        cp.verify(ids(), &bad_root_chain),
        Err(CheckpointError::RootMismatch)
    );

    let mut bad_root_db = MapRoots(Default::default());
    let mut other_db = db();
    other_db.db = DbId(88);
    bad_root_db.0.insert(
        (db(), root_dig),
        FetchedRoot {
            bytes: root_bytes.clone(),
            db: other_db,
            through: Lsn(12),
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    assert_eq!(
        cp.verify(ids(), &bad_root_db),
        Err(CheckpointError::RootMismatch)
    );

    // Sealed checkpoint verifies only when max accepted E == through exactly.
    let cert = certificate(seg.id, &[(4, 12, chain), (5, 11, [9; 32])]);
    let sealed_cp = Checkpoint::sealed(&seg, Lsn(12), chain, root_dig, Lsn(11), cert.clone());
    assert!(sealed_cp.verify(ids(), &roots).is_ok());
    assert_eq!(Checkpoint::decode(&sealed_cp.bytes()), Some(sealed_cp));
    // through < E (11 < 12) is refused.
    let too_low = Checkpoint::sealed(&seg, Lsn(11), [9; 32], root_dig, Lsn(11), cert.clone());
    assert_eq!(
        too_low.verify_evidence(ids()),
        Err(CheckpointError::BadQuorum)
    );
    // through > E (13 > 12) is refused.
    let too_high = Checkpoint::sealed(&seg, Lsn(13), chain, root_dig, Lsn(11), cert);
    assert_eq!(
        too_high.verify_evidence(ids()),
        Err(CheckpointError::BadQuorum)
    );
}

#[test]
fn head_records_and_five_root_bases_round_trip() {
    let writer = Signer::from_seed(&[42; 32]);
    let mut g = genesis();
    g.segment_key = writer.public_key();
    let seg = SegmentRef::new(g.clone());
    let chain = chain_fold_leaves(chain_base(seg.id), &[[1; 32]]);
    let cp = Checkpoint::committed(
        &seg,
        Lsn(11),
        chain,
        root_digest(b"r"),
        Lsn(5),
        BatchSeal::sign_batch(
            &writer,
            seg.id,
            Lsn(11),
            Lsn(10),
            chain_base(seg.id),
            chain,
            [0; 32],
            Lsn(11),
        ),
    );
    for head in [
        Head::hot(g.clone()),
        Head::Cold(ColdImage {
            root: Bytes::from_static(b"empty"),
            basis: RootBasis::Empty,
            cut: Cut {
                through: Lsn(0),
                chain: EMPTY_CHAIN,
                last_masking: Lsn(0),
            },
        }),
        Head::Cold(ColdImage {
            root: Bytes::from_static(b"r"),
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            cut: Cut {
                through: Lsn(11),
                chain,
                last_masking: Lsn(5),
            },
        }),
        Head::Cold(ColdImage {
            root: Bytes::from_static(b"fork"),
            basis: RootBasis::Fork {
                parent: Box::new(cp.clone()),
                cap: Lsn(7),
            },
            cut: Cut {
                through: Lsn(7),
                chain: fork_chain(&cp, Lsn(7)),
                last_masking: Lsn(5),
            },
        }),
        Head::Cold(ColdImage {
            root: Bytes::from_static(b"reroot"),
            basis: RootBasis::Reroot {
                prev: Box::new(cp.clone()),
                leaves: vec![[9; 32]],
            },
            cut: Cut {
                through: Lsn(12),
                chain: chain_fold_leaves(chain, &[[9; 32]]),
                last_masking: Lsn(12),
            },
        }),
        Head::End {
            end: Lsn(11),
            root: Some(Bytes::from_static(b"r")),
            chain,
            basis: RootBasis::Lost {
                durable: DurablePoint::Checkpoint(Box::new(cp)),
                evidence: LossEvidence {
                    keepers: vec![KeeperId(5), KeeperId(6)],
                    statement: Bytes::from_static(b"ticket"),
                },
            },
            cause: EndCause::Lost {
                successor: Some((PoolId::new("q").unwrap(), DbId(3))),
            },
            last_masking: Lsn(5),
        },
    ] {
        let record = HeadRecord {
            db: g.db.clone(),
            feed_key: g.feed_key.clone(),
            version: HeadVersion(5),
            nonce: 77,
            head,
            annex: Bytes::from(vec![0xa7; MAX_HEAD_ANNEX]),
        };
        let encoded = record.bytes();
        assert_eq!(HeadRecord::decode(&encoded), Some(record.clone()));
        // L8: old HEAD_TAG and unknown LOG_FORMAT are refused.
        let mut old_tag = b"logkeeper/head/v20\0".to_vec();
        old_tag.extend_from_slice(&encoded[HEAD_TAG.len()..]);
        assert_eq!(HeadRecord::decode(&old_tag), None);
        for bad_fmt in [LOG_FORMAT - 1, LOG_FORMAT + 1] {
            let mut bad = encoded.clone();
            bad[HEAD_TAG.len()..HEAD_TAG.len() + 2].copy_from_slice(&bad_fmt.to_be_bytes());
            assert_eq!(HeadRecord::decode(&bad), None, "head format {bad_fmt}");
        }
        let annex_at = encoded.len() - MAX_HEAD_ANNEX - 4;
        assert_eq!(
            &encoded[annex_at..annex_at + 4],
            &(MAX_HEAD_ANNEX as u32).to_be_bytes()
        );
        assert!(HeadRecord::decode(&encoded[..annex_at]).is_none());
        assert!(HeadRecord::decode(&encoded[..encoded.len() - 1]).is_none());
        let mut oversize = record.clone();
        oversize.annex = Bytes::from(vec![0; MAX_HEAD_ANNEX + 1]);
        assert!(HeadRecord::decode(&oversize.bytes()).is_none());
    }
}

#[test]
fn a_reader_answers_only_a_committed_unfenced_target() {
    let q = |fenced, target, commit| Query {
        fenced,
        target: Lsn(target),
        commit: Lsn(commit),
        last_masking: Lsn(0),
    };
    assert_eq!(q(true, 5, 5).answerable(Lsn(9)), Answer::Reread);
    assert_eq!(q(false, 5, 4).answerable(Lsn(9)), Answer::Requery);
    assert_eq!(
        q(false, 5, 5).answerable(Lsn(4)),
        Answer::Apply { target: Lsn(5) }
    );
    assert_eq!(
        q(false, 5, 6).answerable(Lsn(5)),
        Answer::Serve { cut: Lsn(5) }
    );
}

/// TERM-v1 (TM1, TM7): an `End` head round-trips under each of its three
/// causes, a terminal memo of up to `MAX_TERMINAL_MEMO` bytes included; a
/// longer memo, a final segment of another database or above the end, and
/// an unknown cause byte do not decode.
#[test]
fn head_records_round_trip_every_end_cause() {
    let g = genesis();
    let seg = SegmentRef::new(g.clone());
    let chain = [3; 32];
    let cert = certificate(seg.id, &[(4, 12, chain), (5, 12, chain)]);
    let sealed = Checkpoint::sealed(&seg, Lsn(12), chain, NO_ROOT, Lsn(11), cert);
    let end = |root: Option<Bytes>, cause: EndCause| HeadRecord {
        db: g.db.clone(),
        feed_key: g.feed_key.clone(),
        version: HeadVersion(9),
        nonce: 5,
        annex: Bytes::new(),
        head: Head::End {
            end: Lsn(12),
            root,
            chain,
            basis: RootBasis::Checkpoint(Box::new(sealed.clone())),
            cause,
            last_masking: Lsn(11),
        },
    };
    let memo = Bytes::from(vec![1; MAX_TERMINAL_MEMO]);
    let records = [
        end(
            Some(Bytes::from_static(b"r")),
            EndCause::Moved {
                to: (PoolId::new("q").unwrap(), DbId(3)),
            },
        ),
        end(None, EndCause::Lost { successor: None }),
        end(
            None,
            EndCause::Lost {
                successor: Some((PoolId::new("q").unwrap(), DbId(4))),
            },
        ),
        end(
            None,
            EndCause::Terminal {
                last: Some(Box::new(g.clone())),
                memo: memo.clone(),
            },
        ),
        end(
            Some(Bytes::from_static(b"r")),
            EndCause::Terminal {
                last: None,
                memo: Bytes::new(),
            },
        ),
    ];
    for record in &records {
        assert_eq!(HeadRecord::decode(&record.bytes()), Some(record.clone()));
    }

    // A memo one byte over the limit: the u16 length before the memo, then
    // one more byte before the trailing `last_masking`.
    let mut long = records[3].bytes();
    let tail = long.len() - 4 - 8;
    let at = tail - MAX_TERMINAL_MEMO - 2;
    long[at..at + 2].copy_from_slice(&u16::try_from(MAX_TERMINAL_MEMO + 1).unwrap().to_be_bytes());
    long.insert(tail, 1);
    assert_eq!(
        HeadRecord::decode(&long),
        None,
        "a memo over MAX_TERMINAL_MEMO"
    );

    // The final segment must be the record's database's...
    let mut other = g.clone();
    other.db.db = DbId(77);
    assert_eq!(
        HeadRecord::decode(
            &end(
                None,
                EndCause::Terminal {
                    last: Some(Box::new(other)),
                    memo: Bytes::new()
                }
            )
            .bytes()
        ),
        None,
        "a final segment of another database"
    );
    // ...and start at or below `end + 1`.
    let mut above = g.clone();
    above.base = Lsn(14);
    assert_eq!(
        HeadRecord::decode(
            &end(
                None,
                EndCause::Terminal {
                    last: Some(Box::new(above)),
                    memo: Bytes::new()
                }
            )
            .bytes()
        ),
        None,
        "a final segment above the end"
    );
    let mut at_end = g.clone();
    at_end.base = Lsn(13);
    let record = end(
        None,
        EndCause::Terminal {
            last: Some(Box::new(at_end)),
            memo: Bytes::new(),
        },
    );
    assert_eq!(HeadRecord::decode(&record.bytes()), Some(record));

    // The cause byte precedes the successor flag, masking position and empty annex.
    let mut unknown = records[1].bytes();
    let cause_at = unknown.len() - 4 - 8 - 1 - 1;
    assert_eq!(unknown[cause_at], 2);
    unknown[cause_at] = 5;
    assert_eq!(HeadRecord::decode(&unknown), None, "an unknown cause byte");
}

#[test]
fn split_head_encoding_bounds_the_ordered_successors() {
    let g = genesis();
    let successors: Vec<_> = (0..MAX_SPLIT_SUCCESSORS)
        .map(|i| {
            let child = DbRef {
                db: DbId(100 + i as u128),
                ..g.db.clone()
            };
            (child, [i as u8; 32])
        })
        .collect();
    let record = |successors| HeadRecord {
        db: g.db.clone(),
        feed_key: g.feed_key.clone(),
        version: HeadVersion(2),
        nonce: 5,
        annex: Bytes::new(),
        head: Head::End {
            end: Lsn(0),
            root: Some(Bytes::from_static(b"r")),
            chain: EMPTY_CHAIN,
            basis: RootBasis::Empty,
            cause: EndCause::Split { successors },
            last_masking: Lsn(0),
        },
    };
    let ordered = record(successors.clone());
    let bytes = ordered.bytes();
    assert_eq!(HeadRecord::decode(&bytes), Some(ordered.clone()));

    let mut suffix = vec![4, MAX_SPLIT_SUCCESSORS as u8];
    for (child, digest) in &successors {
        for name in [child.cell.as_str(), child.pool.as_str()] {
            suffix.push(name.len() as u8);
            suffix.extend_from_slice(name.as_bytes());
        }
        suffix.extend_from_slice(&child.db.0.to_be_bytes());
        suffix.extend_from_slice(digest);
    }
    suffix.extend_from_slice(&0u64.to_be_bytes()); // last_masking
    suffix.extend_from_slice(&0u32.to_be_bytes()); // empty annex
    assert!(bytes.ends_with(&suffix));

    let tail_len = 8 + 4; // last_masking and empty annex length
    assert!(HeadRecord::decode(&bytes[..bytes.len() - tail_len - 1]).is_none());

    let mut extra = successors.clone();
    extra.push((
        DbRef {
            db: DbId(1000),
            ..g.db.clone()
        },
        [0; 32],
    ));
    let first = successors[0].clone();
    for invalid in [
        extra,
        vec![first.clone(), first.clone()],
        vec![(g.db.clone(), [0; 32])],
    ] {
        assert!(HeadRecord::decode(&record(invalid).bytes()).is_none());
    }

    let one = record(vec![first]).bytes();
    let digest_at = one.len() - tail_len - 32;
    let mut legacy = one[..digest_at].to_vec();
    let filter = b"private bound";
    legacy.extend_from_slice(&(filter.len() as u32).to_be_bytes());
    legacy.extend_from_slice(filter);
    legacy.extend_from_slice(&one[digest_at + 32..]);
    assert!(
        HeadRecord::decode(&legacy).is_none(),
        "old payload under current tag"
    );
    legacy[..HEAD_TAG.len()].copy_from_slice(b"logkeeper/head/v19\0");
    legacy[HEAD_TAG.len()..HEAD_TAG.len() + 2].copy_from_slice(&19u16.to_be_bytes());
    assert!(HeadRecord::decode(&legacy).is_none(), "v19 plaintext split");
}

/// TM1: an `End` head whose cause is `Lost` needs a `RootBasis::Lost` basis
/// (`UnprovenLoss` otherwise, decided before any verification). A `Lost`
/// basis under another cause is admitted iff its loss evidence verifies
/// (API-v1 §4.2); with the evidence stripped it is `UnprovenLoss`.
#[test]
fn an_end_cause_disagreeing_with_its_basis_is_refused() {
    let g = genesis();
    let seg = SegmentRef::new(g.clone());
    let chain = [3; 32];
    let cert = certificate(seg.id, &[(4, 12, chain), (5, 12, chain)]);
    let sealed = Checkpoint::sealed(&seg, Lsn(12), chain, NO_ROOT, Lsn(11), cert);
    let roots = MapRoots(std::collections::HashMap::new());
    let unlost = Head::End {
        end: Lsn(12),
        root: None,
        chain,
        basis: RootBasis::Checkpoint(Box::new(sealed)),
        cause: EndCause::Lost { successor: None },
        last_masking: Lsn(11),
    };
    assert_eq!(
        unlost.check_basis(&g.db, ids(), Some(&roots)),
        Err(Refusal::UnprovenLoss)
    );
    let lost_basis = |keepers: Vec<KeeperId>| RootBasis::Lost {
        durable: DurablePoint::Empty,
        evidence: LossEvidence {
            keepers,
            statement: Bytes::from_static(b"ticket"),
        },
    };
    let head = |basis: RootBasis, cause: EndCause| Head::End {
        end: Lsn(0),
        root: None,
        chain: EMPTY_CHAIN,
        basis,
        cause,
        last_masking: Lsn(0),
    };
    for cause in [
        EndCause::Terminal {
            last: None,
            memo: Bytes::new(),
        },
        EndCause::Moved {
            to: (PoolId::new("q").unwrap(), DbId(3)),
        },
        EndCause::Split {
            successors: vec![(
                DbRef {
                    db: DbId(8),
                    ..g.db.clone()
                },
                [6; 32],
            )],
        },
    ] {
        assert_eq!(
            head(lost_basis(vec![KeeperId(4), KeeperId(5)]), cause.clone()).check_basis(
                &g.db,
                ids(),
                Some(&roots)
            ),
            Ok(()),
            "verified loss evidence carried under {cause:?}"
        );
        for stripped in [vec![], vec![KeeperId(4)], vec![KeeperId(4), KeeperId(4)]] {
            assert_eq!(
                head(lost_basis(stripped), cause.clone()).check_basis(&g.db, ids(), Some(&roots)),
                Err(Refusal::UnprovenLoss),
                "loss evidence stripped under {cause:?}"
            );
        }
    }
}

#[test]
fn batch_seal_payload_and_signature_match_known_answer() {
    const CONTEXT: &[u8] = b"logkeeper/batch/v3\0";
    // Independently encoded, with three leaves at positions previous_last + 1 through + 3.
    const PAYLOAD: &[u8; 136] = b"\
        \x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\
        \x11\x12\x13\x14\x15\x16\x17\x1b\
        \x11\x12\x13\x14\x15\x16\x17\x18\
        0123456789abcdef0123456789abcdef\
        ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef\
        \xd7\x4f\x3d\x0e\x0c\x6f\x4d\xe3\x7a\xf8\xb6\x0a\xd2\x79\x90\x4f\
        \x5e\x8e\xe4\x81\x53\x7a\x06\xcb\x87\xfd\x17\x0a\x28\xfa\x71\x32\
        \x11\x12\x13\x14\x15\x16\x17\x18";
    const EMPTY_PAYLOAD: &[u8; 136] = b"\
        \x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\
        \x11\x12\x13\x14\x15\x16\x17\x18\
        \x11\x12\x13\x14\x15\x16\x17\x18\
        0123456789abcdef0123456789abcdef\
        0123456789abcdef0123456789abcdef\
        \x13\xef\x1a\xe7\xd1\x40\xae\xda\x90\xa0\xd4\x7f\xb2\x33\xb6\xcb\
        \xc7\xc3\x2a\xba\x52\xd7\xca\x85\x3a\x4d\x9d\x5b\xdf\x9f\x67\x9b\
        \x11\x12\x13\x14\x15\x16\x17\x18";
    const ROOT: [u8; 32] = [
        0xd7, 0x4f, 0x3d, 0x0e, 0x0c, 0x6f, 0x4d, 0xe3, 0x7a, 0xf8, 0xb6, 0x0a, 0xd2, 0x79, 0x90,
        0x4f, 0x5e, 0x8e, 0xe4, 0x81, 0x53, 0x7a, 0x06, 0xcb, 0x87, 0xfd, 0x17, 0x0a, 0x28, 0xfa,
        0x71, 0x32,
    ];
    const EMPTY: [u8; 32] = [
        0x13, 0xef, 0x1a, 0xe7, 0xd1, 0x40, 0xae, 0xda, 0x90, 0xa0, 0xd4, 0x7f, 0xb2, 0x33, 0xb6,
        0xcb, 0xc7, 0xc3, 0x2a, 0xba, 0x52, 0xd7, 0xca, 0x85, 0x3a, 0x4d, 0x9d, 0x5b, 0xdf, 0x9f,
        0x67, 0x9b,
    ];
    // OpenSSL Ed25519 over CONTEXT followed by the hand-encoded payload, from seed [0x42; 32].
    const PUBLIC_KEY: [u8; 32] = [
        0x21, 0x52, 0xf8, 0xd1, 0x9b, 0x79, 0x1d, 0x24, 0x45, 0x32, 0x42, 0xe1, 0x5f, 0x2e, 0xab,
        0x6c, 0xb7, 0xcf, 0xfa, 0x7b, 0x6a, 0x5e, 0xd3, 0x00, 0x97, 0x96, 0x0e, 0x06, 0x98, 0x81,
        0xdb, 0x12,
    ];
    const SIGNATURE: [u8; 64] = [
        0x74, 0x3f, 0xb8, 0x11, 0xcd, 0xd2, 0xc3, 0x0a, 0x94, 0x2d, 0xe9, 0x72, 0x5b, 0xc4, 0x2c,
        0x66, 0x54, 0xb2, 0x54, 0x0f, 0x8d, 0xe0, 0x2f, 0x1a, 0x61, 0x2c, 0x00, 0xc2, 0xf7, 0xd8,
        0x73, 0x76, 0x32, 0xdd, 0x4e, 0x6f, 0x11, 0x26, 0xfa, 0x35, 0xfd, 0xea, 0x89, 0x17, 0xbd,
        0xe6, 0xc8, 0x18, 0x83, 0xb6, 0xc4, 0x3c, 0xa4, 0xab, 0x33, 0x48, 0x66, 0xa6, 0x50, 0x1e,
        0xef, 0x3d, 0x3c, 0x0d,
    ];
    const EMPTY_SIGNATURE: [u8; 64] = [
        0x68, 0x9d, 0x18, 0x59, 0x8b, 0x17, 0x41, 0x09, 0x6f, 0x52, 0x83, 0x0f, 0x89, 0x91, 0xe7,
        0x21, 0x62, 0xa5, 0xff, 0x6c, 0xe7, 0xa4, 0x9e, 0xaf, 0x97, 0x46, 0xc5, 0x18, 0x41, 0x56,
        0xc3, 0x46, 0x40, 0x11, 0xa6, 0x9f, 0x5e, 0xfb, 0xbc, 0xf1, 0x1e, 0x79, 0x4c, 0x03, 0x13,
        0x42, 0x50, 0xcd, 0x4b, 0x5e, 0x9f, 0x98, 0x58, 0x61, 0xd3, 0x43, 0x19, 0x62, 0x3b, 0x0e,
        0x82, 0x0e, 0xe6, 0x03,
    ];

    let signer = Signer::from_seed(&[0x42; 32]);
    let segment = SegmentId(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
    let previous_last = Lsn(0x1112_1314_1516_1718);
    let first = Lsn(previous_last.0 + 1);
    let commits = [[1; 32], [2; 32], [3; 32]];
    assert_eq!(plain_root(first, commits.into_iter()), Some(ROOT));
    assert_eq!(plain_root(first, std::iter::empty()), Some(EMPTY));
    assert_eq!(EMPTY_PLAIN_ROOT, EMPTY);
    let previous = *b"0123456789abcdef0123456789abcdef";
    let seal = BatchSeal::sign_batch(
        &signer,
        segment,
        Lsn(previous_last.0 + 3),
        previous_last,
        previous,
        *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef",
        ROOT,
        previous_last,
    );
    let beacon = BatchSeal::sign_batch(
        &signer,
        segment,
        previous_last,
        previous_last,
        previous,
        previous,
        EMPTY_PLAIN_ROOT,
        previous_last,
    );
    assert_eq!(SignKind::Batch.context(), CONTEXT);
    assert_eq!(signer.public_key(), PUBLIC_KEY);
    for (seal, payload, signature) in [
        (seal, PAYLOAD, SIGNATURE),
        (beacon, EMPTY_PAYLOAD, EMPTY_SIGNATURE),
    ] {
        assert_eq!(seal.payload_of(segment).as_slice(), payload);
        assert_eq!(seal.signature.0, signature);
        assert!(verify_signature(
            &PUBLIC_KEY,
            SignKind::Batch,
            payload,
            &signature
        ));
    }
}

/// HEADS-v1 H1, H7: the seal is 184 bytes, round-trips, links onto the seal
/// of the batch before it, and two seals of one writer key that disagree
/// about a position equivocate, decided from the two seals alone.
#[test]
fn seal_chain_links_and_a_forged_chain_equivocates() {
    assert_eq!(logkeeper_contract::BATCH_SEAL_BYTES, 184);
    let writer = Signer::from_seed(&[42; 32]);
    let mut g = genesis();
    g.segment_key = writer.public_key();
    let seg = SegmentRef::new(g);
    let header = seg.genesis.header();
    // Batches (10, 12] and (12, 13] of segment base 11.
    let c12 = chain_fold_leaves(chain_base(seg.id), &[[1; 32], [2; 32]]);
    let c13 = chain_fold_leaves(c12, &[[3; 32]]);
    let first = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(12),
        Lsn(10),
        chain_base(seg.id),
        c12,
        [0; 32],
        Lsn(10),
    );
    let second = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        c12,
        c13,
        [0; 32],
        Lsn(12),
    );
    assert!(first.verifies_batch(&header) && second.verifies_batch(&header));
    assert!(first.span_valid(Lsn(11)) && second.span_valid(Lsn(11)));
    assert!(first.holds(Lsn(11)) && first.holds(Lsn(12)) && !first.holds(Lsn(13)));
    assert!(second.links_onto(&first));
    assert!(!first.links_onto(&second));
    let mut bytes = Vec::new();
    second.put(&mut bytes);
    assert_eq!(bytes.len(), 184);
    assert_eq!(BatchSeal::decode(&bytes), Some(second));
    let mut old = bytes.clone();
    old.drain(80..112); // The v2 seal omitted plain_root.
    assert_eq!(BatchSeal::decode(&old), None);
    let other_root = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        c12,
        c13,
        [1; 32],
        Lsn(12),
    );
    assert!(other_root.verifies_batch(&header));
    assert!(second.equivocates(&other_root) && other_root.equivocates(&second));
    assert!(!other_root.reseals(&second));

    // Changing `previous` or `previous_last` breaks the signature.
    let mut moved = second;
    moved.previous[0] ^= 1;
    assert!(!moved.verifies_batch(&header));
    let mut shifted = second;
    shifted.previous_last = Lsn(11);
    assert!(!shifted.verifies_batch(&header));
    // An honest re-signature (another commit) does not equivocate.
    let resigned = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        c12,
        c13,
        [0; 32],
        Lsn(13),
    );
    assert!(!second.equivocates(&resigned));
    assert!(!first.equivocates(&second) && !second.equivocates(&first));
    // A forged chain: the same key signs another history at 13 (another
    // `previous`), or a batch that overlaps (11, 13], or a successor of 12
    // that does not chain onto it. Each pair alone is evidence.
    let forged_previous = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        [9; 32],
        c13,
        [0; 32],
        Lsn(12),
    );
    assert!(second.equivocates(&forged_previous));
    let overlapping = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(11),
        c12,
        c13,
        [0; 32],
        Lsn(12),
    );
    assert!(second.equivocates(&overlapping));
    assert!(first.equivocates(&overlapping));
    let off_chain = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(14),
        Lsn(12),
        [9; 32],
        [8; 32],
        [0; 32],
        Lsn(12),
    );
    assert!(first.equivocates(&off_chain));
    assert!(!off_chain.links_onto(&first));
}

/// HEADS-v1 H1 (RTDB P29): a re-signature of a batch end keeps its
/// `previous_last` and `previous`. Batches base -> A@12 and A -> B@13; B@13
/// re-signed over the base (`previous_last` 10, `previous = chain_base`)
/// reaches 13 with the right chain but is not a re-signature of B: it
/// equivocates with it. An honest re-signature (another commit) is one.
#[test]
fn a_reseal_keeps_its_ends_previous() {
    let writer = Signer::from_seed(&[42; 32]);
    let mut g = genesis();
    g.segment_key = writer.public_key();
    let seg = SegmentRef::new(g);
    let base = chain_base(seg.id);
    let c12 = chain_fold_leaves(base, &[[1; 32], [2; 32]]);
    let c13 = chain_fold_leaves(c12, &[[3; 32]]);
    let b = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        c12,
        c13,
        [0; 32],
        Lsn(12),
    );
    let honest = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        c12,
        c13,
        [0; 32],
        Lsn(13),
    );
    assert!(honest.reseals(&b) && !honest.equivocates(&b));
    let over_base = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(10),
        base,
        c13,
        [0; 32],
        Lsn(13),
    );
    assert!(!over_base.reseals(&b) && over_base.equivocates(&b));
    let other_previous = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(13),
        Lsn(12),
        base,
        c13,
        [0; 32],
        Lsn(13),
    );
    assert!(!other_previous.reseals(&b) && other_previous.equivocates(&b));
    // A seal at another end is never a re-signature of `b`.
    let next = BatchSeal::sign_batch(
        &writer,
        seg.id,
        Lsn(14),
        Lsn(13),
        c13,
        [4; 32],
        [0; 32],
        Lsn(13),
    );
    assert!(!next.reseals(&b));
}

#[test]
fn successor_preserves_the_observed_head_on_ended_refusal() {
    let cold = Versioned {
        value: Head::Cold(ColdImage {
            root: Bytes::from_static(b"parked root"),
            basis: RootBasis::Empty,
            cut: Cut {
                through: Lsn(0),
                chain: EMPTY_CHAIN,
                last_masking: Lsn(0),
            },
        }),
        version: HeadVersion(8),
        annex: Bytes::from_static(b"host annex"),
    };
    let next = Next::End(Ending::Terminal {
        expected_end: Lsn(0),
        memo: Bytes::from_static(b"done"),
    });
    let Planned::Commit(value) = successor(&cold, next, Recovered::NotRun, None).unwrap() else {
        panic!("a cold terminal seal commits directly");
    };
    assert!(matches!(
        &value,
        Head::End { root: Some(root), basis: RootBasis::Empty, .. } if root.as_ref() == b"parked root"
    ));
    let ended = Versioned { value, ..cold };
    assert_eq!(
        successor(
            &ended,
            Next::Hot { checkpoint: None },
            Recovered::NotRun,
            None
        )
        .unwrap_err(),
        Refusal::Ended {
            current: Box::new(ended)
        },
    );
}

#[test]
fn successor_carries_the_recovered_certificate_and_cut_into_a_park() {
    let segment = SegmentRef::new(genesis());
    let current = Versioned {
        value: Head::hot(segment.genesis.clone()),
        version: HeadVersion(4),
        annex: Bytes::new(),
    };
    let root = Bytes::from_static(b"new root");
    let end = Lsn(14);
    let chain = [11; 32];
    let fence = certificate(segment.id, &[(4, end.0, chain), (5, end.0, chain)]);
    let next = Next::Park {
        root: root.clone(),
        through: end,
        chain,
        last_masking: Lsn(2),
    };
    assert!(matches!(
        successor(&current, next.clone(), Recovered::NotRun, None).unwrap(),
        Planned::Fence(old) if old == segment
    ));
    let recovered = || {
        Recovered::Ran(FenceOutcome::Fenced(Box::new(FenceRecovery {
            cut: Cut {
                through: end,
                chain,
                last_masking: Lsn(7),
            },
            seal: None,
            certificate: fence.clone(),
        })))
    };
    assert_eq!(
        successor(
            &current,
            Next::Park {
                root: root.clone(),
                through: end,
                chain: [12; 32],
                last_masking: Lsn(2)
            },
            recovered(),
            None,
        )
        .unwrap_err(),
        Refusal::ChainMismatch { chain },
    );
    let Planned::Commit(value) = successor(&current, next, recovered(), None).unwrap() else {
        panic!("a recovered park commits directly");
    };
    assert_eq!(
        value,
        Head::Cold(ColdImage {
            root: root.clone(),
            basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                &segment,
                end,
                chain,
                root_digest(&root),
                Lsn(7),
                fence,
            ))),
            cut: Cut {
                through: end,
                chain,
                last_masking: Lsn(7)
            },
        }),
    );
}

#[test]
fn successor_requests_the_birth_lookup_only_after_a_covered_loss() {
    let segment = SegmentRef::new(genesis());
    let current = Versioned {
        value: Head::hot(segment.genesis.clone()),
        version: HeadVersion(4),
        annex: Bytes::new(),
    };
    let next = |keepers| {
        Next::End(Ending::Lost {
            evidence: LossEvidence {
                keepers,
                statement: Bytes::from_static(b"destroyed"),
            },
            durable: None,
            successor: None,
        })
    };
    assert_eq!(
        successor(&current, next(vec![KeeperId(4)]), Recovered::NotRun, None).unwrap_err(),
        Refusal::UnprovenLoss,
    );
    assert_eq!(
        successor(
            &current,
            next(vec![KeeperId(4)]),
            Recovered::Ran(FenceOutcome::NoQuorum),
            None,
        )
        .unwrap_err(),
        Refusal::UnprovenLoss,
    );
    let next = next(vec![KeeperId(4), KeeperId(5)]);
    assert!(matches!(
        successor(&current, next.clone(), Recovered::NotRun, None).unwrap(),
        Planned::Fence(old) if old == segment
    ));
    let fence_end = Lsn(14);
    let chain = [11; 32];
    let fenced = FenceRecovery {
        cut: Cut {
            through: fence_end,
            chain,
            last_masking: Lsn(7),
        },
        seal: None,
        certificate: certificate(
            segment.id,
            &[(4, fence_end.0, chain), (5, fence_end.0, chain)],
        ),
    };
    assert_eq!(
        successor(
            &current,
            next.clone(),
            Recovered::Ran(FenceOutcome::Fenced(Box::new(fenced))),
            None,
        )
        .unwrap_err(),
        Refusal::NotLost,
    );
    let Planned::FindBirth {
        segment: lost,
        loss,
    } = successor(&current, next, Recovered::Ran(FenceOutcome::NoQuorum), None).unwrap()
    else {
        panic!("a loss without a checkpoint needs a birth lookup");
    };
    assert_eq!(lost, segment);
    assert!(matches!(
        BirthLoss::step(&lost.genesis.predecessor),
        BirthStep::Fetch {
            id: SegmentId(9),
            ..
        }
    ));
    assert!(matches!(
        loss.finish(&db(), DurablePoint::Empty, ids(), &NoRoots),
        Head::End {
            end: Lsn(0),
            chain: EMPTY_CHAIN,
            root: None,
            cause: EndCause::Lost { .. },
            ..
        }
    ));
}

/// A committed checkpoint of `db()` at 12, its root, and a root store that
/// serves it: the basis of a parked `Cold` head.
fn parked_checkpoint() -> (Checkpoint, Bytes, MapRoots) {
    let writer = Signer::from_seed(&[42; 32]);
    let mut g = genesis();
    g.segment_key = writer.public_key();
    let parked = SegmentRef::new(g);
    let chain = chain_fold_leaves(chain_base(parked.id), &[[1; 32], [2; 32]]);
    let root = Bytes::from_static(b"root@12");
    let seal = BatchSeal::sign_batch(
        &writer,
        parked.id,
        Lsn(12),
        Lsn(10),
        chain_base(parked.id),
        chain,
        [0; 32],
        Lsn(12),
    );
    let cp = Checkpoint::committed(&parked, Lsn(12), chain, root_digest(&root), Lsn(11), seal);
    let mut roots = MapRoots(Default::default());
    roots.0.insert(
        (db(), root_digest(&root)),
        FetchedRoot {
            bytes: root.clone(),
            db: db(),
            through: Lsn(12),
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    (cp, root, roots)
}

fn covering_loss() -> LossEvidence {
    LossEvidence {
        keepers: vec![KeeperId(4), KeeperId(5)],
        statement: Bytes::from_static(b"destroyed"),
    }
}

/// W2d-successor-effects ruling (API-v1 §4.2, SPEC §9): a covered loss with
/// `durable: None` after a wake from a checkpointed `Cold` head settles on the
/// checkpoint the walk discovers, its root fetched before the CAS, and passes
/// its own basis check. A checkpoint whose verification or fetch fails
/// definitely falls back to the birth basis.
#[test]
fn a_loss_after_a_checkpointed_wake_settles_on_the_fetched_root_or_the_birth_basis() {
    let (cp, root, roots) = parked_checkpoint();
    let cold = Versioned {
        value: Head::Cold(ColdImage {
            root: root.clone(),
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            cut: Cut {
                through: cp.through,
                chain: cp.chain,
                last_masking: cp.last_masking,
            },
        }),
        version: HeadVersion(4),
        annex: Bytes::new(),
    };
    assert_eq!(cold.value.check_basis(&db(), ids(), Some(&roots)), Ok(()));
    // The wake installs the parked checkpoint itself as the predecessor.
    let Planned::Install {
        base,
        predecessor,
        masking,
    } = successor(
        &cold,
        Next::Hot { checkpoint: None },
        Recovered::NotRun,
        None,
    )
    .unwrap()
    else {
        panic!("a cold wake installs a segment");
    };
    assert_eq!(*predecessor, Predecessor::Checkpoint(Box::new(cp.clone())));
    let mut woken = genesis();
    woken.base = base;
    woken.predecessor = *predecessor;
    woken.masking_base = masking;
    let hot = Versioned {
        value: Head::hot(woken),
        version: HeadVersion(5),
        annex: Bytes::new(),
    };
    let lost = || {
        let next = Next::End(Ending::Lost {
            evidence: covering_loss(),
            durable: None,
            successor: None,
        });
        let Planned::FindBirth { segment, loss } =
            successor(&hot, next, Recovered::Ran(FenceOutcome::NoQuorum), None).unwrap()
        else {
            panic!("a loss without a given checkpoint walks for its durable point");
        };
        // The walk finds the checkpoint without any predecessor fetch.
        let BirthStep::Found(point) = BirthLoss::step(&segment.genesis.predecessor) else {
            panic!("the woken segment names its checkpoint");
        };
        assert_eq!(point, DurablePoint::Checkpoint(Box::new(cp.clone())));
        (loss, point)
    };

    let (loss, point) = lost();
    let settled = loss.finish(&db(), point, ids(), &roots);
    assert_eq!(
        settled,
        Head::End {
            end: cp.through,
            root: Some(root.clone()),
            chain: cp.chain,
            basis: RootBasis::Lost {
                durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
                evidence: covering_loss(),
            },
            cause: EndCause::Lost { successor: None },
            last_masking: cp.last_masking,
        },
    );
    assert_eq!(settled.check_basis(&db(), ids(), Some(&roots)), Ok(()));
    assert_eq!(check_planned(&db(), &settled, ids()), Ok(()));

    // An unavailable root is a definite fetch failure: the birth basis.
    let (loss, point) = lost();
    let unfetched = loss.finish(&db(), point, ids(), &NoRoots);
    // So is a fetched root that does not match the checkpoint.
    let mut mismatched = MapRoots(Default::default());
    for ((key_db, digest), fetched) in &roots.0 {
        let mut fetched = fetched.clone();
        fetched.through = Lsn(11);
        mismatched.0.insert((key_db.clone(), *digest), fetched);
    }
    let (loss, point) = lost();
    let mismatch = loss.finish(&db(), point, ids(), &mismatched);
    for fallback in [unfetched, mismatch] {
        assert_eq!(
            fallback,
            Head::End {
                end: Lsn(0),
                root: None,
                chain: EMPTY_CHAIN,
                basis: RootBasis::Lost {
                    durable: DurablePoint::Empty,
                    evidence: covering_loss(),
                },
                cause: EndCause::Lost { successor: None },
                last_masking: Lsn(0),
            },
        );
        assert_eq!(fallback.check_basis(&db(), ids(), Some(&roots)), Ok(()));
        assert_eq!(check_planned(&db(), &fallback, ids()), Ok(()));
    }
}

/// The seal guard (W2d-successor-effects ruling): the head the defect
/// committed, a checkpoint-backed loss without the checkpoint's root, fails
/// its own basis check, so `check_planned` refuses it before any CAS.
#[test]
fn the_seal_guard_refuses_a_planned_head_that_fails_its_basis_check() {
    let (cp, root, _) = parked_checkpoint();
    let planned = |root: Option<Bytes>| Head::End {
        end: cp.through,
        root,
        chain: cp.chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
            evidence: covering_loss(),
        },
        cause: EndCause::Lost { successor: None },
        last_masking: cp.last_masking,
    };
    assert_eq!(
        check_planned(&db(), &planned(None), ids()),
        Err(Refusal::InvalidBasis)
    );
    assert_eq!(
        check_planned(&db(), &planned(Some(root.clone())), ids()),
        Ok(())
    );
    // A loss basis under another cause keeps the same root rule, and its
    // evidence must still verify (API-v1 §4.2).
    let terminal = |root: Option<Bytes>, evidence: LossEvidence| Head::End {
        end: cp.through,
        root,
        chain: cp.chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
            evidence,
        },
        cause: EndCause::Terminal {
            last: None,
            memo: Bytes::new(),
        },
        last_masking: cp.last_masking,
    };
    assert_eq!(
        check_planned(&db(), &terminal(None, covering_loss()), ids()),
        Err(Refusal::InvalidBasis)
    );
    assert_eq!(
        check_planned(&db(), &terminal(Some(root.clone()), covering_loss()), ids()),
        Ok(())
    );
    assert_eq!(
        check_planned(&db(), &terminal(Some(root), stripped_loss()), ids()),
        Err(Refusal::UnprovenLoss)
    );
}

/// Loss evidence that covers no lost quorum: a single keeper.
fn stripped_loss() -> LossEvidence {
    LossEvidence {
        keepers: vec![KeeperId(4)],
        statement: Bytes::from_static(b"destroyed"),
    }
}

/// The successor-basis ruling (API-v1 §4.2): a cold head born after a
/// declared loss and then ended `Terminal`, `Moved` or `Split`, without a
/// wake, carries forward the same `RootBasis::Lost` with the same verified
/// loss evidence, and the planned head passes `check_planned`. With the
/// evidence stripped, the same flow is refused `UnprovenLoss`. This is also
/// the mutation control for a cold successor that drops or rewrites the
/// evidence: the planned basis must equal the cold head's.
#[test]
fn an_end_of_a_cold_head_born_after_a_loss_carries_its_loss_evidence() {
    let (cp, root, _) = parked_checkpoint();
    let born = |durable: DurablePoint, evidence: LossEvidence| {
        let (root, cut) = match &durable {
            DurablePoint::Checkpoint(cp) => (
                root.clone(),
                Cut {
                    through: cp.through,
                    chain: cp.chain,
                    last_masking: cp.last_masking,
                },
            ),
            _ => (
                Bytes::from_static(b"reborn"),
                Cut {
                    through: Lsn(0),
                    chain: EMPTY_CHAIN,
                    last_masking: Lsn(0),
                },
            ),
        };
        Versioned {
            value: Head::Cold(ColdImage {
                root,
                basis: RootBasis::Lost { durable, evidence },
                cut,
            }),
            version: HeadVersion(2),
            annex: Bytes::new(),
        }
    };
    let endings = |end: Lsn| {
        [
            Next::End(Ending::Terminal {
                expected_end: end,
                memo: Bytes::from_static(b"done"),
            }),
            Next::End(Ending::Moved {
                to: (PoolId::new("q").unwrap(), DbId(3)),
                checkpoint: None,
            }),
            Next::End(Ending::Split {
                successors: vec![
                    (
                        DbRef {
                            db: DbId(8),
                            ..db()
                        },
                        [6; 32],
                    ),
                    (
                        DbRef {
                            db: DbId(9),
                            ..db()
                        },
                        [7; 32],
                    ),
                ],
                expected_end: end,
            }),
        ]
    };
    for durable in [
        DurablePoint::Empty,
        DurablePoint::Checkpoint(Box::new(cp.clone())),
    ] {
        let cold = born(durable.clone(), covering_loss());
        assert_eq!(
            cold.value.check_basis(&db(), ids(), None),
            Ok(()),
            "the birth is admitted"
        );
        let Head::Cold(ColdImage {
            basis: cold_basis,
            cut,
            ..
        }) = &cold.value
        else {
            unreachable!()
        };
        for next in endings(cut.through) {
            let Planned::Commit(ended) =
                successor(&cold, next.clone(), Recovered::NotRun, None).unwrap()
            else {
                panic!("a cold end commits directly: {next:?}");
            };
            let Head::End { basis, cause, .. } = &ended else {
                panic!("expected an end, got {ended:?}");
            };
            assert!(!matches!(cause, EndCause::Lost { .. }));
            assert_eq!(
                basis, cold_basis,
                "the end keeps the cold head's loss evidence: {next:?}"
            );
            assert_eq!(check_planned(&db(), &ended, ids()), Ok(()), "{next:?}");
        }

        // The same flow with the evidence stripped: the cold head fails its
        // own check, and so does every end planned from it.
        let stripped = born(durable, stripped_loss());
        assert_eq!(
            stripped.value.check_basis(&db(), ids(), None),
            Err(Refusal::UnprovenLoss)
        );
        for next in endings(cut.through) {
            let Planned::Commit(ended) =
                successor(&stripped, next.clone(), Recovered::NotRun, None).unwrap()
            else {
                panic!("a cold end commits directly: {next:?}");
            };
            assert_eq!(
                check_planned(&db(), &ended, ids()),
                Err(Refusal::UnprovenLoss),
                "{next:?}"
            );
        }
    }
}

#[test]
fn zone_names_have_the_genesis_byte_bound() {
    assert!(Zone::new("").is_none());
    assert!(Zone::new("a".repeat(256)).is_none());
    let zone = Zone::new("ü".repeat(127)).unwrap();
    assert_eq!(zone.as_str().len(), 254);
    assert!(Zone::new("ü".repeat(128)).is_none());
}

#[test]
fn the_cold_image_uses_the_canonical_register_field_order() {
    let record = HeadRecord {
        db: db(),
        feed_key: FeedKey::default(),
        version: HeadVersion(3),
        nonce: 8,
        head: Head::Cold(ColdImage {
            root: Bytes::from_static(b"r"),
            cut: Cut {
                through: Lsn(17),
                chain: [23; 32],
                last_masking: Lsn(12),
            },
            basis: RootBasis::Empty,
        }),
        annex: Bytes::from_static(b"x"),
    };
    let mut body = vec![2];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.push(b'r');
    body.extend_from_slice(&17u64.to_be_bytes());
    body.extend_from_slice(&[23; 32]);
    body.push(0);
    body.extend_from_slice(&12u64.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.push(b'x');

    let bytes = record.bytes();
    assert!(bytes.ends_with(&body));
    assert_eq!(HeadRecord::decode(&bytes), Some(record));
}
