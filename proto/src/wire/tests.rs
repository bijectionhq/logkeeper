use crate::{OwnerRefusal, OwnerReply, OwnerRequest};
use logkeeper_contract::Zone;
use std::sync::Arc;

use bytes::Bytes;
use logkeeper_contract::{
    AdvanceStream, BatchSeal, CellId, DbId, DbRef, FeedKey, FeedKeyRange, FenceCertificate,
    IdentitySignature, KeeperId, LOG_FORMAT, Lsn, Member, NodeId, OwnerAdvance, OwnerCursor,
    OwnerPage, PoolId, Predecessor, Record, Scope, SealAdvance, SegmentGenesis, Signature,
    SignedFenced, SignedWitness, SourceAdvance, SourceIncarnation,
};

use super::{
    STORE_VERSION, VERSION, decode_event, decode_reply, decode_request, encode_event, encode_reply,
    encode_reply_reserved, encode_request,
};
use crate::segment::{Event, Fencing, SegRefusal, SegReply, SegRequest, SegState};

fn genesis() -> SegmentGenesis {
    SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
            db: DbId(9),
        },
        writer: [1; 32],
        writer_node: NodeId(2),
        segment_key: [3; 32],
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: ["a", "b", "c"]
            .into_iter()
            .zip(1u128..)
            .map(|(z, k)| Member {
                keeper: KeeperId(k),
                zone: Zone::new(z).unwrap(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce: 42,
    }
}

fn seal(last: u64) -> BatchSeal {
    BatchSeal {
        last: Lsn(last),
        previous_last: Lsn(last.saturating_sub(1)),
        previous: [last.saturating_sub(1) as u8; 32],
        chain: [last as u8; 32],
        plain_root: [0; 32],
        commit: Lsn(last),
        signature: Signature([0xAB; 64]),
    }
}

#[test]
fn every_request_reply_and_event_round_trips_and_refuses_older_versions() {
    let g = genesis();
    let id = g.id();
    let mut rec = logkeeper_testkit::sealed_fixture(false, b"ciphertext");
    rec.plain_commit = [6; 32];
    let scope = Scope {
        cell: g.db.cell.clone(),
        pool: g.db.pool.clone(),
    };
    let range = FeedKeyRange::default();
    let stream = AdvanceStream {
        scope,
        birth: 1,
        range: range.clone(),
    };
    let cursor = OwnerCursor {
        generation: 7,
        seq: 2,
        stream: stream.clone(),
        owner: KeeperId(2),
    };
    let source = SourceIncarnation {
        keeper: KeeperId(1),
        incarnation: 42,
    };
    let requests = vec![
        SegRequest::Owner(OwnerRequest::Read {
            stream: stream.clone(),
            epoch: 1,
            cursor: Some(cursor.clone()),
            delivered: Some([(source, 2)].into()),
            interval: range,
            limit: 1,
        }),
        SegRequest::Owner(OwnerRequest::ReplayCursor {
            cursor: cursor.clone(),
        }),
        SegRequest::Owner(OwnerRequest::Replay {
            stream: stream.clone(),
            epoch: 1,
            interval: stream.range.clone(),
            after: Default::default(),
            through: [(source, 4)].into(),
            point: Some(logkeeper_contract::AdvanceReplayPoint {
                source,
                sequence: 3,
            }),
            limit: 1,
        }),
        SegRequest::Owner(OwnerRequest::Routes {
            scope: stream.scope.clone(),
            interval: stream.range.clone(),
            held: vec![stream.clone()],
        }),
        SegRequest::Owner(OwnerRequest::Tail {
            stream: stream.clone(),
            epoch: 1,
            hold: None,
        }),
        SegRequest::Owner(OwnerRequest::Tail {
            stream,
            epoch: 1,
            hold: Some(crate::OwnerHold {
                generation: u128::MAX - 3,
                seq: 2,
                bound_ms: logkeeper_contract::MAX_ADVANCE_HOLD_MS,
            }),
        }),
        SegRequest::Genesis { genesis: g.clone() },
        SegRequest::Append {
            segment: id,
            at: Lsn(1),
            records: vec![rec.clone(), logkeeper_testkit::sealed_fixture(true, b"m")],
            seal: seal(2),
        },
        SegRequest::Beacon {
            segment: id,
            seal: seal(2),
        },
        SegRequest::Fence { segment: id },
        SegRequest::Repair {
            segment: id,
            at: Lsn(1),
            records: vec![rec.clone()],
            seals: vec![seal(1)],
        },
        SegRequest::Query { segment: id },
        SegRequest::Read {
            segment: id,
            from: Lsn(1),
            max: 64,
        },
        SegRequest::PlainBatch {
            segment: id,
            at: Lsn(1),
        },
        SegRequest::Describe { segment: id },
        SegRequest::Trim {
            segment: id,
            through: Lsn(2),
        },
        SegRequest::Drop { segment: id },
    ];
    for req in requests {
        let bytes = encode_request(&req);
        assert_eq!(bytes[0], VERSION);
        assert_eq!(decode_request(&bytes), Some(req));
        for older in [
            0xDE, 0xDF, 0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xEB,
            0xEC, 0xED, 0xEE, 0xFE, 0xFF,
        ] {
            let mut old = bytes.clone();
            old[0] = older;
            assert_eq!(decode_request(&old), None, "old {older:#x} version refused");
        }
        assert_eq!(decode_request(&bytes[..bytes.len() - 1]), None);
    }
    // A record carries sealed bytes and its commitment. The masking bit is the leading
    // byte, and a byte other than 0 or 1 does not decode.
    let bad = SegRequest::Repair {
        segment: id,
        at: Lsn(1),
        records: vec![Record {
            bytes: Bytes::from_static(b"\x02x"),
            masking: false,
            plain_commit: [0; 32],
        }],
        seals: vec![seal(1)],
    };
    assert_eq!(decode_request(&encode_request(&bad)), None);

    let state = SegState {
        accepted: Lsn(2),
        commit: Lsn(2),
        last_masking: Lsn(2),
        base: Lsn(1),
        tip: Some(seal(2)),
        signed: Some(seal(2)),
        fencing: Fencing::Fenced(Some(SignedFenced {
            keeper: KeeperId(1),
            accepted: Lsn(2),
            chain: [5; 32],
            at_ms: 1234,
            signature: IdentitySignature::new(vec![vec![1, 2, 3]], 0x0807, vec![4, 5, 6]).unwrap(),
        })),
    };
    let genesis = Arc::new(g.clone());
    let replies = vec![
        SegReply::Owner(OwnerReply::Page(OwnerPage {
            entries: (1..=2)
                .map(|seq| OwnerAdvance {
                    seq,
                    advance: SourceAdvance {
                        source,
                        src_seq: seq,
                        accepted_at_us: -1,
                        evidence: SealAdvance {
                            sequence: seq + 5,
                            segment: id,
                            db: g.db.clone(),
                            feed_key: g.feed_key.clone(),
                            seal: seal(seq),
                            genesis: Arc::clone(&genesis),
                        },
                    },
                })
                .collect(),
            next: cursor.clone(),
            complete_through: Some(-1),
            successors: vec![OwnerCursor {
                stream: AdvanceStream {
                    birth: 2,
                    ..cursor.stream.clone()
                },
                seq: 0,
                ..cursor.clone()
            }],
        })),
        SegReply::Owner(OwnerReply::Tail(cursor.clone())),
        SegReply::Owner(OwnerReply::Elapsed),
        SegReply::Owner(OwnerReply::ReplayCursor([(source, 2)].into())),
        SegReply::Owner(OwnerReply::ReplayPage(
            logkeeper_contract::AdvanceReplayPage {
                changes: vec![logkeeper_contract::AdvanceReplayChange {
                    point: logkeeper_contract::AdvanceReplayPoint {
                        source,
                        sequence: 2,
                    },
                    db: g.db.db,
                    feed_key: g.feed_key.clone(),
                    segment: id,
                    committed: Lsn(2),
                }],
                more: true,
            },
        )),
        SegReply::Owner(OwnerReply::Routes(logkeeper_contract::AdvanceRouting {
            view: 2,
            routes: vec![logkeeper_contract::OwnerRoute {
                stream: cursor.stream.clone(),
                owners: vec![KeeperId(2)],
                active: false,
            }],
        })),
        SegReply::Owner(OwnerReply::Load(logkeeper_contract::RangeTraffic {
            hot_key: Some(FeedKey::new(b"split".to_vec()).unwrap()),
            cool: false,
            reconsider_at_us: Some(14),
        })),
        SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired {
            floor: cursor,
        })),
        SegReply::Created,
        SegReply::Accepted {
            accepted: Lsn(2),
            witnessed_us: 99,
        },
        SegReply::State(SegState {
            fencing: Fencing::Open,
            ..state.clone()
        }),
        SegReply::State(SegState {
            fencing: Fencing::Fenced(None),
            ..state.clone()
        }),
        SegReply::State(state.clone()),
        SegReply::Records {
            state,
            chain: [7; 32],
            records: vec![(Lsn(1), rec.clone())],
            seals: vec![seal(1)],
            plain_prefix: vec![[9; 32]],
        },
        SegReply::PlainBatch(logkeeper_contract::PlainBatch {
            seal: seal(1),
            commits: vec![rec.plain_commit],
        }),
        SegReply::Refused(SegRefusal::PlainRootMismatch { seal: seal(2) }),
        SegReply::Described { genesis: g.clone() },
        SegReply::Refused(SegRefusal::Fenced),
        SegReply::Refused(SegRefusal::NotSilent { remaining_ms: 500 }),
        SegReply::Refused(SegRefusal::Gap { accepted: Lsn(1) }),
        SegReply::Refused(SegRefusal::Conflict { at: Lsn(1) }),
        SegReply::Refused(SegRefusal::Trimmed { base: Lsn(2) }),
        SegReply::Refused(SegRefusal::Forged),
        SegReply::Refused(SegRefusal::Expired),
        SegReply::Refused(SegRefusal::ClockAhead),
        SegReply::Refused(SegRefusal::Busy),
        SegReply::Refused(SegRefusal::PeerExpired),
        SegReply::Refused(SegRefusal::Stopping),
        SegReply::Refused(SegRefusal::Draining),
        SegReply::Refused(SegRefusal::Equivocated {
            held: Some(seal(3)),
        }),
        SegReply::Refused(SegRefusal::Equivocated { held: None }),
    ];
    for rep in replies {
        let bytes = encode_reply(&rep);
        assert!(encode_reply_reserved(&rep, |_| None::<()>).is_none());
        let (reserved, len) = encode_reply_reserved(&rep, Some).unwrap();
        assert_eq!(len, bytes.len());
        assert_eq!(reserved, bytes);
        assert_eq!(decode_reply(&bytes), Some(rep));
        // Every retired segment wire version is refused.
        for older in [
            0xDE, 0xDF, 0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xEB,
            0xEC, 0xED, 0xEE, 0xEF, 0xFE,
        ] {
            let mut old = bytes.clone();
            old[0] = older;
            assert_eq!(decode_reply(&old), None);
        }
    }

    let events = vec![
        Event::SealNoted {
            segment: id,
            seal: seal(2),
        },
        Event::Created { genesis: g },
        Event::Accepted {
            segment: id,
            at: Lsn(1),
            records: vec![rec],
            seals: vec![seal(1)],
            witnessed_us: 42,
        },
        Event::Fenced { segment: id },
        Event::Trimmed {
            segment: id,
            through: Lsn(1),
        },
        Event::Dropped { segment: id },
    ];
    for ev in events {
        let bytes = encode_event(&ev);
        assert_eq!(bytes[0], STORE_VERSION);
        assert_eq!(decode_event(&bytes), Some(ev));
        let mut old = bytes.clone();
        old[0] = VERSION;
        assert_eq!(decode_event(&old), None);
        for older in [0xE7, 0xE8] {
            old[0] = older;
            assert_eq!(decode_event(&old), None);
        }
    }

    // FenceCertificate smoke check for import usage
    let _ = FenceCertificate { replies: vec![] };
}

