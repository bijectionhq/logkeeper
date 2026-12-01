use std::{fs, fs::OpenOptions, io::Write, path::PathBuf, sync::LazyLock};

use bytes::Buf;
use futures::poll;
use journal_contract::BoxFuture;
use tempfile::{TempDir, tempdir};

use super::*;

#[cfg(feature = "stream")]
mod chain;
mod scrubbing;
mod restoring;
#[cfg(feature = "stream")]
mod timed_original;

static A: LazyLock<StreamId> = LazyLock::new(|| stream(10));
static B: LazyLock<StreamId> = LazyLock::new(|| stream(20));
/// The geneses of the streams tests create, by stream ID.
static GENESES: LazyLock<parking_lot::Mutex<HashMap<StreamId, Genesis>>> =
    LazyLock::new(Default::default);

/// A stream on `MEMBERS` whose genesis has `nonce`.
fn stream(nonce: u128) -> StreamId {
    let genesis = test_genesis(nonce, MEMBERS);
    let id = genesis.stream_id();
    GENESES.lock().insert(id, genesis);
    id
}

fn genesis(stream: StreamId) -> Genesis {
    GENESES.lock()[&stream].clone()
}
const MEMBERS: [KeeperId; 3] = [KeeperId(1), KeeperId(2), KeeperId(3)];
static CLIENT: Identity = Identity::from_static("urn:logkeeper:client:writer-a");
static OTHER: Identity = Identity::from_static("urn:logkeeper:client:writer-b");

#[test]
fn wal_request_is_encoded_after_the_identity_in_the_final_owner() {
    let request = Request::Append {
        stream: *A,
        epoch: Epoch(2),
        at: Lsn(3),
        entries: records_entries(vec![Bytes::from_static(b"first"), Bytes::from_static(b"second")]),
        head: Lsn(4),
        chain_head: LinkIndex(0),
        certified: None,
    };
    let request_bytes = codec::encode_request(&request).unwrap();
    for identity in [None, Some(&CLIENT)] {
        let identity_bytes = identity.map_or("", Identity::as_str).as_bytes();
        let entry = wal::entry(&request, identity).unwrap();
        let mut expected = (identity_bytes.len() as u32).to_be_bytes().to_vec();
        expected.extend_from_slice(identity_bytes);
        expected.extend_from_slice(&request_bytes);
        assert_eq!(entry.as_ref(), expected.as_slice());
        assert_eq!(
            codec::decode_request(entry.slice(4 + identity_bytes.len()..)).unwrap(),
            request,
        );
    }
    let oversized = Identity::from("a".repeat(wal::MAX_IDENTITY_BYTES + 1).as_str());
    assert_eq!(
        wal::entry(&request, Some(&oversized))
            .unwrap_err()
            .to_string(),
        "oversized WAL identity",
    );
}

#[test]
fn wal_round_keeps_exact_frame_bytes_across_short_vectored_writes() {
    #[derive(Default)]
    struct ShortWrites(Vec<u8>);

    impl Write for ShortWrites {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(7);
            self.0.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut expected = Vec::new();
    let mut round = wal::Round::default();
    let entry = Bytes::from_static(b"a request fragment with binary bytes\0\xff");
    for index in 0..40 {
        let stream = if index % 2 == 0 { *A } else { *B };
        let first = index < 2;
        let last = index >= 38;
        wal::fragment(&mut expected, stream, first, last, &entry);
        round.push(stream, first, last, entry.clone());
    }
    let mut output = ShortWrites::default();
    round.write_to(&mut output).unwrap();
    assert_eq!(round.len(), expected.len());
    assert_eq!(output.0, expected);
}

fn create(stream: StreamId) -> Request {
    Request::Create {
        genesis: genesis(stream),
        roster: Vec::new(),
    }
}
fn seal(stream: StreamId, epoch: u64) -> Request {
    Request::Seal {
        stream,
        epoch: Epoch(epoch),
        proposal: 1,
        chain_head: LinkIndex(0),
        certified: None,
    }
}
/// The `Delete` link of a stream that [`Harness::writer`] opened, at its
/// final size `at`: the first link after the genesis.
fn delete_link(stream: StreamId, at: u64) -> Request {
    use sha2::Digest as _;

    let link = Link {
        stream,
        index: LinkIndex(1),
        previous: sha2::Sha256::digest(genesis(stream).as_bytes()).into(),
        epoch: Epoch(1),
        at: Lsn(at),
        kind: journal_history::LinkKind::Delete,
    };
    Request::Append {
        stream,
        epoch: Epoch(1),
        at: Lsn(at + 1),
        entries: vec![Entry::Link(link)],
        head: Lsn(at),
        chain_head: LinkIndex(0),
        certified: None,
    }
}

/// The publication that commits [`delete_link`]. A keeper answers it once the
/// stream's files are erased.
fn deletion(stream: StreamId, at: u64) -> Request {
    Request::Append {
        stream,
        epoch: Epoch(1),
        at: Lsn(at + 1),
        entries: Vec::new(),
        head: Lsn(at),
        chain_head: LinkIndex(1),
        certified: None,
    }
}
fn sync(
    stream: StreamId,
    epoch: u64,
    from: u64,
    records: &[&'static [u8]],
    head: u64,
    complete: bool,
) -> Request {
    // Synced records take the epoch of the `Seal` link before them: link 1
    // of a stream whose chain holds only its genesis.
    let mut entries = Vec::new();
    if !records.is_empty() {
        entries.push(Entry::Link(seal_link(stream, epoch, from - 1)));
    }
    entries.extend(records_entries(
        records
            .iter()
            .map(|record| Bytes::from_static(record))
            .collect(),
    ));
    Request::Sync {
        stream,
        epoch: Epoch(epoch),
        floor: Lsn(1),
        bookmark: None,
        replay: None,
        from: Lsn(from),
        entries,
        head: Lsn(head),
        complete,
        // A cut past the `Seal` link includes it.
        chain_head: LinkIndex(u64::from(!records.is_empty() && from - 1 < head)),
        certified: None,
        leaves: Vec::new(),
    }
}
/// The `Seal` link of `epoch` as link 1 at `at`.
fn seal_link(stream: StreamId, epoch: u64, at: u64) -> Link {
    use sha2::Digest as _;

    Link {
        stream,
        index: LinkIndex(1),
        previous: sha2::Sha256::digest(genesis(stream).as_bytes()).into(),
        epoch: Epoch(epoch),
        at: Lsn(at),
        kind: journal_history::LinkKind::Seal {
            proposal: 1,
            identity: Identity::from_static("urn:logkeeper:client:test"),
        },
    }
}
fn append(stream: StreamId, epoch: u64, at: u64, records: &[&'static [u8]], head: u64) -> Request {
    Request::Append {
        stream,
        epoch: Epoch(epoch),
        at: Lsn(at),
        head: Lsn(head),
        entries: records_entries(records
            .iter()
            .map(|record| Bytes::from_static(record))
            .collect()),
        chain_head: LinkIndex(0),
        certified: None,
    }
}
fn trim(stream: StreamId, epoch: u64, through: u64) -> Request {
    Request::Trim {
        stream,
        epoch: Epoch(epoch),
        through: Lsn(through),
        bookmark: None,
    }
}
fn check(stream: StreamId) -> Request {
    Request::Check {
        stream,
        epoch: Epoch(99),
    }
}
fn read(stream: StreamId, from: u64) -> Request {
    Request::Read {
        stream,
        from: Lsn(from),
        max: 100,
        wait_ms: 0,
    }
}
fn recover(stream: StreamId, epoch: u64, from: u64) -> Request {
    Request::Recover {
        stream,
        epoch: Epoch(epoch),
        from: Lsn(from),
        max: 100,
    }
}
fn page(floor: u64, head: u64, records: &[(u64, &'static [u8])]) -> Reply {
    Reply::Records {
        floor: Lsn(floor),
        head: Lsn(head),
        records: records
            .iter()
            .map(|(lsn, record)| (Lsn(*lsn), Bytes::from_static(record)))
            .collect(),
    }
}

fn synced(tail: Lsn) -> Reply {
    Reply::Synced {
        tail,
        shares: Vec::new(),
        admission: None,
    }
}

fn appended(tail: Lsn) -> Reply {
    Reply::Appended {
        tail,
        chain_tail: LinkIndex(0),
        shares: Vec::new(),
        admission: None,
    }
}

fn sealed(view: StreamView) -> Reply {
    Reply::Sealed {
        view,
        shares: Vec::new(),
    }
}

/// A reply without the round's shares and the views' idle time.
fn bare(reply: Reply) -> Reply {
    match reply {
        Reply::Sealed { mut view, .. } => {
            view.idle_ms = 0;
            sealed(view)
        }
        Reply::Checked(mut view) => {
            view.idle_ms = 0;
            view.retained_bytes = None;
            Reply::Checked(view)
        }
        Reply::Synced { tail, .. } => synced(tail),
        Reply::Appended {
            tail, chain_tail, ..
        } => Reply::Appended {
            tail,
            chain_tail,
            shares: Vec::new(),
            admission: None,
        },
        Reply::Envelope(replies) => Reply::Envelope(replies.into_iter().map(bare).collect()),
        reply => reply,
    }
}

fn work(identity: &Identity, request: Request) -> (Work, oneshot::Receiver<Response>) {
    Work::new(identity, request)
}

struct Harness {
    engine: Engine,
    dir: TempDir,
}

impl Harness {
    fn new(limits: Limits) -> Self {
        let dir = tempdir().unwrap();
        let engine = Engine::open_test(dir.path(), MEMBERS[0], limits, Arc::new(Allow)).unwrap();
        Self { engine, dir }
    }

    /// The replies with their shares, after any erasing checkpoint.
    fn signed(&mut self, requests: impl IntoIterator<Item = Request>) -> Vec<Reply> {
        let (pending, results): (VecDeque<_>, Vec<_>) = requests
            .into_iter()
            .map(|request| work(&CLIENT, request))
            .unzip();
        self.engine.process(pending).unwrap();
        self.engine.drain_proofs();
        results
            .into_iter()
            .map(|mut result| match result.try_recv() {
                Ok(response) => response.0.unwrap(),
                // An erasing reply waits for its checkpoint.
                Err(_) => {
                    self.engine.drain_checkpoints().unwrap();
                    result.try_recv().unwrap().0.unwrap()
                }
            })
            .collect()
    }

    /// The replies without shares or clock readings. A recovery of records
    /// alone reads as the page of those records.
    fn batch(&mut self, requests: impl IntoIterator<Item = Request>) -> Vec<Reply> {
        let requests: Vec<Request> = requests.into_iter().collect();
        let froms: Vec<Option<Lsn>> = requests
            .iter()
            .map(|request| match request {
                Request::Recover { from, .. } => Some(*from),
                _ => None,
            })
            .collect();
        self.signed(requests)
            .into_iter()
            .zip(froms)
            .map(|(reply, from)| match (reply, from) {
                (Reply::Entries { floor, entries, head }, Some(from))
                    if entries.iter().all(|entry| matches!(entry, Entry::Records(_))) =>
                {
                    let records = entries
                        .into_iter()
                        .flat_map(|entry| match entry {
                            Entry::Records(records) => records,
                            _ => unreachable!(),
                        })
                        .enumerate()
                        .map(|(index, record)| (Lsn(from.0 + index as u64), record))
                        .collect();
                    Reply::Records { floor, records, head }
                }
                (reply, _) => bare(reply),
            })
            .collect()
    }

    fn send(&mut self, request: Request) -> Reply {
        self.batch([request]).pop().unwrap()
    }

    /// The records a `Recover` returns, without the links among them, which
    /// take no LSN.
    fn records(&mut self, request: Request) -> Reply {
        let Request::Recover { from, .. } = request else {
            unreachable!("records come from a Recover")
        };
        match self.send(request) {
            Reply::Entries { floor, entries, head } => Reply::Records {
                floor,
                records: entries
                    .into_iter()
                    .flat_map(|entry| match entry {
                        Entry::Records(records) => records,
                        _ => Vec::new(),
                    })
                    .enumerate()
                    .map(|(index, record)| (Lsn(from.0 + index as u64), record))
                    .collect(),
                head,
            },
            reply => reply,
        }
    }

    fn writer(&mut self, stream: StreamId) {
        self.batch([
            create(stream),
            seal(stream, 1),
            sync(stream, 1, 1, &[], 0, true),
        ]);
    }

    fn segment(&self) -> PathBuf {
        self.engine.wal.segment()
    }
}

#[test]
fn create_is_durable_and_idempotent() {
    let mut test = Harness::new(Limits::default());
    assert_eq!(test.send(check(*A)), Reply::Refused(Refusal::NotFound));
    assert_eq!(test.send(create(*A)), Reply::Created);
    let rounds = test.engine.wal.rounds.len();
    assert_eq!(test.send(create(*A)), Reply::Created);
    assert_eq!(test.engine.wal.rounds.len(), rounds);
    let Reply::Checked(view) = test.send(check(*A)) else {
        panic!("missing stream")
    };
    assert_eq!(
        (
            view.promised,
            view.synced,
            view.tail,
            view.head,
            view.floor,
            view.chain_tail,
        ),
        (None, None, Lsn(0), Lsn(0), Lsn(1), LinkIndex(0))
    );
}

#[test]
fn retained_bookmark_survives_wal_replay_and_keeper_checkpoint() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"past", b"a", b"bookmark"], 3));
    let install = Request::Trim {
        stream: *A,
        epoch: Epoch(1),
        through: Lsn(1),
        bookmark: Some(Lsn(3)),
    };
    assert_eq!(
        test.send(install.clone()),
        Reply::Trimmed {
            floor: Lsn(2),
            bookmark: Some(Lsn(3))
        }
    );

    let replay = crate::stream::wire::ReplayBookmark {
        through: Lsn(2),
        at: Lsn(3),
    };
    assert!(matches!(
        test.send(Request::MarkReplay { stream: *A, epoch: Epoch(1), through: replay.through, at: replay.at }),
        Reply::Checked(view) if view.replay == Some(replay)
    ));

    let Harness { engine, dir } = test;
    drop(engine);
    let engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert!(matches!(
        test.send(check(*A)),
        Reply::Checked(view) if (view.floor, view.head, view.bookmark, view.replay) == (Lsn(2), Lsn(3), Some(Lsn(3)), Some(replay))
    ));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    test.engine.drain_checkpoints().unwrap();

    let Harness { engine, dir } = test;
    drop(engine);
    let engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert!(matches!(
        test.send(check(*A)),
        Reply::Checked(view) if (view.floor, view.head, view.bookmark, view.replay) == (Lsn(2), Lsn(3), Some(Lsn(3)), Some(replay))
    ));
    assert_eq!(test.send(read(*A, 3)), page(2, 3, &[(3, b"bookmark")]));
}

#[test]
fn a_checkpoint_retains_the_seal_proposal() {
    let mut test = Harness::new(Limits::default());
    assert_eq!(test.send(create(*A)), Reply::Created);
    let seal = |proposal| Request::Seal {
        stream: *A,
        epoch: Epoch(1),
        proposal,
        chain_head: LinkIndex(0),
        certified: None,
    };
    let promised = test.send(seal(1));
    assert!(
        matches!(&promised, Reply::Sealed { view, .. } if view.promised == Some((Epoch(1), CLIENT.clone(), 1)))
    );
    let Harness { mut engine, dir } = test;
    engine.wal.rotate(&engine.streams).unwrap();
    engine.drain_checkpoints().unwrap();
    drop(engine);

    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut reopened = Harness { engine, dir };
    assert_eq!(
        reopened.send(seal(2)),
        Reply::Refused(Refusal::Fenced { promised: Epoch(1) }),
        "reopened keeper accepted a different proposal"
    );
    assert_eq!(reopened.send(seal(1)), promised);
}

#[test]
fn seal_fences_lower_epochs_and_equal_epochs_from_other_identities() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"accepted"], 0));
    let accepted = test.send(seal(*A, 2));
    let Reply::Sealed { view, .. } = &accepted else {
        panic!("missing seal")
    };
    assert_eq!(
        (view.tail, view.head, view.synced),
        (Lsn(1), Lsn(0), Some(Epoch(1)))
    );
    let synced_rounds = test.engine.wal.rounds.len();
    assert_eq!(test.send(seal(*A, 2)), accepted);
    let fenced = Reply::Refused(Refusal::Fenced { promised: Epoch(2) });
    assert_eq!(test.send(seal(*A, 1)), fenced);
    let (work, mut result) = work(&OTHER, seal(*A, 2));
    test.engine.process(VecDeque::from([work])).unwrap();
    assert_eq!(result.try_recv().unwrap().0.unwrap(), fenced);
    assert_eq!(test.engine.wal.rounds.len(), synced_rounds);
}

