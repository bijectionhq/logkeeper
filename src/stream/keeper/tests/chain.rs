//! Entries, links, round signing and the chain requests (sections 3, 4.4,
//! 4.5, 5.7 and 7): one test per request rule and per link rule.

use journal_history::{
    Certificate, LinkKind, Member, Statement, TreeHead, merkle, sign_round, stream_id,
};
use sha2::{Digest as _, Sha256};

use super::*;

const JOINER: KeeperId = KeeperId(4);

fn harness(keeper: KeeperId) -> Harness {
    let dir = tempdir().unwrap();
    let engine = Engine::open_test(dir.path(), keeper, Limits::default(), Arc::new(Allow)).unwrap();
    Harness { engine, dir }
}

fn reopen(test: Harness) -> Harness {
    let Harness { engine, dir } = test;
    let keeper = engine.keeper;
    drop(engine);
    let engine = Engine::open_test(dir.path(), keeper, Limits::default(), Arc::new(Allow)).unwrap();
    Harness { engine, dir }
}

fn member(keeper: KeeperId) -> Member {
    Member {
        keeper,
        key: test_signer(keeper).public_key(),
        attestation: None,
    }
}

fn genesis_digest(stream: StreamId) -> Digest {
    Sha256::digest(genesis(stream).as_bytes()).into()
}

fn link(
    stream: StreamId,
    index: u64,
    previous: Digest,
    epoch: u64,
    at: u64,
    kind: LinkKind,
) -> Link {
    Link {
        stream,
        index: LinkIndex(index),
        previous,
        epoch: Epoch(epoch),
        at: Lsn(at),
        kind,
    }
}

fn seal_kind() -> LinkKind {
    LinkKind::Seal {
        proposal: 1,
        identity: CLIENT.clone(),
    }
}

/// Link 1 of `stream`: the writer's seal at epoch 1, before any record.
fn seal_link(stream: StreamId) -> Link {
    link(stream, 1, genesis_digest(stream), 1, 0, seal_kind())
}

/// A `Reconfigure` after `previous` that puts `JOINER` in `slot`, with its admission.
fn reconfigure(stream: StreamId, index: u64, previous: &Link, slot: u8, at: u64) -> Link {
    let joiner = member(JOINER);
    let statement = Statement::Admission {
        previous: previous.digest(),
        member: joiner,
    };
    let admission = sign_round(&test_signer(JOINER), JOINER, &[statement])
        .pop()
        .unwrap();
    link(
        stream,
        index,
        previous.digest(),
        1,
        at,
        LinkKind::Reconfigure {
            slot,
            member: joiner,
            admission,
        },
    )
}

fn certify(link: &Link, signers: &[KeeperId]) -> CertifiedLink {
    CertifiedLink {
        link: link.clone(),
        shares: signers
            .iter()
            .map(|keeper| {
                sign_round(&test_signer(*keeper), *keeper, &[link.commit()])
                    .pop()
                    .unwrap()
            })
            .collect(),
    }
}

fn entries(
    stream: StreamId,
    epoch: u64,
    at: u64,
    entries: Vec<Entry>,
    head: u64,
    chain_head: u64,
) -> Request {
    Request::Append {
        stream,
        epoch: Epoch(epoch),
        at: Lsn(at),
        entries,
        head: Lsn(head),
        chain_head: LinkIndex(chain_head),
        certified: None,
    }
}

fn records(payloads: &[&'static [u8]]) -> Entry {
    Entry::Records(
        payloads
            .iter()
            .map(|payload| Bytes::from_static(payload))
            .collect(),
    )
}

fn leaf(stream: StreamId, at: u64, payload: &[u8]) -> Leaf {
    Leaf {
        stream,
        at: Lsn(at),
        writer_epoch: Epoch(1),
        payload_sha256: Sha256::digest(payload).into(),
        timing: None,
    }
}

fn root(stream: StreamId, payloads: &[&[u8]]) -> Digest {
    let hashes: Vec<Digest> = payloads
        .iter()
        .enumerate()
        .map(|(index, payload)| leaf(stream, index as u64 + 1, payload).hash())
        .collect();
    merkle::root(&hashes)
}

/// The reply's shares; each travels with the statement it signs.
fn shares(reply: &Reply) -> Vec<Share> {
    match reply {
        Reply::Sealed { shares, .. }
        | Reply::Synced { shares, .. }
        | Reply::Appended { shares, .. } => shares
            .iter()
            .map(|certificate| {
                assert_eq!(certificate.shares.len(), 1);
                certificate.shares[0].clone()
            })
            .collect(),
        other => panic!("no shares in {other:?}"),
    }
}

fn statements(reply: &Reply) -> Vec<Statement> {
    match reply {
        Reply::Sealed { shares, .. }
        | Reply::Synced { shares, .. }
        | Reply::Appended { shares, .. } => shares
            .iter()
            .map(|certificate| certificate.statement.clone())
            .collect(),
        other => panic!("no shares in {other:?}"),
    }
}

/// A stream sealed at epoch 1 whose writer appended its `Seal` link and two
/// records, and committed them all.
fn committed(test: &mut Harness, stream: StreamId) -> Vec<Reply> {
    test.writer(stream);
    [
        entries(
            stream,
            1,
            1,
            vec![Entry::Link(seal_link(stream)), records(&[b"a", b"b"])],
            0,
            0,
        ),
        entries(stream, 1, 3, vec![], 2, 1),
    ]
    .into_iter()
    .map(|request| test.signed([request]).pop().unwrap())
    .collect()
}

#[test]
fn links_take_no_lsn_and_commit_with_records() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    let replies = committed(&mut test, stream);
    assert!(matches!(
        &replies[0],
        Reply::Appended {
            tail: Lsn(2),
            chain_tail: LinkIndex(1),
            ..
        }
    ));
    let Reply::Checked(view) = test.send(check(stream)) else {
        panic!("missing stream");
    };
    assert_eq!(
        (view.tail, view.head, view.chain_tail, view.chain_head),
        (Lsn(2), Lsn(2), LinkIndex(1), LinkIndex(1))
    );
    assert_eq!(
        test.send(read(stream, 1)),
        page(1, 2, &[(1, b"a"), (2, b"b")]),
        "a read returns records only"
    );
    assert_eq!(
        test.send(recover(stream, 1, 1)),
        Reply::Entries {
            floor: Lsn(1),
            entries: vec![Entry::Link(seal_link(stream)), records(&[b"a", b"b"])],
            head: Lsn(2),
        },
        "recovery returns the links among the records"
    );
}

#[test]
fn a_round_signs_the_committed_head_and_link_once() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    let replies = committed(&mut test, stream);
    let key = test_signer(MEMBERS[0]).public_key();
    assert!(
        shares(&replies[0]).is_empty(),
        "accepting entries commits nothing, so nothing is signed"
    );
    let published = shares(&replies[1]);
    let head = Statement::Head(TreeHead {
        stream,
        size: 2,
        root: root(stream, &[b"a", b"b"]),
        link: LinkIndex(1),
        digest: seal_link(stream).digest(),
    });
    let committed_link = seal_link(stream).commit();
    assert_eq!(published.len(), 2, "one head and one link statement");
    assert_eq!(
        statements(&replies[1]),
        vec![head.clone(), committed_link.clone()]
    );
    assert_eq!(published[0].verify(&head, &key), Ok(()));
    assert_eq!(published[1].verify(&committed_link, &key), Ok(()));
    assert_eq!(
        published[0].signature, published[1].signature,
        "one signature covers the round"
    );
    assert_eq!(published[0].round_size, 2);
    assert!(
        published[0].verify(&committed_link, &key).is_err(),
        "a statement's path matches only its own position in the round"
    );
    // Two members' shares over the same head form a certificate.
    let mut second = harness(MEMBERS[1]);
    let other = shares(&committed(&mut second, stream)[1]);
    let certificate = Certificate {
        statement: head,
        shares: vec![published[0].clone(), other[0].clone()],
    };
    let ensemble = test_genesis(10, MEMBERS);
    let ensemble = journal_history::StreamGenesis::parse(&ensemble)
        .unwrap()
        .ensemble;
    assert_eq!(certificate.verify(&ensemble), Ok(()));
}

#[test]
fn a_keeper_never_signs_an_uncommitted_head() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let key = test_signer(MEMBERS[0]).public_key();
    // Accept two more records without committing them.
    let accepted = test.signed([entries(stream, 1, 3, vec![records(&[b"c", b"d"])], 2, 1)]);
    assert!(shares(&accepted[0]).is_empty());
    let tail = Statement::Head(TreeHead {
        stream,
        size: 4,
        root: root(stream, &[b"a", b"b", b"c", b"d"]),
        link: LinkIndex(1),
        digest: seal_link(stream).digest(),
    });
    let published = test.signed([entries(stream, 1, 5, vec![], 3, 1)]);
    let published = shares(&published[0]);
    assert_eq!(published.len(), 1);
    assert!(published[0].verify(&tail, &key).is_err());
    let head = Statement::Head(TreeHead {
        stream,
        size: 3,
        root: root(stream, &[b"a", b"b", b"c"]),
        link: LinkIndex(1),
        digest: seal_link(stream).digest(),
    });
    assert_eq!(published[0].verify(&head, &key), Ok(()));
}