#[test]
fn authenticated_owner_mutations_and_ack_preserve_positions() {
    use crate::OwnerMutation;
    use logkeeper_contract::OwnerCheckpoint;

    let genesis = Arc::new(genesis());
    let stream = AdvanceStream {
        scope: Scope {
            cell: genesis.db.cell.clone(),
            pool: genesis.db.pool.clone(),
        },
        birth: 1,
        range: FeedKeyRange::default(),
    };
    let source = SourceIncarnation {
        keeper: KeeperId(1),
        incarnation: 42,
    };
    let evidence = SealAdvance {
        sequence: 21,
        segment: genesis.id(),
        db: genesis.db.clone(),
        feed_key: genesis.feed_key.clone(),
        seal: seal(1),
        genesis,
    };
    let checkpoint = OwnerCheckpoint {
        position: OwnerCursor {
            stream: stream.clone(),
            owner: KeeperId(2),
            generation: 7,
            seq: 10,
        },
        previous: Some(5),
        changes: [(source, 3)].into(),
    };
    for mutation in [
        OwnerMutation::Backfill {
            source,
            floor: 2,
            through: 3,
        },
        OwnerMutation::Forward(SourceAdvance {
            source,
            src_seq: 3,
            accepted_at_us: -7,
            evidence,
        }),
        OwnerMutation::Watermark {
            source,
            through: 3,
            at_us: -6,
        },
        OwnerMutation::Replicate {
            checkpoint: checkpoint.clone(),
            retired_before: None,
        },
        OwnerMutation::Relay {
            predecessor: 1,
            checkpoint,
            retired_before: Some(1),
        },
        OwnerMutation::Boundary(logkeeper_contract::SourceMarker {
            predecessor: stream.clone(),
            source,
            sequence: 4,
            view: 2,
        }),
        OwnerMutation::Starts {
            transition: 2,
            cursors: vec![OwnerCursor {
                stream: AdvanceStream {
                    birth: 2,
                    ..stream.clone()
                },
                owner: KeeperId(2),
                generation: 3,
                seq: 0,
            }],
        },
        OwnerMutation::Origin,
        OwnerMutation::Load,
        OwnerMutation::Catchup { generation: 3 },
    ] {
        let request = SegRequest::Owner(OwnerRequest::Apply {
            stream: stream.clone(),
            epoch: 1,
            mutation,
        });
        let bytes = encode_request(&request);
        assert_eq!(decode_request(&bytes), Some(request));
        for end in 0..bytes.len() {
            assert_eq!(decode_request(&bytes[..end]), None);
        }
    }
    let reply = SegReply::Owner(OwnerReply::Applied { seq: 10 });
    let (bytes, len) = encode_reply_reserved(&reply, Some).unwrap();
    assert_eq!(bytes.len(), len);
    assert_eq!(decode_reply(&bytes), Some(reply));
}