#[test]
fn sync_preserves_head_and_completes_explicitly() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"committed", b"tail"], 1));
    test.send(seal(*A, 2));
    assert_eq!(
        test.send(sync(*A, 1, 2, &[], 1, true)),
        Reply::Refused(Refusal::Fenced { promised: Epoch(2) })
    );
    assert_eq!(
        test.send(sync(*A, 2, 1, &[b"wrong"], 1, true)),
        Reply::Refused(Refusal::Conflict { head: Lsn(1) })
    );
    assert_eq!(
        test.send(sync(*A, 2, 1, &[], 0, true)),
        Reply::Refused(Refusal::AboveHead { head: Lsn(1) })
    );
    assert_eq!(
        test.send(sync(*A, 2, 4, &[], 1, true)),
        Reply::Refused(Refusal::Gap { head: Lsn(1) })
    );
    assert_eq!(
        test.send(sync(*A, 2, 2, &[b"replacement"], 1, false)),
        synced(Lsn(2))
    );
    assert_eq!(
        test.send(append(*A, 2, 3, &[b"early"], 1)),
        Reply::Refused(Refusal::NotSynced)
    );
    assert_eq!(
        test.send(sync(*A, 2, 3, &[], 1, true)),
        synced(Lsn(2))
    );
    // The synced history carries its `Seal` link, link 1.
    assert_eq!(
        test.send(append(*A, 2, 3, &[b"new"], 1)),
        Reply::Appended {
            tail: Lsn(3),
            chain_tail: LinkIndex(1),
            shares: Vec::new(),
            admission: None,
        }
    );
    assert_eq!(
        test.send(sync(*A, 2, 3, &[], 1, true)),
        synced(Lsn(3))
    );
    assert_eq!(
        test.send(sync(*A, 2, 3, &[], 1, false)),
        Reply::Refused(Refusal::Conflict { head: Lsn(1) })
    );
    assert_eq!(
        test.records(recover(*A, 2, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"replacement"), (3, b"new")])
    );
}

#[test]
fn incomplete_sync_is_invisible_until_complete() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"committed", b"divergent"], 1));
    test.send(seal(*A, 2));
    let voted = test.send(check(*A));
    assert_eq!(
        test.send(sync(*A, 2, 2, &[b"staged"], 1, false)),
        synced(Lsn(2))
    );
    assert_eq!(
        test.send(check(*A)),
        voted,
        "an incomplete Sync keeps the voted view"
    );
    assert_eq!(
        test.records(recover(*A, 2, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"divergent")])
    );

    let reopen = |test: Harness, rotate: bool| {
        let Harness { mut engine, dir } = test;
        if rotate {
            engine.wal.rotate(&engine.streams).unwrap();
        }
        drop(engine);
        let engine =
            Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
        Harness { engine, dir }
    };
    let mut test = reopen(test, false);
    assert_eq!(
        test.send(check(*A)),
        voted,
        "WAL replay restores the staged Sync"
    );
    assert_eq!(
        test.send(sync(*A, 2, 3, &[b"more"], 1, false)),
        synced(Lsn(2))
    );
    let mut test = reopen(test, true);
    assert_eq!(
        test.send(check(*A)),
        voted,
        "a checkpoint keeps the staged Sync"
    );
    assert_eq!(
        test.send(sync(*A, 2, 4, &[], 1, true)),
        synced(Lsn(3))
    );
    assert_eq!(
        test.records(recover(*A, 2, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"staged"), (3, b"more")])
    );
    let mut test = reopen(test, true);
    assert_eq!(
        test.records(recover(*A, 2, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"staged"), (3, b"more")])
    );

    test.send(seal(*A, 3));
    let voted = test.send(check(*A));
    test.send(sync(*A, 3, 2, &[b"abandoned"], 1, false));
    test.send(seal(*A, 4));
    assert_eq!(
        test.send(sync(*A, 4, 4, &[], 1, true)),
        synced(Lsn(3)),
        "a new promise discards the staged Sync"
    );
    assert_eq!(
        test.records(recover(*A, 4, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"staged"), (3, b"more")])
    );
    let Reply::Checked(view) = voted else {
        panic!("missing stream")
    };
    assert_eq!(view.tail, Lsn(3));
}

#[test]
fn background_checkpoint_follows_staged_records_into_the_completed_history() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"committed", b"divergent"], 1));
    test.send(seal(*A, 2));
    test.send(sync(*A, 2, 2, &[b"staged"], 1, false));
    let (gate, wait) = std::sync::mpsc::channel();
    test.engine.wal.rotation_gate = Some(wait);
    test.engine
        .wal
        .start_rotation(&test.engine.streams, false)
        .unwrap();
    // The Sync completes while the checkpoint of its staged record is being written.
    assert_eq!(
        test.send(sync(*A, 2, 3, &[], 1, true)),
        synced(Lsn(2))
    );
    drop(gate);
    test.engine.wal.finish_rotation().unwrap();
    let pending = test.engine.streams[&A]
        .records
        .iter()
        .map(|record| matches!(*record.payload.read(), state::Payload::Pending(_)))
        .collect::<Vec<_>>();
    assert_eq!(pending, [false, false], "the staged copy now backs LSN 2");
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(
        test.records(recover(*A, 2, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"staged")])
    );
}