#[test]
fn append_link_rules() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let first = seal_link(stream);
    let conflict = Reply::Refused(Refusal::Conflict { head: Lsn(2) });
    let unauthorized = Reply::Refused(Refusal::Unauthorized);
    let cases = [
        // index = chain_tail + 1
        (
            link(stream, 3, first.digest(), 1, 2, LinkKind::Delete),
            conflict.clone(),
        ),
        // previous = digest(chain_tail)
        (
            link(stream, 2, [9; 32], 1, 2, LinkKind::Delete),
            conflict.clone(),
        ),
        // at = the tail
        (
            link(stream, 2, first.digest(), 1, 1, LinkKind::Delete),
            conflict.clone(),
        ),
        // the promised epoch
        (
            link(stream, 2, first.digest(), 2, 2, LinkKind::Delete),
            unauthorized.clone(),
        ),
        // a Seal link names the promise exactly
        (
            link(
                stream,
                2,
                first.digest(),
                1,
                2,
                LinkKind::Seal {
                    proposal: 1,
                    identity: OTHER.clone(),
                },
            ),
            unauthorized.clone(),
        ),
        // roster kinds belong to the journal stream
        (
            link(
                stream,
                2,
                first.digest(),
                1,
                2,
                LinkKind::Retire { keeper: MEMBERS[2] },
            ),
            conflict.clone(),
        ),
    ];
    for (link, refusal) in cases {
        assert_eq!(
            test.send(entries(stream, 1, 3, vec![Entry::Link(link.clone())], 2, 1)),
            refusal,
            "accepted {link:?}"
        );
    }
    // A Reconfigure changes one slot and carries the joiner's admission.
    let joined = reconfigure(stream, 2, &first, 2, 2);
    let mut forged = joined.clone();
    if let LinkKind::Reconfigure { admission, .. } = &mut forged.kind {
        admission.signature[0] ^= 1;
    }
    assert_eq!(
        test.send(entries(stream, 1, 3, vec![Entry::Link(forged)], 2, 1)),
        unauthorized
    );
    let mut duplicate = joined.clone();
    if let LinkKind::Reconfigure { member, .. } = &mut duplicate.kind {
        *member = self::member(MEMBERS[1]);
    }
    assert_eq!(
        test.send(entries(stream, 1, 3, vec![Entry::Link(duplicate)], 2, 1)),
        unauthorized,
        "a Reconfigure may not repeat a member"
    );
    assert!(matches!(
        test.send(entries(
            stream,
            1,
            3,
            vec![Entry::Link(joined.clone())],
            2,
            1
        )),
        Reply::Appended {
            chain_tail: LinkIndex(2),
            ..
        }
    ));
    assert_eq!(
        test.engine.streams[&stream].ensemble(),
        Some([MEMBERS[0], MEMBERS[1], JOINER])
    );
    // An identical retry is accepted; a different entry at a held position is not.
    assert!(matches!(
        test.send(entries(stream, 1, 3, vec![Entry::Link(joined)], 2, 1)),
        Reply::Appended {
            chain_tail: LinkIndex(2),
            ..
        }
    ));
}

#[test]
fn the_publication_cut_holds_its_links() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    test.writer(stream);
    test.send(entries(
        stream,
        1,
        1,
        vec![Entry::Link(seal_link(stream)), records(&[b"a", b"b"])],
        0,
        0,
    ));
    // Link 1 sits at 0, below head 2, but above chain head 0.
    assert_eq!(
        test.send(entries(stream, 1, 3, vec![], 2, 0)),
        Reply::Refused(Refusal::AboveHead { head: Lsn(0) })
    );
    // The link at the chain head must lie at or below the head.
    assert_eq!(
        test.send(entries(stream, 1, 3, vec![], 2, 2)),
        Reply::Refused(Refusal::AboveHead { head: Lsn(0) })
    );
    assert!(matches!(
        test.send(entries(stream, 1, 3, vec![], 0, 1)),
        Reply::Appended { .. }
    ));
}

#[test]
fn a_committed_delete_erases_the_records_and_keeps_a_tombstone() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let delete = link(
        stream,
        2,
        seal_link(stream).digest(),
        1,
        2,
        LinkKind::Delete,
    );
    test.send(entries(
        stream,
        1,
        3,
        vec![Entry::Link(delete.clone())],
        2,
        1,
    ));
    assert_eq!(
        test.send(entries(stream, 1, 3, vec![records(&[b"late"])], 2, 1)),
        Reply::Refused(Refusal::Deleted),
        "no record follows a Delete"
    );
    let ledger = test
        .dir
        .path()
        .join("history")
        .join(format!("{:032x}.leaves", stream.0));
    assert!(ledger.exists());
    // The publication that commits the Delete is answered after the erasure.
    assert!(matches!(
        test.send(entries(stream, 1, 3, vec![], 2, 2)),
        Reply::Appended { .. }
    ));
    assert!(!ledger.exists(), "the ledger is retired with the stream");
    assert_eq!(test.send(check(stream)), Reply::Refused(Refusal::Deleted));
    assert_eq!(test.send(create(stream)), Reply::Refused(Refusal::Deleted));
    let mut test = reopen(test);
    assert_eq!(test.send(create(stream)), Reply::Refused(Refusal::Deleted));
    assert_eq!(
        served(&mut test, stream),
        vec![
            (seal_link(stream), vec![MEMBERS[0]]),
            (delete, vec![MEMBERS[0]])
        ],
        "the tombstone keeps the chain, with this keeper's share of each link"
    );
}

/// The links `Chain` serves, each with the keepers whose shares it carries,
/// after checking every share against that keeper's key.
fn served(test: &mut Harness, stream: StreamId) -> Vec<(Link, Vec<KeeperId>)> {
    let Reply::Chain {
        genesis: served,
        links,
        ..
    } = test.send(Request::Chain {
        stream,
        from: LinkIndex(0),
    })
    else {
        panic!("the keeper serves the chain");
    };
    assert_eq!(served, genesis(stream));
    links
        .into_iter()
        .map(|certified| {
            let statement = certified.link.commit();
            let keepers = certified
                .shares
                .iter()
                .map(|share| {
                    assert_eq!(share.verify(&statement, &member(share.keeper).key), Ok(()));
                    share.keeper
                })
                .collect();
            (certified.link, keepers)
        })
        .collect()
}

/// A keeper keeps its own share of every link it commits and serves it with
/// `Chain`, so the shares of any two members that committed a link certify it
/// even when its writer stopped before piggybacking the certificate. A restart
/// before any checkpoint signs the committed link again, and a piggybacked
/// certificate adds the other members' shares, one per keeper.
#[test]
fn a_keeper_keeps_and_serves_its_own_share_of_each_committed_link() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    test.writer(stream);
    test.send(entries(
        stream,
        1,
        1,
        vec![Entry::Link(seal_link(stream)), records(&[b"a"])],
        0,
        0,
    ));
    assert_eq!(
        served(&mut test, stream),
        Vec::new(),
        "an uncommitted link is neither served nor signed"
    );
    test.send(entries(stream, 1, 2, vec![], 1, 1));
    let own = vec![(seal_link(stream), vec![MEMBERS[0]])];
    assert_eq!(served(&mut test, stream), own);

    // Restarting before a checkpoint signs the committed link again.
    let mut test = reopen(test);
    assert_eq!(served(&mut test, stream), own);

    // A piggybacked certificate merges: one share per keeper.
    let piggyback = Request::Append {
        stream,
        epoch: Epoch(1),
        at: Lsn(2),
        entries: Vec::new(),
        head: Lsn(1),
        chain_head: LinkIndex(1),
        certified: Some(Certified {
            head: Certificate {
                statement: Statement::Head(TreeHead {
                    stream,
                    size: 1,
                    root: root(stream, &[b"a"]),
                    link: LinkIndex(1),
                    digest: seal_link(stream).digest(),
                }),
                shares: Vec::new(),
            },
            links: vec![certify(&seal_link(stream), &MEMBERS[..2])],
        }),
    };
    assert!(matches!(test.send(piggyback), Reply::Appended { .. }));
    let merged = vec![(seal_link(stream), vec![MEMBERS[0], MEMBERS[1]])];
    assert_eq!(served(&mut test, stream), merged);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    test.engine.drain_checkpoints().unwrap();
    let mut test = reopen(test);
    assert_eq!(served(&mut test, stream), merged);
}

