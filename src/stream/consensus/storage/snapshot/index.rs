//! A selected snapshot describes exact retained bytes without copying them.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::{self, Read, Write},
    path::Path,
    sync::Arc,
};

use crate::stream::consensus::legacy::StreamId;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::{Genesis, Image, Payload, Selected, SnapshotMeta, invalid, sha256};
use crate::stream::consensus::{
    decode, encode,
    state::{EpochRuns, MAX_RETAINED_WITH_HEADROOM, Offload, RecordKind, Recorded, Recoveries},
    storage::objects::{Key, Location, Object, Objects, Reference},
};

/// Roots that also store the epochs of the retained records. An N format:
/// written only once the cluster version is finalized, since a keeper from
/// before it cannot open one.
pub(super) const MAGIC: &[u8; 8] = b"LKRIDX02";
/// Roots without epochs, which reopen with unknown record epochs. Written
/// until the cluster version is finalized, so a keeper can roll back.
pub(super) const MAGIC_WITHOUT_EPOCHS: &[u8; 8] = b"LKRIDX01";
/// Roots that also store offload progress. Written only once a stream has
/// offloaded, which needs the finalized `CLUSTER_VERSION_OFFLOAD`.
const MAGIC_WITH_OFFLOAD: &[u8; 8] = b"LKRIDX03";
/// Roots that also store a recorded recovery. Written only while a recorded
/// recovery's fence stands, which needs the finalized
/// `CLUSTER_VERSION_RECOVERY_ENTRY`.
const MAGIC_WITH_RECOVERY: &[u8; 8] = b"LKRIDX04";
const MAGIC_WITH_CUSTODY: &[u8; 8] = b"LKRIDX05";
/// Roots that also store the stream's recovery summary, beside an optional
/// recorded recovery and an optional checkpoint custody. Written only for a
/// stream that had an operator recovery once the cluster finalized
/// `CLUSTER_VERSION_RETRY_RECOVERY`.
const MAGIC_WITH_RECOVERIES: &[u8; 8] = b"LKRIDX06";
const MAGIC_WITH_AUTHENTICATION: &[u8; 8] = b"LKRIDX07";

/// Whether a selected snapshot starts with an index root.
pub(in crate::stream::consensus::storage) fn indexed(magic: &[u8; 8]) -> bool {
    magic == MAGIC
        || magic == MAGIC_WITHOUT_EPOCHS
        || magic == MAGIC_WITH_OFFLOAD
        || magic == MAGIC_WITH_RECOVERY
        || magic == MAGIC_WITH_CUSTODY
        || magic == MAGIC_WITH_RECOVERIES
        || magic == MAGIC_WITH_AUTHENTICATION
}
const PAGE: usize = 128;
// A partial first page and the recovery headroom each add at most a page.
const MAX_PAGES: usize = MAX_RETAINED_WITH_HEADROOM / PAGE + 2;
const MAX_PAGE_BYTES: usize = 16 * 1024;
pub(in crate::stream::consensus::storage) const MAX_ROOT_BYTES: u64 = 384 * 1024;
// The encoded size of one page reference. A full stream's references take
// under half the root, which leaves the rest for its genesis, metadata and
// image.
const PAGE_REF_BYTES: u64 = 92;
const _: () = assert!(MAX_PAGES as u64 * PAGE_REF_BYTES <= MAX_ROOT_BYTES / 2);

// One full set of index pages and a root. A snapshot rewrites only the pages
// that changed since the previous one, but keeper batches of up to 256 records
// per entry can change every page between two snapshots, so the scratch
// reservation covers a full set.
pub(super) const SCRATCH: u64 = 36 * 1024 * 1024;
const _: () = assert!((MAX_PAGES * MAX_PAGE_BYTES) as u64 + MAX_ROOT_BYTES <= SCRATCH);
const _: () = assert!(SCRATCH <= crate::stream::consensus::decisions::SCRATCH_BYTES);

#[derive(Clone, Default)]
pub(super) struct Dependencies {
    pages: BTreeMap<u64, (usize, Arc<Object>)>,
    legacy: BTreeSet<[u8; 32]>,
    authenticated: Option<Arc<super::authenticated::Stored>>,
}

