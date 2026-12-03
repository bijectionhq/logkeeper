//! Materialize power-cut images independently of the keeper's recovery code.
//!
//! File sync makes contents durable, directory sync makes names durable, and
//! a rename is one namespace change. The simulator retains each possible subset
//! of pending namespace changes and deterministically samples unsynced bytes.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use super::network::random;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Directory,
    File(usize),
}

type Namespace = BTreeMap<PathBuf, Node>;

struct Change {
    path: PathBuf,
    old_name: Option<PathBuf>,
    node: Option<Node>,
}

impl Change {
    fn apply(&self, names: &mut Namespace) {
        if let Some(old_name) = &self.old_name {
            names.remove(old_name);
        }
        if let Some(node) = self.node {
            names.insert(self.path.clone(), node);
        } else {
            names.remove(&self.path);
        }
    }
}

#[derive(Default)]
struct Contents {
    visible: Vec<u8>,
    synced: Vec<u8>,
}

impl Contents {
    fn crash_choices(&self, seed: u64) -> BTreeSet<Vec<u8>> {
        let mut choices = BTreeSet::from([self.synced.clone()]);
        if self.synced == self.visible {
            return choices;
        }
        let stable_prefix = self
            .synced
            .iter()
            .zip(&self.visible)
            .take_while(|(synced, visible)| synced == visible)
            .count();
        let tail = self.visible.len() - stable_prefix;
        let prefix = &self.visible[..stable_prefix];
        choices.insert(self.visible.clone());
        choices.insert(prefix.to_vec());
        choices.insert(self.visible[..stable_prefix + tail / 2].to_vec());
        let mut zeroed = prefix.to_vec();
        zeroed.resize(self.visible.len(), 0);
        choices.insert(zeroed);
        let mut garbage = prefix.to_vec();
        let mut seed = seed;
        garbage.extend((0..tail).map(|_| random(&mut seed).to_le_bytes()[0]));
        choices.insert(garbage);
        choices
    }
}

#[derive(Default)]
struct CrashDisk {
    files: Vec<Contents>,
    visible: Namespace,
    synced: Namespace,
    pending: Vec<Change>,
}

impl CrashDisk {
    fn create_directory(&mut self, path: &Path) {
        assert!(
            !self.visible.contains_key(path),
            "duplicate directory {path:?}"
        );
        self.change(path, None, Some(Node::Directory));
    }

    fn write_file(&mut self, path: &Path, observed_bytes: Vec<u8>) {
        let inode = match self.visible.get(path) {
            Some(Node::File(inode)) => *inode,
            Some(Node::Directory) => panic!("write to directory {path:?}"),
            None => {
                let inode = self.files.len();
                self.files.push(Contents::default());
                self.change(path, None, Some(Node::File(inode)));
                inode
            }
        };
        self.files[inode].visible = observed_bytes;
    }

    fn sync_file(&mut self, path: &Path) {
        let Node::File(inode) = self.visible[path] else {
            panic!("file sync on directory {path:?}");
        };
        let contents = &mut self.files[inode];
        contents.synced.clone_from(&contents.visible);
    }

    fn rename_file(&mut self, from: &Path, to: &Path) {
        assert_eq!(from.parent(), to.parent(), "rename crosses directories");
        let node = self.visible[from];
        assert!(
            matches!(node, Node::File(_)),
            "rename source is a directory"
        );
        self.change(to, Some(from), Some(node));
    }

    fn remove_file(&mut self, path: &Path) {
        assert!(matches!(self.visible[path], Node::File(_)));
        self.change(path, None, None);
    }

    fn change(&mut self, path: &Path, old_name: Option<&Path>, node: Option<Node>) {
        let parent = path.parent().expect("effect names a file within the store");
        assert!(!path.is_absolute(), "expected a store-relative path");
        assert!(
            parent.as_os_str().is_empty() || self.visible.get(parent) == Some(&Node::Directory)
        );
        let change = Change {
            path: path.to_path_buf(),
            old_name: old_name.map(Path::to_path_buf),
            node,
        };
        change.apply(&mut self.visible);
        self.pending.push(change);
    }

    fn sync_directory(&mut self, path: &Path) {
        self.pending.retain(|change| {
            if change.path.parent() == Some(path) {
                change.apply(&mut self.synced);
                false
            } else {
                true
            }
        });
    }