#[test]
fn witness_requests_and_replies_round_trip() {
    let request = SegRequest::Witness {
        cell: CellId::new("c1").unwrap(),
        nonce: [9; 32],
    };
    assert_eq!(decode_request(&encode_request(&request)), Some(request));
    let ids = logkeeper_testkit::TestIdentities::new();
    let reply = SegReply::Witnessed(
        SignedWitness::sign(
            &ids.issue(KeeperId(4)),
            &CellId::new("c1").unwrap(),
            &Zone::new("z").unwrap(),
            -5,
            &[9; 32],
        )
        .unwrap(),
    );
    let bytes = encode_reply(&reply);
    assert_eq!(decode_reply(&bytes), Some(reply));
    let mut old = bytes.clone();
    old[0] = 0xF0;
    assert_eq!(decode_reply(&old), None);
}

#[test]
fn fencing_has_one_state_tag_and_refuses_the_retired_reply() {
    let open = SegState {
        fencing: Fencing::Open,
        accepted: Lsn(0),
        commit: Lsn(0),
        last_masking: Lsn(0),
        base: Lsn(1),
        tip: None,
        signed: None,
    };
    let bytes = encode_reply(&SegReply::State(open.clone()));
    assert_eq!(bytes.last(), Some(&0));
    let fenced = SegState {
        fencing: Fencing::Fenced(None),
        ..open
    };
    let mut bytes = encode_reply(&SegReply::State(fenced));
    assert_eq!(bytes.last(), Some(&1));
    bytes[1] = 0x83;
    assert_eq!(decode_reply(&bytes), None);
    bytes[1] = 0x84;
    *bytes.last_mut().unwrap() = 3;
    assert_eq!(decode_reply(&bytes), None);
}