#[test]
fn create_checks_the_genesis_keys_and_derives_the_id() {
    let mut test = Harness::new(Limits::default());
    let genesis = test_genesis(77, MEMBERS);
    let id = stream_id(&genesis);
    assert_eq!(id, genesis.stream_id());
    assert_eq!(
        test.send(Request::Create {
            genesis: genesis.clone(),
            roster: Vec::new(),
        }),
        Reply::Created
    );
    assert!(matches!(test.send(check(id)), Reply::Checked(_)));
    assert_eq!(
        test.send(Request::Create {
            genesis,
            roster: Vec::new()
        }),
        Reply::Created,
        "an identical genesis creates the same stream"
    );
    let mut wrong = [member(MEMBERS[0]), member(MEMBERS[1]), member(MEMBERS[2])];
    wrong[0].key = test_signer(KeeperId(9)).public_key();
    let wrong = journal_history::genesis(
        journal_history::JournalId(1),
        &CLIENT,
        78,
        LinkIndex(0),
        &wrong,
    );
    assert_eq!(
        test.send(Request::Create {
            genesis: wrong,
            roster: Vec::new()
        }),
        Reply::Refused(Refusal::Unauthorized),
        "a genesis naming this keeper under a key it does not hold"
    );
    let outside = test_genesis(79, [MEMBERS[1], MEMBERS[2], JOINER]);
    assert_eq!(
        test.send(Request::Create {
            genesis: outside,
            roster: Vec::new()
        }),
        Reply::Refused(Refusal::Unauthorized),
        "a genesis that does not name this keeper"
    );
}

#[test]
fn seal_refuses_a_chain_head_behind_a_committed_move() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let seal = |chain_head: u64| Request::Seal {
        stream,
        epoch: Epoch(2),
        proposal: 2,
        chain_head: LinkIndex(chain_head),
        certified: None,
    };
    // Newer `Seal` links move no member: the seal's election adopts them.
    assert!(matches!(test.send(seal(0)), Reply::Sealed { .. }));
    let first = seal_link(stream);
    let moved = reconfigure(stream, 2, &first, 2, 2);
    let mut test = Harness::new(Limits::default());
    committed(&mut test, stream);
    test.send(entries(
        stream,
        1,
        3,
        vec![Entry::Link(moved.clone())],
        2,
        1,
    ));
    test.send(entries(stream, 1, 3, vec![], 2, 2));
    let stale = |test: &mut Harness, chain_head: u64| match test.send(seal(chain_head)) {
        Reply::Refused(Refusal::Stale { links }) => links
            .into_iter()
            .map(|certified| certified.link)
            .collect::<Vec<_>>(),
        other => panic!("not refused as stale: {other:?}"),
    };
    assert_eq!(stale(&mut test, 0), vec![first, moved.clone()]);
    assert_eq!(stale(&mut test, 1), vec![moved]);
    assert!(matches!(test.send(seal(2)), Reply::Sealed { .. }));
}

/// The authority of a stream whose chain is `links`, certified by the first two members.
fn authority(stream: StreamId, links: &[Link]) -> Authority {
    Authority {
        journal: Vec::new(),
        genesis: genesis(stream),
        links: links
            .iter()
            .map(|link| certify(link, &MEMBERS[..2]))
            .collect(),
    }
}

fn list_request(member: KeeperId, cursor: StreamId, max: u32) -> Request {
    Request::List {
        cursor,
        member,
        max,
    }
}

fn list(test: &mut Harness, member: KeeperId) -> Reply {
    test.send(list_request(member, StreamId(0), LIST_MAX))
}

#[test]
fn list_paginates_one_member_in_stream_order() {
    let mut keeper = memory::Memory::default();
    let limits = Limits::default();
    let mut call = |request| keeper.call(MEMBERS[0], &CLIENT, request, &limits);
    let mut expected = Vec::new();
    for nonce in 1..=u128::from(LIST_MAX) + 3 {
        if nonce % 257 == 0 {
            assert_eq!(
                call(Request::Create {
                    genesis: test_genesis(nonce, [MEMBERS[0], KeeperId(4), KeeperId(5)]),
                    roster: Vec::new(),
                }),
                Reply::Created
            );
        }
        let genesis = test_genesis(nonce, MEMBERS);
        expected.push((genesis.stream_id(), MEMBERS));
        assert_eq!(
            call(Request::Create {
                genesis,
                roster: Vec::new(),
            }),
            Reply::Created
        );
    }
    expected.sort_unstable_by_key(|(id, _)| *id);
    let member = MEMBERS[1];
    let (first, rest) = expected.split_at(LIST_MAX as usize);
    assert_eq!(
        call(list_request(member, StreamId(0), u32::MAX)),
        Reply::Listed {
            streams: first.to_vec(),
        }
    );
    assert_eq!(
        call(list_request(member, first.last().unwrap().0, LIST_MAX)),
        Reply::Listed {
            streams: rest.to_vec(),
        }
    );
    assert_eq!(
        call(list_request(member, first[0].0, 2)),
        Reply::Listed {
            streams: first[1..3].to_vec(),
        }
    );
    for request in [
        list_request(member, StreamId(0), 0),
        list_request(member, expected.last().unwrap().0, LIST_MAX),
        list_request(member, StreamId(u128::MAX), LIST_MAX),
        list_request(KeeperId(6), StreamId(0), LIST_MAX),
    ] {
        assert_eq!(call(request), Reply::Listed { streams: vec![] });
    }
}

#[test]
fn list_tracks_the_installed_ensemble_across_sync_and_reopen() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let first = seal_link(stream);
    let moved = reconfigure(stream, 2, &first, 2, 2);
    let initial = Reply::Listed {
        streams: vec![(stream, MEMBERS)],
    };
    let accepted = Reply::Listed {
        streams: vec![(stream, [MEMBERS[0], MEMBERS[1], JOINER])],
    };
    let installed = Reply::Listed {
        streams: vec![(stream, [JOINER, MEMBERS[1], MEMBERS[2]])],
    };
    let empty = Reply::Listed { streams: vec![] };
    let replies = test.batch([
        list_request(MEMBERS[2], StreamId(0), 1),
        entries(stream, 1, 3, vec![Entry::Link(moved)], 2, 1),
        list_request(MEMBERS[2], StreamId(0), 1),
        list_request(JOINER, StreamId(0), 1),
    ]);
    assert_eq!(replies[0], initial);
    assert!(matches!(
        replies[1],
        Reply::Appended {
            chain_tail: LinkIndex(2),
            ..
        }
    ));
    assert_eq!(replies[2], initial);
    assert_eq!(replies[3], accepted);

    let mut test = reopen(test);
    assert_eq!(list(&mut test, JOINER), accepted);
    assert_eq!(list(&mut test, MEMBERS[2]), initial);
    assert!(matches!(test.send(seal(stream, 2)), Reply::Sealed { .. }));
    let sync = |entries, complete| Request::Sync {
        stream,
        epoch: Epoch(2),
        floor: Lsn(1),
        bookmark: None,
        replay: None,
        from: Lsn(3),
        entries,
        leaves: Vec::new(),
        head: Lsn(2),
        chain_head: LinkIndex(1),
        complete,
        certified: None,
    };
    let alternate = reconfigure(stream, 2, &first, 0, 2);
    let mut invalid = alternate.clone();
    if let LinkKind::Reconfigure { slot, .. } = &mut invalid.kind {
        *slot = 3;
    }
    assert_eq!(
        test.send(sync(vec![Entry::Link(invalid)], false)),
        Reply::Refused(Refusal::Conflict { head: Lsn(2) })
    );
    assert_eq!(
        test.send(sync(vec![Entry::Link(alternate)], false)),
        synced(Lsn(2))
    );
    assert_eq!(list(&mut test, JOINER), accepted);
    assert_eq!(test.send(sync(vec![], true)), synced(Lsn(2)));
    assert_eq!(list(&mut test, JOINER), installed);
    assert_eq!(list(&mut test, MEMBERS[0]), initial);
    assert_eq!(list(&mut test, MEMBERS[2]), initial);

    assert!(matches!(
        test.send(entries(stream, 2, 3, vec![], 2, 2)),
        Reply::Appended { .. }
    ));
    assert_eq!(list(&mut test, MEMBERS[0]), empty);
    assert_eq!(list(&mut test, MEMBERS[2]), installed);

    test.engine.wal.rotate(&test.engine.streams).unwrap();
    test.engine.drain_checkpoints().unwrap();
    let mut test = reopen(test);
    assert_eq!(list(&mut test, JOINER), installed);
    assert_eq!(list(&mut test, MEMBERS[0]), empty);
    assert_eq!(list(&mut test, MEMBERS[2]), installed);
}