    fn visit_crashes(&self, seed: u64, mut check: impl FnMut(&Path)) -> io::Result<usize> {
        let mut possible = BTreeSet::from([self.synced.clone()]);
        for change in &self.pending {
            let persisted: Vec<_> = possible
                .iter()
                .map(|names| {
                    let mut names = names.clone();
                    change.apply(&mut names);
                    names
                })
                .collect();
            possible.extend(persisted);
        }
        let images = possible
            .into_iter()
            .map(reachable_paths)
            .collect::<BTreeSet<_>>();
        let mut count = 0;
        for names in images {
            let mut directories = Vec::new();
            let mut files = Vec::new();
            for (path, node) in &names {
                match *node {
                    Node::Directory => directories.push(path.as_path()),
                    Node::File(inode) => files.push((
                        path.as_path(),
                        self.files[inode].crash_choices(seed ^ inode as u64),
                    )),
                }
            }
            visit_file_choices(&directories, &files, &mut Vec::new(), &mut |path| {
                count += 1;
                check(path);
            })?;
        }
        Ok(count)
    }
}

fn reachable_paths(mut names: Namespace) -> Namespace {
    let reachable = names
        .keys()
        .filter(|path| {
            path.ancestors()
                .skip(1)
                .take_while(|parent| !parent.as_os_str().is_empty())
                .all(|parent| names.get(parent) == Some(&Node::Directory))
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    names.retain(|path, _| reachable.contains(path));
    names
}

fn visit_file_choices<'files>(
    directories: &[&Path],
    files: &'files [(&'files Path, BTreeSet<Vec<u8>>)],
    selected: &mut Vec<(&'files Path, &'files [u8])>,
    check: &mut impl FnMut(&Path),
) -> io::Result<()> {
    if let Some(((path, choices), rest)) = files.split_first() {
        for bytes in choices {
            selected.push((path, bytes));
            visit_file_choices(directories, rest, selected, check)?;
            selected.pop();
        }
    } else {
        let image = tempfile::tempdir()?;
        for path in directories {
            fs::create_dir_all(image.path().join(path))?;
        }
        for (path, contents) in selected {
            fs::write(image.path().join(path), contents)?;
        }
        check(image.path());
    }
    Ok(())
}

#[test]
fn power_cut_images_preserve_only_published_names_and_synced_bytes() {
    let mut disk = CrashDisk::default();
    let root = Path::new("");
    let segments = Path::new("segments");
    let tail = Path::new("segments/log.seg");
    let marker = Path::new("segments/end");
    let staged_marker = Path::new("segments/end.tmp");
    let retired = Path::new("segments/retired.seg");
    disk.create_directory(segments);
    disk.sync_directory(root);
    for (path, bytes) in [
        (tail, b"kept".as_slice()),
        (marker, b"4"),
        (retired, b"old"),
    ] {
        disk.write_file(path, bytes.to_vec());
        disk.sync_file(path);
    }
    disk.sync_directory(segments);

    // A failed sync leaves the full append readable in the live process.
    disk.write_file(tail, b"keptunsynced".to_vec());
    assert_eq!(disk.files[0].visible, b"keptunsynced");
    let mut tails = BTreeSet::new();
    assert_eq!(
        disk.visit_crashes(7, |image| {
            assert_eq!(fs::read(image.join(marker)).unwrap(), b"4");
            assert_eq!(fs::read(image.join(retired)).unwrap(), b"old");
            let bytes = fs::read(image.join(tail)).unwrap();
            assert!(bytes.starts_with(b"kept"));
            tails.insert(bytes);
        })
        .unwrap(),
        5
    );
    assert!(tails.contains(b"kept".as_slice()));
    assert!(tails.contains(b"keptunsy".as_slice()));
    assert!(tails.contains(b"keptunsynced".as_slice()));
    assert!(tails.contains(b"kept\0\0\0\0\0\0\0\0".as_slice()));

    // Replacing a synced marker before directory sync can persist either name.
    disk.sync_file(tail);
    disk.write_file(staged_marker, b"12".to_vec());
    disk.sync_file(staged_marker);
    disk.rename_file(staged_marker, marker);
    disk.remove_file(retired);
    let mut states = BTreeSet::new();
    disk.visit_crashes(7, |image| {
        assert_eq!(fs::read(image.join(tail)).unwrap(), b"keptunsynced");
        states.insert((
            fs::read(image.join(marker)).unwrap(),
            image.join(retired).exists(),
        ));
    })
    .unwrap();
    assert_eq!(
        states,
        BTreeSet::from([
            (b"4".to_vec(), false),
            (b"4".to_vec(), true),
            (b"12".to_vec(), false),
            (b"12".to_vec(), true),
        ])
    );
    disk.sync_directory(segments);
    assert_eq!(
        disk.visit_crashes(7, |image| {
            assert_eq!(fs::read(image.join(marker)).unwrap(), b"12");
            assert!(!image.join(staged_marker).exists());
            assert!(!image.join(retired).exists());
        })
        .unwrap(),
        1
    );

    // A synced row file is reachable only if the new directory name survives.
    let rows = Path::new("checkpoint/rows");
    let checkpoint = rows.parent().unwrap();
    disk.create_directory(checkpoint);
    disk.write_file(rows, b"row bytes".to_vec());
    disk.sync_file(rows);
    disk.sync_directory(checkpoint);
    let mut found = BTreeSet::new();
    assert_eq!(
        disk.visit_crashes(7, |image| {
            let exists = image.join(rows).exists();
            assert_eq!(image.join(checkpoint).exists(), exists);
            if exists {
                assert_eq!(fs::read(image.join(rows)).unwrap(), b"row bytes");
            }
            found.insert(exists);
        })
        .unwrap(),
        2
    );
    assert_eq!(found, BTreeSet::from([false, true]));
}