impl Dependencies {
    /// The dependencies of an image file, whose authenticated tree, if any,
    /// is named by the frontier in the file.
    pub fn legacy(digest: [u8; 32], authenticated: Option<super::authenticated::Stored>) -> Self {
        Self {
            legacy: BTreeSet::from([digest]),
            authenticated: authenticated.map(Arc::new),
            ..Self::default()
        }
    }

    pub fn legacy_files(&self) -> &BTreeSet<[u8; 32]> {
        &self.legacy
    }
}

#[derive(Serialize, Deserialize)]
struct Root {
    genesis: Genesis,
    meta: SnapshotMeta,
    image: Image,
    pages: Vec<PageRef>,
    legacy: BTreeSet<[u8; 32]>,
}

#[derive(Serialize, Deserialize)]
struct PageRef {
    first: u64,
    count: u32,
    object: Key,
}

pub(super) fn authentication_reservation(image: &Image) -> u64 {
    image
        .authenticated
        .as_ref()
        .map_or(0, super::authenticated::reservation)
}

#[derive(Serialize, Deserialize)]
struct Span {
    source: Source,
    offset: u64,
    len: u32,
    crc: u32,
}

#[derive(Serialize, Deserialize)]
enum Source {
    Object(Key),
    Legacy([u8; 32]),
    Segment(Location),
}

pub(super) fn build(
    file: &mut File,
    objects: &Objects,
    genesis: &Genesis,
    meta: &SnapshotMeta,
    image: &mut Image,
    previous: &Dependencies,
    with_epochs: bool,
    with_recoveries: bool,
) -> io::Result<Dependencies> {
    let mut dependencies = Dependencies::default();
    let mut first = image.state.retained_floor().0;
    let mut left = usize::try_from(image.state.record_count()?).map_err(io::Error::other)?;
    if left > MAX_RETAINED_WITH_HEADROOM {
        return Err(invalid("snapshot exceeds retained record geometry"));
    }
    let mut records = image.state.records();
    let mut pages = Vec::new();
    while left > 0 {
        let count = left.min(PAGE - ((first - 1) % PAGE as u64) as usize);
        let payloads = records.by_ref().take(count);
        let leaf = match previous.pages.get(&first).filter(|(len, _)| *len == count) {
            Some((_, page)) => {
                for payload in payloads {
                    if let Payload::Snapshot { digest, .. } = payload {
                        dependencies.legacy.insert(*digest);
                    }
                }
                page.clone()
            }
            None => {
                let spans = payloads
                    .map(|payload| Span::from_record(payload, &mut dependencies.legacy))
                    .collect::<Vec<_>>();
                let body = encode(&spans)?;
                if spans.len() != count || body.len() > MAX_PAGE_BYTES {
                    return Err(invalid("snapshot page exceeds its geometry"));
                }
                objects.put(genesis.stream, &body)?
            }
        };
        pages.push(PageRef {
            first,
            count: count as u32,
            object: leaf
                .key()
                .ok_or_else(|| invalid("snapshot page is not a standalone object"))?,
        });
        dependencies.pages.insert(first, (count, leaf));
        first += count as u64;
        left -= count;
    }
    if pages.len() > MAX_PAGES || dependencies.legacy.len() > 1 {
        return Err(invalid("snapshot dependency geometry exceeded"));
    }
    let authenticated = match &mut image.authenticated {
        Some(tree) => {
            let (key, stored) = super::authenticated::store(objects, genesis.stream, tree)?;
            dependencies.authenticated = Some(Arc::new(stored));
            Some(key)
        }
        None => None,
    };
    objects.publish_files()?;
    let root = Root {
        genesis: genesis.clone(),
        meta: meta.clone(),
        image: image.clone(),
        pages,
        legacy: dependencies.legacy.clone(),
    };
    let offload = image.state.offload();
    let custody = image.state.checkpoint_custody().ok().flatten();
    if custody.is_some() && image.state.recorded().is_some() {
        return Err(invalid(
            "immutable checkpoint custody cannot carry a recovery fence",
        ));
    }
    let recoveries = image.state.recoveries().filter(|_| with_recoveries);
    let (magic, root) = if let Some(authenticated) = authenticated {
        (
            MAGIC_WITH_AUTHENTICATION,
            encode(&(
                root,
                image.state.epoch_runs(),
                offload,
                custody,
                authenticated,
            ))?,
        )
    } else if let Some(recoveries) = recoveries {
        (
            MAGIC_WITH_RECOVERIES,
            encode(&(
                root,
                image.state.epoch_runs(),
                offload,
                image.state.recorded(),
                custody,
                recoveries,
            ))?,
        )
    } else if let Some(custody) = custody {
        (
            MAGIC_WITH_CUSTODY,
            encode(&(root, image.state.epoch_runs(), offload, custody))?,
        )
    } else if let Some(recorded) = image.state.recorded() {
        (
            MAGIC_WITH_RECOVERY,
            encode(&(root, image.state.epoch_runs(), offload, recorded))?,
        )
    } else if offload != Offload::default() {
        (
            MAGIC_WITH_OFFLOAD,
            encode(&(root, image.state.epoch_runs(), offload))?,
        )
    } else if with_epochs {
        (MAGIC, encode(&(root, image.state.epoch_runs()))?)
    } else {
        (MAGIC_WITHOUT_EPOCHS, encode(&root)?)
    };
    if root.len() as u64 > MAX_ROOT_BYTES {
        return Err(invalid("snapshot root exceeds its bound"));
    }
    file.write_all(magic)?;
    file.write_all(&root)?;
    Ok(dependencies)
}

