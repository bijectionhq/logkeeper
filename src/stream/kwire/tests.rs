use std::io::ErrorKind;

use bytes::Bytes;
use journal_history::{
    JournalId, KeeperId, LinkIndex, Lsn, Share, StreamId,
    attest::{Certificate, Committed, Leaf, Link as HistoryLink, RosterEntry, stamp::Stamp},
    kernel::{Ballot, Entry, Genesis, Guard, Link, LinkKind, Member, Params, Tenure},
};

use super::{
    Certified, CertifiedLink, CopyStatus, JoinRole, KReply, KRequest, ListedStream, Record,
    Refusal, Reply, Request,
    codec::{
        decode_reply, decode_request, decode_wal_request, encode_reply, encode_request,
        encode_wal_request, read_reply, read_request, write_reply, write_request,
    },
    layout::{ACCEPT_HEADER_BYTES, ENTRY_HEADER_BYTES},
};

const STREAM: StreamId = StreamId(0x1234);
const BALLOT: Ballot = Ballot {
    epoch: 17,
    identity: [0xab; 32],
    proposal: 0x3456,
    tenure: Tenure::Custody,
};
const MEMBER: Member = Member {
    keeper: KeeperId(1),
    key: [0x22; 32],
};

fn genesis() -> Genesis {
    Genesis {
        journal: JournalId(1),
        creator: BALLOT.identity,
        nonce: 8,
        roster_at: Lsn(4),
        params: Params {
            n: 3,
            quiet_ms: 10_000,
            quota_bytes: 4096,
            max_record_bytes: 64,
            max_batch_bytes: 128,
        },
        members: (1..=3)
            .map(|id| {
                (
                    Member {
                        keeper: KeeperId(id),
                        key: [id as u8; 32],
                    },
                    format!("zone-{id}"),
                )
            })
            .collect(),
    }
}

fn links() -> Vec<Link> {
    [
        LinkKind::Seal {
            proposal: BALLOT.proposal,
            tenure: BALLOT.tenure,
        },
        LinkKind::Reconfigure {
            slot: 2,
            member: MEMBER,
            zone: "zone-μ".into(),
            roster_at: Lsn(9),
        },
        LinkKind::End,
    ]
    .into_iter()
    .map(|kind| Link {
        epoch: BALLOT.epoch,
        at: Lsn(5),
        kind,
    })
    .collect()
}

fn certificate() -> Certificate {
    Certificate {
        statement: Committed {
            stream: STREAM,
            size: 5,
            root: [0x33; 32],
            link: LinkIndex(3),
            digest: [0x44; 32],
        },
        shares: vec![Share {
            keeper: MEMBER.keeper,
            round_size: 4,
            index: 2,
            path: vec![[0x55; 32], [0x66; 32]],
            signature: [0x77; 64],
        }],
    }
}

fn certified_link() -> CertifiedLink {
    CertifiedLink {
        link: HistoryLink {
            stream: STREAM,
            index: LinkIndex(3),
            previous: [0x04; 32],
            entry: links().pop().unwrap(),
        },
        root: [0x33; 32],
        shares: certificate().shares,
    }
}

fn certified() -> Certified {
    Certified {
        head: certificate(),
        links: vec![certified_link()],
    }
}

fn trimmed_and_payload() -> Vec<Entry<Record<Bytes>>> {
    vec![
        Entry::Record(Record::Payload(Bytes::from_static(b"xyz"))),
        Entry::Record(Record::Leaf([9; 32])),
    ]
}

fn accept(entries: Vec<Entry<Record<Bytes>>>) -> KRequest<Bytes> {
    KRequest::Accept {
        b: BALLOT,
        start: 2,
        entries,
        cut: 7,
        floor: Lsn(5),
    }
}