#[test]
fn staged_floor_skips_the_retained_history_on_completion() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"old"], 1));
    test.send(seal(*A, 2));
    let voted = test.send(check(*A));
    let skip = |from: u64, entries: Vec<Entry>, complete| Request::Sync {
        stream: *A,
        epoch: Epoch(2),
        floor: Lsn(5),
        bookmark: Some(Lsn(5)),
        replay: None,
        from: Lsn(from),
        entries,
        head: Lsn(4),
        complete,
        chain_head: LinkIndex(0),
        certified: None,
        leaves: Vec::new(),
    };
    let kept = vec![
        Entry::Link(seal_link(*A, 1, 4)),
        Entry::Records(vec![Bytes::from_static(b"kept")]),
    ];
    assert_eq!(
        test.send(skip(5, kept, false)),
        synced(Lsn(1))
    );
    assert_eq!(test.send(check(*A)), voted);
    assert_eq!(
        test.send(sync(*A, 2, 6, &[], 4, true)),
        Reply::Refused(Refusal::Conflict { head: Lsn(1) }),
        "completion must carry the selected floor and bookmark"
    );
    assert_eq!(test.send(check(*A)), voted);
    assert_eq!(test.send(skip(6, vec![], true)), synced(Lsn(5)));
    let Reply::Checked(view) = test.send(check(*A)) else {
        panic!("expected a stream view");
    };
    assert_eq!((view.floor, view.bookmark), (Lsn(5), Some(Lsn(5))));
    assert_eq!(test.records(recover(*A, 2, 5)), page(5, 4, &[(5, b"kept")]));
}

#[test]
fn sync_charges_only_the_retained_and_staged_prefixes_it_keeps() {
    let mut test = Harness::new(Limits {
        stream_quota_bytes: 4,
        ..Limits::default()
    });
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"a", b"bb"], 1));
    test.send(seal(*A, 2));
    assert_eq!(
        test.send(sync(*A, 2, 2, &[b"c", b"dd"], 1, false)),
        synced(Lsn(2)),
        "Sync replaces the uncommitted retained suffix"
    );
    assert_eq!(
        test.send(sync(*A, 2, 3, &[b"eee"], 1, false)),
        Reply::Refused(Refusal::Full { floor: Lsn(1) }),
        "quota includes the staged prefix"
    );
    assert_eq!(
        test.send(sync(*A, 2, 3, &[b"ff"], 1, true)),
        synced(Lsn(3)),
        "quota excludes the replaced staged suffix"
    );
    assert_eq!(
        test.records(recover(*A, 2, 1)),
        page(1, 1, &[(1, b"a"), (2, b"c"), (3, b"ff")])
    );
}

#[test]
fn complete_sync_can_skip_past_an_empty_keeper() {
    let mut test = Harness::new(Limits::default());
    assert_eq!(test.send(create(*A)), Reply::Created);
    assert!(matches!(test.send(seal(*A, 1)), Reply::Sealed { .. }));
    let request = Request::Sync {
        stream: *A,
        epoch: Epoch(1),
        floor: Lsn(2),
        bookmark: None,
        replay: None,
        from: Lsn(2),
        entries: records_entries(vec![]),
        head: Lsn(1),
        complete: true,
        chain_head: LinkIndex(0),
        certified: None,
        leaves: Vec::new(),
    };
    assert_eq!(
        test.send(request),
        synced(Lsn(1)),
        "the skipped prefix is absent from the request and local history"
    );
    let Reply::Checked(view) = test.send(check(*A)) else {
        panic!("missing stream");
    };
    assert_eq!((view.floor, view.head, view.tail), (Lsn(2), Lsn(1), Lsn(1)));
}

#[test]
fn append_requires_current_sync_next_position_or_an_identical_retry() {
    let mut test = Harness::new(Limits {
        stream_quota_bytes: 4,
        max_record_bytes: 3,
        ..Limits::default()
    });
    test.writer(*A);
    assert_eq!(
        test.send(append(*A, 0, 1, &[b"a"], 0)),
        Reply::Refused(Refusal::Fenced { promised: Epoch(1) })
    );
    let (job, mut result) = work(&OTHER, append(*A, 1, 1, &[b"a"], 0));
    test.engine.process(VecDeque::from([job])).unwrap();
    assert_eq!(
        result.try_recv().unwrap().0.unwrap(),
        Reply::Refused(Refusal::Fenced { promised: Epoch(1) }),
        "keeper admitted an append from a different identity"
    );
    assert_eq!(
        test.send(append(*A, 1, 2, &[b"a"], 0)),
        Reply::Refused(Refusal::Gap { head: Lsn(0) })
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"long"], 0)),
        Reply::Refused(Refusal::TooLarge { max: 3 })
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"abc"], 2)),
        Reply::Refused(Refusal::AboveHead { head: Lsn(0) })
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"abc"], 0)),
        appended(Lsn(1))
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"abc"], 1)),
        appended(Lsn(1))
    );
    let rounds = test.engine.wal.rounds.len();
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"abc"], 0)),
        appended(Lsn(1))
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"abd"], 0)),
        Reply::Refused(Refusal::Conflict { head: Lsn(1) })
    );
    assert_eq!(
        test.send(append(*A, 1, 2, &[b"ab"], 1)),
        Reply::Refused(Refusal::Full { floor: Lsn(1) })
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"abc"], 1)),
        appended(Lsn(1)),
        "a retained identical retry charged quota"
    );
    assert_eq!(test.engine.wal.rounds.len(), rounds);
}

#[test]
fn applying_an_append_with_a_gap_preserves_the_existing_tail() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"first"], 1));
    let state = test.engine.streams.get_mut(&*A).unwrap();
    let error = state.apply(MEMBERS[0], append(*A, 1, 3, &[b"third"], 3), None).unwrap_err();
    assert_eq!(error.to_string(), "record does not follow the keeper tail");
    assert_eq!((state.view.head, state.view.tail), (Lsn(1), Lsn(1)));
    assert!(state.record(Lsn(2)).is_none());
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"first")]));
}

#[test]
fn commit_only_append_preserves_a_later_accepted_record() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"first", b"later"], 0));
    assert_eq!(
        test.send(append(*A, 1, 2, &[], 1)),
        appended(Lsn(2)),
        "head publication inside the accepted prefix"
    );
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"first")]));
    assert_eq!(
        test.records(recover(*A, 1, 1)),
        page(1, 1, &[(1, b"first"), (2, b"later")])
    );
    assert_eq!(
        test.send(append(*A, 1, 2, &[], 3)),
        Reply::Refused(Refusal::AboveHead { head: Lsn(1) })
    );
}

#[test]
fn synced_floor_catch_up_preserves_the_retained_suffix() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"retired", b"committed", b"accepted"], 2));
    let floor = |epoch| Request::Sync {
        stream: *A,
        epoch: Epoch(epoch),
        floor: Lsn(2),
        bookmark: None,
        replay: None,
        from: Lsn(2),
        entries: records_entries(vec![]),
        head: Lsn(1),
        complete: false,
        chain_head: LinkIndex(0),
        certified: None,
        leaves: Vec::new(),
    };
    assert_eq!(
        test.send(floor(0)),
        Reply::Refused(Refusal::Fenced { promised: Epoch(1) }),
        "floor catch-up requires the current promise"
    );
    assert_eq!(
        test.send(floor(1)),
        synced(Lsn(3)),
        "floor catch-up preserves accepted tail"
    );
    assert_eq!(
        test.records(recover(*A, 1, 2)),
        page(2, 2, &[(2, b"committed"), (3, b"accepted")])
    );
    let Harness { engine, dir } = test;
    drop(engine);
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(
        test.records(recover(*A, 1, 2)),
        page(2, 2, &[(2, b"committed"), (3, b"accepted")]),
        "floor catch-up survives WAL replay"
    );
}

#[test]
fn trim_is_monotone_committed_and_frees_quota() {
    let mut test = Harness::new(Limits {
        stream_quota_bytes: 1,
        ..Limits::default()
    });
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"x"], 0));
    assert_eq!(
        test.send(trim(*A, 2, 1)),
        Reply::Refused(Refusal::Fenced { promised: Epoch(1) })
    );
    assert_eq!(
        test.send(trim(*A, 1, 1)),
        Reply::Refused(Refusal::AboveHead { head: Lsn(0) })
    );
    assert_eq!(
        test.send(append(*A, 1, 2, &[], 1)),
        appended(Lsn(1))
    );
    assert_eq!(
        test.send(trim(*A, 1, 1)),
        Reply::Trimmed {
            floor: Lsn(2),
            bookmark: None,
        }
    );
    assert_eq!(
        test.send(trim(*A, 1, 0)),
        Reply::Trimmed {
            floor: Lsn(2),
            bookmark: None
        }
    );
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"x"], 1)),
        Reply::Refused(Refusal::BelowFloor { floor: Lsn(2) })
    );
    assert_eq!(
        test.send(append(*A, 1, 2, &[b"y"], 2)),
        appended(Lsn(2))
    );
    assert_eq!(test.send(read(*A, 2)), page(2, 2, &[(2, b"y")]));
}

#[test]
fn check_reports_the_durable_view_without_writing() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"committed", b"accepted"], 1));
    let rounds = test.engine.wal.rounds.len();
    let Reply::Checked(view) = test.send(check(*A)) else {
        panic!("missing check")
    };
    assert_eq!(
        (view.promised, view.synced, view.tail, view.head),
        (
            Some((Epoch(1), CLIENT.clone(), 1)),
            Some(Epoch(1)),
            Lsn(2),
            Lsn(1)
        )
    );
    assert_eq!(test.engine.wal.rounds.len(), rounds);
}

#[test]
fn read_stops_at_head_and_recover_requires_the_writer() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"committed", b"accepted"], 1));
    let rounds = test.engine.wal.rounds.len();
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"committed")]));
    assert_eq!(
        test.records(recover(*A, 1, 1)),
        page(1, 1, &[(1, b"committed"), (2, b"accepted")])
    );
    assert_eq!(
        test.records(recover(*A, 0, 1)),
        Reply::Refused(Refusal::Fenced { promised: Epoch(1) })
    );
    test.send(trim(*A, 1, 1));
    assert_eq!(
        test.send(read(*A, 1)),
        Reply::Refused(Refusal::BelowFloor { floor: Lsn(2) })
    );
    assert_eq!(test.send(read(*A, 2)), page(2, 1, &[]));
    assert_eq!(test.engine.wal.rounds.len(), rounds + 1);
}