#[cfg(feature = "testing")]
mod kernel {
    use std::{
        io::{Read, Write},
        time::Duration,
    };

    use bytes::{BufMut, Bytes, BytesMut};
    use journal_history::{
        Lsn,
        kernel::{Ballot, Entry, Guard, Link, LinkKind},
    };
    use sha2::{Digest, Sha256};
    use tokio::sync::oneshot;

    use crate::stream::{
        keeper::{
            checkpoint::open_checkpoint06,
            engine::Engine,
            kernel::{IdentityClass, JoinRole, KReply, KRequest, Life, Record},
            plan::{Caller, RoundInput, RoundPlan, Work, apply_replayed, plan_round},
            sigma::{ActivityImage, Images},
            store_id::StoreMount,
            wal::{Output, ScheduledIo, WalIo},
            wal_replay::Entry06,
        },
        kwire::{Reply, Request},
        proposer::seal::machine_tests::{ballot, genesis},
        testing::dst::{Outcome, Quiescence, Scheduler},
        wire::{KeeperId, StreamId},
    };

    use super::*;

    const KEEPER: KeeperId = KeeperId(1);
    const STREAMS: [StreamId; 2] = [StreamId(11), StreamId(12)];
    const SEGMENTS: &str = "data/segments";
    const SEGMENT: &str = "data/segments/00000000000000000000.seg";
    const MARKER: &str = "data/segments/00000000000000000000.end";
    const TEMP_MARKER: &str = "data/segments/00000000000000000000.tmp";

    const PAYLOAD_BYTES: usize = 48;
    const ROW_BYTES: usize = 16 + PAYLOAD_BYTES;
    const RESERVE: u64 = 1024 * 1024;
    type FixtureRecord = (StreamId, [u8; PAYLOAD_BYTES]);
    type EntryDigest = (StreamId, [u8; 32]);
    type RecordDigests = BTreeMap<StreamId, Vec<[u8; 32]>>;
    type KernelOperation = (StreamId, KRequest<Bytes>);

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum ReserveRefusal {
        Promise,
        LinkOnlyAccept,
    }

    impl ReserveRefusal {
        fn refuses(self, request: &KRequest<Bytes>) -> bool {
            match (self, request) {
                (Self::Promise, KRequest::Promise { .. }) => true,
                (Self::LinkOnlyAccept, KRequest::Accept { entries, .. }) => {
                    !entries.is_empty()
                        && entries.iter().all(|entry| matches!(entry, Entry::Link(_)))
                }
                _ => false,
            }
        }
    }

    fn records(seed: u64, round: u64) -> [FixtureRecord; 2] {
        let mut entropy = seed ^ round;
        STREAMS.map(|stream| {
            let mut payload = [0; PAYLOAD_BYTES];
            let mut buffer = payload.as_mut_slice();
            buffer.put_u64(stream.0 as u64);
            buffer.put_u64(round);
            for _ in 0..4 {
                buffer.put_u64(random(&mut entropy));
            }
            (stream, payload)
        })
    }

    /// Hash the admitted bytes before encoding any WAL frames.
    fn admitted(
        records: &[FixtureRecord],
    ) -> (
        RoundPlan<EntryDigest>,
        Vec<EntryDigest>,
        Vec<oneshot::Receiver<EntryDigest>>,
    ) {
        let mut plan = RoundPlan::default();
        let mut expected = Vec::new();
        let mut replies = Vec::new();
        for (stream, payload) in records {
            let digest = (*stream, Sha256::digest(payload).into());
            let mut stored = BytesMut::with_capacity(1 + PAYLOAD_BYTES);
            stored.put_u8(1);
            stored.extend_from_slice(payload);
            plan.entries.push_back((*stream, stored.freeze()));
            let (send, receive) = oneshot::channel();
            plan.hold(send, Output::Reply(digest));
            expected.push(digest);
            replies.push(receive);
        }
        (plan, expected, replies)
    }