fn requests() -> Vec<Request> {
    let mut entries = trimmed_and_payload();
    entries.push(Entry::Record(Record::Payload(Bytes::new())));
    entries.extend(links().into_iter().map(Entry::Link));
    let kernel = [
        KRequest::Join {
            genesis: genesis(),
            role: JoinRole::Create,
        },
        KRequest::Join {
            genesis: genesis(),
            role: JoinRole::Learn,
        },
        KRequest::Promise {
            b: Ballot {
                tenure: Tenure::Writer,
                ..BALLOT
            },
            guard: Guard::None,
        },
        KRequest::Promise {
            b: Ballot {
                tenure: Tenure::Writer,
                ..BALLOT
            },
            guard: Guard::Quiet { ms: u64::MAX },
        },
        accept(Vec::new()),
        KRequest::Fetch {
            b: BALLOT,
            from: 6,
            max: u64::MAX,
        },
        KRequest::Trim {
            b: BALLOT,
            through: Lsn(3),
        },
        KRequest::Observe {
            b: None,
            after_link: LinkIndex(0),
        },
        KRequest::Observe {
            b: Some(BALLOT),
            after_link: LinkIndex(2),
        },
        KRequest::Discard { b: BALLOT },
    ];
    let mut requests: Vec<_> = kernel
        .into_iter()
        .map(|req| Request::kernel(STREAM, req))
        .collect();
    requests.extend([
        Request::Kernel {
            stream: STREAM,
            kernel: accept(entries),
            certified: Some(certified()),
        },
        Request::Stamp {
            challenge: [0xee; 32],
        },
        Request::List {
            cursor: None,
            member: MEMBER.keeper,
            max: 1,
        },
        Request::List {
            cursor: Some(StreamId(0)),
            member: MEMBER.keeper,
            max: 18,
        },
        Request::Enrollment,
        Request::Read {
            stream: STREAM,
            from: Lsn(8),
            max: 15,
            wait_ms: 123,
        },
        Request::Chain {
            stream: STREAM,
            from: LinkIndex(13),
        },
        Request::Leaves {
            stream: STREAM,
            from: Lsn(3),
            max: 18,
        },
        Request::Path {
            stream: STREAM,
            at: Lsn(8),
            size: Lsn(10),
        },
    ]);
    requests
}

fn replies() -> Vec<Reply> {
    let kernel = [
        KReply::Joined,
        KReply::Promised {
            synced: Some(BALLOT),
            len: 8,
            cut: 5,
            floor: Lsn(3),
        },
        KReply::Accepted { len: 10 },
        KReply::Entries {
            from: 9,
            entries: trimmed_and_payload(),
        },
        KReply::Trimmed { floor: Lsn(10) },
        KReply::Fenced {
            promised: Some(BALLOT),
        },
        KReply::Fenced { promised: None },
        KReply::Active { quiet_ms: 10_000 },
        KReply::Unauthorized,
        KReply::NotMember,
        KReply::Departed,
        KReply::Gone,
        KReply::Conflict { cut: 3 },
        KReply::InvalidLink,
        KReply::Ended { size: Lsn(10) },
        KReply::Busy,
    ];
    let mut replies: Vec<_> = kernel.into_iter().map(Reply::kernel).collect();
    let leaf = Leaf {
        payload_sha256: [9; 32],
    };
    replies.extend([
        Reply::Kernel {
            kernel: KReply::Observed {
                len: 8,
                cut: 7,
                floor: Lsn(3),
                promised: Some(BALLOT),
                synced: None,
                ended: true,
                retained_bytes: 10,
                idle_ms: 13,
                links: links(),
            },
            shares: vec![certificate()],
        },
        Reply::Stamp(Stamp {
            challenge: [0xee; 32],
            keeper: KeeperId(6),
            lower_micros: 4,
            upper_micros: 10,
            signature: [0xff; 64],
        }),
        Reply::Listed(
            [CopyStatus::Live, CopyStatus::Departed, CopyStatus::Gone]
                .into_iter()
                .enumerate()
                .map(|(i, status)| ListedStream {
                    stream: StreamId(i as u128),
                    status,
                    ensemble: vec![KeeperId(1)],
                })
                .collect(),
        ),
        Reply::Enrollment {
            entry: RosterEntry {
                member: MEMBER,
                zone: "zone-1".into(),
                attestation: Some([0x45; 32]),
            },
            possession: [0x76; 64],
        },
        Reply::Records {
            floor: Lsn(1),
            records: vec![
                (Lsn(1), Bytes::new()),
                (Lsn(2), Bytes::from_static(b"nonempty")),
            ],
            head: Lsn(2),
            ended: false,
        },
        Reply::Chain {
            genesis: genesis(),
            links: vec![certified_link()],
            certified: Some(certificate()),
        },
        Reply::Leaves { leaves: vec![leaf] },
        Reply::Path {
            leaf,
            path: vec![[5; 32]],
        },
        Reply::Refused(Refusal::NotFound),
        Reply::Refused(Refusal::Unauthorized),
        Reply::Refused(Refusal::Busy),
        Reply::Refused(Refusal::Trimmed { floor: Lsn(12) }),
        Reply::Refused(Refusal::AboveHead { head: Lsn(4) }),
    ]);
    replies
}