#[test]
fn delete_rotates_and_removes_only_its_payloads() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"keep"], 1),
        append(*B, 1, 1, &[b"remove"], 1),
    ]);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let segment = test.segment();
    let pack = pack_files(test.dir.path()).pop().unwrap();
    let before = fs::read(&pack).unwrap();
    assert!(before.windows(6).any(|bytes| bytes == b"remove"));
    assert!(matches!(test.send(delete_link(*B, 1)), Reply::Appended { .. }));
    let list = Request::List {
        cursor: StreamId(0),
        member: MEMBERS[1],
        max: 10,
    };
    let mut both = vec![(*A, MEMBERS), (*B, MEMBERS)];
    both.sort_unstable_by_key(|(id, _)| *id);
    assert_eq!(test.send(list.clone()), Reply::Listed { streams: both });
    assert!(matches!(test.send(deletion(*B, 1)), Reply::Appended { .. }));
    let kept = Reply::Listed {
        streams: vec![(*A, MEMBERS)],
    };
    assert_eq!(test.send(list.clone()), kept);
    assert_ne!(test.segment(), segment, "delete must rotate");
    assert!(!segment.exists(), "old shared segment still exists");
    assert!(!pack.exists(), "deleted stream kept a shared pack");
    let packs = pack_files(test.dir.path());
    assert_eq!(packs.len(), 1);
    assert_eq!(fs::read(&packs[0]).unwrap(), b"keep");
    assert_eq!(test.send(create(*B)), Reply::Refused(Refusal::Deleted));
    assert_eq!(test.send(deletion(*B, 1)), Reply::Refused(Refusal::Deleted));
    let Harness { engine, dir } = test;
    drop(engine);
    let mut reopened = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap(),
        dir,
    };
    assert_eq!(reopened.send(list), kept);
    assert_eq!(reopened.send(check(*B)), Reply::Refused(Refusal::Deleted));
    assert_eq!(reopened.send(read(*A, 1)), page(1, 1, &[(1, b"keep")]));
}

#[test]
fn group_commit_shares_one_durable_round_across_streams() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    let rounds = test.engine.wal.rounds.len();
    assert_eq!(
        test.batch([
            append(*A, 1, 1, &[b"a"], 1),
            append(*B, 1, 1, &[b"b"], 1),
            check(*A)
        ]),
        [
            appended(Lsn(1)),
            appended(Lsn(1)),
            Reply::Checked(StreamView {
                can_finish_publication: true,
                ..test.engine.streams[&A].view.clone()
            })
        ]
    );
    assert_eq!(
        test.engine.wal.rounds.len() - rounds,
        1,
        "two streams must share one durable round"
    );
}

#[test]
fn sync_failure_publishes_neither_the_ack_nor_a_read_of_staged_data() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    let (pending, results): (VecDeque<_>, Vec<_>) = [
        append(*A, 1, 1, &[b"a"], 1),
        append(*B, 1, 1, &[b"b"], 1),
        read(*A, 1),
    ]
    .into_iter()
    .map(|request| work(&CLIENT, request))
    .unzip();
    test.engine.wal.fail_sync = true;
    assert!(test.engine.process(pending).is_err());
    for mut result in results {
        assert!(
            matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
            "reply escaped a failed sync"
        );
    }
}

#[test]
fn round_cap_is_enforced_even_for_a_record_larger_than_the_cap() {
    let cap = 128;
    let large = vec![2; 512];
    let mut test = Harness::new(Limits {
        round_bytes_per_stream: cap,
        ..Limits::default()
    });
    test.writer(*A);
    test.writer(*B);
    let baseline = test.engine.wal.rounds.len();
    let mut request = append(*A, 1, 1, &[], 1);
    if let Request::Append { entries, .. } = &mut request {
        *entries = records_entries(vec![Bytes::from(large)]);
    }
    assert_eq!(
        test.batch([request, append(*B, 1, 1, &[b"small"], 1)]),
        [
            appended(Lsn(1)),
            appended(Lsn(1))
        ]
    );
    let file = fs::read(test.segment()).unwrap();
    let mut rounds = file.as_slice();
    for (index, &round_bytes) in test.engine.wal.rounds.iter().enumerate() {
        let (mut round, rest) = rounds.split_at(round_bytes);
        rounds = rest;
        let mut used = HashMap::<StreamId, usize>::new();
        while round.has_remaining() {
            let len = round.get_u32() as usize;
            round.advance(4);
            let (mut body, rest) = round.split_at(len);
            round = rest;
            *used.entry(StreamId(body.get_u128())).or_default() += len + 8;
        }
        assert!(
            used.values().all(|&bytes| bytes <= cap),
            "a stream exceeded its byte cap"
        );
        if index == baseline {
            assert_eq!(
                used.len(),
                2,
                "small stream must advance alongside a fragmented request"
            );
        }
    }
    assert!(test.engine.wal.rounds.len() > baseline + 1);
}

fn reopen(test: Harness) -> io::Result<Harness> {
    let Harness { engine, dir } = test;
    drop(engine);
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))?;
    Ok(Harness { engine, dir })
}

#[test]
fn a_damaged_frame_quarantines_only_its_stream_for_good() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([append(*A, 1, 1, &[b"record-of-stream-a-1"], 1)]);
    test.batch([append(*B, 1, 1, &[b"record-of-stream-b-1"], 1)]);
    test.batch([
        append(*A, 1, 2, &[b"record-of-stream-a-2"], 2),
        append(*B, 1, 2, &[b"record-of-stream-b-2"], 2),
    ]);
    let segment = test.segment();
    let mut bytes = fs::read(&segment).unwrap();
    let at = bytes.windows(20).position(|window| window == b"record-of-stream-a-1").unwrap();
    bytes[at + 10] ^= 1;
    fs::write(&segment, &bytes).unwrap();

    let mut test = reopen(test).expect("a damaged frame with an intact header quarantines its stream");
    assert_eq!(test.engine.wal.quarantined, HashSet::from([*A]));
    let lost = |test: &mut Harness| {
        for request in [
            read(*A, 1),
            check(*A),
            recover(*A, 1, 1),
            seal(*A, 2),
            create(*A),
            append(*A, 1, 3, &[b"record-of-stream-a-3"], 2),
        ] {
            assert_eq!(test.send(request), Reply::Refused(Refusal::NotFound), "the quarantined stream answered");
        }
    };
    lost(&mut test);
    assert_eq!(
        test.send(read(*B, 1)),
        page(1, 2, &[(1, b"record-of-stream-b-1"), (2, b"record-of-stream-b-2")]),
        "a stream with no damaged frame keeps its acknowledged records"
    );
    assert_eq!(test.send(append(*B, 1, 3, &[b"record-of-stream-b-3"], 3)), appended(Lsn(3)));

    test.engine.drain_checkpoints().unwrap();
    assert!(!segment.exists(), "the checkpoint retired the damaged segment");
    let mut test = reopen(test).unwrap();
    assert_eq!(test.engine.wal.quarantined, HashSet::from([*A]), "the quarantine outlives the damaged frame");
    lost(&mut test);
    assert_eq!(test.send(read(*B, 3)), page(1, 3, &[(3, b"record-of-stream-b-3")]));

    let quarantine = test.dir.path().join("QUARANTINE");
    let mut recorded = fs::read(&quarantine).unwrap();
    recorded[10] ^= 1;
    fs::write(&quarantine, &recorded).unwrap();
    let error = reopen(test).err().expect("a damaged quarantine was accepted");
    assert_eq!(error.to_string(), "invalid keeper quarantine");
}

#[test]
fn recovery_refuses_a_damaged_frame_whose_header_check_fails() {
    for field in [wal_bytes::FRAME_HEADER_BYTES, wal_bytes::FRAME_HEADER_BYTES + 17] {
        let mut test = Harness::new(Limits::default());
        test.writer(*A);
        test.batch([append(*A, 1, 1, &[b"a1"], 1)]);
        let segment = test.segment();
        let mut bytes = fs::read(&segment).unwrap();
        bytes[field] ^= 1;
        fs::write(&segment, &bytes).unwrap();
        let error = reopen(test).err().expect("a frame with an untrusted header was replayed");
        assert_eq!(error.to_string(), "damaged frame in durable keeper WAL", "byte {field}");
    }
}

#[test]
fn recovery_refuses_a_checksum_valid_body_with_an_overstated_length() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let segment = test.segment();
    let at = fs::metadata(&segment).unwrap().len() as usize;
    test.send(append(*A, 1, 1, &[b"acknowledged"], 1));
    let mut bytes = fs::read(&segment).unwrap();
    let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    bytes[at..at + 4].copy_from_slice(&(length + 1).to_be_bytes());
    fs::write(&segment, &bytes).unwrap();

    let Harness { engine, dir } = test;
    drop(engine);
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "damaged frame in durable keeper WAL");
    assert_eq!(fs::read(&segment).unwrap(), bytes);
}

#[test]
fn recovery_refuses_to_guess_a_missing_or_damaged_durable_end() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"acknowledged"], 1));
    let segment = test.segment();
    let frontier = segment.with_extension("end");
    let bytes = fs::read(&segment).unwrap();
    let mut damaged = fs::read(&frontier).unwrap();
    damaged[23] ^= 1;
    let Harness { engine, dir } = test;
    drop(engine);
    fs::write(&frontier, damaged).unwrap();
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "invalid keeper WAL durable end");
    let foreign_sequence = wal::sequence(&segment).unwrap() + 1;
    let foreign_marker = wal_bytes::encode_durable_end(foreign_sequence, bytes.len() as u64);
    fs::write(&frontier, foreign_marker).unwrap();
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "invalid keeper WAL durable end");
    fs::remove_file(frontier).unwrap();
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "missing keeper WAL durable end");
    assert_eq!(fs::read(&segment).unwrap(), bytes);
}

#[test]
fn keeper_acks_only_after_publishing_the_durable_end() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"acknowledged"], 1));
    let segment = test.segment();
    let end_before = fs::metadata(&segment).unwrap().len();
    let blocker = segment.with_extension("tmp");
    fs::create_dir(&blocker).unwrap();
    let (pending, mut answer) = work(&CLIENT, append(*A, 1, 2, &[b"unpublished"], 2));
    assert!(test.engine.process(VecDeque::from([pending])).is_err());
    assert!(matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
    assert!(fs::metadata(&segment).unwrap().len() > end_before);

    let Harness { engine, dir } = test;
    drop(engine);
    fs::remove_dir(blocker).unwrap();
    let mut test = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap(),
        dir,
    };
    assert_eq!(fs::metadata(&segment).unwrap().len(), end_before);
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"acknowledged")]));
}