pub(super) fn open(
    file: File,
    directory: &Path,
    selected: Selected,
    genesis: &Genesis,
    objects: &Objects,
) -> io::Result<(SnapshotMeta, Image, Dependencies)> {
    let mut bytes = Vec::new();
    file.take(MAX_ROOT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ROOT_BYTES {
        return Err(invalid("invalid indexed snapshot root"));
    }
    let (mut root, epochs, offload, recorded, custody, recoveries, authenticated) =
        decode_root(&bytes)?;
    root.image.stage_intent = root.meta.snapshot_id.starts_with(super::STAGED_IMAGE);
    if &root.genesis != genesis
        || root.meta.last_log_id != Some(selected.log_id)
        || root.image.applied != root.meta.last_log_id
        || root.image.membership != root.meta.last_membership
        || root.pages.len() > MAX_PAGES
        || root.legacy.len() > 1
    {
        return Err(invalid(
            "indexed snapshot differs from the selected scope or cut",
        ));
    }
    let mut dependencies = Dependencies {
        legacy: root.legacy,
        ..Dependencies::default()
    };
    let mut legacy = BTreeMap::new();
    for &digest in &dependencies.legacy {
        let path = Selected {
            digest,
            log_id: selected.log_id,
        }
        .path(directory);
        let file = File::open(path)?;
        if sha256(&file)? != digest {
            return Err(invalid("legacy extent checksum changed"));
        }
        legacy.insert(digest, Arc::new(Mutex::new(file)));
    }
    let count = root.image.state.record_count()?;
    if count > MAX_RETAINED_WITH_HEADROOM as u64 {
        return Err(invalid("snapshot has too many records"));
    }
    let mut first = root.image.state.retained_floor().0;
    let mut records = VecDeque::new();
    let mut entry = None;
    for page in root.pages {
        if page.first != first
            || page.count == 0
            || page.count as usize > PAGE
            || page.object.scope != genesis.stream
            || page.object.len > MAX_PAGE_BYTES as u64
        {
            return Err(invalid("invalid snapshot page reference"));
        }
        let object = objects.pin(page.object)?;
        let spans: Vec<Span> = decode(&object.read()?)?;
        if spans.len() != page.count as usize || records.len() as u64 + page.count as u64 > count {
            return Err(invalid(
                "snapshot page does not cover its declared retained position",
            ));
        }
        for span in spans {
            records.push_back(span.open(genesis.stream, objects, &legacy, &mut entry)?);
        }
        dependencies
            .pages
            .insert(first, (page.count as usize, object));
        first += page.count as u64;
    }
    if records.len() as u64 != count {
        return Err(invalid("incomplete retained snapshot"));
    }
    root.image
        .state
        .restore_records(records, genesis.quota_bytes)?;
    root.image.state.restore_epochs(epochs)?;
    root.image.state.restore_offload(offload)?;
    root.image.state.restore_recorded(recorded)?;
    if let Some(custody) = custody {
        root.image.state.restore_checkpoint_custody(custody)?;
    }
    root.image.state.restore_recoveries(recoveries)?;
    if let Some(key) = authenticated {
        let (tree, stored) = super::authenticated::open(objects, genesis.stream, key)?;
        if root
            .image
            .state
            .head()
            .is_ok_and(|head| tree.size() != head.0)
        {
            return Err(invalid("authenticated tree differs from the snapshot head"));
        }
        root.image.authenticated = Some(tree);
        dependencies.authenticated = Some(Arc::new(stored));
    }
    root.image.validate_authenticated(genesis)?;
    Ok((root.meta, root.image, dependencies))
}

type DecodedRoot = (
    Root,
    EpochRuns,
    Offload,
    Option<Recorded>,
    Option<crate::stream::consensus::legacy::CheckpointCustody>,
    Option<Recoveries>,
    Option<Key>,
);

fn decode_root(bytes: &[u8]) -> io::Result<DecodedRoot> {
    if bytes.len() as u64 > MAX_ROOT_BYTES {
        return Err(invalid("invalid indexed snapshot root"));
    }
    if let Some(body) = bytes.strip_prefix(MAGIC_WITH_AUTHENTICATION) {
        let (root, epochs, offload, custody, authenticated) = decode(body)?;
        Ok((
            root,
            epochs,
            offload,
            None,
            custody,
            None,
            Some(authenticated),
        ))
    } else if let Some(body) = bytes.strip_prefix(MAGIC) {
        let (root, epochs) = decode(body)?;
        Ok((root, epochs, Offload::default(), None, None, None, None))
    } else if let Some(body) = bytes.strip_prefix(MAGIC_WITH_OFFLOAD) {
        let (root, epochs, offload) = decode(body)?;
        Ok((root, epochs, offload, None, None, None, None))
    } else if let Some(body) = bytes.strip_prefix(MAGIC_WITH_RECOVERY) {
        let (root, epochs, offload, recorded) = decode(body)?;
        Ok((root, epochs, offload, Some(recorded), None, None, None))
    } else if let Some(body) = bytes.strip_prefix(MAGIC_WITH_CUSTODY) {
        let (root, epochs, offload, custody) = decode(body)?;
        Ok((root, epochs, offload, None, Some(custody), None, None))
    } else if let Some(body) = bytes.strip_prefix(MAGIC_WITH_RECOVERIES) {
        let (root, epochs, offload, recorded, custody, recoveries) = decode(body)?;
        Ok((
            root,
            epochs,
            offload,
            recorded,
            custody,
            Some(recoveries),
            None,
        ))
    } else if let Some(body) = bytes.strip_prefix(MAGIC_WITHOUT_EPOCHS) {
        Ok((
            decode(body)?,
            EpochRuns::default(),
            Offload::default(),
            None,
            None,
            None,
            None,
        ))
    } else {
        Err(invalid("invalid indexed snapshot root"))
    }
}

/// Lists a selected root's dependencies without opening a replica.
pub(in crate::stream::consensus::storage) fn scrub_root(
    bytes: &[u8],
    stream: StreamId,
    selected: Selected,
) -> io::Result<(
    VecDeque<Key>,
    VecDeque<[u8; 32]>,
    Option<Key>,
)> {
    let (root, _, _, _, _, _, authenticated) = decode_root(bytes)?;
    if root.genesis.stream != stream
        || root.meta.last_log_id != Some(selected.log_id)
        || root.pages.len() > MAX_PAGES
        || root.legacy.len() > 1
    {
        return Err(invalid(
            "indexed snapshot differs from the selected scope or cut",
        ));
    }
    let pages = root.pages.into_iter().map(|page| {
        if page.object.scope != stream || page.object.len > MAX_PAGE_BYTES as u64 {
            return Err(invalid("invalid snapshot page reference"));
        }
        Ok(page.object)
    });
    Ok((
        pages.collect::<io::Result<_>>()?,
        root.legacy.into_iter().collect(),
        authenticated,
    ))
}

pub(in crate::stream::consensus::storage) fn scrub_page(
    bytes: &[u8],
    stream: StreamId,
) -> io::Result<VecDeque<Reference>> {
    let spans: Vec<Span> = decode(bytes)?;
    if spans.len() > PAGE {
        return Err(invalid("invalid snapshot page"));
    }
    spans
        .into_iter()
        .filter_map(|span| match span.source {
            Source::Object(key) if key.scope == stream => Some(Ok(Reference::Object(key))),
            Source::Segment(location) if location.scope == stream => {
                Some(Ok(Reference::Segment(location)))
            }
            Source::Legacy(_) => None,
            _ => Some(Err(invalid("snapshot page references a different stream"))),
        })
        .collect()
}

impl Span {
    fn from_record(payload: &Payload, legacy: &mut BTreeSet<[u8; 32]>) -> Self {
        match payload {
            Payload::Extent {
                object,
                offset,
                len,
                crc,
                kind,
            } => Self {
                source: match object.reference() {
                    Reference::Object(key) => Source::Object(key),
                    Reference::Segment(location) => Source::Segment(location),
                },
                offset: *offset,
                len: *len | kind.flag(),
                crc: *crc,
            },
            Payload::Snapshot {
                digest,
                offset,
                len,
                crc,
                kind,
                ..
            } => {
                legacy.insert(*digest);
                Self {
                    source: Source::Legacy(*digest),
                    offset: *offset,
                    len: *len | kind.flag(),
                    crc: *crc,
                }
            }
        }
    }

    fn open(
        self,
        scope: StreamId,
        objects: &Objects,
        legacy: &BTreeMap<[u8; 32], Arc<Mutex<File>>>,
        entry: &mut Option<(Location, Arc<Object>)>,
    ) -> io::Result<Payload> {
        let Self {
            source,
            offset,
            len,
            crc,
        } = self;
        let (kind, len) = RecordKind::split(len)
            .filter(|(kind, len)| kind.fits(*len as usize))
            .ok_or_else(|| invalid("snapshot extent exceeds record bound"))?;
        let payload = match source {
            Source::Object(key) if key.scope == scope => Payload::Extent {
                object: objects.pin(key)?,
                offset,
                len,
                crc,
                kind,
            },
            // Records of one batch entry share its slice, as they did when
            // the entry was applied.
            Source::Segment(location) if location.scope == scope => Payload::Extent {
                object: match entry {
                    Some((last, object)) if *last == location => object.clone(),
                    _ => entry.insert((location, objects.slice(location)?)).1.clone(),
                },
                offset,
                len,
                crc,
                kind,
            },
            Source::Legacy(digest) => Payload::Snapshot {
                file: legacy
                    .get(&digest)
                    .ok_or_else(|| invalid("undeclared legacy extent"))?
                    .clone(),
                digest,
                offset,
                len,
                crc,
                kind,
            },
            _ => return Err(invalid("foreign snapshot payload extent")),
        };
        payload.load()?;
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree_objects(dir: &Path) -> usize {
        std::fs::read_dir(dir.join("objects"))
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                uuid::Uuid::parse_str(name.split_once('-')?.1).ok()
            })
            .filter(|id| id.get_version_num() == 8)
            .count()
    }

    #[test]
    fn authenticated_snapshot_opens_from_its_frontier_and_reaches_its_subtrees() {
        use crate::stream::consensus::authenticated::{FANOUT, Leaf, PAGE};
        use crate::stream::consensus::legacy::{Epoch, Lsn};
        use openraft::vote::leader_id_std::CommittedLeaderId;
        use uuid::Uuid;

        let dir = tempfile::tempdir().unwrap();
        let objects = Objects::open(dir.path()).unwrap();
        let genesis = Genesis {
            stream: StreamId(125),
            voters: crate::stream::consensus::Voters::from([1, 2, 3].map(Uuid::from_u128)),
            quota_bytes: 1024 * 1024,
            immutable: true,
            authenticated: true,
        };
        let log_id = crate::stream::consensus::LogId::new(CommittedLeaderId::new(1), 120);
        let meta = SnapshotMeta {
            last_log_id: Some(log_id),
            last_membership: Default::default(),
            snapshot_id: "authenticated".into(),
        };
        let count = (PAGE * FANOUT + PAGE + 44) as u64;
        let leaves = (1..=count).map(|position| Leaf {
            stream: genesis.stream,
            at: Lsn(position),
            writer_epoch: Epoch(1),
            payload_sha256: [((position % 256) as u8); 32],
            quorum_durable_upper_micros: 10,
            timing: None,
        });
        let mut image = Image::new(&genesis);
        image.applied = meta.last_log_id;
        image.state = super::super::State::Deleted;
        image
            .authenticated
            .as_mut()
            .unwrap()
            .extend(leaves)
            .unwrap();
        let resident = image.authenticated.clone().unwrap();

        let mut index = tempfile::tempfile().unwrap();
        let dependencies = build(
            &mut index,
            &objects,
            &genesis,
            &meta,
            &mut image,
            &Dependencies::default(),
            true,
            true,
        )
        .unwrap();
        assert_eq!(image.authenticated.as_ref().unwrap().resident_leaves(), 44);
        assert_eq!(tree_objects(dir.path()), 1 + FANOUT + 1);
        std::io::Seek::rewind(&mut index).unwrap();
        let selected = Selected {
            digest: [0; 32],
            log_id,
        };
        let (_, mut recovered, retained) =
            open(index, dir.path(), selected, &genesis, &objects).unwrap();
        let reopened = recovered.authenticated.as_ref().unwrap();
        assert_eq!(reopened, &resident);
        assert_eq!(reopened.resident_leaves(), 44);
        for (at, size) in [(1, count), (300, 650), (count - 50, count), (PAGE as u64 * 7 + 3, count - 1)] {
            assert_eq!(
                reopened.inclusion(Lsn(at), size).unwrap(),
                resident.inclusion(Lsn(at), size).unwrap()
            );
        }

        let mut index = tempfile::tempfile().unwrap();
        let rebuilt_dependencies = build(
            &mut index,
            &objects,
            &genesis,
            &meta,
            &mut recovered,
            &retained,
            true,
            true,
        )
        .unwrap();
        assert_eq!(tree_objects(dir.path()), 1 + FANOUT + 1, "a rebuild writes no stored subtree again");
        std::io::Seek::rewind(&mut index).unwrap();
        let mut root = Vec::new();
        index.read_to_end(&mut root).unwrap();
        let (_, _, frontier) = scrub_root(&root, genesis.stream, selected).unwrap();
        let mut checks = vec![super::super::authenticated::Check::frontier(frontier.unwrap(), genesis.stream).unwrap()];
        let mut visited = 0;
        let mut corrupted = None;
        while let Some(check) = checks.pop() {
            let bytes = objects.pin(check.key()).unwrap().read().unwrap();
            if visited == 5 {
                let mut flipped = bytes.clone();
                *flipped.last_mut().unwrap() ^= 1;
                corrupted = Some(check.scrub(&flipped, genesis.stream).is_err());
            }
            checks.extend(check.scrub(&bytes, genesis.stream).unwrap());
            visited += 1;
        }
        assert_eq!(visited, 1 + 1 + FANOUT + 1, "the scrubber walks the frontier and every subtree");
        assert_eq!(corrupted, Some(true));
        std::io::Seek::rewind(&mut index).unwrap();
        let (_, rebuilt, _) = open(index, dir.path(), selected, &genesis, &objects).unwrap();
        assert_eq!(rebuilt.authenticated.as_ref(), Some(&resident));

        let mut wire = tempfile::tempfile().unwrap();
        super::super::write_image(&mut wire, &genesis, &meta, &recovered, true, true, |_| {}).unwrap();
        assert!(
            wire.metadata().unwrap().len() < 64 * 1024,
            "a transferred image names the frontier instead of carrying the leaves"
        );
        let (_, received, received_stored) =
            super::super::read_image(wire, &genesis, [0; 32], 0, &objects).unwrap();
        assert_eq!(received.authenticated.as_ref(), Some(&resident));

        objects.enable_reaping();
        let reap = || {
            for _ in 0..64 {
                objects.reap().unwrap();
            }
        };
        drop((image, dependencies, retained, received, received_stored));
        reap();
        assert_eq!(tree_objects(dir.path()), 1 + FANOUT + 1, "a selected snapshot's reach keeps its subtrees");
        drop((recovered, rebuilt, rebuilt_dependencies));
        reap();
        assert_eq!(tree_objects(dir.path()), 0, "subtrees no snapshot reaches are reaped");
    }

    struct LocalSubtrees {
        objects: Objects,
        reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl super::super::authenticated::SubtreeSource for LocalSubtrees {
        fn subtree(&self, key: Key) -> futures::future::BoxFuture<'static, io::Result<Vec<u8>>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let read = self.objects.pin(key).and_then(|object| object.read());
            Box::pin(async move { read })
        }
    }

    #[tokio::test]
    async fn a_transfer_fetches_only_the_subtrees_the_receiver_lacks() {
        use crate::stream::consensus::authenticated::{FANOUT, Leaf, PAGE, Tree};
        use crate::stream::consensus::legacy::{Epoch, Lsn};
        use std::sync::atomic::Ordering::Relaxed;

        let scope = StreamId(126);
        let leaf = |position| Leaf {
            stream: scope,
            at: Lsn(position),
            writer_epoch: Epoch(1),
            payload_sha256: [((position % 251) as u8); 32],
            quorum_durable_upper_micros: 10,
            timing: None,
        };
        let sender_dir = tempfile::tempdir().unwrap();
        let sender = Objects::open(sender_dir.path()).unwrap();
        let count = (PAGE * FANOUT + 2 * PAGE + 7) as u64;
        let mut tree = Tree::default();
        tree.extend((1..=count).map(leaf)).unwrap();
        let resident = tree.clone();
        let (_, _sender_stored) = super::super::authenticated::store(&sender, scope, &mut tree).unwrap();
        let frontier = encode(&super::super::authenticated::frontier(&tree).unwrap()).unwrap();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let source: Arc<dyn super::super::authenticated::SubtreeSource> = Arc::new(LocalSubtrees {
            objects: sender.clone(),
            reads: reads.clone(),
        });

        let receiver_dir = tempfile::tempdir().unwrap();
        let receiver = Objects::open(receiver_dir.path()).unwrap();
        let (received, _received_stored) =
            super::super::authenticated::open_frontier(&receiver, scope, decode(&frontier).unwrap()).unwrap();
        let refuse: Arc<dyn Fn(u64) -> io::Result<()> + Send + Sync> =
            Arc::new(|_| Err(io::Error::other("no space")));
        assert!(
            super::super::authenticated::fetch(&receiver, &received, 0, source.clone(), refuse)
                .await
                .is_err()
        );
        assert_eq!(tree_objects(receiver_dir.path()), 0, "a refused admission stores nothing");
        reads.store(0, Relaxed);
        let admitted = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let admit: Arc<dyn Fn(u64) -> io::Result<()> + Send + Sync> = {
            let admitted = admitted.clone();
            Arc::new(move |bytes| {
                admitted.fetch_add(bytes, Relaxed);
                Ok(())
            })
        };
        let fetched = super::super::authenticated::fetch(&receiver, &received, 0, source.clone(), admit.clone())
            .await
            .unwrap();
        assert_eq!(admitted.load(Relaxed), fetched);
        assert_eq!(reads.swap(0, Relaxed), 1 + FANOUT + 2);
        assert!(fetched > 0);
        assert_eq!(tree_objects(receiver_dir.path()), 1 + FANOUT + 2);
        for at in [1, 300, count - 3] {
            assert_eq!(
                received.inclusion(Lsn(at), count).unwrap(),
                resident.inclusion(Lsn(at), count).unwrap()
            );
        }
        assert_eq!(received.leaves().filter(Result::is_ok).count() as u64, count);

        super::super::authenticated::fetch(&receiver, &received, count, source.clone(), admit.clone())
            .await
            .unwrap();
        assert_eq!(reads.swap(0, Relaxed), 0, "a receiver whose tree covers every subtree fetches none");
        super::super::authenticated::fetch(&receiver, &received, (PAGE * FANOUT) as u64, source, admit)
            .await
            .unwrap();
        assert_eq!(
            reads.swap(0, Relaxed),
            2,
            "subtrees beyond the receiver's own tree are fetched again"
        );

        let (_, page) = super::super::authenticated::frontier_page_key(&tree).unwrap();
        let forged = Key {
            digest: [7; 32],
            ..page
        };
        assert!(sender.read_unpinned(forged).is_err());
        assert!(sender.pin(page).unwrap().read().is_ok(), "a refused read leaves the real key readable");
        assert!(crate::stream::consensus::storage::objects::tree_id(0, 1 << 44, &[0; 32]).is_none());
    }

    #[test]
    fn a_full_stream_of_page_references_fits_its_share_of_the_root() {
        let page = PageRef {
            first: u64::MAX,
            count: PAGE as u32,
            object: Key {
                scope: StreamId(u128::MAX),
                id: uuid::Uuid::from_u128(u128::MAX),
                len: u64::MAX,
                digest: [0xff; 32],
            },
        };
        assert_eq!(encode(&page).unwrap().len() as u64, PAGE_REF_BYTES);
        let pages = (0..MAX_PAGES)
            .map(|_| PageRef { ..page })
            .collect::<Vec<_>>();
        assert!(encode(&pages).unwrap().len() as u64 <= MAX_ROOT_BYTES / 2);
    }
}