#[test]
fn round_trips_every_request_and_reply_with_canonical_bytes() {
    for request in requests() {
        let wire = encode_request(&request).unwrap();
        let recovered = decode_request(wire.clone()).unwrap();
        assert_eq!(request, recovered);
        assert_eq!(wire, encode_request(&recovered).unwrap());
        if let Request::Kernel {
            stream,
            kernel,
            certified,
        } = recovered
        {
            let body = encode_wal_request(stream, &kernel, certified.as_ref()).unwrap();
            assert_eq!(body, wire.slice(8..wire.len() - 4));
            assert_eq!(
                decode_wal_request(stream, body).unwrap(),
                (kernel, certified)
            );
        }
        assert!(decode_reply(wire).is_err());
    }
    for reply in replies() {
        let wire = encode_reply(&reply).unwrap();
        let recovered = decode_reply(wire.clone()).unwrap();
        assert_eq!(reply, recovered);
        assert_eq!(wire, encode_reply(&recovered).unwrap());
        assert!(decode_request(wire).is_err());
    }
}

#[test]
fn every_torn_prefix_and_every_single_bit_change_are_rejected() {
    for request in requests() {
        let wire = encode_request(&request).unwrap();
        assert_torn_or_corrupt(&wire, |frame| decode_request(frame).is_err());
    }
    for reply in replies() {
        let wire = encode_reply(&reply).unwrap();
        assert_torn_or_corrupt(&wire, |frame| decode_reply(frame).is_err());
    }
}

fn assert_torn_or_corrupt(wire: &Bytes, rejects: impl Fn(Bytes) -> bool) {
    for i in 0..wire.len() {
        assert!(rejects(wire.slice(..i)), "accepted torn frame of {i} bytes");
        for bit in 0..8 {
            let mut corrupted = wire.to_vec();
            corrupted[i] ^= 1 << bit;
            assert!(
                rejects(corrupted.into()),
                "accepted corrupt byte {i}, bit {bit}"
            );
        }
    }
    let mut trailing = wire.to_vec();
    trailing.push(0);
    assert!(rejects(trailing.into()));
}

#[test]
fn accept_has_fixed_network_and_wal_bytes() {
    let request = accept(trimmed_and_payload());
    let wire = encode_request(&Request::kernel(STREAM, request.clone())).unwrap();
    let hex = wire
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(
        hex,
        concat!(
            "0000009c4c4b5731030000000000000000000000000000123400000000000000",
            "11ababababababababababababababababababababababababababababababab",
            "ab00000000000000000000000000003456010000000000000002000000000000",
            "0007000000000000000500000002010000000378797a02000000200909090909",
            "090909090909090909090909090909090909090909090909090909003b8506ad",
        )
    );
    let wal = encode_wal_request(STREAM, &request, None).unwrap();
    assert_eq!(wal, wire.slice(8..wire.len() - 4));
    assert_eq!(decode_wal_request(STREAM, wal).unwrap(), (request, None));
}

#[test]
fn wal_preserves_the_shell_attachment_and_refuses_misrouting() {
    let request = accept(trimmed_and_payload());
    let attachment = certified();
    let body = encode_wal_request(STREAM, &request, Some(&attachment)).unwrap();
    let frame = encode_request(&Request::Kernel {
        stream: STREAM,
        kernel: request.clone(),
        certified: Some(attachment.clone()),
    })
    .unwrap();
    assert_eq!(body, frame.slice(8..frame.len() - 4));
    for stop in 0..body.len() {
        assert!(decode_wal_request(STREAM, body.slice(..stop)).is_err());
    }
    assert!(decode_wal_request(StreamId(STREAM.0 + 1), body.clone()).is_err());
    assert_eq!(
        decode_wal_request(STREAM, body).unwrap(),
        (request, Some(attachment))
    );
    assert!(
        encode_request(&Request::Kernel {
            stream: STREAM,
            kernel: KRequest::Promise {
                b: BALLOT,
                guard: Guard::None
            },
            certified: Some(certified()),
        })
        .is_err()
    );
}

#[test]
fn accept_rejects_malformed_bodies_inside_valid_frames() {
    let request = accept(trimmed_and_payload());
    let body = encode_wal_request(STREAM, &request, None).unwrap();
    let leaf = ACCEPT_HEADER_BYTES + ENTRY_HEADER_BYTES + b"xyz".len();
    for (offset, value) in [
        (0, 0xff),  // Unknown request tag.
        (73, 2),    // Tenure.
        (98, 0xff), // Entry count.
        (ACCEPT_HEADER_BYTES, 0xff),
        (leaf + 4, 31),      // A leaf must hold the full digest.
        (body.len() - 1, 2), // Attachment flag.
    ] {
        let mut bad = body.to_vec();
        bad[offset] = value;
        assert!(decode_wal_request(STREAM, Bytes::copy_from_slice(&bad)).is_err());
        assert!(decode_request(frame_with_valid_checksum(&bad)).is_err());
    }
    let mut trailing = body.to_vec();
    trailing.push(0);
    assert!(decode_wal_request(STREAM, Bytes::copy_from_slice(&trailing)).is_err());
    assert!(decode_request(frame_with_valid_checksum(&trailing)).is_err());
}