#[test]
fn recovery_discards_the_whole_unpublished_round() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([append(*A, 1, 1, &[b"a1"], 1), append(*B, 1, 1, &[b"b1"], 1)]);
    let segment = test.segment();
    let a = wal::entry(&append(*A, 1, 2, &[b"a2"], 2), None).unwrap();
    let b = wal::entry(&append(*B, 1, 2, &[b"b2"], 2), None).unwrap();
    let mut tail = Vec::new();
    wal::fragment(&mut tail, *A, true, false, &a[..30]);
    wal::fragment(&mut tail, *B, true, true, &b);
    wal::fragment(&mut tail, *A, false, true, &a[30..]);
    // The write stopped partway through A's final fragment.
    tail.truncate(tail.len() - 3);
    OpenOptions::new()
        .append(true)
        .open(&segment)
        .unwrap()
        .write_all(&tail)
        .unwrap();

    let Harness { engine, dir } = test;
    drop(engine);
    let mut reopened = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap(),
        dir,
    };
    assert_eq!(
        reopened.send(read(*A, 1)),
        page(1, 1, &[(1, b"a1")]),
        "torn record was replayed"
    );
    assert_eq!(
        reopened.send(read(*B, 1)),
        page(1, 1, &[(1, b"b1")]),
        "a complete but unpublished frame was replayed"
    );
    reopened.engine.drain_checkpoints().unwrap();
    assert!(!segment.exists());
    assert!(!segment.with_extension("end").exists());
}

#[test]
fn recovery_refuses_damage_before_the_last_segment() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let segment = test.segment();
    OpenOptions::new()
        .append(true)
        .open(&segment)
        .unwrap()
        .write_all(b"short")
        .unwrap();
    wal::new_segment(segment.parent().unwrap(), 1, false).unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .expect("middle segment damage was accepted");
    assert_eq!(error.to_string(), "keeper WAL segment length differs from its durable end");
}

#[test]
fn existing_keeper_directory_rejects_identity_change_and_missing_wal() {
    let test = Harness::new(Limits::default());
    let segment = test.segment();
    let Harness { engine, dir } = test;
    drop(engine);
    assert!(Engine::open_test(dir.path(), MEMBERS[1], Limits::default(), Arc::new(Allow)).is_err());
    let identity = dir.path().join("KEEPER");
    let current_identity = fs::read(&identity).unwrap();
    let mut previous_format = current_identity.clone();
    previous_format[..8].copy_from_slice(b"LKKEEP03");
    fs::write(&identity, previous_format).unwrap();
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .expect("accepted a retired keeper format with only a WAL");
    assert_eq!(error.to_string(), "unsupported keeper storage format");
    fs::write(identity, current_identity).unwrap();

    fs::remove_file(segment).unwrap();
    assert!(Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).is_err());
}

#[tokio::test(start_paused = true)]
async fn read_waits_for_commit_and_times_out_at_the_end() {
    const WAIT_MS: u32 = 100;
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"x"], 0));
    let (work, mut incoming) = mpsc::channel(1);
    let (scrapes, _) = mpsc::channel(1);
    let (scrubs, _) = mpsc::channel(1);
    let keeper = Keeper {
        work,
        admission: Admission::default(),
        scrapes,
        scrubs,
        metrics: Arc::clone(&test.engine.metrics),
    };
    let process_read = |test: &mut Harness,
                        incoming: &mut mpsc::Receiver<Vec<Work>>,
                        wait_ms,
                        check| {
        let mut envelope = incoming.try_recv().expect(check);
        assert_eq!(envelope.len(), 1, "a read is resubmitted alone");
        let work = envelope.pop().unwrap();
        assert!(matches!(work.request, Request::Read { wait_ms: actual, .. } if actual == wait_ms));
        test.engine.process(VecDeque::from([work])).unwrap();
    };
    let read = |from| Request::Read {
        stream: *A,
        from: Lsn(from),
        max: 1,
        wait_ms: WAIT_MS,
    };
    let mut waiting = std::pin::pin!(keeper.call(&CLIENT, read(1)));
    assert!(poll!(waiting.as_mut()).is_pending());
    process_read(&mut test, &mut incoming, WAIT_MS, "keeper queued the read");
    assert!(
        poll!(waiting.as_mut()).is_pending(),
        "read completed before commit"
    );
    assert_eq!(
        test.send(append(*A, 1, 2, &[], 1)),
        appended(Lsn(1))
    );
    assert!(poll!(waiting.as_mut()).is_pending());
    process_read(
        &mut test,
        &mut incoming,
        WAIT_MS,
        "read did not recheck after commit",
    );
    assert_eq!(waiting.await.unwrap(), page(1, 1, &[(1, b"x")]));

    let mut expiring = std::pin::pin!(keeper.call(&CLIENT, read(2)));
    assert!(poll!(expiring.as_mut()).is_pending());
    process_read(&mut test, &mut incoming, WAIT_MS, "keeper queued the read");
    assert!(poll!(expiring.as_mut()).is_pending());
    tokio::time::advance(Duration::from_millis(u64::from(WAIT_MS - 1))).await;
    assert!(poll!(expiring.as_mut()).is_pending());
    assert!(incoming.is_empty(), "read resampled before deadline");
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(poll!(expiring.as_mut()).is_pending());
    process_read(
        &mut test,
        &mut incoming,
        0,
        "read did not recheck at the deadline",
    );
    assert_eq!(expiring.await.unwrap(), page(1, 1, &[]));
}

#[test]
fn nomination_policy_can_refuse_a_seal() {
    let mut test = Harness::new(Limits::default());
    test.engine.policy = Arc::new(|_: &Identity, stream, epoch| stream == *A && epoch == Epoch(2));
    test.send(create(*A));
    assert_eq!(test.send(seal(*A, 1)), Reply::Refused(Refusal::Unauthorized));
    assert!(matches!(test.send(seal(*A, 2)), Reply::Sealed { .. }));
}

struct Local(HashMap<KeeperId, Keeper>);
impl Transport for Local {
    fn identity(&self) -> &Identity {
        &CLIENT
    }

    fn call(&self, keeper: KeeperId, request: Request) -> BoxFuture<'_, CallResult> {
        Box::pin(async move {
            self.0
                .get(&keeper)
                .ok_or(TransportError::Unreachable)?
                .call(&CLIENT, request)
                .await
        })
    }
}

#[test]
fn checkpoint_boundary_controls_wal_replay() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"a1"], 1),
        append(*B, 1, 1, &[b"b1"], 1),
        trim(*A, 1, 1),
    ]);
    let old = test.segment();
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    // Crash after publishing the index and before unlinking the covered segment.
    fs::write(&old, b"damaged redundant data").unwrap();
    test.send(append(*A, 1, 2, &[b"a2"], 2));

    let Harness { engine, dir } = test;
    drop(engine);
    let mut reopened = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
            .expect("covered WAL was applied again"),
        dir,
    };
    let view = reopened.send(check(*A));
    assert!(
        matches!(view, Reply::Checked(view) if view.floor == Lsn(2) && view.tail == Lsn(2)),
        "replay lost the indexed floor or the WAL suffix"
    );
    assert_eq!(reopened.send(read(*A, 2)), page(2, 2, &[(2, b"a2")]));
    assert_eq!(reopened.send(read(*B, 1)), page(1, 1, &[(1, b"b1")]));
    reopened.engine.drain_checkpoints().unwrap();
    assert!(!old.exists());
}

#[test]
fn checkpoint_rotation_appends_only_changed_rows() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    for reply in test.batch((100..356).map(|nonce| create(stream(nonce)))) {
        assert_eq!(reply, Reply::Created);
    }
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let root = test.dir.path();
    let log_path = root.join("INDEX.rows.0");
    let base = fs::read(&log_path).unwrap();

    assert_eq!(test.send(append(*A, 1, 1, &[b"new"], 1)), appended(Lsn(1)));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let log = fs::read(&log_path).unwrap();
    let delta = log
        .strip_prefix(base.as_slice())
        .expect("the original rows were changed");
    let (body, rest) = wal_bytes::decode_frame(delta, u32::MAX as usize).unwrap();
    assert!(rest.is_empty(), "rotation wrote more than one row");
    let row = checkpoint_bytes::decode_stream_index(body).unwrap();
    assert_eq!(row.stream, A.0);
    assert!(!test.dir.path().join("INDEX.rows.1").exists());
    let manifest_bytes = fs::metadata(test.dir.path().join("INDEX")).unwrap().len();
    eprintln!(
        "{} changed-row bytes + {manifest_bytes} manifest bytes, {} prior row bytes",
        delta.len(),
        base.len()
    );
}

#[test]
fn checkpoint_delta_recovers_latest_rows_and_wal_suffix() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"trimmed"], 1)),
        appended(Lsn(1))
    );
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let trimmed_pack = pack_files(test.dir.path()).pop().unwrap();
    test.batch([trim(*A, 1, 1), append(*B, 1, 1, &[b"unchanged"], 1)]);
    let covered = test.segment();
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    assert!(!trimmed_pack.exists(), "a superseded row pinned its pack");
    assert_eq!(test.engine.wal.uncheckpointed, 0);

    fs::write(&covered, b"damaged redundant WAL").unwrap();
    assert_eq!(
        test.send(append(*A, 1, 2, &[b"suffix"], 2)),
        appended(Lsn(2))
    );
    let suffix_bytes = fs::metadata(test.segment()).unwrap().len();
    let Harness { engine, dir } = test;
    drop(engine);
    let engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    assert_eq!(engine.wal.uncheckpointed, suffix_bytes);
    let mut test = Harness { engine, dir };
    assert_eq!(test.send(read(*A, 2)), page(2, 2, &[(2, b"suffix")]));
    assert_eq!(test.send(read(*B, 1)), page(1, 1, &[(1, b"unchanged")]));
    test.engine.drain_checkpoints().unwrap();
    assert!(!covered.exists());
}

#[test]
fn checkpoint_delta_failure_keeps_the_prior_boundary() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"first"], 1));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let root = test.dir.path();
    let log = root.join("INDEX.rows.0");
    let manifest = root.join("INDEX");
    let previous = fs::read(&manifest).unwrap();
    let previous_len = fs::metadata(&log).unwrap().len();
    assert_eq!(
        test.send(append(*A, 1, 2, &[b"acknowledged"], 2)),
        appended(Lsn(2))
    );
    let covered = test.segment();
    let blocker = test.dir.path().join("INDEX.tmp");
    fs::create_dir(&blocker).unwrap();
    assert!(test.engine.wal.rotate(&test.engine.streams).is_err());
    assert_eq!(fs::read(&manifest).unwrap(), previous);
    assert!(covered.exists());
    let appended_len = fs::metadata(&log).unwrap().len();
    assert!(appended_len > previous_len);
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"torn tail")
        .unwrap();
    let (_, _, indexed) = checkpoint::Checkpoint::load(test.dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(indexed[&*A].view.tail, Lsn(1));

    fs::remove_dir(blocker).unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(test.send(read(*A, 2)), page(1, 2, &[(2, b"acknowledged")]));
    test.engine.drain_checkpoints().unwrap();
    assert_eq!(fs::metadata(log).unwrap().len(), appended_len);
    assert!(!covered.exists());
}