    fn reopen(image: &Path) -> Vec<EntryDigest> {
        let root = image.join("data");
        let mut wal =
            WalIo::open(&image.join("identity"), &root, KEEPER, StoreMount::Reopen).unwrap();
        let (first, mut recovered) = match open_checkpoint06(&root).unwrap() {
            Some((first, mut file)) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                assert_eq!(
                    bytes.len() % ROW_BYTES,
                    0,
                    "checkpoint contains a partial row"
                );
                let rows = bytes
                    .chunks_exact(ROW_BYTES)
                    .map(|row| {
                        let stream = StreamId(u128::from_be_bytes(row[..16].try_into().unwrap()));
                        (stream, Sha256::digest(&row[16..]).into())
                    })
                    .collect();
                (first, rows)
            }
            None => (0, Vec::new()),
        };
        let lost = wal
            .recover(first, Default::default(), |stream, entry| {
                let Entry06::Operation(payload) = entry else {
                    panic!("a power cut lost stream {stream:?}");
                };
                recovered.push((stream, Sha256::digest(payload).into()));
                Ok(())
            })
            .unwrap();
        assert!(lost.is_empty(), "a power cut lost streams {lost:?}");
        recovered
    }

    async fn fresh_engine(root: &Path) -> Engine {
        Engine::open(
            &root.join("identity"),
            &root.join("data"),
            KEEPER,
            StoreMount::Enroll,
            |rows| {
                assert!(rows.is_none());
                Ok(((), Default::default()))
            },
            |_, _, _| panic!("a fresh store has no replay entries"),
        )
        .await
        .unwrap()
        .0
    }

    async fn committed_round(engine: &mut Engine, records: &[FixtureRecord]) -> Vec<EntryDigest> {
        let (plan, expected, replies) = admitted(records);
        engine.run_round(plan, |_| Ok(())).await.unwrap();
        for (reply, expected) in replies.into_iter().zip(&expected) {
            assert_eq!(&reply.await.unwrap(), expected);
        }
        expected
    }

    fn seal_link(ballot: Ballot, head: Lsn) -> Entry<Record<Bytes>> {
        Entry::Link(Link {
            epoch: ballot.epoch,
            at: head,
            kind: LinkKind::Seal {
                proposal: ballot.proposal,
                tenure: ballot.tenure,
            },
        })
    }

    fn plan_requests(
        images: &mut Images,
        free: u64,
        refuse_from_reserve: Option<ReserveRefusal>,
        requests: impl IntoIterator<Item = KernelOperation>,
    ) -> (RoundPlan<Reply>, Vec<oneshot::Receiver<Reply>>) {
        let mut replies = Vec::new();
        let mut refused = Vec::new();
        let work = requests.into_iter().filter_map(|(stream, kernel)| {
            let (response, receive) = oneshot::channel();
            replies.push(receive);
            if free < RESERVE && refuse_from_reserve.is_some_and(|fault| fault.refuses(&kernel)) {
                refused.push(response);
                return None;
            }
            let identity = match &kernel {
                KRequest::Join { genesis, .. } => genesis.creator,
                KRequest::Accept { b, .. } | KRequest::Promise { b, .. } => b.identity,
                _ => unreachable!("fixture sends only Join, Promise and Accept"),
            };
            Some(Work::Request {
                caller: Caller {
                    identity,
                    class: IdentityClass::Writer,
                },
                request: Request::kernel(stream, kernel),
                response,
            })
        });
        let mut plan = plan_round(
            images,
            &mut ActivityImage::default(),
            work,
            RoundInput {
                now: 0,
                free,
                reserve: RESERVE,
                keeper: KEEPER,
                key: [1; 32],
                learner_gaps: Default::default(),
                #[cfg(feature = "testing")]
                outputs: None,
                sample_idle_once_per_round: false,
            },
            |_, _| unreachable!("fixture sends only kernel requests"),
        )
        .unwrap();
        for response in refused {
            plan.round
                .hold(response, Output::Reply(Reply::kernel(KReply::Busy)));
        }
        // The WAL observer recovers the kernel projection. Its floor is 1,
        // so the fixture never needs independently persisted trim leaves.
        (plan.round, replies)
    }

    fn accept_records(
        seed: u64,
        round: u64,
        streams: [StreamId; 2],
        expected: &mut RecordDigests,
    ) -> [KernelOperation; 2] {
        let b = ballot(1);
        std::array::from_fn(|i| {
            let stream = streams[i];
            let (_, payload) = records(seed, round)[i];
            expected
                .entry(stream)
                .or_default()
                .push(Sha256::digest(payload).into());
            let start = if round == 1 { 0 } else { 2 };
            let mut entries = Vec::new();
            if round == 1 {
                entries.push(seal_link(b, Lsn(0)));
            }
            entries.push(Entry::Record(Record::Payload(Bytes::copy_from_slice(
                &payload,
            ))));
            (
                stream,
                KRequest::Accept {
                    b,
                    start,
                    cut: start + entries.len() as u64,
                    entries,
                    floor: Lsn(1),
                },
            )
        })
    }

    fn recovered_images(image: &Path, drop_record_bytes: bool) -> Images {
        let root = image.join("data");
        let mut wal =
            WalIo::open(&image.join("identity"), &root, KEEPER, StoreMount::Reopen).unwrap();
        let mut images = Images::default();
        let losses = wal
            .recover(0, Default::default(), |stream, entry| {
                apply_replayed(KEEPER, &mut images, stream, entry)
            })
            .unwrap();
        assert!(losses.is_empty(), "a power cut lost streams {losses:?}");
        if drop_record_bytes {
            for image in images.values_mut() {
                let Life::Live(state) = &image.meta else {
                    continue;
                };
                let mut lsn = 0;
                for entry in &mut image.entries {
                    let Entry::Record(record) = entry else {
                        continue;
                    };
                    lsn += 1;
                    if lsn >= state.floor.0
                        && let Record::Payload(bytes) = record
                    {
                        *record = Record::Leaf(Sha256::digest(bytes.as_ref()).into());
                    }
                }
            }
        }
        images
    }

    fn check_records(images: &Images, expected: &RecordDigests) -> Result<(), RecordDigests> {
        let mut recovered = RecordDigests::new();
        let mut leaves_only = RecordDigests::new();
        for (&stream, image) in images {
            let Life::Live(state) = &image.meta else {
                panic!("stream {stream:?} must still be live");
            };
            let mut lsn = 0;
            for entry in &image.entries[..state.cut as usize] {
                let Entry::Record(record) = entry else {
                    continue;
                };
                lsn += 1;
                if lsn < state.floor.0 {
                    continue;
                }
                match record {
                    Record::Payload(bytes) => recovered
                        .entry(stream)
                        .or_default()
                        .push(Sha256::digest(bytes.as_ref()).into()),
                    Record::Leaf(leaf) => leaves_only.entry(stream).or_default().push(*leaf),
                }
            }
        }
        if leaves_only.is_empty() {
            assert_eq!(&recovered, expected);
            Ok(())
        } else {
            Err(leaves_only)
        }
    }

    fn runtime(quiescence: &Quiescence) -> tokio::runtime::Runtime {
        let mut builder = tokio::runtime::Builder::new_current_thread();
        quiescence.install(&mut builder);
        builder.enable_time().start_paused(true).build().unwrap()
    }

    fn snapshot(root: &Path, directory: &Path, disk: &mut CrashDisk) -> io::Result<()> {
        for entry in fs::read_dir(root.join(directory))? {
            let entry = entry?;
            let name = directory.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                disk.create_directory(&name);
                snapshot(root, &name, disk)?;
            } else {
                assert!(
                    entry.file_type()?.is_file(),
                    "unexpected storage object {name:?}"
                );
                disk.write_file(&name, fs::read(entry.path())?);
                disk.sync_file(&name);
            }
        }
        disk.sync_directory(directory);
        Ok(())
    }

    fn observe_durable_effect(root: &Path, disk: &mut CrashDisk, operation: &str) {
        let segment = Path::new(SEGMENT);
        let marker = Path::new(MARKER);
        let staged = Path::new(TEMP_MARKER);
        match operation {
            "wal.torn_tail" => disk.write_file(segment, fs::read(root.join(segment)).unwrap()),
            "wal.segment_synced" => disk.sync_file(segment),
            "wal.marker_written" => disk.write_file(staged, fs::read(root.join(staged)).unwrap()),
            "wal.marker_synced" => disk.sync_file(staged),
            "wal.marker_renamed" => disk.rename_file(staged, marker),
            "wal.durable" => disk.sync_directory(Path::new(SEGMENTS)),
            _ => (),
        }
    }

    fn sampled_power_cuts(seed: u64, fail_sync: bool, drop_record_bytes: bool) -> usize {
        let quiescence = Quiescence::default();
        runtime(&quiescence).block_on(async {
            let store = tempfile::tempdir().unwrap();
            let root = store.path();
            let mut engine = fresh_engine(root).await;
            let mut images = Images::default();
            let mut join = Vec::new();
            let streams = std::array::from_fn(|i| {
                let mut g = genesis();
                g.nonce += i as u128;
                let stream = g.stream_id().unwrap();
                join.push((
                    stream,
                    KRequest::Join {
                        genesis: g,
                        role: JoinRole::Create,
                    },
                ));
                join.push((
                    stream,
                    KRequest::Promise {
                        b: ballot(1),
                        guard: Guard::None,
                    },
                ));
                stream
            });
            let mut original = RecordDigests::new();
            join.extend(accept_records(seed, 1, streams, &mut original));
            let (first, initial_replies) = plan_requests(&mut images, u64::MAX, None, join);
            engine.run_round(first, |_| Ok(())).await.unwrap();
            for reply in initial_replies.into_iter().skip(4) {
                assert_eq!(
                    reply.await.unwrap(),
                    Reply::kernel(KReply::Accepted { len: 2 })
                );
            }
            let baseline_marker = fs::read(root.join(MARKER)).unwrap();
            let mut both = original.clone();
            let second_requests = accept_records(seed, 2, streams, &mut both);
            let (second, mut replies) = plan_requests(&mut images, u64::MAX, None, second_requests);
            let mut disk = CrashDisk::default();
            snapshot(root, Path::new(""), &mut disk).unwrap();
            let (mut scheduler, io) = Scheduler::new(seed, quiescence);
            engine.wal.schedule(ScheduledIo::new(KEEPER, io));
            let mut phases = Vec::new();
            let mut choices = 0;
            let mut rejected = 0;
            let mut published = false;
            let mut check = |disk: &CrashDisk, step: &str, published: bool| {
                choices += disk
                    .visit_crashes(seed, |image| {
                        let marker = fs::read(image.join(MARKER)).unwrap();
                        let prefix = if marker == baseline_marker {
                            assert!(
                                !published,
                                "published end disappeared: seed {seed}, effect {step}"
                            );
                            &original
                        } else {
                            &both
                        };
                        let recovered = recovered_images(image, drop_record_bytes);
                        match check_records(&recovered, prefix) {
                            Ok(()) => (),
                            Err(leaves) => {
                                assert!(
                                    drop_record_bytes,
                                    "seed {seed}, effect {step} lost record bytes"
                                );
                                assert_eq!(
                                    &leaves, prefix,
                                    "the mutant should retain all the leaves"
                                );
                                rejected += 1;
                            }
                        }
                    })
                    .unwrap();
            };
            let result = scheduler
                .drive_with(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        engine.run_round(second, |_| Ok(())),
                    ),
                    None,
                    |ready, chosen| {
                        let failed = fail_sync && ready[chosen].operation == "wal.sync";
                        (
                            chosen,
                            if failed {
                                Outcome::Lose
                            } else {
                                Outcome::Complete
                            },
                        )
                    },
                    |effect, _outcome| {
                        let step = effect.operation.as_str();
                        phases.push(effect.operation.clone());
                        observe_durable_effect(root, &mut disk, step);
                        published |= step == "wal.durable";
                        use oneshot::error::TryRecvError::{Closed, Empty};
                        let waiting = if step == "wal.stop" { Closed } else { Empty };
                        for reply in &mut replies {
                            assert!(
                                matches!(reply.try_recv(), Err(error) if error == waiting),
                                "reply released or dropped at unexpected effect {step}"
                            );
                        }
                        check(&disk, step, published);
                    },
                )
                .await
                .unwrap()
                .expect("scheduled runtime must finish");
            if fail_sync {
                assert!(result.is_err());
                assert!(!published);
                assert!(phases.iter().any(|phase| phase == "wal.stop"));
                assert_eq!(
                    phases.iter().filter(|phase| *phase == "wal.sync").count(),
                    1
                );
                let live = fs::read(root.join(SEGMENT)).unwrap();
                assert!(
                    live.len()
                        > disk.files[match disk.visible[Path::new(SEGMENT)] {
                            Node::File(inode) => inode,
                            Node::Directory => panic!("expected a segment file"),
                        }]
                        .synced
                        .len(),
                    "the failed sync must leave the page-cache write readable"
                );
            } else {
                result.unwrap();
                for reply in replies {
                    assert_eq!(
                        reply.await.unwrap(),
                        Reply::kernel(KReply::Accepted { len: 3 })
                    );
                }
                assert!(published);
                assert!(phases.iter().any(|phase| phase == "wal.marker_renamed"));
                check(&disk, "after release", true);
            }
            assert!(choices > phases.len(), "no unsynced bytes were explored");
            if drop_record_bytes {
                assert_eq!(
                    rejected, choices,
                    "a leaf-only image passed the byte oracle"
                );
            }
            rejected
        })
    }

    #[test]
    fn kernel_recovery_preserves_replies_at_every_wal_effect() {
        for seed in [11, 23, 71] {
            assert_eq!(sampled_power_cuts(seed, false, false), 0);
            assert_eq!(sampled_power_cuts(seed, true, false), 0);
        }
    }

    #[test]
    fn control_nd22() {
        assert!(sampled_power_cuts(11, false, true) > 0);
    }

    async fn full_disk_after_writer_loss(
        mutant: Option<ReserveRefusal>,
    ) -> Result<(), (ReserveRefusal, Reply)> {
        let store = tempfile::tempdir().unwrap();
        let root = store.path();
        let mut engine = fresh_engine(root).await;
        let mut images = Images::default();
        let g = genesis();
        let stream = g.stream_id().unwrap();
        let b = ballot(1);
        let payload = Bytes::from_static(b"acknowledged by the lost writer");
        let (initial, replies) = plan_requests(
            &mut images,
            u64::MAX,
            None,
            [
                (
                    stream,
                    KRequest::Join {
                        genesis: g,
                        role: JoinRole::Create,
                    },
                ),
                (
                    stream,
                    KRequest::Promise {
                        b,
                        guard: Guard::None,
                    },
                ),
                (
                    stream,
                    KRequest::Accept {
                        b,
                        start: 0,
                        entries: vec![
                            seal_link(b, Lsn(0)),
                            Entry::Record(Record::Payload(payload.clone())),
                        ],
                        cut: 2,
                        floor: Lsn(1),
                    },
                ),
            ],
        );
        engine.run_round(initial, |_| Ok(())).await.unwrap();
        assert_eq!(
            replies.into_iter().last().unwrap().await.unwrap(),
            Reply::kernel(KReply::Accepted { len: 2 })
        );
        drop(engine);

        let (mut engine, mut images) = Engine::open(
            &root.join("identity"),
            &root.join("data"),
            KEEPER,
            StoreMount::Reopen,
            |rows| {
                assert!(rows.is_none());
                Ok((Images::default(), Default::default()))
            },
            |images, stream, entry| apply_replayed(KEEPER, images, stream, entry),
        )
        .await
        .unwrap();
        let successor = Ballot {
            identity: [5; 32],
            ..ballot(2)
        };
        // The store is below the admission threshold, with space still
        // available for the reserved WAL operations.
        let free = 512 * 1024;
        for (stage, request) in [
            (
                ReserveRefusal::Promise,
                KRequest::Promise {
                    b: successor,
                    guard: Guard::None,
                },
            ),
            (
                ReserveRefusal::LinkOnlyAccept,
                KRequest::Accept {
                    b: successor,
                    start: 2,
                    entries: vec![seal_link(successor, Lsn(1))],
                    cut: 3,
                    floor: Lsn(1),
                },
            ),
        ] {
            let (plan, mut replies) = plan_requests(&mut images, free, mutant, [(stream, request)]);
            engine.run_round(plan, |_| Ok(())).await.unwrap();
            let reply = replies.pop().unwrap().await.unwrap();
            let accepted = match stage {
                ReserveRefusal::Promise => matches!(
                    &reply,
                    Reply::Kernel {
                        kernel: KReply::Promised {
                            len: 2,
                            cut: 2,
                            floor: Lsn(1),
                            ..
                        },
                        ..
                    }
                ),
                ReserveRefusal::LinkOnlyAccept => {
                    reply == Reply::kernel(KReply::Accepted { len: 3 })
                }
            };
            if !accepted {
                return Err((stage, reply));
            }
        }

        let (plan, mut replies) = plan_requests(
            &mut images,
            free,
            mutant,
            [(
                stream,
                KRequest::Accept {
                    b: successor,
                    start: 3,
                    entries: vec![Entry::Record(Record::Payload(Bytes::from_static(
                        b"new record",
                    )))],
                    cut: 4,
                    floor: Lsn(1),
                },
            )],
        );
        assert!(
            plan.entries.is_empty(),
            "a record append must preserve the reserve"
        );
        engine.run_round(plan, |_| Ok(())).await.unwrap();
        assert_eq!(
            replies.pop().unwrap().await.unwrap(),
            Reply::kernel(KReply::Busy)
        );
        drop(engine);

        let recovered = recovered_images(root, false);
        let image = &recovered[&stream];
        let Life::Live(state) = &image.meta else {
            panic!("successor must recover a live stream");
        };
        assert_eq!(state.promised, Some(successor));
        assert_eq!(state.synced, Some(successor));
        assert_eq!(state.cut, 3);
        assert_eq!(image.payload(1).unwrap(), Some(payload));
        Ok(())
    }

    #[tokio::test]
    async fn control_nk16() {
        assert_eq!(full_disk_after_writer_loss(None).await, Ok(()));
        for mutant in [ReserveRefusal::Promise, ReserveRefusal::LinkOnlyAccept] {
            assert_eq!(
                full_disk_after_writer_loss(Some(mutant)).await,
                Err((mutant, Reply::kernel(KReply::Busy)))
            );
        }
    }

    fn write_rows(mut output: impl Write, rows: &[FixtureRecord]) -> io::Result<()> {
        for (stream, payload) in rows {
            output.write_all(&stream.0.to_be_bytes())?;
            output.write_all(payload)?;
        }
        Ok(())
    }

    #[test]
    fn checkpoint_rename_and_retirement_preserve_the_same_stream_images() {
        const ROOT: &str = "data";
        const INDEX: &str = "data/INDEX";
        const PENDING: &str = "data/INDEX.tmp";
        const ROWS: &str = "data/rows-0000000000000002.v6";
        const NEW_SEGMENT: &str = "data/segments/00000000000000000002.seg";
        const NEW_MARKER: &str = "data/segments/00000000000000000002.end";
        const RETIRED: [&str; 3] = [
            "data/rows-0000000000000001.v6",
            "data/segments/00000000000000000001.seg",
            "data/segments/00000000000000000001.end",
        ];

        let seed = 49;
        let quiescence = Quiescence::default();
        runtime(&quiescence).block_on(async {
            let store = tempfile::tempdir().unwrap();
            let root = store.path();
            let mut engine = fresh_engine(root).await;
            let mut records_at_cut = records(seed, 1).to_vec();
            let mut expected = committed_round(&mut engine, &records_at_cut).await;
            engine
                .checkpoint(|rows| write_rows(rows, &records_at_cut))
                .await
                .unwrap();
            let second = records(seed, 2);
            expected.extend(committed_round(&mut engine, &second).await);
            records_at_cut.extend(second);
            let old_index = fs::read(root.join(INDEX)).unwrap();
            let mut disk = CrashDisk::default();
            snapshot(root, Path::new(""), &mut disk).unwrap();
            let (mut scheduler, io) = Scheduler::new(seed, quiescence);
            engine.wal.schedule(ScheduledIo::new(KEEPER, io));

            let record_file = |disk: &mut CrashDisk, name: &str| {
                disk.write_file(Path::new(name), fs::read(root.join(name)).unwrap());
            };
            let mut index_window = BTreeSet::new();
            let mut stages = Vec::new();
            scheduler
                .drive_with(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        engine.checkpoint(|rows| write_rows(rows, &records_at_cut)),
                    ),
                    None,
                    |_, chosen| (chosen, Outcome::Complete),
                    |effect, _| {
                        let stage = effect.operation.as_str();
                        stages.push(effect.operation.clone());
                        let retired = stage == "checkpoint.retired";
                        for path in RETIRED {
                            assert_eq!(
                                root.join(path).exists(),
                                !retired,
                                "checkpoint retirement timing at {stage}: {path}"
                            );
                        }
                        match stage {
                            "checkpoint.rows_written" => {
                                // The WAL rotates to an empty published segment before writing rows.
                                for path in [NEW_MARKER, NEW_SEGMENT] {
                                    record_file(&mut disk, path);
                                    disk.sync_file(Path::new(path));
                                }
                                disk.sync_directory(Path::new(SEGMENTS));
                                record_file(&mut disk, ROWS);
                            }
                            "checkpoint.rows_synced" => disk.sync_file(Path::new(ROWS)),
                            "checkpoint.rows_published" | "checkpoint.index_published" => {
                                disk.sync_directory(Path::new(ROOT));
                            }
                            "checkpoint.index_written" => record_file(&mut disk, PENDING),
                            "checkpoint.index_synced" => disk.sync_file(Path::new(PENDING)),
                            "checkpoint.index_renamed" => {
                                disk.rename_file(Path::new(PENDING), Path::new(INDEX))
                            }
                            "checkpoint.retired" => {
                                for path in RETIRED {
                                    disk.remove_file(Path::new(path));
                                }
                                disk.sync_directory(Path::new(SEGMENTS));
                                disk.sync_directory(Path::new(ROOT));
                            }
                            _ => (),
                        }
                        disk.visit_crashes(seed, |image| {
                            if stage == "checkpoint.index_renamed" {
                                index_window
                                    .insert(fs::read(image.join(INDEX)).unwrap() == old_index);
                            }
                            assert_eq!(reopen(image), expected, "checkpoint crash at {stage}");
                        })
                        .unwrap();
                    },
                )
                .await
                .unwrap()
                .expect("scheduled runtime must finish")
                .unwrap();
            assert_eq!(index_window, BTreeSet::from([false, true]));
            assert!(stages.iter().any(|stage| stage == "checkpoint.retired"));
        });
    }
}