#[test]
fn promise_rejects_an_unknown_guard_and_a_torn_quiet_value() {
    let request = KRequest::Promise {
        b: Ballot {
            tenure: Tenure::Writer,
            ..BALLOT
        },
        guard: Guard::Quiet { ms: 10_000 },
    };
    let body = encode_wal_request(STREAM, &request, None).unwrap();
    let mut bad_guard = body.to_vec();
    let guard_offset = bad_guard.len() - 9;
    bad_guard[guard_offset] = 2;
    assert!(decode_request(frame_with_valid_checksum(&bad_guard)).is_err());

    let short = &body[..body.len() - 1];
    assert!(decode_request(frame_with_valid_checksum(short)).is_err());
    assert!(decode_wal_request(STREAM, body.slice(..body.len() - 1)).is_err());
}

fn frame_with_valid_checksum(body: &[u8]) -> Bytes {
    let mut frame = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(b"LKW1");
    frame.extend_from_slice(body);
    let crc = crc32fast::hash(&frame[4..]);
    frame.extend_from_slice(&crc.to_be_bytes());
    frame.into()
}

#[test]
fn accept_payload_borrows_the_input_frame() {
    let request = Request::kernel(STREAM, accept(trimmed_and_payload()));
    let wire = encode_request(&request).unwrap();
    let offset = 8 + ACCEPT_HEADER_BYTES + ENTRY_HEADER_BYTES;
    let Request::Kernel {
        kernel: KRequest::Accept { entries, .. },
        ..
    } = decode_request(wire.clone()).unwrap()
    else {
        panic!("expected an Accept");
    };
    let Entry::Record(Record::Payload(payload)) = &entries[0] else {
        panic!("expected a payload");
    };
    assert_eq!(payload.as_ptr(), wire[offset..].as_ptr());
}

#[test]
fn encoder_rejects_an_oversized_frame_before_copying_the_payload() {
    let payload: Bytes = vec![0; super::MAX_FRAME_BYTES].into();
    let kernel = accept(vec![Entry::Record(Record::Payload(payload))]);
    assert_eq!(
        encode_request(&Request::kernel(STREAM, kernel))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData,
    );
}

#[test]
fn kernel_config_distinguishes_authenticated_transport_roles() {
    use crate::stream::transport::{IdentityClass, KernelConfig, identity_id};
    use journal_history::Identity;
    use rcgen::{CertificateParams, KeyPair, SanType};
    use tokio_rustls::rustls::pki_types::CertificateDer;

    fn certificate(uri: &str) -> CertificateDer<'static> {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.subject_alt_names = vec![SanType::URI(uri.try_into().unwrap())];
        params.self_signed(&key).unwrap().der().clone()
    }

    const CLIENT: &str = "urn:logkeeper:client:client";
    const WRITER: &str = "urn:logkeeper:client:writer";
    const REPAIRER: &str = "urn:logkeeper:client:repairer";

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keeper.json");
    let mut json = serde_json::json!({
        "keeper": "00000000-0000-0000-0000-000000000001",
        "listen": "127.0.0.1:8000",
        "data": "data",
        "zone": "zone-1",
        "tls": {"certificate": "cert", "private_key": "key", "ca": "ca"},
        "clients": [CLIENT, WRITER],
        "writers": [WRITER],
        "repairers": [REPAIRER],
        "limits": {
            "stream_quota_bytes": 100,
            "max_record_bytes": 32,
            "round_bytes_per_stream": 64,
            "round_requests": 1,
        },
        "history": {"keys": ["history-key"]},
    });

    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let config = KernelConfig::read(&path).unwrap();
    for (uri, class) in [
        (CLIENT, IdentityClass::Client),
        (WRITER, IdentityClass::Writer),
        (REPAIRER, IdentityClass::Repairer),
    ] {
        let expected = (identity_id(&Identity::from(uri)), class);
        let original = certificate(uri);
        let renewed = certificate(uri);
        assert_ne!(original, renewed);
        assert_eq!(config.authenticate(&original).unwrap(), expected);
        assert_eq!(config.authenticate(&renewed).unwrap(), expected);
    }
    assert_eq!(
        config
            .authenticate(&certificate("urn:logkeeper:client:other"))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied,
    );
    assert_ne!(
        identity_id(&Identity::from(WRITER)),
        identity_id(&Identity::from(REPAIRER)),
    );

    json["repairers"] = serde_json::json!([WRITER]);
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(KernelConfig::read(&path).is_err());

    json.as_object_mut().unwrap().remove("repairers");
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let config = KernelConfig::read(&path).unwrap();
    assert!(config.repairers.is_empty());
    assert_eq!(
        config
            .authenticate(&certificate(REPAIRER))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied,
    );

    json["unknown"] = serde_json::json!(true);
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(KernelConfig::read(&path).is_err());
}