#[test]
fn wal_fragments_carry_a_checked_header() {
    let stream = u128::from_be_bytes(core::array::from_fn(|index| index as u8));
    let mut encoded = Vec::new();
    wal::fragment(&mut encoded, StreamId(stream), true, true, &[0, 255]);
    let frame = b"\x00\x00\x00\x17\x6b\xbf\x2a\xb7\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x03\xef\xc0\x19\x8d\x00\xff";
    assert_eq!(encoded.as_slice(), frame, "WAL fragment bytes changed");
    assert_eq!(encoded.len(), wal::FRAME_OVERHEAD + 2);
}

#[test]
fn wal_frames_match_the_current_format() {
    let mut encoded = Vec::new();
    let stream = u128::from_be_bytes(core::array::from_fn(|index| index as u8));
    assert!(wal_bytes::encode_fragment(
        &mut encoded,
        stream,
        3,
        &[0, 255]
    ));
    let frame = b"\x00\x00\x00\x13\x2f\xb7\xbc\xe9\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x03\x00\xff";
    assert_eq!(encoded.as_slice(), frame, "WAL frame bytes changed");
    let (body, rest) = wal_bytes::decode_frame(frame, 64).unwrap();
    assert!(rest.is_empty());
    assert_eq!(
        wal_bytes::decode_fragment(body),
        Some((stream, 3, &[0, 255][..]))
    );
    for cut in 0..frame.len() {
        assert!(
            wal_bytes::decode_frame(&frame[..cut], 64).is_none(),
            "accepted a torn frame at {cut}"
        );
    }
    let mut corrupt = *frame;
    corrupt[4] ^= 1;
    assert!(
        wal_bytes::decode_frame(&corrupt, 64).is_none(),
        "accepted a corrupted frame CRC"
    );
}

#[test]
fn checkpoint_index_requires_every_byte() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"retained"], 1));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let path = test.dir.path().join("INDEX");
    let bytes = fs::read(&path).unwrap();
    let opens = || checkpoint::Checkpoint::load(test.dir.path()).is_ok_and(|index| index.is_some());

    assert!(opens(), "valid index must open");
    for cut in 0..bytes.len() {
        fs::write(&path, &bytes[..cut]).unwrap();
        assert!(!opens(), "index opened after truncation at byte {cut}");
    }

    let mut wrong_magic = bytes.clone();
    wrong_magic[0] ^= 1;
    fs::write(&path, wrong_magic).unwrap();
    assert!(!opens(), "index accepted an unknown manifest tag");
    let mut bad_checksum = bytes.clone();
    bad_checksum[8 + wal_bytes::FRAME_HEADER_BYTES] ^= 1;
    fs::write(&path, bad_checksum).unwrap();
    assert!(!opens(), "index opened with a corrupt manifest");

    let mut trailing = bytes.clone();
    trailing.push(0);
    fs::write(&path, trailing).unwrap();
    assert!(!opens(), "index opened with trailing bytes");
    fs::write(&path, bytes).unwrap();
    let rows = test.dir.path().join("INDEX.rows.0");
    let mut body = fs::read(&rows).unwrap();
    fs::write(&rows, &body[..body.len() - 1]).unwrap();
    assert!(!opens(), "index opened with a truncated committed row log");
    body[wal_bytes::FRAME_HEADER_BYTES] ^= 1;
    fs::write(&rows, body).unwrap();
    assert!(!opens(), "index opened with a corrupt committed row");
}

#[test]
fn checkpoint_pack_writes_and_reopens_exact_extents() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"first", b"", b"third-longer"], 3),
        append(*B, 1, 1, &[b"old"], 1),
    ]);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    // Deleting *B makes the next checkpoint repack *A's already packed records.
    test.send(delete_link(*B, 1));
    test.send(deletion(*B, 1));
    let mut paths = pack_files(test.dir.path());
    assert_eq!(paths.len(), 1);
    assert_eq!(
        fs::read(paths.pop().unwrap()).unwrap(),
        b"firstthird-longer",
        "pack write changed the payload bytes"
    );

    let Harness { engine, dir } = test;
    drop(engine);
    let mut reopened = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap(),
        dir,
    };
    assert_eq!(
        reopened.send(read(*A, 1)),
        page(1, 3, &[(1, b"first"), (2, b""), (3, b"third-longer")]),
        "packed payloads changed on reopen",
    );
}

#[test]
fn corrupt_extent_cannot_supply_a_read() {
    use std::io::{Seek, SeekFrom};
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"valid"], 1));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let path = pack_files(test.dir.path()).pop().unwrap();
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::End(-1)).unwrap();
    file.write_all(b"!").unwrap();
    let (work, mut result) = work(&CLIENT, read(*A, 1));
    test.engine.process(VecDeque::from([work])).unwrap();
    assert_eq!(
        result.try_recv().unwrap().0,
        Err(TransportError::Unreachable)
    );
}

#[test]
fn blocked_payload_reads_keep_their_cut_across_trim_and_pack_retirement() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.send(append(*A, 1, 1, &[b"committed", b"accepted"], 1));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let path = pack_files(test.dir.path()).pop().unwrap();

    let (started, blocked) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    test.engine.reads.gate = Some((started, resume));
    test.engine
        .reads
        .start(test.engine.metrics.clone())
        .unwrap();
    let mut reads = Vec::new();
    let mut round = VecDeque::new();
    for request in [read(*A, 1), recover(*A, 1, 1)]
        .into_iter()
        .cycle()
        .take(read_io::READ_JOBS)
    {
        let (work, answer) = work(&CLIENT, request);
        round.push_back(work);
        reads.push(answer);
    }
    let (extra, mut refused) = work(&CLIENT, read(*A, 1));
    let (write, mut ack) = work(&CLIENT, append(*B, 1, 1, &[b"independent"], 1));
    round.extend([extra, write]);
    let before = test.engine.wal.rounds.len();
    test.engine.process(round).unwrap();
    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(test.engine.wal.rounds.len(), before + 1);
    assert!(matches!(
        ack.try_recv().unwrap().0,
        Ok(Reply::Appended { tail: Lsn(1), .. })
    ));
    assert_eq!(
        refused.try_recv().unwrap().0,
        Ok(Reply::Refused(Refusal::Busy))
    );
    for read in &mut reads {
        assert!(matches!(
            read.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }
    assert!(matches!(
        test.send(append(*B, 1, 2, &[b"later"], 2)),
        Reply::Appended { tail: Lsn(2), .. }
    ));

    test.send(trim(*A, 1, 1));
    assert_eq!(
        test.send(read(*A, 1)),
        Reply::Refused(Refusal::BelowFloor { floor: Lsn(2) })
    );
    test.send(delete_link(*A, 2));
    test.send(deletion(*A, 2));
    assert!(!path.exists());
    assert_eq!(
        test.send(recover(*A, 1, 2)),
        Reply::Refused(Refusal::Deleted)
    );

    release.send(()).unwrap();
    let mut held = Vec::new();
    for (index, read) in reads.into_iter().enumerate() {
        let (answer, _, credit) = read.blocking_recv().unwrap();
        let expected = if index % 2 == 0 {
            page(1, 1, &[(1, b"committed")])
        } else {
            Reply::Entries {
                floor: Lsn(1),
                head: Lsn(1),
                entries: records_entries(vec![
                    Bytes::from_static(b"committed"),
                    Bytes::from_static(b"accepted"),
                ]),
            }
        };
        assert_eq!(answer.as_ref(), Ok(&expected));
        held.push((answer, credit));
    }
    assert_eq!(test.engine.reads.outstanding().0, read_io::READ_JOBS);
    assert_eq!(test.send(read(*B, 1)), Reply::Refused(Refusal::Busy));
    drop(held);
    assert_eq!(test.engine.reads.outstanding(), (0, 0));
    let (work, answer) = work(&CLIENT, read(*B, 1));
    test.engine.process(VecDeque::from([work])).unwrap();
    assert_eq!(
        answer.blocking_recv().unwrap().0,
        Ok(page(1, 2, &[(1, b"independent"), (2, b"later")]))
    );
}

#[test]
fn payload_byte_budget_is_independent_of_worker_slots() {
    let reads = read_io::Reads::default();
    let read = read_io::Kind::Read;
    let recover = read_io::Kind::Recover;
    let budget = codec::MAX_FRAME_BYTES;
    let held = reads.charge(read, reads.slot(read).unwrap(), budget).unwrap();
    assert_eq!(reads.outstanding(), (1, budget));
    assert!(reads.charge(read, reads.slot(read).unwrap(), 1).is_none());
    let takeover = reads.charge(recover, reads.slot(recover).unwrap(), 3 * budget).unwrap();
    assert!(reads.charge(recover, reads.slot(recover).unwrap(), 1).is_none());
    assert_eq!(reads.outstanding(), (2, 4 * budget));
    drop(held);
    assert!(reads.charge(read, reads.slot(read).unwrap(), 1).is_some());
    drop(takeover);
    assert_eq!(reads.outstanding(), (0, 0));
}

#[tokio::test]
async fn keeper_reserves_commit_and_takeover_credits_when_background_is_full() {
    let dir = tempdir().unwrap();
    let keeper = Keeper::open(dir.path(), MEMBERS[0], Limits::default(), test_history(MEMBERS[0])).unwrap();
    let read = read(*A, 1);
    let background = keeper.admission.admit(Traffic::Background, &vec![read.clone(); codec::MAX_ENVELOPE_REQUESTS]).unwrap();
    assert_eq!(keeper.call(&CLIENT, read.clone()).await.unwrap(), Reply::Refused(Refusal::Busy));
    assert_eq!(keeper.call(&CLIENT, Request::Envelope(vec![read.clone(), check(*A)])).await.unwrap(),
        Reply::Envelope(vec![Reply::Refused(Refusal::Busy); 2]));
    assert_eq!(keeper.call(&CLIENT, create(*A)).await.unwrap(), Reply::Created);
    assert!(matches!(keeper.call(&CLIENT, check(*A)).await.unwrap(), Reply::Checked(_)));
    drop(background);
    assert_ne!(keeper.call(&CLIENT, read).await.unwrap(), Reply::Refused(Refusal::Busy));
}

#[test]
fn keeper_services_admitted_commit_and_background_in_one_contended_round() {
    let limits = Limits { round_requests: 4, ..Limits::default() };
    let mut test = Harness::new(limits);
    test.writer(*A);
    let mut pending = VecDeque::new();
    let mut results = Vec::new();
    for _ in 0..3 {
        let (work, answer) = work(&CLIENT, read(*B, 1));
        pending.push_back(work);
        results.push(answer);
    }
    let (commit, mut acknowledged) = work(&CLIENT, append(*A, 1, 1, &[b"commit"], 1));
    pending.push_back(commit);
    test.engine.process_round(&mut pending).unwrap();
    assert_eq!(acknowledged.try_recv().unwrap().0.map(bare), Ok(appended(Lsn(1))));
    assert_eq!(results[0].try_recv().unwrap().0, Ok(Reply::Refused(Refusal::NotFound)));
    assert_eq!(pending.len(), 2);
    test.engine.process(pending).unwrap();
    for result in &mut results[1..] {
        assert_eq!(result.try_recv().unwrap().0, Ok(Reply::Refused(Refusal::NotFound)));
    }
}

#[test]
fn keeper_services_an_arriving_commit_during_fragmented_sync_before_checkpointing() {
    let limits = Limits { round_bytes_per_stream: 256, ..Limits::default() };
    let mut test = Harness::new(limits);
    test.batch([create(*A), seal(*A, 1)]);
    test.writer(*B);
    let data = &[7u8; 1024];
    let (sync, mut synced) = work(&CLIENT, sync(*A, 1, 1, &[data], 1, true));
    let mut pending = VecDeque::from([sync]);
    test.engine.process_round(&mut pending).unwrap();
    assert!(pending.front().unwrap().pending.is_some());

    test.engine.wal.uncheckpointed = wal::SEGMENT_BYTES;
    let (commit, mut acknowledged) = work(&CLIENT, append(*B, 1, 1, &[b"commit"], 1));
    pending.push_back(commit);
    test.engine.process_round(&mut pending).unwrap();
    assert_eq!(acknowledged.try_recv().unwrap().0.map(bare), Ok(appended(Lsn(1))));
    assert!(pending.front().unwrap().pending.is_some());
    assert!(!test.engine.wal.rotating());

    test.engine.process(pending).unwrap();
    assert!(matches!(synced.try_recv().unwrap().0, Ok(Reply::Synced { tail: Lsn(1), .. })));
    test.engine.drain_checkpoints().unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let mut reopened = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], limits, Arc::new(Allow)).unwrap(),
        dir,
    };
    assert_eq!(reopened.send(read(*A, 1)), page(1, 1, &[(1, data)]));
    assert_eq!(reopened.send(read(*B, 1)), page(1, 1, &[(1, b"commit")]));
}