#[test]
fn a_held_advance_position_round_trips_and_refuses_torn_or_unknown_holds() {
    use std::time::Duration;

    use logkeeper_contract::MAX_ADVANCE_HOLD_MS;

    use crate::OwnerHold;

    let stream = AdvanceStream {
        scope: Scope {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
        },
        birth: 1,
        range: FeedKeyRange::default(),
    };
    let cursor = OwnerCursor {
        stream: stream.clone(),
        owner: KeeperId(2),
        generation: 7,
        seq: 9,
    };
    let hold = OwnerHold::after(&cursor, 1_500);
    assert_eq!(
        hold,
        OwnerHold {
            generation: 7,
            seq: 9,
            bound_ms: 1_500
        }
    );
    let held = SegRequest::Owner(OwnerRequest::Tail {
        stream: stream.clone(),
        epoch: 3,
        hold: Some(hold),
    });
    let unheld = SegRequest::Owner(OwnerRequest::Tail {
        stream,
        epoch: 3,
        hold: None,
    });
    assert_eq!(held.hold_bound(), Some(Duration::from_millis(1_500)));
    assert_eq!(unheld.hold_bound(), None);

    // The hold trails the unheld read: a flag, then generation, sequence and bound.
    let bytes = encode_request(&held);
    let plain = encode_request(&unheld);
    assert_eq!(plain.last(), Some(&0));
    let prefix = plain.len() - 1;
    assert_eq!(bytes[..prefix], plain[..prefix]);
    let mut trailer = vec![1];
    trailer.extend_from_slice(&7u128.to_be_bytes());
    trailer.extend_from_slice(&9u64.to_be_bytes());
    trailer.extend_from_slice(&1_500u32.to_be_bytes());
    assert_eq!(&bytes[prefix..], trailer.as_slice());
    assert_eq!(decode_request(&bytes), Some(held));
    assert_eq!(decode_request(&plain), Some(unheld));
    for end in 0..bytes.len() {
        assert_eq!(
            decode_request(&bytes[..end]),
            None,
            "a torn held read at {end} decodes"
        );
    }
    let mut unknown = plain.clone();
    *unknown.last_mut().unwrap() = 2;
    assert_eq!(decode_request(&unknown), None);
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(decode_request(&trailing), None);

    // The held position is exclusive; another generation always passes it.
    assert!(!hold.passed_by(&cursor));
    assert!(hold.passed_by(&OwnerCursor {
        seq: 10,
        ..cursor.clone()
    }));
    assert!(hold.passed_by(&OwnerCursor {
        generation: 8,
        seq: 0,
        ..cursor.clone()
    }));
    assert!(hold.ahead_of(&OwnerCursor {
        seq: 8,
        ..cursor.clone()
    }));
    assert!(!hold.ahead_of(&OwnerCursor {
        generation: 8,
        seq: 0,
        ..cursor.clone()
    }));
    assert!(cursor.passed_by(&OwnerCursor {
        generation: 8,
        seq: 0,
        ..cursor.clone()
    }));
    assert!(hold.bounded());
    assert!(
        OwnerHold {
            bound_ms: MAX_ADVANCE_HOLD_MS,
            ..hold
        }
        .bounded()
    );
    assert!(
        !OwnerHold {
            bound_ms: MAX_ADVANCE_HOLD_MS + 1,
            ..hold
        }
        .bounded()
    );

    let elapsed = encode_reply(&SegReply::Owner(OwnerReply::Elapsed));
    assert_eq!(elapsed, vec![VERSION, 0x92]);
    assert_eq!(
        decode_reply(&elapsed),
        Some(SegReply::Owner(OwnerReply::Elapsed))
    );
    assert_eq!(decode_reply(&[VERSION, 0x92, 0]), None);
}