#[tokio::test]
async fn continued_frames_deliver_one_complete_accept_and_fetch_reply() {
    use tokio::io::AsyncReadExt;

    let payload = Bytes::from(vec![0xa7; super::MAX_FRAME_BYTES / 2]);
    let entries = vec![
        Entry::Record(Record::Payload(payload.clone())),
        Entry::Record(Record::Payload(payload)),
        Entry::Link(Link {
            epoch: BALLOT.epoch,
            at: Lsn(2),
            kind: LinkKind::Seal {
                proposal: BALLOT.proposal,
                tenure: BALLOT.tenure,
            },
        }),
    ];
    let kernel = KRequest::Accept {
        b: BALLOT,
        start: 0,
        entries: entries.clone(),
        cut: 2,
        floor: Lsn(1),
    };

    let body = encode_wal_request(STREAM, &kernel, None).unwrap();
    assert!(body.len() > super::MAX_FRAME_BYTES);
    let (replayed, certified) = decode_wal_request(STREAM, body).unwrap();
    assert!(replayed == kernel, "WAL replay changed the Accept");
    assert!(certified.is_none());
    drop(replayed);

    let request = Request::kernel(STREAM, kernel);
    let mut frames = Vec::new();
    write_request(&mut frames, &request).await.unwrap();
    let first_end = 4 + u32::from_be_bytes(frames[..4].try_into().unwrap()) as usize;
    assert_eq!(first_end, super::MAX_FRAME_BYTES);
    assert!(first_end < frames.len());

    assert!(read_request(&mut &frames[..first_end]).await.is_err());
    assert!(read_request(&mut &frames[first_end..]).await.is_err());

    // A changed continuation with a valid physical CRC fails the message CRC.
    let mut changed_tail = frames[first_end + 8..frames.len() - 4].to_vec();
    *changed_tail.last_mut().unwrap() ^= 1;
    let changed_frame = frame_with_valid_checksum(&changed_tail);
    let mut corrupted = (&frames[..first_end]).chain(changed_frame.as_ref());
    let error = read_request(&mut corrupted).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "kwire fragmented message checksum mismatch"
    );

    let next = Request::Enrollment;
    let next_start = frames.len();
    write_request(&mut frames, &next).await.unwrap();
    assert_eq!(
        &frames[next_start..],
        encode_request(&next).unwrap().as_ref()
    );
    let mut stream = frames.as_slice();
    assert!(
        read_request(&mut stream).await.unwrap() == request,
        "continued Accept changed"
    );
    assert_eq!(read_request(&mut stream).await.unwrap(), next);
    assert!(stream.is_empty());
    drop(frames);

    let reply = Reply::kernel(KReply::Entries { from: 0, entries });
    let mut frames = Vec::new();
    write_reply(&mut frames, &reply).await.unwrap();
    assert!(frames.len() > super::MAX_FRAME_BYTES);
    assert!(
        read_reply(&mut frames.as_slice()).await.unwrap() == reply,
        "continued Fetch reply changed"
    );
}

#[tokio::test]
async fn continuations_reject_noncanonical_lengths_and_offsets() {
    const HEADER_BYTES: usize = 1 + 8 + 8 + 4;
    let mut fragment = vec![0; HEADER_BYTES + 1];
    fragment[0] = 0xff;

    for (total, offset) in [
        (1, 0), // Fits in a single frame.
        (super::MAX_FRAME_BYTES as u64, 1),
        (super::MAX_FRAME_BYTES as u64, 0), // The first fragment must fill its frame.
        (u64::MAX, 0),
    ] {
        fragment[1..9].copy_from_slice(&total.to_be_bytes());
        fragment[9..17].copy_from_slice(&u64::to_be_bytes(offset));
        let frame = frame_with_valid_checksum(&fragment);
        assert!(read_request(&mut frame.as_ref()).await.is_err());
    }
}