#[test]
fn payload_page_advances_past_a_record_larger_than_its_quantum() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let large = Bytes::from(vec![7; 5 * 1024 * 1024]);
    let mut write = append(*A, 1, 1, &[], 2);
    let Request::Append { entries, .. } = &mut write else { unreachable!() };
    *entries = records_entries(vec![large.clone(), Bytes::from_static(b"next")]);
    assert_eq!(test.send(write), appended(Lsn(2)));
    assert_eq!(test.send(read(*A, 1)), Reply::Records {
        floor: Lsn(1), head: Lsn(2), records: vec![(Lsn(1), large)],
    });
    assert_eq!(test.send(read(*A, 2)), page(1, 2, &[(2, b"next")]));
}

#[test]
fn recover_includes_tail_links_only_when_its_page_reaches_the_tail() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"first", b"last"], 2));
    let request = delete_link(*A, 2);
    let Request::Append { entries, .. } = &request else {
        unreachable!();
    };
    let link = entries[0].clone();
    assert!(matches!(test.send(request), Reply::Appended { .. }));

    let mut recover = |from, max| {
        test.signed([Request::Recover {
            stream: *A,
            epoch: Epoch(1),
            from: Lsn(from),
            max,
        }])
        .pop()
        .unwrap()
    };
    let expected = |entries| Reply::Entries {
        floor: Lsn(1),
        head: Lsn(2),
        entries,
    };
    let run = |bytes| Entry::Records(vec![Bytes::from_static(bytes)]);
    assert_eq!(recover(1, 1), expected(vec![run(b"first")]));
    assert_eq!(recover(2, 1), expected(vec![run(b"last"), link.clone()]));
    assert_eq!(recover(3, 0), expected(vec![link]));
    assert_eq!(recover(4, 1), expected(Vec::new()));
}

fn rounds_for_envelopes(batched: bool) -> usize {
    const STREAMS: u128 = 10;
    let limits = Limits {
        round_requests: 4,
        ..Limits::default()
    };
    let mut test = Harness::new(limits);
    let streams: Vec<_> = (1..=STREAMS).map(|id| stream(100 + id)).collect();
    for &stream in &streams {
        test.writer(stream);
    }
    let before = test.engine.wal.rounds.len();
    let (works, mut results): (Vec<_>, Vec<_>) = streams
        .iter()
        .map(|&stream| work(&CLIENT, append(stream, 1, 1, &[b"x"], 0)))
        .unzip();
    let (send, mut incoming) = mpsc::channel(STREAMS as usize);
    if batched {
        send.try_send(works).unwrap();
    } else {
        for work in works {
            send.try_send(vec![work]).unwrap();
        }
    }
    while let Ok(first) = incoming.try_recv() {
        let pending = admit(first, &mut incoming, limits.round_requests);
        test.engine.process(pending).unwrap();
    }
    for result in &mut results {
        assert_eq!(
            result.try_recv().unwrap().0.map(bare),
            Ok(appended(Lsn(1)))
        );
    }
    test.engine.wal.rounds.len() - before
}

#[test]
fn a_batch_envelope_is_decided_and_synced_in_one_round() {
    assert_eq!(rounds_for_envelopes(true), 1);
    // Negative control: the same requests as separate envelopes need one durable round per
    // `round_requests` requests.
    assert_eq!(rounds_for_envelopes(false), 3);
}

#[tokio::test]
async fn keeper_answers_a_batch_in_request_order_with_per_request_refusals() {
    let dir = tempdir().unwrap();
    let keeper = Keeper::open(dir.path(), MEMBERS[0], Limits::default(), test_history(MEMBERS[0])).unwrap();
    let reply = keeper
        .call(
            &CLIENT,
            Request::Envelope(vec![
                create(*A),
                seal(*A, 1),
                append(*A, 1, 1, &[b"early"], 0),
                sync(*A, 1, 1, &[], 0, true),
                append(*A, 1, 1, &[b"x", b"y"], 0),
                check(*B),
            ]),
        )
        .await
        .unwrap();
    let Reply::Envelope(replies) = reply else {
        panic!("batch answered with {reply:?}");
    };
    assert_eq!(replies.len(), 6);
    assert_eq!(replies[0], Reply::Created);
    assert!(matches!(replies[1], Reply::Sealed { .. }));
    assert_eq!(replies[2], Reply::Refused(Refusal::NotSynced));
    assert_eq!(bare(replies[3].clone()), synced(Lsn(0)));
    assert_eq!(bare(replies[4].clone()), appended(Lsn(2)));
    assert_eq!(replies[5], Reply::Refused(Refusal::NotFound));
    for malformed in [
        Request::Envelope(Vec::new()),
        Request::Envelope(vec![Request::Envelope(vec![check(*A)])]),
    ] {
        assert_eq!(
            keeper.call(&CLIENT, malformed).await,
            Ok(Reply::Refused(Refusal::Unauthorized))
        );
    }
}

fn segment_count(dir: &Path) -> usize {
    fs::read_dir(dir.join("segments"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().extension().is_some_and(|ext| ext == "seg"))
        .count()
}

#[test]
fn background_rotation_keeps_deciding_rounds_until_its_checkpoints_are_durable() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"a1", b"a2"], 2),
        append(*B, 1, 1, &[b"b1", b"b2"], 2),
    ]);
    let index = test.dir.path().join("INDEX");
    let (gate, wait) = std::sync::mpsc::channel();
    test.engine.wal.rotation_gate = Some(wait);
    test.engine
        .wal
        .start_rotation(&test.engine.streams, false)
        .unwrap();

    // The checkpoint worker is held, yet rounds are decided and synced in the new segment.
    let rounds = test.engine.wal.rounds.len();
    assert_eq!(
        test.batch([append(*A, 1, 3, &[b"a3"], 3), trim(*B, 1, 1)]),
        [
            appended(Lsn(3)),
            Reply::Trimmed {
                floor: Lsn(2),
                bookmark: None
            }
        ]
    );
    assert_eq!(test.engine.wal.rounds.len(), rounds + 1);
    assert!(!index.exists());
    assert_eq!(
        segment_count(test.dir.path()),
        2,
        "old segment retired early"
    );

    drop(gate);
    test.engine.wal.finish_rotation().unwrap();
    assert!(index.exists());
    assert_eq!(segment_count(test.dir.path()), 1);
    let kinds = |stream: StreamId, engine: &Engine| {
        engine.streams[&stream]
            .records
            .iter()
            .map(|record| matches!(*record.payload.read(), state::Payload::Pending(_)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(*A, &test.engine),
        [false, false, true],
        "a1 and a2 moved to the extent"
    );
    assert_eq!(
        kinds(*B, &test.engine),
        [false],
        "b1 was trimmed before installation"
    );
    assert_eq!(
        test.send(read(*A, 1)),
        page(1, 3, &[(1, b"a1"), (2, b"a2"), (3, b"a3")])
    );

    let Harness { engine, dir } = test;
    drop(engine);
    let mut reopened = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap(),
        dir,
    };
    assert_eq!(
        reopened.send(read(*A, 1)),
        page(1, 3, &[(1, b"a1"), (2, b"a2"), (3, b"a3")])
    );
    assert_eq!(reopened.send(read(*B, 2)), page(2, 2, &[(2, b"b2")]));
}

fn pack_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|file| file.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .collect()
}

#[test]
fn rotation_sync_count_is_independent_of_dirty_streams() {
    let rotate = |count| {
        let mut test = Harness::new(Limits::default());
        test.writer(*A);
        assert_eq!(
            test.send(append(*A, 1, 1, &[b"record"], 1)),
            appended(Lsn(1))
        );
        for nonce in 1..count {
            let id = stream(1_000 + nonce);
            let state = test.engine.streams.entry(id).or_default();
            assert_eq!(
                state.apply(MEMBERS[0], create(id), None).unwrap(),
                Reply::Created
            );
            test.engine.wal.dirty.insert(id);
        }
        let before = durability::syncs();
        test.engine.wal.rotate(&test.engine.streams).unwrap();
        assert_eq!(pack_files(test.dir.path()).len(), 1);
        durability::syncs() - before + test.engine.wal.rotation_syncs()
    };
    let one = rotate(1);
    let many = rotate(10_000);
    assert_eq!(
        one, many,
        "rotation sync count depends on dirty stream count"
    );
    // Publishing the new segment's durable end syncs the marker and directory.
    assert_eq!(many, 11);
}