#[test]
fn a_joined_learner_accepts_appends_and_admits_itself() {
    let mut learner = harness(JOINER);
    let stream = *A;
    let first = seal_link(stream);
    let mut tampered = authority(stream, std::slice::from_ref(&first));
    tampered.links[0].shares.pop();
    assert_eq!(
        learner.send(Request::Join {
            stream,
            authority: tampered
        }),
        Reply::Refused(Refusal::Unauthorized),
        "an authority whose link lacks a certificate"
    );
    assert_eq!(
        list(&mut learner, MEMBERS[0]),
        Reply::Listed { streams: vec![] }
    );
    assert_eq!(
        learner.send(Request::Join {
            stream,
            authority: authority(stream, std::slice::from_ref(&first)),
        }),
        Reply::Joined
    );
    assert_eq!(
        list(&mut learner, MEMBERS[0]),
        Reply::Listed {
            streams: vec![(stream, MEMBERS)],
        }
    );
    assert_eq!(list(&mut learner, JOINER), Reply::Listed { streams: vec![] });
    let Reply::Checked(view) = learner.send(check(stream)) else {
        panic!("missing learner copy");
    };
    assert_eq!(
        learner.engine.streams[&stream].ensemble(),
        Some(MEMBERS),
        "a learner is outside the ensemble"
    );
    assert_eq!(
        (view.chain_tail, view.chain_head),
        (LinkIndex(1), LinkIndex(1))
    );
    let seal = Request::Seal {
        stream,
        epoch: Epoch(1),
        proposal: 1,
        chain_head: LinkIndex(1),
        certified: None,
    };
    assert!(matches!(learner.send(seal), Reply::Sealed { .. }));
    // The writer syncs the learner from the floor with the committed history.
    let synced = learner.signed([Request::Sync {
        stream,
        epoch: Epoch(1),
        floor: Lsn(1),
        bookmark: None,
        replay: None,
        from: Lsn(1),
        entries: vec![records(&[b"a", b"b"])],
        leaves: Vec::new(),
        head: Lsn(2),
        chain_head: LinkIndex(1),
        complete: true,
        certified: None,
    }]);
    let Reply::Synced {
        tail: Lsn(2),
        admission: Some(admission),
        ..
    } = &synced[0]
    else {
        panic!("a complete learner did not admit itself: {synced:?}");
    };
    let statement = Statement::Admission {
        previous: first.digest(),
        member: member(JOINER),
    };
    assert_eq!(admission.verify(&statement, &member(JOINER).key), Ok(()));
    let appended = learner.signed([entries(stream, 1, 3, vec![records(&[b"c"])], 2, 1)]);
    assert!(
        matches!(
            &appended[0],
            Reply::Appended {
                tail: Lsn(3),
                admission: Some(_),
                ..
            }
        ),
        "a learner accepts appends: {appended:?}"
    );
    // A learner signs no head: it is not a member.
    let published = learner.signed([entries(stream, 1, 4, vec![], 3, 1)]);
    assert!(shares(&published[0]).is_empty());
}

#[test]
fn join_and_discard_refuse_an_authority_shorter_than_the_committed_chain() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let Reply::Chain { links, .. } = test.send(Request::Chain {
        stream,
        from: LinkIndex(0),
    }) else {
        panic!("the keeper serves the chain");
    };
    let stale = Reply::Refused(Refusal::Stale { links });
    assert_eq!(
        test.send(Request::Join {
            stream,
            authority: authority(stream, &[])
        }),
        stale
    );
    assert_eq!(
        test.send(Request::Discard {
            stream,
            authority: authority(stream, &[])
        }),
        stale
    );
}

#[test]
fn a_departed_copy_refuses_everything_except_chain_reads() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let first = seal_link(stream);
    // MEMBERS[0] still governs: it may not discard its own copy.
    assert_eq!(
        test.send(Request::Discard {
            stream,
            authority: authority(stream, std::slice::from_ref(&first)),
        }),
        Reply::Refused(Refusal::Unauthorized)
    );
    let moved = reconfigure(stream, 2, &first, 0, 2);
    let tip = authority(stream, &[first, moved]);
    assert_eq!(
        list(&mut test, MEMBERS[0]),
        Reply::Listed {
            streams: vec![(stream, MEMBERS)],
        }
    );
    assert_eq!(
        test.send(Request::Discard {
            stream,
            authority: tip.clone()
        }),
        Reply::Discarded
    );
    assert_eq!(list(&mut test, MEMBERS[0]), Reply::Listed { streams: vec![] });
    let listed = Reply::Listed {
        streams: vec![(stream, [JOINER, MEMBERS[1], MEMBERS[2]])],
    };
    assert_eq!(list(&mut test, JOINER), listed);
    let departed = Reply::Refused(Refusal::Departed);
    for request in [
        check(stream),
        read(stream, 1),
        seal(stream, 3),
        create(stream),
        Request::Join {
            stream,
            authority: tip.clone(),
        },
        Request::Leaves {
            stream,
            from: Lsn(1),
            max: 10,
        },
    ] {
        assert_eq!(test.send(request.clone()), departed, "served {request:?}");
    }
    let mut test = reopen(test);
    assert_eq!(test.send(check(stream)), departed);
    assert_eq!(
        test.send(Request::Chain {
            stream,
            from: LinkIndex(0)
        }),
        Reply::Chain {
            genesis: genesis(stream),
            links: tip.links,
            roster: Vec::new(),
        }
    );
    assert_eq!(
        list(&mut test, JOINER),
        listed,
        "a departed copy is listed under the ensemble that excludes it"
    );
}

#[test]
fn proof_reads_serve_leaves_paths_and_consistency() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let payloads: [&[u8]; 2] = [b"a", b"b"];
    assert_eq!(
        test.send(Request::Leaves {
            stream,
            from: Lsn(1),
            max: 10
        }),
        Reply::Leaves {
            leaves: vec![leaf(stream, 1, b"a"), leaf(stream, 2, b"b")]
        }
    );
    let Reply::Path { leaf: proved, path } = test.send(Request::Path {
        stream,
        at: Lsn(1),
        size: Lsn(2),
    }) else {
        panic!("no path");
    };
    assert_eq!(proved, leaf(stream, 1, b"a"));
    assert_eq!(
        merkle::verify_inclusion(1, proved.hash(), 2, root(stream, &payloads), &path),
        Ok(())
    );
    let Reply::Consistency {
        root: earlier,
        path,
    } = test.send(Request::Consistency {
        stream,
        earlier: Lsn(1),
        later: Lsn(2),
    })
    else {
        panic!("no consistency path");
    };
    assert_eq!(earlier, root(stream, &payloads[..1]));
    assert_eq!(
        merkle::verify_consistency(1, 2, earlier, root(stream, &payloads), &path),
        Ok(())
    );
    assert!(matches!(
        test.send(entries(
            stream,
            1,
            3,
            vec![records(&[b"unpublished"])],
            2,
            1
        )),
        Reply::Appended { tail: Lsn(3), .. }
    ));
    assert_eq!(
        test.send(Request::Path {
            stream,
            at: Lsn(1),
            size: Lsn(3)
        }),
        Reply::Refused(Refusal::AboveHead { head: Lsn(2) }),
        "proofs stop at the committed head"
    );
}