#[test]
fn delete_joins_its_compaction_without_blocking_other_rounds() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.send(append(*B, 1, 1, &[b"secret"], 1));
    assert!(matches!(test.send(delete_link(*B, 1)), Reply::Appended { .. }));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let old_pack = pack_files(test.dir.path()).pop().unwrap();
    let (gate, wait) = std::sync::mpsc::channel();
    test.engine.wal.rotation_gate = Some(wait);

    let (delete_work, mut deleted) = work(&CLIENT, deletion(*B, 1));
    let Harness { mut engine, dir } = test;
    let (return_engine, returned) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        engine.process(VecDeque::from([delete_work])).unwrap();
        let _ = return_engine.send(engine);
    });
    let engine = returned.recv_timeout(Duration::from_secs(5));
    assert!(
        engine.is_ok(),
        "delete blocked the keeper round thread on compaction"
    );
    let mut test = Harness {
        engine: engine.unwrap(),
        dir,
    };
    let (retry_work, mut retried) = work(&CLIENT, deletion(*B, 1));
    test.engine.process(VecDeque::from([retry_work])).unwrap();

    assert!(old_pack.exists());
    assert!(
        matches!(deleted.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "delete replied before the tombstone and erasure checkpoint"
    );
    assert!(
        matches!(retried.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "delete retry replied before erasure"
    );
    assert_eq!(test.send(read(*B, 1)), Reply::Refused(Refusal::Deleted));
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"other stream"], 1)),
        appended(Lsn(1))
    );

    drop(gate);
    test.engine.drain_checkpoints().unwrap();
    assert!(matches!(deleted.try_recv().unwrap().0, Ok(Reply::Appended { .. })));
    assert_eq!(
        retried.try_recv().unwrap().0,
        Ok(Reply::Refused(Refusal::Deleted))
    );
    assert!(!old_pack.exists());
}

#[test]
fn replay_and_new_rounds_do_not_wait_for_startup_compaction() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"one"], 1));
    let old = test.segment();
    let Harness { engine, dir } = test;
    drop(engine);
    let mut engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let (gate, wait) = std::sync::mpsc::channel();
    engine.wal.rotation_gate = Some(wait);
    let mut test = Harness { engine, dir };
    assert!(old.exists(), "startup checkpoint ran synchronously");
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"one")]));
    assert_eq!(
        test.send(append(*A, 1, 2, &[b"two"], 2)),
        appended(Lsn(2))
    );
    assert!(old.exists(), "startup ran compaction on the round thread");
    drop(gate);
    test.engine.drain_checkpoints().unwrap();
    assert!(!old.exists());
    assert_eq!(
        test.send(read(*A, 1)),
        page(1, 2, &[(1, b"one"), (2, b"two")])
    );
}

#[test]
fn segment_rollover_caps_files_and_keeps_interleaved_fragments() {
    let mut test = Harness::new(Limits {
        round_bytes_per_stream: 85,
        ..Limits::default()
    });
    test.engine.wal.segment_bytes = 256;
    test.writer(*A);
    test.writer(*B);
    let mut large = append(*A, 1, 1, &[], 3);
    let data = Bytes::from(vec![7; 720]);
    let interior = Bytes::from_static(b"\0interior\xff");
    let last = Bytes::from_static(b"last");
    let Request::Append { entries, .. } = &mut large else {
        unreachable!()
    };
    *entries = records_entries(vec![data.clone(), interior.clone(), last.clone()]);
    assert_eq!(
        test.batch([large, append(*B, 1, 1, &[b"small"], 1)]),
        [
            appended(Lsn(3)),
            appended(Lsn(1))
        ]
    );
    for path in fs::read_dir(test.dir.path().join("segments")).unwrap() {
        assert!(
            path.unwrap().metadata().unwrap().len() <= 256,
            "segment exceeded its byte cap"
        );
    }
    assert!(
        segment_count(test.dir.path()) > 2,
        "fixture must roll across multiple segments"
    );
    let Harness { engine, dir } = test;
    drop(engine);
    let mut test = Harness {
        engine: Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
            .expect("cross-segment fragment was lost"),
        dir,
    };
    assert_eq!(
        test.send(read(*A, 1)),
        Reply::Records {
            floor: Lsn(1),
            head: Lsn(3),
            records: vec![(Lsn(1), data), (Lsn(2), interior), (Lsn(3), last)]
        }
    );
    for at in 1..=3 {
        let record = test.engine.streams[&*A].record(Lsn(at)).unwrap();
        assert_eq!(record.epoch, Epoch(1));
    }
    assert_eq!(test.send(read(*B, 1)), page(1, 1, &[(1, b"small")]));
}

#[test]
fn startup_reuses_a_checkpoint_boundary_with_an_unpublished_pack() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"live"], 1));
    let next = test.segment().with_file_name("00000000000000000001.seg");
    let orphan = test.dir.path().join("00000000000000000001.pack");
    // Crash after syncing the new pack but before publishing INDEX.
    wal::new_segment(next.parent().unwrap(), 1, false).unwrap();
    fs::write(&orphan, b"unpublished").unwrap();
    let covered = fs::metadata(test.segment()).unwrap().len();
    let Harness { engine, dir } = test;
    drop(engine);
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(
        test.engine.wal.uncheckpointed, covered,
        "reopen lost the WAL suffix charge"
    );
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"live")]));
    test.engine
        .drain_checkpoints()
        .expect("orphan pack blocked recovery");
    assert_eq!(test.segment(), next);
    assert_eq!(fs::read(orphan).unwrap(), b"live");
    assert_eq!(test.engine.wal.uncheckpointed, 0);
}

#[test]
fn recovered_delete_retry_waits_for_obsolete_pack_cleanup() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"ciphertext"], 1));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let orphan = pack_files(test.dir.path()).pop().unwrap();
    let data = fs::read(&orphan).unwrap();
    let retired_log = test.dir.path().join("INDEX.rows.0");
    let old_rows = fs::read(&retired_log).unwrap();
    assert!(matches!(
        test.send(delete_link(*A, 1)),
        Reply::Appended { .. }
    ));
    assert!(matches!(test.send(deletion(*A, 1)), Reply::Appended { .. }));
    // Crash after publishing the tombstone index but before unlinking the old files.
    assert!(!retired_log.exists());
    fs::write(&retired_log, old_rows).unwrap();
    fs::write(&orphan, data).unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let mut engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let (gate, wait) = std::sync::mpsc::channel();
    engine.wal.rotation_gate = Some(wait);
    let (retry, mut result) = work(&CLIENT, deletion(*A, 1));
    engine.process(VecDeque::from([retry])).unwrap();
    assert!(
        matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "recovered delete replied before durable cleanup"
    );
    drop(gate);
    engine.drain_checkpoints().unwrap();
    assert_eq!(
        result.try_recv().unwrap().0,
        Ok(Reply::Refused(Refusal::Deleted))
    );
    assert!(!orphan.exists());
    assert!(!retired_log.exists());
}

#[test]
fn wal_backlog_keeps_observations_running_without_growing_replay() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let (gate, wait) = std::sync::mpsc::channel();
    test.engine.wal.rotation_gate = Some(wait);
    test.engine.wal.uncheckpointed = wal::MAX_WAL_SUFFIX_BYTES;
    let (job, mut result) = work(&CLIENT, append(*A, 1, 1, &[b"later"], 1));
    test.engine.process(VecDeque::from([job])).unwrap();
    assert_eq!(
        result.try_recv().unwrap().0,
        Err(TransportError::TimedOut),
        "the keeper admitted a new mutation above the recovery bound"
    );
    assert_eq!(test.send(read(*A, 1)), page(1, 0, &[]));
    drop(gate);
    test.engine.drain_checkpoints().unwrap();
    assert_eq!(
        test.send(append(*A, 1, 1, &[b"later"], 1)),
        appended(Lsn(1))
    );
}

#[test]
fn failed_index_publication_leaves_covered_wal_for_recovery() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"durable"], 1));
    let old = test.segment();
    let blocker = test.dir.path().join("INDEX.tmp");
    fs::create_dir(&blocker).unwrap();
    test.engine
        .wal
        .start_rotation(&test.engine.streams, false)
        .unwrap();
    assert!(test.engine.wal.finish_rotation().is_err());
    assert!(
        old.exists(),
        "covered WAL was retired before index publication"
    );
    assert!(!test.dir.path().join("INDEX").exists());
    assert_eq!(
        pack_files(test.dir.path()).len(),
        1,
        "the pack precedes index publication"
    );
    fs::remove_dir(blocker).unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"durable")]));
    test.engine.drain_checkpoints().unwrap();
    assert!(!old.exists());
}

#[test]
fn rotation_reclaims_mixed_packs_with_excess_discarded_bytes() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"retained"], 1),
        append(*B, 1, 1, &[b"trimmed"], 1),
    ]);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    let mixed = pack_files(test.dir.path()).pop().unwrap();
    // A sparse tail supplies the same physical file-length input without writing
    // tens of megabytes of payloads in this regression.
    OpenOptions::new()
        .write(true)
        .open(&mixed)
        .unwrap()
        .set_len(2 * wal::SEGMENT_BYTES)
        .unwrap();
    let Harness { engine, dir } = test;
    drop(engine);
    let engine =
        Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    test.send(trim(*B, 1, 1));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    assert!(
        mixed.exists(),
        "the first rotation still indexes the retained record"
    );
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    assert!(
        !mixed.exists(),
        "excess discarded bytes still pin the mixed pack"
    );
    assert_eq!(test.send(read(*A, 1)), page(1, 1, &[(1, b"retained")]));
}

struct Identified(Arc<HashMap<KeeperId, Keeper>>, Identity);
impl Transport for Identified {
    fn identity(&self) -> &Identity {
        &self.1
    }

    fn call(&self, keeper: KeeperId, request: Request) -> BoxFuture<'_, CallResult> {
        Box::pin(async move {
            self.0
                .get(&keeper)
                .ok_or(TransportError::Unreachable)?
                .call(&self.1, request)
                .await
        })
    }
}

#[tokio::test]
async fn writers_on_durable_keepers_conform_to_the_journal_contract() {
    use journal_contract::conformance;

    let directories: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let limits = Limits {
        max_record_bytes: conformance::LIMITS.max_record_bytes.try_into().unwrap(),
        stream_quota_bytes: conformance::LIMITS.stream_quota_bytes,
        ..Limits::default()
    };
    let keepers = Arc::new(
        MEMBERS
            .into_iter()
            .zip(&directories)
            .map(|(id, dir)| (id, Keeper::open(dir.path(), id, limits, test_history(id)).unwrap()))
            .collect::<HashMap<_, _>>(),
    );
    conformance::run(|identity| {
        Arc::new(
            crate::stream::writer::Writer::new(
                Arc::new(Identified(keepers.clone(), identity)),
                MEMBERS,
                crate::stream::wire::test_anchor(),
            )
            .unwrap(),
        )
    }, |nonce| crate::stream::wire::test_genesis(nonce, MEMBERS))
    .await;
}