#[test]
fn large_history_proofs_yield_to_an_unrelated_write_after_restart() {
    const SIZE: u64 = 1285;
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    let payloads = [b"record".as_slice(); SIZE as usize];
    assert!(matches!(
        test.send(entries(
            *A,
            1,
            1,
            vec![Entry::Link(seal_link(*A)), records(&payloads)],
            SIZE,
            1,
        )),
        Reply::Appended {
            tail: Lsn(SIZE),
            ..
        }
    ));
    assert_eq!(
        test.send(trim(*A, 1, 900)),
        Reply::Trimmed {
            floor: Lsn(901),
            bookmark: None
        }
    );
    // The durable trimmed prefix is intact. A torn tail must be filled from
    // retained records when the proof is the first read after reopening.
    let path = test
        .dir
        .path()
        .join("history")
        .join(format!("{:032x}.leaves", A.0));
    let file = OpenOptions::new().write(true).open(path).unwrap();
    let record_bytes = file.metadata().unwrap().len() / SIZE;
    file.set_len(1000 * record_bytes + 1).unwrap();
    drop(file);
    let mut test = reopen(test);
    let mut tree = merkle::Tree::default();
    tree.extend((1..=SIZE).map(|at| leaf(*A, at, b"record")))
        .unwrap();

    let at = Lsn(257);
    let size = Lsn(1103);
    let earlier = Lsn(511);
    let later = Lsn(SIZE - 2);
    let (path, mut proved) = work(
        &CLIENT,
        Request::Path {
            stream: *A,
            at,
            size,
        },
    );
    let (consistency, mut consistent) = work(
        &CLIENT,
        Request::Consistency {
            stream: *A,
            earlier,
            later,
        },
    );
    test.engine
        .process(VecDeque::from([path, consistency]))
        .unwrap();
    test.engine.advance_proof();
    assert!(matches!(
        proved.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    let (mutation, mut written) = work(&CLIENT, append(*B, 1, 1, &[b"unrelated"], 0));
    test.engine.process(VecDeque::from([mutation])).unwrap();
    assert_eq!(
        written.try_recv().unwrap().0.map(bare),
        Ok(appended(Lsn(1)))
    );
    assert!(matches!(
        proved.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    test.engine.drain_proofs();
    let Reply::Path { leaf, path } = proved.try_recv().unwrap().0.unwrap() else {
        panic!("the keeper supplies a path after the trim");
    };
    assert_eq!(leaf, tree.leaf(at).unwrap().unwrap());
    assert_eq!(path, tree.inclusion(at, size.0).unwrap());
    assert_eq!(
        merkle::verify_inclusion(
            at.0,
            leaf.hash(),
            size.0,
            tree.root_at(size.0).unwrap(),
            &path
        ),
        Ok(())
    );
    let Reply::Consistency { root, path } = consistent.try_recv().unwrap().0.unwrap() else {
        panic!("the keeper supplies consistency after the trim");
    };
    assert_eq!(root, tree.root_at(earlier.0).unwrap());
    assert_eq!(path, tree.consistency(earlier.0, later.0).unwrap());
    assert_eq!(
        merkle::verify_consistency(
            earlier.0,
            later.0,
            root,
            tree.root_at(later.0).unwrap(),
            &path,
        ),
        Ok(())
    );
}

#[test]
fn the_first_append_after_restart_replays_only_the_torn_ledger_tail() {
    const CHECKPOINTED: u64 = 3 * ledger::FRONTIER_INTERVAL;
    const PUBLISHED: u64 = CHECKPOINTED + 37;
    const SURVIVED: u64 = 11;
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let first = seal_link(*A);
    let bulk = vec![b"old".as_slice(); CHECKPOINTED as usize];
    assert!(matches!(
        test.send(entries(
            *A,
            1,
            1,
            vec![Entry::Link(first.clone()), records(&bulk)],
            CHECKPOINTED,
            1,
        )),
        Reply::Appended {
            tail: Lsn(CHECKPOINTED),
            ..
        }
    ));
    assert_eq!(
        test.send(trim(*A, 1, CHECKPOINTED)),
        Reply::Trimmed {
            floor: Lsn(CHECKPOINTED + 1),
            bookmark: None,
        }
    );
    let tail = [b"retained".as_slice(); (PUBLISHED - CHECKPOINTED) as usize];
    assert!(matches!(
        test.send(entries(
            *A,
            1,
            CHECKPOINTED + 1,
            vec![records(&tail)],
            PUBLISHED,
            1
        )),
        Reply::Appended {
            tail: Lsn(PUBLISHED),
            ..
        }
    ));
    let path = test
        .dir
        .path()
        .join("history")
        .join(format!("{:032x}.leaves", A.0));
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    let record_bytes = file.metadata().unwrap().len() / PUBLISHED;
    file.set_len((CHECKPOINTED + SURVIVED) * record_bytes + 1)
        .unwrap();
    drop(file);

    let mut test = reopen(test);
    let next = PUBLISHED + 1;
    let reply = &test.signed([entries(*A, 1, next, vec![records(&[b"new"])], next, 1)])[0];
    let mut payloads = bulk;
    payloads.extend(tail);
    payloads.push(b"new");
    let expected = Statement::Head(TreeHead {
        stream: *A,
        size: next,
        root: root(*A, &payloads),
        link: LinkIndex(1),
        digest: first.digest(),
    });
    assert!(matches!(reply, Reply::Appended { tail, .. } if *tail == Lsn(next)));
    assert_eq!(statements(reply), vec![expected.clone()]);
    assert_eq!(
        shares(reply)[0].verify(&expected, &member(MEMBERS[0]).key),
        Ok(())
    );
    assert_eq!(test.engine.ledger.replayed_leaves(*A), SURVIVED);
    assert_eq!(fs::metadata(path).unwrap().len(), next * record_bytes);
}

#[test]
fn a_failed_wal_round_cannot_publish_a_ledger_frontier() {
    const SIZE: u64 = ledger::FRONTIER_INTERVAL;
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let first = seal_link(*A);
    let old = vec![b"interrupted".as_slice(); SIZE as usize];
    let (pending, _replies): (VecDeque<_>, Vec<_>) = [
        entries(
            *A,
            1,
            1,
            vec![Entry::Link(first.clone()), records(&old)],
            SIZE,
            1,
        ),
        Request::Leaves {
            stream: *A,
            from: Lsn(1),
            max: 1,
        },
        trim(*A, 1, SIZE),
    ]
    .into_iter()
    .map(|request| work(&CLIENT, request))
    .unzip();
    test.engine.wal.retain_unsynced = Some(0);
    assert!(test.engine.process(pending).is_err());
    let path = test
        .dir
        .path()
        .join("history")
        .join(format!("{:032x}.leaves", A.0));
    assert!(fs::metadata(&path).unwrap().len() > 0);
    assert!(!path.with_extension("frontier").exists());

    let mut test = reopen(test);
    let reply = &test.signed([entries(
        *A,
        1,
        1,
        vec![Entry::Link(first.clone()), records(&[b"replacement"])],
        1,
        1,
    )])[0];
    assert!(statements(reply).contains(&Statement::Head(TreeHead {
        stream: *A,
        size: 1,
        root: root(*A, &[b"replacement"]),
        link: LinkIndex(1),
        digest: first.digest(),
    })));
    assert_eq!(test.engine.ledger.replayed_leaves(*A), 0);
}

#[test]
fn sync_leaves_fill_the_ledger_against_the_certified_head() {
    let mut learner = harness(JOINER);
    let stream = *A;
    let first = seal_link(stream);
    learner.send(Request::Join {
        stream,
        authority: authority(stream, std::slice::from_ref(&first)),
    });
    learner.send(Request::Seal {
        stream,
        epoch: Epoch(1),
        proposal: 1,
        chain_head: LinkIndex(1),
        certified: None,
    });
    let payloads: [&[u8]; 4] = [b"a", b"b", b"c", b"d"];
    let head = |root| Certified {
        head: Certificate {
            statement: Statement::Head(TreeHead {
                stream,
                size: 4,
                root,
                link: LinkIndex(1),
                digest: first.digest(),
            }),
            shares: Vec::new(),
        },
        links: Vec::new(),
    };
    let sync = |certified, leaves: Vec<Leaf>| Request::Sync {
        stream,
        epoch: Epoch(1),
        floor: Lsn(3),
        bookmark: None,
        replay: None,
        from: Lsn(3),
        entries: vec![records(&[b"c", b"d"])],
        leaves,
        head: Lsn(4),
        chain_head: LinkIndex(1),
        complete: true,
        certified: Some(certified),
    };
    let leaves = vec![leaf(stream, 1, b"a"), leaf(stream, 2, b"b")];
    let certified = head(root(stream, &payloads));
    // Leaves that disagree with the certified root stay out of the ledger.
    let rejected = learner.signed([sync(
        certified.clone(),
        vec![leaf(stream, 1, b"a"), leaf(stream, 2, b"forged")],
    )]);
    assert!(matches!(
        &rejected[0],
        Reply::Synced {
            admission: None,
            ..
        }
    ));
    assert_eq!(
        learner.send(Request::Leaves {
            stream,
            from: Lsn(1),
            max: 10
        }),
        Reply::Refused(Refusal::Gap { head: Lsn(0) })
    );
    let mut learner = reopen(learner);
    assert_eq!(
        learner.send(Request::Path {
            stream,
            at: Lsn(3),
            size: Lsn(4)
        }),
        Reply::Refused(Refusal::Gap { head: Lsn(0) }),
    );
    learner.send(Request::Seal {
        stream,
        epoch: Epoch(2),
        proposal: 1,
        chain_head: LinkIndex(1),
        certified: None,
    });
    let resync = |certified, leaves| match sync(certified, leaves) {
        Request::Sync {
            stream,
            floor,
            bookmark,
            from,
            entries,
            leaves,
            head,
            chain_head,
            complete,
            certified,
            ..
        } => Request::Sync {
            stream,
            epoch: Epoch(2),
            floor,
            bookmark,
            replay: None,
            from,
            entries,
            leaves,
            head,
            chain_head,
            complete,
            certified,
        },
        _ => unreachable!(),
    };
    learner.send(resync(certified, leaves.clone()));
    assert_eq!(
        learner.send(Request::Leaves {
            stream,
            from: Lsn(1),
            max: 10
        }),
        Reply::Leaves {
            leaves: payloads
                .iter()
                .enumerate()
                .map(|(index, payload)| leaf(stream, index as u64 + 1, payload))
                .collect()
        }
    );
    let Reply::Checked(view) = learner.send(check(stream)) else {
        panic!("missing learner copy");
    };
    assert!(view.ledger_complete);
}

#[test]
fn an_incremental_seed_admits_only_after_the_published_floor_is_durable() {
    const HELD: u64 = 37;
    const FLOOR: u64 = 2 * ledger::FRONTIER_INTERVAL + 719;
    let stream = *A;
    let first = seal_link(stream);
    let mut learner = harness(JOINER);
    assert_eq!(
        learner.send(Request::Join {
            stream,
            authority: authority(stream, std::slice::from_ref(&first)),
        }),
        Reply::Joined
    );
    let seal = |epoch| Request::Seal {
        stream,
        epoch: Epoch(epoch),
        proposal: 1,
        chain_head: LinkIndex(1),
        certified: None,
    };
    let sync = |epoch, floor, entries, leaves, head, complete, certified| Request::Sync {
        stream,
        epoch: Epoch(epoch),
        floor: Lsn(floor),
        bookmark: None,
        replay: None,
        from: Lsn(floor),
        entries,
        leaves,
        head: Lsn(head),
        chain_head: LinkIndex(1),
        complete,
        certified,
    };
    learner.send(seal(1));
    learner.send(sync(
        1,
        1,
        vec![records(&[b"history".as_slice(); HELD as usize])],
        vec![],
        HELD,
        true,
        None,
    ));
    assert_eq!(
        learner.send(trim(stream, 1, 20)),
        Reply::Trimmed {
            floor: Lsn(21),
            bookmark: None
        }
    );
    learner.send(seal(2));

    let leaves_path = learner
        .dir
        .path()
        .join("history")
        .join(format!("{:032x}.leaves", stream.0));
    let seed_path = leaves_path.with_extension("seed");
    let record_bytes = fs::metadata(&leaves_path).unwrap().len() / HELD;
    let prefix: Vec<Leaf> = (1..FLOOR).map(|at| leaf(stream, at, b"history")).collect();
    for page in prefix.chunks(317) {
        assert!(matches!(
            &learner.signed([sync(
                2,
                FLOOR,
                vec![],
                page.to_vec(),
                FLOOR - 1,
                false,
                None
            )])[0],
            Reply::Synced {
                admission: None,
                ..
            }
        ));
    }
    assert_eq!(
        fs::metadata(&seed_path).unwrap().len(),
        (FLOOR - 1 - HELD) * record_bytes
    );
    assert_eq!(
        fs::metadata(&leaves_path).unwrap().len(),
        HELD * record_bytes
    );

    let retained = leaf(stream, FLOOR, b"retained");
    let hashes: Vec<_> = prefix.iter().chain([&retained]).map(Leaf::hash).collect();
    let statement = Statement::Head(TreeHead {
        stream,
        size: FLOOR,
        root: merkle::root(&hashes),
        link: LinkIndex(1),
        digest: first.digest(),
    });
    let certified = Certified {
        head: Certificate {
            shares: MEMBERS[..2]
                .iter()
                .map(|&keeper| {
                    sign_round(
                        &test_signer(keeper),
                        keeper,
                        std::slice::from_ref(&statement),
                    )
                    .pop()
                    .unwrap()
                })
                .collect(),
            statement,
        },
        links: vec![],
    };
    let complete = sync(
        2,
        FLOOR,
        vec![records(&[b"retained"])],
        vec![],
        FLOOR,
        true,
        Some(certified),
    );
    let admission = Statement::Admission {
        previous: first.digest(),
        member: member(JOINER),
    };
    let check_admission = |reply: &Reply| {
        let Reply::Synced {
            tail: Lsn(FLOOR),
            admission: Some(share),
            ..
        } = reply
        else {
            panic!("the exact seed is durable before the learner admits itself: {reply:?}");
        };
        assert_eq!(share.verify(&admission, &member(JOINER).key), Ok(()));
    };
    check_admission(&learner.signed([complete.clone()])[0]);
    assert!(!seed_path.exists());

    let file = OpenOptions::new().write(true).open(&leaves_path).unwrap();
    file.set_len((FLOOR - 1) * record_bytes + 1).unwrap();
    drop(file);
    let mut learner = reopen(learner);
    check_admission(&learner.signed([complete])[0]);
    assert_eq!(learner.engine.ledger.replayed_leaves(stream), 0);
    let mut expected = prefix;
    expected.push(retained);
    for page in expected.chunks(ledger::LEAF_PAGE) {
        assert_eq!(
            learner.send(Request::Leaves {
                stream,
                from: page[0].at,
                max: page.len() as u32,
            }),
            Reply::Leaves {
                leaves: page.to_vec()
            }
        );
    }
}

#[test]
fn link_frames_and_certified_heads_survive_replay_and_checkpoints() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    committed(&mut test, stream);
    let first = seal_link(stream);
    let head = Certificate {
        statement: Statement::Head(TreeHead {
            stream,
            size: 2,
            root: root(stream, &[b"a", b"b"]),
            link: LinkIndex(1),
            digest: first.digest(),
        }),
        shares: Vec::new(),
    };
    let certified_link = certify(&first, &MEMBERS[..2]);
    let piggyback = Request::Append {
        stream,
        epoch: Epoch(1),
        at: Lsn(3),
        entries: Vec::new(),
        head: Lsn(2),
        chain_head: LinkIndex(1),
        certified: Some(Certified {
            head: head.clone(),
            links: vec![certified_link.clone()],
        }),
    };
    assert!(matches!(test.send(piggyback), Reply::Appended { .. }));
    let expect = |test: &mut Harness| {
        let Reply::Checked(view) = test.send(check(stream)) else {
            panic!("missing stream");
        };
        assert_eq!(view.certified.as_ref(), Some(&head));
        assert_eq!(
            (view.chain_tail, view.chain_head),
            (LinkIndex(1), LinkIndex(1))
        );
        // This keeper's own share, and the piggybacked one of the other member.
        assert_eq!(
            served(test, stream),
            vec![(certified_link.link.clone(), MEMBERS[..2].to_vec())]
        );
    };
    expect(&mut test);
    // Replay from the WAL.
    let mut test = reopen(test);
    expect(&mut test);
    // Replay from a checkpoint.
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    test.engine.drain_checkpoints().unwrap();
    let mut test = reopen(test);
    expect(&mut test);
}

#[test]
fn roster_prefix_survives_wal_replay_and_checkpoint() {
    let mut test = Harness::new(Limits::default());
    let anchor = crate::stream::wire::test_anchor();
    let roster = vec![certify(
        &link(
            anchor.stream(),
            1,
            Sha256::digest(anchor.genesis().as_bytes()).into(),
            1,
            0,
            seal_kind(),
        ),
        &MEMBERS[..2],
    )];
    let genesis = journal_history::genesis(
        anchor.journal(),
        &CLIENT,
        10,
        LinkIndex(1),
        &anchor.ensemble(),
    );
    assert_eq!(
        test.send(Request::Create {
            genesis: genesis.clone(),
            roster: roster.clone(),
        }),
        Reply::Created
    );

    let request = Request::Chain {
        stream: genesis.stream_id(),
        from: LinkIndex(0),
    };
    let expected = Reply::Chain {
        genesis,
        links: Vec::new(),
        roster,
    };
    let mut test = reopen(test);
    assert_eq!(test.send(request.clone()), expected);

    test.engine.wal.rotate(&test.engine.streams).unwrap();
    test.engine.drain_checkpoints().unwrap();
    assert_eq!(reopen(test).send(request), expected);
}

#[test]
fn sync_installs_adopted_links_after_checking_their_linkage() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    test.batch([create(stream), seal(stream, 2)]);
    let first = seal_link(stream);
    let second = link(
        stream,
        2,
        first.digest(),
        2,
        2,
        LinkKind::Seal {
            proposal: 1,
            identity: CLIENT.clone(),
        },
    );
    let sync = |links: Vec<Link>| Request::Sync {
        stream,
        epoch: Epoch(2),
        floor: Lsn(1),
        bookmark: None,
        replay: None,
        from: Lsn(1),
        entries: [
            vec![Entry::Link(links[0].clone()), records(&[b"a", b"b"])],
            links[1..].iter().cloned().map(Entry::Link).collect(),
        ]
        .concat(),
        leaves: Vec::new(),
        head: Lsn(0),
        chain_head: LinkIndex(0),
        complete: true,
        certified: None,
    };
    let unlinked = link(stream, 2, [3; 32], 2, 2, LinkKind::Delete);
    assert_eq!(
        test.send(sync(vec![first.clone(), unlinked])),
        Reply::Refused(Refusal::Conflict { head: Lsn(0) })
    );
    assert_eq!(test.send(sync(vec![first.clone(), second])), synced(Lsn(2)));
    let Reply::Checked(view) = test.send(check(stream)) else {
        panic!("missing stream");
    };
    assert_eq!(view.chain_tail, LinkIndex(2));
    // Records after the first Seal link take its epoch.
    assert_eq!(
        test.send(recover(stream, 2, 1)),
        Reply::Entries {
            floor: Lsn(1),
            entries: vec![
                Entry::Link(first),
                records(&[b"a", b"b"]),
                Entry::Link(test_link(&test, stream, 2)),
            ],
            head: Lsn(0),
        }
    );
    let record = test.engine.streams[&stream].record(Lsn(1)).unwrap();
    assert_eq!(record.epoch, Epoch(1));
}

fn test_link(test: &Harness, stream: StreamId, index: u64) -> Link {
    test.engine.streams[&stream]
        .chain
        .as_ref()
        .unwrap()
        .link(LinkIndex(index))
        .unwrap()
        .link
        .clone()
}

#[test]
fn idle_time_counts_from_the_last_change() {
    let mut test = Harness::new(Limits::default());
    let stream = *A;
    test.writer(stream);
    test.engine
        .streams
        .get_mut(&stream)
        .unwrap()
        .age(Duration::from_secs(5));
    let Reply::Checked(view) = test.signed([check(stream)]).pop().unwrap() else {
        panic!("missing stream");
    };
    assert!(view.idle_ms >= 5000, "idle for {} ms", view.idle_ms);
    test.send(append(stream, 1, 1, &[b"record"], 0));
    let Reply::Checked(view) = test.signed([check(stream)]).pop().unwrap() else {
        panic!("missing stream");
    };
    assert!(view.idle_ms < 5000, "an append resets the idle time");
}

#[test]
fn a_timed_entry_needs_samples_under_the_chain_attestation_keys() {
    use crate::stream::timed::{TimedEvidence, TimedOrigin, TimedOriginal, TimedSample};
    let attestation = |keeper: KeeperId| test_signer(KeeperId(keeper.0 + 100));
    let members = MEMBERS.map(|keeper| Member {
        attestation: Some(attestation(keeper).public_key()),
        ..member(keeper)
    });
    let genesis = journal_history::genesis(
        journal_history::JournalId(1),
        &CLIENT,
        90,
        LinkIndex(0),
        &members,
    );
    let stream = genesis.stream_id();
    GENESES.lock().insert(stream, genesis);
    let mut test = Harness::new(Limits::default());
    test.writer(stream);
    let payload = Bytes::from_static(b"timed");
    let original = TimedOriginal {
        stream,
        epoch: Epoch(1),
        at: Lsn(1),
        payload_sha256: Sha256::digest(&payload).into(),
        exclusive_cutoff_micros: 1000,
        receiver_certificate_sha256: [7; 32],
    };
    let staged = |staging: [KeeperId; 2], sign: &dyn Fn(KeeperId) -> Signer| {
        let origin = TimedOrigin { original, staging };
        Arc::new(TimedEvidence {
            origin,
            samples: staging.map(|keeper| TimedSample {
                upper_micros: 100,
                signature: sign(keeper).sign(&origin.statement(keeper, 100)),
            }),
        })
    };
    let evidence = |sign: &dyn Fn(KeeperId) -> Signer| staged([MEMBERS[0], MEMBERS[1]], sign);
    let timed = |evidence| {
        entries(
            stream,
            1,
            1,
            vec![Entry::Timed {
                evidence,
                payload: payload.clone(),
            }],
            0,
            0,
        )
    };
    assert_eq!(
        test.send(timed(evidence(&test_signer))),
        Reply::Refused(Refusal::Unauthorized),
        "samples under the history keys, not the attestation keys"
    );
    assert_eq!(
        test.send(timed(staged([MEMBERS[0], KeeperId(9)], &attestation))),
        Reply::Refused(Refusal::Unauthorized),
        "a staging member outside the governing ensemble"
    );
    assert!(matches!(
        test.send(timed(evidence(&attestation))),
        Reply::Appended { tail: Lsn(1), .. }
    ));
}

/// A survivor serves the records and leaves a stored certified head covers
/// above its own head, when its own records there are the certified ones
/// (section 9), and never a suffix whose root differs.
#[test]
fn reads_reach_a_stored_certified_head_above_the_head() {
    let payloads: [&'static [u8]; 3] = [b"a", b"b", b"c"];
    let piggyback = |stream: StreamId, root: Digest| Request::Append {
        stream,
        epoch: Epoch(1),
        at: Lsn(4),
        entries: Vec::new(),
        head: Lsn(1),
        chain_head: LinkIndex(1),
        certified: Some(Certified {
            head: Certificate {
                statement: Statement::Head(TreeHead {
                    stream,
                    size: 3,
                    root,
                    link: LinkIndex(1),
                    digest: seal_link(stream).digest(),
                }),
                shares: Vec::new(),
            },
            links: Vec::new(),
        }),
    };
    let read = |stream: StreamId| Request::Read {
        stream,
        from: Lsn(1),
        max: 10,
        wait_ms: 0,
    };
    for (certified, served) in [(root(*A, &payloads), 3), ([7; 32], 1)] {
        let mut test = Harness::new(Limits::default());
        let stream = *A;
        test.writer(stream);
        test.send(entries(
            stream,
            1,
            1,
            vec![Entry::Link(seal_link(stream)), records(&payloads)],
            0,
            0,
        ));
        // The keeper learns only head 1, then a certified head at 3.
        test.send(entries(stream, 1, 4, vec![], 1, 1));
        assert!(matches!(
            test.send(piggyback(stream, certified)),
            Reply::Appended { .. }
        ));
        let Reply::Records { records, head, .. } = test.send(read(stream)) else {
            panic!("the keeper serves reads");
        };
        assert_eq!((records.len(), head), (served, Lsn(served as u64)));
        let Reply::Leaves { leaves } = test.send(Request::Leaves {
            stream,
            from: Lsn(1),
            max: 10,
        }) else {
            panic!("the keeper serves leaves");
        };
        assert_eq!(
            leaves,
            (1..=served as u64)
                .map(|at| leaf(stream, at, payloads[at as usize - 1]))
                .collect::<Vec<_>>()
        );
        let path = test.send(Request::Path {
            stream,
            at: Lsn(2),
            size: Lsn(2),
        });
        assert_eq!(matches!(path, Reply::Path { .. }), served == 3, "{path:?}");
        let beyond = Reply::Refused(Refusal::AboveHead {
            head: Lsn(served as u64),
        });
        let consistent = test.send(Request::Consistency {
            stream,
            earlier: Lsn(1),
            later: Lsn(3),
        });
        if served == 3 {
            let Reply::Consistency {
                root: earlier,
                path,
            } = consistent
            else {
                panic!("a verified certified suffix supplies consistency");
            };
            assert_eq!(
                merkle::verify_consistency(1, 3, earlier, certified, &path),
                Ok(())
            );
        } else {
            assert_eq!(consistent, beyond);
        }
        assert_eq!(
            test.send(Request::Path {
                stream,
                at: Lsn(0),
                size: Lsn(1)
            }),
            beyond
        );
    }
}

mod authenticated {
    use std::{fs, io};

    use journal_history::{
        JournalId, KeeperId, LinkIndex, Lsn, Signer,
        attest::{
            Certificate, CertifiedLink, Committed, Leaf,
            merkle::{self, Sha256Tree},
            sign_round as sign_attest, verify_certificate,
        },
        kernel::{Genesis, Link, LinkKind, Member, Params, QUIET_MIN_MS, Tenure},
    };

    use crate::stream::{
        keeper::{
            attest::{HistoryKeyring, sign_round, statements},
            chain::authenticated::{Chain, StoreImage},
            round::authenticated::Shares,
        },
        kwire::Certified,
    };

    const LOCAL: KeeperId = KeeperId(1);

    fn setup() -> (tempfile::TempDir, HistoryKeyring, Genesis, [Link; 2]) {
        let directory = tempfile::tempdir().unwrap();
        let old_path = directory.path().join("history-old.pk8");
        let new_path = directory.path().join("history-new.pk8");
        let (old, old_pkcs8) = Signer::generate();
        let (new, new_pkcs8) = Signer::generate();
        fs::write(&old_path, old_pkcs8).unwrap();
        fs::write(&new_path, new_pkcs8).unwrap();
        let keys = HistoryKeyring::open(&[old_path, new_path], &[]).unwrap();
        let genesis = Genesis {
            journal: JournalId(1),
            creator: [4; 32],
            nonce: 1,
            roster_at: Lsn(0),
            params: Params {
                n: 3,
                quiet_ms: QUIET_MIN_MS,
                quota_bytes: 4096,
                max_record_bytes: 1024,
                max_batch_bytes: 2048,
            },
            members: vec![
                (
                    Member {
                        keeper: LOCAL,
                        key: old.public_key(),
                    },
                    "a".into(),
                ),
                (
                    Member {
                        keeper: KeeperId(2),
                        key: Signer::from_seed(&[2; 32]).public_key(),
                    },
                    "b".into(),
                ),
                (
                    Member {
                        keeper: KeeperId(3),
                        key: [3; 32],
                    },
                    "c".into(),
                ),
            ],
        };
        let links = [
            Link {
                epoch: 1,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: 1,
                    tenure: Tenure::Writer,
                },
            },
            Link {
                epoch: 1,
                at: Lsn(1),
                kind: LinkKind::Reconfigure {
                    slot: 0,
                    member: Member {
                        keeper: LOCAL,
                        key: new.public_key(),
                    },
                    zone: "a".into(),
                    roster_at: Lsn(1),
                },
            },
        ];
        (directory, keys, genesis, links)
    }

    #[test]
    fn control_nv20_canonical_cut_waits_for_link_commit() -> io::Result<()> {
        let (_directory, keys, genesis, log) = setup();
        let chain = Chain::new(&genesis, &log, Lsn(1), LinkIndex(1)).unwrap();
        let items = statements(&chain, LOCAL, &keys, LinkIndex(0), true, |lsn| {
            Ok(Some([lsn.0 as u8; 32]))
        })?;
        let signed = sign_round(LOCAL, &keys, &items);
        assert_eq!(signed.len(), 2);
        assert!(
            signed
                .iter()
                .all(|share| share.certificate.statement.link == LinkIndex(1))
        );
        let mut shares = Shares::default();
        shares.keep(&chain, signed);
        assert_eq!(shares.observed(&chain)[0].statement.size, 1);
        let links = shares.links(&StoreImage::default(), LinkIndex(0));
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].link.index, LinkIndex(1));
        assert_eq!(links[0].root, [0; 32]);
        Ok(())
    }

    #[test]
    fn control_nv21_a_missing_durable_leaf_blocks_trim_and_attestation() -> io::Result<()> {
        let (_directory, keys, genesis, log) = setup();
        let chain = Chain::new(&genesis, &log, Lsn(1), LinkIndex(2)).unwrap();
        assert!(!crate::stream::keeper::plan::leaves_cover(chain.head.0, 0));
        let items = statements(&chain, LOCAL, &keys, LinkIndex(0), true, |_| Ok(None))?;
        assert!(sign_round(LOCAL, &keys, &items).is_empty());
        Ok(())
    }

    #[test]
    fn rotation_signs_the_same_cut_in_both_roles() -> io::Result<()> {
        let (_directory, keys, genesis, log) = setup();
        let chain = Chain::new(&genesis, &log, Lsn(1), LinkIndex(2)).unwrap();
        let items = statements(&chain, LOCAL, &keys, LinkIndex(1), true, |_| {
            Ok(Some([8; 32]))
        })?;
        let mut signed = sign_round(LOCAL, &keys, &items);
        signed.sort_by_key(|share| share.governs);
        assert_eq!(signed.len(), 2);
        assert_eq!(signed[0].governs, LinkIndex(1));
        assert_eq!(signed[1].governs, LinkIndex(2));
        assert_eq!(
            signed[0].certificate.statement,
            signed[1].certificate.statement
        );
        assert_ne!(
            signed[0].certificate.shares[0].signature,
            signed[1].certificate.shares[0].signature
        );
        let peer = Signer::from_seed(&[2; 32]);
        for signed in signed {
            let Certificate {
                statement,
                mut shares,
            } = signed.certificate;
            shares.extend(sign_attest(&peer, KeeperId(2), &[statement]));
            verify_certificate(chain.ensemble(signed.governs), &statement, &shares).unwrap();
        }
        Ok(())
    }

    #[test]
    fn one_signature_covers_multiple_streams_in_a_keeper_round() -> io::Result<()> {
        let (_directory, keys, genesis, log) = setup();
        let other_genesis = Genesis {
            nonce: genesis.nonce + 1,
            ..genesis.clone()
        };
        let first = Chain::new(&genesis, &log[..1], Lsn(0), LinkIndex(1)).unwrap();
        let advanced = Chain::new(&genesis, &log[..1], Lsn(1), LinkIndex(1)).unwrap();
        let second = Chain::new(&other_genesis, &log[..1], Lsn(0), LinkIndex(1)).unwrap();
        let root = merkle::root::<Sha256Tree>(&[]);
        let mut items = statements(&first, LOCAL, &keys, LinkIndex(0), true, |_| Ok(Some(root)))?;
        items.extend(statements(
            &second,
            LOCAL,
            &keys,
            LinkIndex(0),
            true,
            |_| Ok(Some(root)),
        )?);
        items.extend(statements(
            &advanced,
            LOCAL,
            &keys,
            LinkIndex(1),
            true,
            |_| Ok(Some(Leaf::new(b"record").hash())),
        )?);
        let signed = sign_round(LOCAL, &keys, &items);
        assert_eq!(signed.len(), 5);
        let first_share = &signed[0].certificate.shares[0];
        for item in &signed {
            let share = &item.certificate.shares[0];
            assert_eq!(share.signature, first_share.signature);
            assert_eq!(share.round_size, 3, "identical cuts share one leaf");
        }
        for chain in [&first, &second, &advanced] {
            assert_eq!(
                signed
                    .iter()
                    .filter_map(|share| share.head_for(chain))
                    .count(),
                1
            );
        }
        let mut shares = Shares::default();
        for item in signed.into_iter().rev() {
            let chain = if item.head_for(&advanced).is_some() {
                &advanced
            } else {
                &first
            };
            shares.keep(chain, [item]);
        }
        assert_eq!(shares.observed(&advanced).len(), 1);
        assert!(shares.observed(&first).is_empty());
        Ok(())
    }

    #[test]
    fn store_keeps_the_latest_committed_cut_and_retirement_needs_complete_links() {
        let (_directory, mut keys, genesis, log) = setup();
        let before = Chain::new(&genesis, &log, Lsn(1), LinkIndex(1)).unwrap();
        let chain = Chain::new(&genesis, &log, Lsn(1), LinkIndex(2)).unwrap();
        let head = |view: &Chain| Certificate {
            statement: Committed {
                stream: view.stream,
                size: view.head.0,
                root: [8; 32],
                link: view.committed_link,
                digest: view.digest(view.committed_link).unwrap(),
            },
            shares: Vec::new(),
        };
        let old = genesis.members[0].0.key;
        let local = keys.signer(&old).unwrap();
        let peer = Signer::from_seed(&[2; 32]);
        let links = (1..=2)
            .map(|index| {
                let mut certified = CertifiedLink {
                    link: chain.link(LinkIndex(index)).unwrap().clone(),
                    root: [index as u8; 32],
                    shares: Vec::new(),
                };
                let statement = certified.statement().unwrap();
                certified
                    .shares
                    .extend(sign_attest(local, LOCAL, &[statement]));
                certified
                    .shares
                    .extend(sign_attest(&peer, KeeperId(2), &[statement]));
                certified
            })
            .collect::<Vec<_>>();
        let attachment = Certified {
            head: head(&chain),
            links,
        };
        let mut store = StoreImage::default();
        store.store_certified(&before, attachment.clone());
        assert!(store.head().is_none());
        assert_eq!(store.links().count(), 1);
        assert!(
            !store
                .retirement_evidence(&before, LOCAL, &old)
                .required_links_certified
        );

        let missing = store.retirement_evidence(&chain, LOCAL, &old);
        assert!(!missing.tail_references_key);
        assert!(!missing.required_links_certified);
        keys.retire_unreferenced(|key| store.retirement_evidence(&chain, LOCAL, key))
            .unwrap();
        assert!(keys.signer(&old).is_some());

        store.store_certified(&chain, attachment.clone());
        store.store_certified(
            &chain,
            Certified {
                head: head(&before),
                links: Vec::new(),
            },
        );
        assert_eq!(store.head(), Some(&attachment.head));
        let mut forged = attachment.clone();
        forged.links[1].shares[0].signature[0] ^= 1;
        let mut incomplete = StoreImage::default();
        incomplete.store_certified(&chain, forged.clone());
        assert!(
            !incomplete
                .retirement_evidence(&chain, LOCAL, &old)
                .required_links_certified
        );
        incomplete.store_certified(&chain, attachment);
        assert!(
            incomplete
                .retirement_evidence(&chain, LOCAL, &old)
                .required_links_certified
        );
        store.store_certified(&chain, forged);
        assert!(
            store
                .retirement_evidence(&chain, LOCAL, &old)
                .required_links_certified
        );
        keys.retire_unreferenced(|key| store.retirement_evidence(&chain, LOCAL, key))
            .unwrap();
        assert!(keys.signer(&old).is_none());
        assert_eq!(keys.destroyed(), 1);
    }
}
