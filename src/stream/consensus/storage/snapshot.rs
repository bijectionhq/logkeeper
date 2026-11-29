pub(super) mod authenticated;
mod file;
pub(in crate::stream::consensus) use authenticated::SubtreeSource;
pub(super) mod index;

use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use bincode::Options;
use futures::TryStreamExt;
use crate::stream::consensus::legacy::{Epoch, JournalError, Lsn, Page, RecoveryFence, StreamId};
use openraft::{
    EntryPayload, OptionalSend, RaftSnapshotBuilder,
    storage::{EntryResponder, RaftStateMachine},
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

pub(in crate::stream::consensus) use file::SnapshotFile;
use file::{Open as WireFile, Temporary};

use super::{
    Disk, Record,
    media::{hex, sha256},
};
use crate::stream::consensus::Voters;
use crate::stream::{
    consensus::{
        Configuration, Entry, Genesis, LogId, MAX_MESSAGE, Membership, RaftTypes, SnapshotMeta,
        Stage,
        authenticated::{Leaf, ReadError, Timing, Tree},
        decisions::WrittenStep,
        invalid, options, ownership,
        placement::Placement,
        state::{
            Command, EpochRuns, MAX_RETAINED_WITH_HEADROOM, Outcome, Payload, RecordKind,
            Recoveries, State, TimedRecord, quota_with_headroom,
        },
    },
    keeper::durability::{sync_directory, sync_file},
};

/// The applied state a timed original stage depends on.
pub(in crate::stream::consensus) struct TimedView {
    pub head: Lsn,
    pub floor: Lsn,
    pub writer: Option<(super::super::Fence, String)>,
    pub configuration: Configuration,
    pub changing: bool,
    pub fits: bool,
}

fn ordinary_leaf(
    genesis: &Genesis,
    at: Lsn,
    epoch: Epoch,
    payload: &[u8],
    upper_micros: i64,
) -> Leaf {
    Leaf {
        stream: genesis.stream,
        at,
        writer_epoch: epoch,
        payload_sha256: Sha256::digest(payload).into(),
        quorum_durable_upper_micros: upper_micros,
        timing: None,
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Image {
    applied: Option<LogId>,
    membership: Membership,
    configuration: Option<Configuration>,
    previous_revision: Option<u64>,
    stage: Option<Stage>,
    #[serde(skip)]
    stage_intent: bool,
    state: State,
    #[serde(skip)]
    authenticated: Option<Tree>,
}

impl Image {
    fn new(genesis: &Genesis) -> Self {
        Self {
            authenticated: genesis.authenticated.then(Tree::default),
            ..Self::default()
        }
    }

    fn validate_authenticated(&self, genesis: &Genesis) -> io::Result<()> {
        match &self.authenticated {
            None if !genesis.authenticated => Ok(()),
            Some(tree)
                if genesis.authenticated
                    && tree
                        .stream()
                        .is_none_or(|stream| stream == genesis.stream)
                    && self.state.head().is_ok_and(|head| head.0 == tree.size()) =>
            {
                Ok(())
            }
            Some(tree)
                if genesis.authenticated
                    && tree.size() == 0
                    && matches!(self.state, State::Absent) =>
            {
                Ok(())
            }
            Some(tree)
                if genesis.authenticated
                    && self.state.is_deleted()
                    && tree
                        .stream()
                        .is_none_or(|stream| stream == genesis.stream) =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "snapshot authentication does not match its stream and head",
            )),
        }
    }

    fn apply_application(
        &mut self,
        command: Command,
        genesis: &Genesis,
        segment: Arc<super::Object>,
    ) -> io::Result<Outcome> {
        let (command, durability) = command.into_durable_record();
        let Some(tree) = &mut self.authenticated else {
            return if durability.is_some() || matches!(command, Command::DeleteAuthenticated { .. })
            {
                Ok(Outcome::Refused(JournalError::Unsupported))
            } else {
                self.state.apply(command, genesis, segment)
            };
        };

        let command = match command {
            Command::DeleteAuthenticated { size, root }
                if size == tree.size() && root == tree.root() =>
            {
                Command::Delete
            }
            Command::DeleteAuthenticated { .. } => {
                return Ok(Outcome::Refused(JournalError::Conflict {
                    head: Lsn(tree.size()),
                }));
            }
            Command::Delete | Command::Restore(_) => {
                return Ok(Outcome::Refused(JournalError::Unsupported));
            }
            command => command,
        };
        let before = tree.size();
        let last = match &command {
            Command::Append { at, .. } => Some(at.0),
            Command::AppendBatch { at, payloads, .. } => {
                Some(at.0.saturating_add(payloads.len().saturating_sub(1) as u64))
            }
            Command::InstallCheckpoint { checkpoint, .. } => Some(checkpoint.checkpoint_lsn.0),
            _ => None,
        };
        let candidates = if last.is_some_and(|last| last > before) {
            let Some((upper, revision)) = durability.filter(|(upper, _)| *upper > 0) else {
                return Ok(Outcome::Refused(JournalError::Unavailable));
            };
            if self
                .configuration
                .is_none_or(|configuration| configuration.revision != revision)
                || self.membership.membership().get_joint_config().len() != 1
            {
                return Ok(Outcome::Refused(JournalError::Unavailable));
            }
            match &command {
                Command::Append {
                    fence, at, payload, ..
                } => {
                    vec![ordinary_leaf(genesis, *at, fence.epoch, payload, upper)]
                }
                Command::AppendBatch {
                    fence,
                    at,
                    payloads,
                    ..
                } => payloads
                    .iter()
                    .enumerate()
                    .map(|(index, payload)| {
                        ordinary_leaf(
                            genesis,
                            Lsn(at.0.saturating_add(index as u64)),
                            fence.epoch,
                            payload,
                            upper,
                        )
                    })
                    .collect(),
                Command::InstallCheckpoint {
                    fence, checkpoint, ..
                } => {
                    vec![ordinary_leaf(
                        genesis,
                        checkpoint.checkpoint_lsn,
                        fence.epoch,
                        &checkpoint.record,
                        upper,
                    )]
                }
                _ => unreachable!(),
            }
        } else if let Command::AppendOriginal { record, .. } = &command {
            use crate::stream::timed::{EVIDENCE_BYTES, TimedEvidence};

            let Some(evidence) = record.get(..EVIDENCE_BYTES).and_then(TimedEvidence::decode)
            else {
                return Ok(Outcome::Refused(JournalError::Unavailable));
            };
            let original = evidence.origin.original;
            if original.at.0 > before
                && (self.membership.membership().get_joint_config().len() != 1
                    || self.configuration.and_then(|configuration| {
                        super::super::timed::origin(
                            original,
                            configuration.voters,
                            configuration.revision,
                        )
                    }) != Some(evidence.origin))
            {
                return Ok(Outcome::Refused(JournalError::Unavailable));
            }
            vec![Leaf {
                stream: original.stream,
                at: original.at,
                writer_epoch: original.epoch,
                payload_sha256: original.payload_sha256,
                quorum_durable_upper_micros: evidence.samples[0]
                    .upper_micros
                    .max(evidence.samples[1].upper_micros),
                timing: Some(Timing {
                    exclusive_cutoff_micros: original.exclusive_journal_cutoff_micros,
                    receiver_certificate_sha256: original.original_receiver_certificate_sha256,
                }),
            }]
        } else {
            Vec::new()
        };

        if candidates.iter().any(|leaf| !leaf.valid()) {
            return Ok(Outcome::Refused(JournalError::Unavailable));
        }
        let outcome = self.state.apply(command, genesis, segment)?;
        let after = self.state.head().map_or(before, |head| head.0);
        if after > before {
            tree.extend(candidates.into_iter().filter(|leaf| leaf.at.0 > before))
                .map_err(|_| invalid("committed record has invalid authenticated metadata"))?;
            if tree.size() != after {
                return Err(invalid("committed record has no authentication leaf"));
            }
        }
        Ok(outcome)
    }
    fn stage(
        &mut self,
        stage: Stage,
        genesis: &Genesis,
        placement: &Placement,
        explicit: bool,
    ) -> Outcome {
        let head = match self.state.head() {
            Ok(head) => head,
            Err(error) => return Outcome::Refused(error),
        };
        if self.configuration
            == Some(Configuration {
                revision: stage.source,
                voters: stage.old,
            })
            && self.membership.membership().get_joint_config().len() == 1
            && stage.stream == genesis.stream
            && placement.structural_stage(&stage)
        {
            self.stage = Some(stage);
            self.stage_intent = explicit;
            Outcome::Unit
        } else {
            Outcome::Refused(JournalError::Conflict { head })
        }
    }

    /// Applies an operator recovery: stages the move from the current
    /// configuration to the recovery target and fences the stream under the
    /// recovery writer. The recovered membership entry that follows it is
    /// accepted only while both hold.
    fn recover(
        &mut self,
        stage: Stage,
        recorded: Option<crate::stream::consensus::state::Recorded>,
        genesis: &Genesis,
        placement: &Placement,
    ) -> Outcome {
        let head = match self.state.head() {
            Ok(head) => head,
            Err(error) => return Outcome::Refused(error),
        };
        if self.configuration
            != Some(Configuration {
                revision: stage.source,
                voters: stage.old,
            })
            || self.membership.membership().get_joint_config().len() != 1
            || stage.stream != genesis.stream
            || !placement.structural_stage(&stage)
            || !stage.recovery()
            || recorded.is_some_and(|recorded| {
                recorded.record.stream != genesis.stream
                    || Some(recorded.record.epoch) != stage.source.checked_add(1)
            })
        {
            return Outcome::Refused(JournalError::Conflict { head });
        }
        let recovered = match recorded {
            Some(recorded) => self.state.recover_recorded(recorded),
            None => self.state.recover(),
        };
        match recovered {
            Ok(outcome) => {
                self.stage = Some(stage);
                self.stage_intent = true;
                outcome
            }
            Err(error) => Outcome::Refused(error),
        }
    }

    /// Whether `stable` may change to `target` in one step: only after an
    /// applied operator recovery staged exactly this move.
    fn recovers(
        &self,
        genesis: &Genesis,
        stable: &std::collections::BTreeSet<u128>,
        target: &std::collections::BTreeSet<u128>,
    ) -> bool {
        self.state.recovering()
            && self.stage_intent
            && self.has_stage(genesis, target)
            && self.stage.as_ref().is_some_and(|stage| {
                stage.recovery() && stable.iter().copied().eq(stage.old.map(|id| id.as_u128()))
            })
    }

    fn verify_placement(&self, placement: &Placement, genesis: &Genesis) -> io::Result<()> {
        if !self.state.matches_genesis(genesis) {
            return Err(invalid("snapshot history differs from its genesis"));
        }
        let membership = self.membership.membership();
        let current = self
            .configuration
            .ok_or_else(|| invalid("snapshot lacks finalized placement"))?;
        let configs = membership.get_joint_config();
        if placement.structural_membership(genesis.stream, membership)
            && genesis.admits_voter_width(current.voters)
            && placement.structural_roster(&current.voters)
            && configs.first().is_some_and(|old| {
                old.iter()
                    .copied()
                    .eq(current.voters.map(|id| id.as_u128()))
            })
            && match configs.as_slice() {
                [_] => self.stage.as_ref().is_none_or(|stage| {
                    stage.stream == genesis.stream
                        && stage.source == current.revision
                        && stage.old == current.voters
                        && placement.structural_stage(stage)
                }),
                [_, target] => self.has_stage(genesis, target),
                _ => false,
            }
        {
            Ok(())
        } else {
            Err(invalid("snapshot placement is invalid"))
        }
    }

    fn has_stage(&self, genesis: &Genesis, target: &std::collections::BTreeSet<u128>) -> bool {
        self.stage.as_ref().is_some_and(|stage| {
            stage.stream == genesis.stream
                && self.configuration
                    == Some(Configuration {
                        revision: stage.source,
                        voters: stage.old,
                    })
                && target
                    .iter()
                    .copied()
                    .eq(stage.target.map(|id| id.as_u128()))
        })
    }

    fn verify_transition(
        &self,
        membership: &openraft::Membership<u128, openraft::BasicNode>,
        placement: &Placement,
        genesis: &Genesis,
    ) -> io::Result<()> {
        let before = self.membership.membership().get_joint_config();
        let after = membership.get_joint_config();
        if placement.structural_membership(genesis.stream, membership)
            && match (before.as_slice(), after.as_slice()) {
                ([], [new]) => new
                    .iter()
                    .copied()
                    .eq(genesis.voters.map(|id| id.as_u128())),
                ([stable], [unchanged]) => {
                    stable == unchanged || self.recovers(genesis, stable, unchanged)
                }
                ([stable], [old, new]) => stable == old && self.has_stage(genesis, new),
                ([_, target], [finalized]) => target == finalized,
                _ => false,
            }
        {
            Ok(())
        } else {
            Err(invalid("invalid committed placement transition"))
        }
    }
}

type Snapshot = openraft::type_config::alias::SnapshotOf<RaftTypes, Box<SnapshotFile>>;

#[derive(Clone)]
pub(in crate::stream::consensus) struct StateMachine {
    inner: Arc<Inner>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::stream::consensus) struct Selected {
    pub log_id: LogId,
    pub(super) digest: [u8; 32],
}

pub(super) fn verify_selected_file(
    file: File,
    directory: &Path,
    genesis: &Genesis,
    selected: Selected,
    objects: &super::objects::Objects,
) -> io::Result<()> {
    read_selected(file, directory, genesis, selected, objects)?;
    Ok(())
}

impl Selected {
    pub(super) fn path(self, directory: &Path) -> PathBuf {
        directory.join(format!("snapshot-{}", hex(&self.digest)))
    }
}

struct Inner {
    genesis: Genesis,
    generation: u64,
    lifetime: Arc<()>,
    placement: Placement,
    disk: Disk,
    directory: PathBuf,
    applied: RwLock<Image>,
    /// The voters every operator recovery this copy applied in this
    /// process fenced (`decisions::recovery_excludes`), with the revision
    /// each recovery installed. A recovery still staged in the image, or in
    /// the WAL a reopened copy replays, counts too; one compacted away
    /// before a restart is covered by the catalog's fences and by
    /// certification.
    excluded: RwLock<BTreeMap<uuid::Uuid, u64>>,
    snapshot: Mutex<Option<ActiveSnapshot>>,
    wire: Mutex<BTreeMap<String, Weak<[u8; 32]>>>,
    publishing: tokio::sync::Mutex<()>,
    healthy: AtomicBool,
    stopped: AtomicBool,
    published: watch::Sender<Option<LogId>>,
    changed: watch::Sender<()>,
    /// The last index and time of this leader's recent durable application
    /// appends, oldest first, which time the replication commit stage.
    durable: Mutex<VecDeque<(u64, std::time::Instant)>>,
    #[cfg(test)]
    snapshot_paused: watch::Sender<bool>,
}

/// Durable appends remembered for the replication stage timer. Older ones
/// are forgotten, so a stream that never applies holds a bounded queue.
const TIMED_APPENDS: usize = 256;

#[derive(Clone)]
struct ActiveSnapshot {
    meta: SnapshotMeta,
    selected: Selected,
    image: Image,
    dependencies: index::Dependencies,
}

/// What a closed replica keeps instead of its state machine: the segments
/// its selected snapshot and applied records lie in, a hold on its
/// standalone objects (index pages, entries from before segments), its
/// lifetime and its finalized configuration. Reopening loads the image
/// again from the selected snapshot and the WAL suffix, which pins itself.
pub(in crate::stream::consensus) struct Pin {
    pub selected: Option<Selected>,
    pub finalized: Option<Configuration>,
    pub generation: u64,
    _segments: Vec<Arc<super::objects::Segment>>,
    _files: super::objects::Hold,
    _lifetime: Arc<()>,
}

impl Pin {
    pub fn lifetime(&self) -> Weak<()> {
        Arc::downgrade(&self._lifetime)
    }

    /// The segments the pin keeps.
    pub fn segments(&self) -> impl Iterator<Item = u64> + '_ {
        self._segments.iter().map(|segment| segment.id())
    }

    /// Makes the pin durable in the replica's directory, so a restart keeps
    /// the copy parked without loading its image. The mark is an N format:
    /// before the cluster version is finalized none is written, so an N-1
    /// keeper never meets one and a later N never trusts one an N-1 outran.
    /// The copy then reopens at restart, as N-1 does.
    pub fn persist(&self, disk: &Disk, stream: StreamId) -> io::Result<()> {
        if !disk.write_version_allows(crate::stream::consensus::CLUSTER_VERSION_V2) {
            return Ok(());
        }
        // Segments that slices of the selected snapshot left stay named
        // until a rebuilt snapshot is selected.
        let mut segments = self.segments().collect::<Vec<_>>();
        segments.extend(disk.objects.moved_segments(stream));
        segments.sort_unstable();
        segments.dedup();
        let mark = Mark {
            selected: self.selected,
            finalized: self.finalized,
            segments,
        };
        let mut body = PARK_MARK.to_vec();
        options()
            .with_limit(MAX_MARK_BYTES)
            .serialize_into(&mut body, &mark)
            .map_err(io::Error::other)?;
        body.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        let directory = ownership::directory(&disk.path, stream, self.generation);
        let temporary = directory.join(format!("{PARK_FILE}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .open(&temporary)?;
        file.write_all(&body)?;
        sync_file(&file)?;
        fs::rename(&temporary, directory.join(PARK_FILE))?;
        sync_directory(&directory)
    }

    /// The pin a restart restores from the park mark of `stream`'s current
    /// copy. `None` when there is no mark, or the mark was taken for another
    /// selected snapshot than the one the WAL names: the copy then reopens
    /// as usual. A mark for the selected snapshot names every segment its
    /// records lie in; the WAL suffix pins itself.
    pub fn restore(disk: &Disk, stream: StreamId) -> io::Result<Option<Self>> {
        let Some(generation) = disk
            .ownership(stream)
            .and_then(|ownership| ownership.generation())
        else {
            return Ok(None);
        };
        let current = disk.log(stream, |log| log.snapshot);
        let Some(mark) = matching_park_mark(&disk.path, stream, generation, current)? else {
            return Ok(None);
        };
        let files = disk.objects.hold(stream);
        let segments = mark
            .segments
            .into_iter()
            .map(|id| disk.objects.segment(id))
            .collect::<io::Result<_>>()?;
        Ok(Some(Self {
            selected: mark.selected,
            finalized: mark.finalized,
            generation,
            _segments: segments,
            _files: files,
            _lifetime: Arc::new(()),
        }))
    }

    /// Removes the park mark of copy `generation` of `stream`, if any.
    pub fn forget(disk: &Disk, stream: StreamId, generation: u64) -> io::Result<()> {
        let directory = ownership::directory(&disk.path, stream, generation);
        match fs::remove_file(directory.join(PARK_FILE)) {
            Ok(()) => sync_directory(&directory),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

const PARK_FILE: &str = "parked";
const PARK_MARK: &[u8; 8] = b"LKRPRK01";
const MAX_MARK_BYTES: u64 = 1024 * 1024;

/// A parked copy's pin on disk.
#[derive(Serialize, Deserialize)]
struct Mark {
    selected: Option<Selected>,
    finalized: Option<Configuration>,
    segments: Vec<u64>,
}

fn matching_park_mark(
    root: &Path,
    stream: StreamId,
    generation: u64,
    current: Option<Selected>,
) -> io::Result<Option<Mark>> {
    let path = ownership::directory(root, stream, generation).join(PARK_FILE);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let (body, crc) = bytes
        .split_last_chunk::<4>()
        .ok_or_else(|| invalid("short park mark"))?;
    if crc32fast::hash(body) != u32::from_le_bytes(*crc) || !body.starts_with(PARK_MARK) {
        return Err(invalid("park mark failed its checksum"));
    }
    let mark: Mark = options()
        .with_limit(MAX_MARK_BYTES)
        .deserialize(&body[PARK_MARK.len()..])
        .map_err(io::Error::other)?;
    let matches = match (mark.selected, current) {
        (None, None) => true,
        (Some(mark), Some(current)) => {
            mark.log_id == current.log_id && mark.digest == current.digest
        }
        _ => false,
    };
    Ok(matches.then_some(mark))
}

pub(super) fn is_parked(
    root: &Path,
    stream: StreamId,
    generation: u64,
    current: Option<Selected>,
    objects: &super::objects::Objects,
) -> bool {
    matching_park_mark(root, stream, generation, current).is_ok_and(|mark| {
        mark.is_some_and(|mark| mark.segments.iter().all(|&id| objects.segment(id).is_ok()))
    })
}

/// Captures an applied state before handing snapshot work to a background task.
pub(in crate::stream::consensus) struct Builder {
    inner: Arc<Inner>,
    image: Image,
}

impl StateMachine {
    pub fn durable_tip(&self) -> Option<LogId> {
        self.inner.disk.log(self.inner.genesis.stream, |log| {
            log.entries
                .last_key_value()
                .map(|(_, entry)| entry.log_id)
                .or(log.purged)
        })
    }

    pub fn selected_checkpoint(
        &self,
    ) -> crate::stream::consensus::legacy::Result<Option<crate::stream::consensus::legacy::CheckpointReceipt>> {
        self.inner.applied.read().state.selected_checkpoint()
    }

    pub fn checkpoint_custody(
        &self,
    ) -> crate::stream::consensus::legacy::Result<Option<crate::stream::consensus::legacy::CheckpointCustody>> {
        self.inner.applied.read().state.checkpoint_custody()
    }

    pub fn reserve_command(
        &self,
        command: &Command,
        ticket: uuid::Uuid,
        slots: usize,
    ) -> Result<super::space::Reservation, super::space::Admission> {
        use super::space::{Admission, WAL_METADATA_BYTES};
        let bytes = bincode::serialized_size(command).map_err(|_| Admission::Space)?;
        let disk = &self.inner.disk;
        let scope = self.inner.genesis.stream;
        disk.space.ordinary_slot(
            scope,
            ticket,
            slots,
            bytes.saturating_add(WAL_METADATA_BYTES),
            || disk.log(scope, |log| log.entries.len()),
        )
    }

    pub fn covered(&self) -> Option<LogId> {
        *self.inner.published.borrow()
    }

    pub fn suffix_len(&self) -> usize {
        self.inner
            .disk
            .log(self.inner.genesis.stream, |log| log.entries.len())
    }

    pub fn metrics(&self) -> &Arc<super::super::metrics::Metrics> {
        &self.inner.disk.metrics
    }

    /// Notes that this leader's own application append through `index`
    /// became durable now.
    pub fn appended(&self, index: u64) {
        let mut durable = self.inner.durable.lock();
        if durable.len() >= TIMED_APPENDS {
            durable.pop_front();
        }
        durable.push_back((index, std::time::Instant::now()));
    }

    /// Forgets timed appends from `index` on, which a truncation removed.
    pub fn truncated(&self, index: u64) {
        self.inner.durable.lock().retain(|(last, _)| *last < index);
    }

    pub fn retained_stats(&self) -> (u64, u64) {
        self.inner.applied.read().state.retained_stats()
    }

    pub fn is_deleted(&self) -> bool {
        self.inner.applied.read().state.is_deleted()
    }

    pub async fn open(disk: &Disk, genesis: Genesis, placement: Placement) -> io::Result<Self> {
        let root = disk.path.clone();
        let generation = disk
            .ownership(genesis.stream)
            .and_then(|owner| owner.generation())
            .ok_or_else(|| invalid("replica is detached"))?;
        let (purged, selected) = disk.log(genesis.stream, |log| (log.purged, log.snapshot));
        let disk = disk.clone();
        tokio::task::spawn_blocking(move || {
            let directory =
                crate::stream::consensus::ownership::directory(&root, genesis.stream, generation);
            fs::create_dir_all(&directory)?;
            sync_directory(&root)?;
            let (snapshot, applied) = if let Some(selected) = selected {
                let (meta, image, dependencies) = read_selected(
                    File::open(selected.path(&directory))?,
                    &directory,
                    &genesis,
                    selected,
                    &disk.objects,
                )?;
                image.verify_placement(&placement, &genesis)?;
                (
                    Some(ActiveSnapshot {
                        meta,
                        selected,
                        image: image.clone(),
                        dependencies,
                    }),
                    image,
                )
            } else {
                (None, Image::new(&genesis))
            };
            if purged.is_some_and(|purged| {
                applied.applied.is_none_or(|id| {
                    id < purged
                        || id.index < purged.index
                        || (id.index == purged.index && id != purged)
                })
            }) {
                return Err(invalid("purged log lacks a durable snapshot"));
            }
            for item in fs::read_dir(&directory)? {
                let item = item?;
                if !item.file_name().to_str().is_some_and(|name| {
                    name.starts_with("incoming-")
                        || name.starts_with("building-")
                        || name.starts_with("outgoing-")
                        || (name.starts_with("snapshot-")
                            && snapshot.as_ref().is_none_or(|state| {
                                state.selected.path(&directory) != item.path()
                                    && !state.dependencies.legacy_files().iter().any(|digest| {
                                        Selected {
                                            digest: *digest,
                                            ..state.selected
                                        }
                                        .path(&directory)
                                            == item.path()
                                    })
                            }))
                }) {
                    continue;
                }
                match fs::remove_file(item.path()) {
                    Ok(()) => (),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
            let published =
                watch::channel(snapshot.as_ref().and_then(|active| active.meta.last_log_id)).0;
            Ok(Self {
                inner: Arc::new(Inner {
                    genesis,
                    generation,
                    lifetime: Arc::new(()),
                    placement,
                    disk,
                    directory,
                    applied: RwLock::new(applied),
                    excluded: RwLock::default(),
                    snapshot: Mutex::new(snapshot),
                    wire: Mutex::default(),
                    stopped: AtomicBool::new(false),
                    healthy: AtomicBool::new(true),
                    publishing: Default::default(),
                    published,
                    changed: watch::channel(()).0,
                    durable: Mutex::default(),
                    #[cfg(test)]
                    snapshot_paused: watch::channel(false).0,
                }),
            })
        })
        .await
        .map_err(io::Error::other)?
    }

    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Whether this state machine is still allocated, without keeping it.
    #[cfg(test)]
    pub fn downgrade(&self) -> Weak<impl Sized + use<>> {
        Arc::downgrade(&self.inner)
    }

    /// The pins that keep what reopening needs once this state machine is
    /// dropped. Taken after the group shut down, so no later snapshot or
    /// apply can depend on anything else.
    pub fn pin(&self) -> Pin {
        let files = self.inner.disk.objects.hold(self.inner.genesis.stream);
        let mut segments = BTreeMap::new();
        let snapshot = self.inner.snapshot.lock();
        let applied = self.inner.applied.read();
        let images = snapshot
            .as_ref()
            .map(|active| &active.image)
            .into_iter()
            .chain([&*applied]);
        for image in images {
            for payload in image.state.records() {
                if let Payload::Extent { object, .. } = payload
                    && let Some(segment) = object.segment()
                {
                    segments.entry(segment.id()).or_insert(segment);
                }
            }
        }
        Pin {
            selected: snapshot.as_ref().map(|active| active.selected),
            finalized: applied.configuration,
            generation: self.inner.generation,
            _segments: segments.into_values().collect(),
            _files: files,
            _lifetime: self.inner.lifetime.clone(),
        }
    }

    pub fn lifetime(&self) -> Weak<()> {
        Arc::downgrade(&self.inner.lifetime)
    }

    pub fn suspend(&self) {
        self.inner.suspend();
    }

    pub fn quarantine_corrupt(&self, reason: &str) {
        self.inner.quarantine_corrupt(reason);
    }

    pub fn is_quarantined(&self) -> bool {
        self.inner.disk.is_quarantined(self.inner.genesis.stream)
    }

    pub fn healthy(&self) -> bool {
        self.inner.disk.healthy()
            && self.inner.healthy.load(Ordering::Acquire)
            && self
                .inner
                .disk
                .current_generation(self.inner.genesis.stream)
                == Some(self.inner.generation)
    }

    pub(in crate::stream::consensus) fn with_authenticated_tree<R>(
        &self,
        read: impl FnOnce(&Tree) -> R,
    ) -> Option<R> {
        if !self.healthy() {
            return None;
        }
        self.inner.applied.read().authenticated.as_ref().map(read)
    }

    pub(in crate::stream::consensus) fn authenticated_tree(&self) -> Option<Tree> {
        self.with_authenticated_tree(Clone::clone)
    }

    /// The bytes of a subtree this replica's tree reaches, for a keeper
    /// receiving a snapshot of this stream.
    pub(in crate::stream::consensus) async fn read_subtree(&self, key: super::objects::Key) -> io::Result<Vec<u8>> {
        let size = self
            .with_authenticated_tree(Tree::size)
            .ok_or_else(|| invalid("replica holds no authenticated tree"))?;
        if !self.inner.disk.objects.reaches(key, self.inner.genesis.stream, size) {
            return Err(invalid("subtree is not in this replica's tree"));
        }
        let objects = self.inner.disk.objects.clone();
        blocking(move || objects.read_unpinned(key)).await
    }

    /// Reads the authenticated tree on a blocking thread, outside the
    /// applied lock. A stored page that fails its checksum quarantines the
    /// replica, as a corrupt retained record does.
    pub(in crate::stream::consensus) async fn read_authenticated<R: Send + 'static>(
        &self,
        read: impl FnOnce(&Tree) -> Result<R, ReadError> + Send + 'static,
    ) -> Option<Result<R, ReadError>> {
        let tree = self.authenticated_tree()?;
        let result = tokio::task::spawn_blocking(move || read(&tree)).await.ok()?;
        if let Err(ReadError::Page(error)) = &result {
            self.inner.fail(error);
        }
        Some(result)
    }

    pub fn head(&self) -> crate::stream::consensus::legacy::Result<Lsn> {
        if !self.healthy() {
            return Err(if self.is_quarantined() {
                JournalError::Corrupted
            } else {
                JournalError::Unavailable
            });
        }
        self.inner.applied.read().state.head()
    }

    pub fn recovery_fence(&self) -> crate::stream::consensus::legacy::Result<Option<RecoveryFence>> {
        self.head()?;
        self.inner.applied.read().state.recovery_fence()
    }

    /// The standing fence of a recorded recovery and the catalog's record
    /// of it, from the applied image.
    pub fn recorded_recovery(
        &self,
    ) -> crate::stream::consensus::legacy::Result<Option<(RecoveryFence, crate::stream::consensus::state::Recorded)>>
    {
        self.head()?;
        Ok(self.inner.applied.read().state.recorded_recovery())
    }

    /// The summary of the stream's operator recoveries, from the applied
    /// image.
    #[cfg(test)]
    pub fn recoveries(&self) -> Option<Recoveries> {
        self.inner.applied.read().state.recoveries()
    }

    pub async fn page(&self, from: Lsn, limit: usize) -> crate::stream::consensus::legacy::Result<Page> {
        if self.is_quarantined() {
            return Err(JournalError::Corrupted);
        }
        if !self.healthy() {
            return Err(JournalError::Unavailable);
        }
        let page = self.inner.applied.read().state.read(from, limit)?;
        let result = if page.needs_disk() {
            tokio::task::spawn_blocking(move || page.load())
                .await
                .map_err(io::Error::other)
                .and_then(|page| page)
        } else {
            page.load()
        };
        result.map_err(|error| {
            if self.inner.fail(&error) {
                JournalError::Corrupted
            } else {
                JournalError::Unavailable
            }
        })
    }

    /// Where a read from `from` must go when this replica dropped the
    /// record after offloading it.
    pub fn remote(&self, from: Lsn) -> Option<crate::stream::consensus::state::Remote> {
        self.inner.applied.read().state.remote(from)
    }

    pub fn offload_view(&self) -> Option<crate::stream::consensus::state::OffloadView> {
        self.inner.applied.read().state.offload_view()
    }

    /// The applied records from `from`, about `max_bytes` of them, loaded
    /// and checked, with the epoch runs that cover them.
    pub async fn offload_records(
        &self,
        from: Lsn,
        max_bytes: u64,
    ) -> io::Result<(
        Vec<crate::stream::consensus::offload::Record>,
        Vec<(Lsn, Epoch)>,
    )> {
        let (payloads, epochs) = self
            .inner
            .applied
            .read()
            .state
            .offload_records(from, max_bytes)
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        let inner = self.inner.clone();
        blocking(move || {
            let records = payloads
                .into_iter()
                .map(|(lsn, payload)| {
                    Ok(crate::stream::consensus::offload::Record {
                        lsn,
                        kind: payload.kind(),
                        bytes: payload.load()?,
                    })
                })
                .collect::<io::Result<Vec<_>>>();
            if let Err(error) = &records {
                inner.fail(error);
            }
            Ok((records?, epochs))
        })
        .await
    }

    pub fn waiting_bytes(&self, from: Lsn) -> u64 {
        self.inner.applied.read().state.waiting_bytes(from)
    }

    pub fn retention_floor(&self, bytes: u64) -> Lsn {
        self.inner.applied.read().state.retention_floor(bytes)
    }

    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.inner.changed.subscribe()
    }

    /// Starts receiving a snapshot whose authenticated subtrees, if any, are
    /// read from `subtrees`.
    pub async fn receive_snapshot(
        &self,
        digest: [u8; 32],
        meta: SnapshotMeta,
        subtrees: Arc<dyn SubtreeSource>,
    ) -> io::Result<Box<SnapshotFile>> {
        SnapshotFile::receive(
            &self.inner.directory,
            &self.inner.disk.space,
            self.inner.lifetime.clone(),
            self.inner.genesis.authenticated,
            digest,
            meta,
            subtrees,
        )
        .await
        .map(Box::new)
    }

    pub fn snapshot_digest(&self, meta: &SnapshotMeta) -> Option<[u8; 32]> {
        self.inner
            .wire
            .lock()
            .get(&meta.snapshot_id)
            .and_then(Weak::upgrade)
            .map(|digest| *digest)
    }

    pub async fn shutdown(&self) {
        // OpenRaft can return from shutdown with snapshot workers still running.
        // Exclude any late publication before releasing the keeper lock.
        let _publication = self.inner.publishing.lock().await;
        self.inner.stopped.store(true, Ordering::Relaxed);
    }

    pub async fn wait_for_snapshot(&self, through: LogId) -> io::Result<()> {
        // OpenRaft can enqueue a purge while a snapshot install still runs in
        // the state-machine worker. Only a published file can cover log removal.
        let mut published = self.inner.published.subscribe();
        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            published.wait_for(|snapshot| {
                snapshot
                    .is_some_and(|selected| selected.index > through.index || selected == through)
            }),
        )
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
        Ok(())
    }

    pub fn membership(&self) -> Membership {
        self.inner.applied.read().membership.clone()
    }

    pub fn placement(
        &self,
    ) -> crate::stream::consensus::legacy::Result<(Lsn, Configuration, Option<u64>, Membership)> {
        let image = self.inner.applied.read();
        Ok((
            image.state.head()?,
            image
                .configuration
                .ok_or(crate::stream::consensus::legacy::JournalError::Unavailable)?,
            image.previous_revision,
            image.membership.clone(),
        ))
    }

    /// What a timed original stage checks, read from one applied image.
    pub fn timed_view(&self, payload_len: usize) -> crate::stream::consensus::legacy::Result<TimedView> {
        if !self.healthy() {
            return Err(JournalError::Unavailable);
        }
        let image = self.inner.applied.read();
        Ok(TimedView {
            head: image.state.head()?,
            floor: image.state.retained_floor(),
            writer: image
                .state
                .writer()
                .map(|(fence, owner)| (fence, owner.to_owned())),
            configuration: image.configuration.ok_or(JournalError::Unavailable)?,
            changing: image.stage.is_some()
                || image.membership.membership().get_joint_config().len() > 1,
            fits: image
                .state
                .fits_timed(payload_len, self.inner.genesis.quota_bytes),
        })
    }

    /// Whether a writer of `epoch` appended exactly `payloads` from `at`:
    /// the last LSN when it did, `Conflict` when it did not, and
    /// `Unavailable` when this replica cannot tell. When the retained
    /// history misses the attempt but an operator recovery since `epoch`
    /// kept less than it, the attempt may have committed before that
    /// recovery erased it: `Recovered` with the lowest loss point once the
    /// cluster keeps the recovery summary durably, `Unavailable` before
    /// (`decisions::written_step`).
    pub async fn written(
        &self,
        epoch: crate::stream::consensus::legacy::Epoch,
        at: Lsn,
        payloads: Vec<bytes::Bytes>,
    ) -> crate::stream::consensus::legacy::Result<Lsn> {
        if !self.healthy() {
            return Err(JournalError::Unavailable);
        }
        let count = payloads.len() as u64;
        let durable = self
            .inner
            .disk
            .write_version_allows(crate::stream::consensus::CLUSTER_VERSION_RETRY_RECOVERY);
        let (lookup, head, mut summary, entries) = {
            let image = self.inner.applied.read();
            let summary = image.state.recoveries();
            // A standing recovery fence kept exactly the head.
            let summary = match image.state.recovery_fence()? {
                Some(fence) => Some(Recoveries::absorb(summary, fence.epoch, fence.head)),
                None => summary,
            };
            (
                image.state.written(epoch, at, payloads.len()),
                image.state.head()?,
                summary,
                // Below the level, a summary from before a restart may be
                // gone: the retained typed entries still tell.
                if durable {
                    Vec::new()
                } else {
                    image.state.retained_recovery_entries()
                },
            )
        };
        let records = match lookup {
            Ok(records) => Some(records),
            Err(JournalError::Conflict { .. }) => None,
            Err(error) => return Err(error),
        };
        let (matches, retained) = tokio::task::spawn_blocking(move || {
            let matches =
                match &records {
                    Some(records) => records.iter().zip(&payloads).try_fold(
                        true,
                        |same, (record, payload)| {
                            Ok::<_, io::Error>(
                                same && record.len() == payload.len() && record.load()? == *payload,
                            )
                        },
                    )?,
                    None => false,
                };
            let retained = entries
                .iter()
                .map(|record| {
                    crate::stream::consensus::legacy::RecoveryEntry::decode(&record.load()?)
                        .ok_or_else(|| invalid("retained recovery entry does not decode"))
                })
                .collect::<io::Result<Vec<_>>>()?;
            Ok::<_, io::Error>((matches, retained))
        })
        .await
        .map_err(|_| JournalError::Unavailable)?
        .map_err(|_| JournalError::Unavailable)?;
        if matches {
            return Ok(Lsn(at.0 + count - 1));
        }
        for entry in retained {
            summary = Some(Recoveries::absorb(
                summary,
                entry.fence.epoch,
                entry.loss_point,
            ));
        }
        let Some(last) = at.0.checked_add(count).and_then(|end| end.checked_sub(1)) else {
            return Err(JournalError::Conflict { head });
        };
        match crate::stream::consensus::decisions::written_step(
            true,
            summary.is_some(),
            summary.map_or(0, |summary| summary.epoch.0),
            summary.map_or(0, |summary| summary.loss_point.0),
            epoch.0,
            last,
            durable,
        ) {
            WrittenStep::Lookup => Err(JournalError::Conflict { head }),
            WrittenStep::Recovered => Err(JournalError::Recovered {
                head: summary.map_or(head, |summary| summary.loss_point),
            }),
            WrittenStep::Unavailable => Err(JournalError::Unavailable),
        }
    }

    pub fn timed_record(&self, at: Lsn) -> crate::stream::consensus::legacy::Result<TimedRecord> {
        if !self.healthy() {
            return Err(JournalError::Unavailable);
        }
        self.inner.applied.read().state.timed_record(at)
    }

    pub fn staged(&self, stage: &Stage) -> bool {
        self.inner.applied.read().stage.as_ref() == Some(stage)
    }

    pub fn staged_intent(&self, stage: &Stage) -> bool {
        let image = self.inner.applied.read();
        image.stage_intent && image.stage.as_ref() == Some(stage)
    }

    pub fn finalized(&self) -> Option<Configuration> {
        self.inner.applied.read().configuration
    }

    /// Whether an operator recovery this copy applied, or still holds
    /// staged, fenced `keeper` by identity (`decisions::excludes_sender`),
    /// and no later move named it again (`excludes_at`).
    pub fn recovery_excludes(&self, keeper: uuid::Uuid) -> bool {
        let staged = self.inner.applied.read().stage.as_ref().and_then(|stage| {
            recovery_fenced(stage)
                .contains(&keeper)
                .then(|| stage.source.saturating_add(1))
        });
        let applied = self.inner.excluded.read().get(&keeper).copied();
        staged
            .into_iter()
            .chain(applied)
            .any(|revision| self.excludes_at(keeper, revision))
    }

    /// Whether a recovery that installed `revision` and fenced `keeper`
    /// still fences it for this copy: no ordinary move the copy applied
    /// stages `keeper` again, and the copy finalized no later revision.
    pub fn excludes_at(&self, keeper: uuid::Uuid, revision: u64) -> bool {
        let image = self.inner.applied.read();
        crate::stream::consensus::decisions::exclusion_holds(
            true,
            image.stage.as_ref().is_some_and(|stage| {
                !stage.recovery() && stage.target.contains(&keeper) && stage.source >= revision
            }),
            image
                .configuration
                .map_or(0, |configuration| configuration.revision),
            revision,
        )
    }

    pub fn serves_applied_pages(&self, keeper: u128) -> bool {
        self.inner
            .applied
            .read()
            .membership
            .membership()
            .voter_ids()
            .any(|id| id == keeper)
    }

    pub fn active(&self) -> bool {
        self.healthy() && self.inner.disk.installed(self.inner.genesis.stream)
    }

    pub fn placement_proof(
        &self,
    ) -> crate::stream::consensus::legacy::Result<crate::stream::consensus::network::Proof> {
        let image = self.inner.applied.read();
        let configuration = image.configuration.ok_or(JournalError::Unavailable)?;
        let joint = image
            .membership
            .membership()
            .get_joint_config()
            .get(1)
            .map(|target| {
                let target = target.iter().copied().map(uuid::Uuid::from_u128);
                Voters::new(&target.collect::<Vec<_>>()).expect("checked joint roster")
            });
        Ok(crate::stream::consensus::network::Proof {
            genesis: self.inner.genesis.clone(),
            configuration,
            joint,
            stage: image.stage.clone(),
        })
    }

    #[cfg(test)]
    pub fn snapshot_path(&self) -> Option<PathBuf> {
        self.inner
            .snapshot
            .lock()
            .as_ref()
            .map(|active| active.selected.path(&self.inner.directory))
    }

    /// The file holding the first retained record, and where in it the
    /// record's last byte sits.
    #[cfg(test)]
    pub fn payload_path(&self) -> Option<(PathBuf, u64)> {
        match self.inner.applied.read().state.records().next()? {
            Payload::Extent {
                object,
                offset,
                len,
                ..
            } => Some((
                object.path().to_owned(),
                object.position() + offset + u64::from(*len) - 1,
            )),
            Payload::Snapshot { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn pause_snapshots(&self, pause: bool) {
        self.inner.snapshot_paused.send_replace(pause);
    }

    #[cfg(test)]
    pub fn suffix_slots(&self) -> usize {
        self.inner
            .disk
            .log(self.inner.genesis.stream, |log| log.entries.len())
    }

    #[cfg(test)]
    pub fn occupy_transfers(&self) -> Box<dyn std::any::Any + Send> {
        let mut transfers = Vec::new();
        while let Ok(mut transfer) = self
            .inner
            .disk
            .space
            .transfer(self.inner.genesis.authenticated)
        {
            transfer.grow(64 * 1024).unwrap();
            transfers.push(transfer);
        }
        assert_eq!(transfers.len(), 4);
        Box::new(transfers)
    }

    #[cfg(test)]
    pub fn applied(&self) -> Option<LogId> {
        self.inner.applied.read().applied
    }

    /// The epochs this replica knows its retained records were written under.
    #[cfg(test)]
    pub fn epoch_runs(&self) -> EpochRuns {
        self.inner.applied.read().state.epoch_runs()
    }
}

impl RaftStateMachine<RaftTypes> for StateMachine {
    type SnapshotData = Box<SnapshotFile>;
    type SnapshotBuilder = Builder;

    async fn applied_state(&mut self) -> io::Result<(Option<LogId>, Membership)> {
        let image = self.inner.applied.read();
        Ok((image.applied, image.membership.clone()))
    }

    async fn apply<S>(&mut self, entries: S) -> io::Result<()>
    where
        S: futures::Stream<Item = io::Result<EntryResponder<RaftTypes>>> + Unpin + OptionalSend,
    {
        let (entries, responders): (Vec<_>, Vec<_>) =
            entries.try_collect::<Vec<_>>().await?.into_iter().unzip();
        // A leader can learn an entry is committed from its followers before
        // its own write of it lands. Applying reads the entry's WAL segment.
        if let Some(last) = entries.last() {
            self.inner
                .disk
                .inflight(self.inner.genesis.stream)
                .durable_through(last.log_id.index)
                .await?;
        }
        let started = std::time::Instant::now();
        let last = entries.last().map(|entry| entry.log_id.index);
        let may_read_snapshot = self.head().is_ok_and(|head| entries.iter().any(|entry| {
            matches!(&entry.payload, EntryPayload::Normal(command) if command.record_position().is_some_and(|at| at <= head))
        }));
        let outcomes = if may_read_snapshot {
            let inner = self.inner.clone();
            tokio::task::spawn_blocking(move || inner.apply(entries))
                .await
                .map_err(io::Error::other)
                .and_then(|outcomes| outcomes)
        } else {
            self.inner.apply(entries)
        };
        let outcomes = outcomes.inspect_err(|error| {
            self.inner.fail(error);
        })?;
        let metrics = &self.inner.disk.metrics;
        metrics.commit_stage_apply.observe(started.elapsed());
        if let Some(last) = last {
            let mut durable = self.inner.durable.lock();
            while let Some(&(index, at)) = durable.front()
                && index <= last
            {
                durable.pop_front();
                metrics
                    .commit_stage_replication
                    .observe(started.saturating_duration_since(at));
            }
        }
        let revision = self
            .inner
            .applied
            .read()
            .configuration
            .map_or(0, |configuration| configuration.revision);
        let scope = self.inner.genesis.stream;
        let disk = &self.inner.disk;
        if disk
            .ownership(scope)
            .is_some_and(|owner| owner.high_water() < revision)
        {
            disk.maintenance(Record::Ownership(
                scope,
                crate::stream::consensus::ownership::Change::Observe {
                    revision,
                    generation: self.inner.generation,
                },
            ))
            .await?;
        }
        for (responder, outcome) in responders.into_iter().zip(outcomes) {
            if let Some(responder) = responder {
                responder.send(outcome);
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        Builder {
            inner: self.inner.clone(),
            image: self.inner.applied.read().clone(),
        }
    }

    async fn install_snapshot(
        &mut self,
        meta: &openraft::type_config::alias::SnapshotMetaOf<RaftTypes>,
        snapshot: Box<SnapshotFile>,
    ) -> io::Result<()> {
        let inner = self.inner.clone();
        let source = inner.clone();
        let expected = meta.clone();
        let transferred = snapshot.meta().clone();
        let (file, temporary, digest, subtrees) = snapshot.received().await?;
        let objects = inner.disk.objects.clone();
        let booked = Arc::new(Mutex::new(Vec::new()));
        let (meta, image, selected, temporary, tree) = blocking(move || {
            let (stored, image, tree) = read_image(
                file.try_clone()?,
                &source.genesis,
                digest,
                MAX_RETAINED_WITH_HEADROOM as u64,
                &objects,
            )?;
            if stored != transferred || stored.raft() != expected {
                return Err(invalid("snapshot metadata does not match its body"));
            }
            image.verify_placement(&source.placement, &source.genesis)?;
            let selected = prepare_selection(file, &stored)?;
            if selected.digest != digest {
                return Err(invalid(
                    "incoming snapshot differs from the authenticated source selection",
                ));
            }
            Ok((stored, image, selected, temporary, tree))
        })
        .await?;
        if let Some(received) = &image.authenticated {
            let subtrees = subtrees
                .ok_or_else(|| invalid("transferred authenticated image has no subtree source"))?;
            let trusted = inner
                .snapshot
                .lock()
                .as_ref()
                .and_then(|active| active.image.authenticated.as_ref().map(Tree::size))
                .unwrap_or(0);
            // Fetched subtrees are booked before each is written and stay
            // booked until selection, after which the filesystem accounts
            // for them, as a build's are.
            let space = inner.disk.space.clone();
            let admit: Arc<dyn Fn(u64) -> io::Result<()> + Send + Sync> = {
                let booked = booked.clone();
                Arc::new(move |bytes| {
                    booked.lock().push(space.reserve_authentication(bytes)?);
                    Ok(())
                })
            };
            authenticated::fetch(&inner.disk.objects, received, trusted, subtrees, admit).await?;
            let objects = inner.disk.objects.clone();
            blocking(move || objects.publish_files()).await?;
        }
        let _publish = inner.publishing.lock().await;
        // An installed image carries its records in its own file.
        let moved = inner.disk.objects.last_move(inner.genesis.stream);
        if inner.applied.read().applied > meta.last_log_id {
            return Err(invalid("snapshot would roll back applied state"));
        }
        inner.select(&temporary.path, selected, true).await?;
        drop(booked);
        #[cfg(test)]
        if let Some(trace) = &inner.disk.trace {
            trace.event(
                "InstallSnapshot",
                inner.genesis.stream,
                super::super::trace::cut(meta.last_log_id),
            );
        }
        *inner.applied.write() = image.clone();
        inner.installed(ActiveSnapshot {
            meta,
            selected,
            image,
            dependencies: index::Dependencies::legacy(selected.digest, tree),
        });
        if let Some(moved) = moved {
            inner
                .disk
                .objects
                .release_moved(inner.genesis.stream, moved);
        }
        inner.changed.send_replace(());
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> io::Result<Option<Snapshot>> {
        Ok(self.inner.current_snapshot())
    }
}

impl Inner {
    fn suspend(&self) {
        self.healthy.store(false, Ordering::Release);
        self.changed.send_replace(());
    }

    fn quarantine_corrupt(&self, reason: &str) {
        self.disk.quarantine_stream(self.genesis.stream, reason);
        self.healthy.store(false, Ordering::Release);
        self.changed.send_replace(());
    }

    /// Takes the replica out of service after `error`. Only data that fails
    /// its checksum or does not decode (`InvalidData`) quarantines it
    /// durably; another error, such as a failed read, only suspends it until
    /// it reopens. Whether it was quarantined.
    fn fail(&self, error: &io::Error) -> bool {
        if error.kind() == io::ErrorKind::InvalidData {
            self.quarantine_corrupt(&error.to_string());
            true
        } else {
            self.suspend();
            false
        }
    }

    async fn select(&self, temporary: &Path, selected: Selected, incoming: bool) -> io::Result<()> {
        self.ensure_running()?;
        let directory = self.directory.clone();
        let temporary = temporary.to_path_buf();
        blocking(move || {
            fs::rename(temporary, selected.path(&directory))?;
            sync_directory(&directory)
        })
        .await?;
        let record = Record::Owned(
            self.generation,
            Box::new(Record::Snapshot(self.genesis.stream, selected)),
        );
        if incoming {
            self.disk.maintenance(record).await
        } else {
            self.disk.covered(record).await
        }
    }

    fn installed(&self, active: ActiveSnapshot) {
        let selected = active.selected;
        let keep = active.dependencies.legacy_files().clone();
        let previous = self.snapshot.lock().replace(active);
        self.published.send_replace(Some(selected.log_id));
        if let Some(previous) = previous {
            let mut old = previous.dependencies.legacy_files().clone();
            old.insert(previous.selected.digest);
            for digest in old
                .into_iter()
                .filter(|digest| *digest != selected.digest && !keep.contains(digest))
            {
                // An older read or transfer may still pin the inode. Unlink
                // only removes its name and available_space counts that pin.
                let path = Selected { digest, ..selected }.path(&self.directory);
                tokio::task::spawn_blocking(move || {
                    let _ = fs::remove_file(path);
                });
            }
        }
    }

    fn current_snapshot(self: &Arc<Self>) -> Option<Snapshot> {
        let active = self.snapshot.lock().clone()?;
        let meta = active.meta.clone();
        let inner = self.clone();
        let snapshot = SnapshotFile::send(meta.clone(), move || {
            let mut transfer = inner.disk.space.transfer(inner.genesis.authenticated)?;
            // An N-1 receiver reads only `LKRIMG03`: carry the epoch runs
            // once the cluster version is finalized.
            let with_epochs = inner
                .disk
                .write_version_allows(crate::stream::consensus::CLUSTER_VERSION_V2);
            let with_recoveries = inner
                .disk
                .write_version_allows(crate::stream::consensus::CLUSTER_VERSION_RETRY_RECOVERY);
            let epochs = with_epochs.then(|| active.image.state.epoch_runs());
            let frontier = active
                .image
                .authenticated
                .as_ref()
                .map(authenticated::frontier)
                .transpose()?;
            let metadata = options()
                .serialized_size(&(&inner.genesis, &active.meta, &active.image))
                .and_then(|size| match &epochs {
                    Some(epochs) => Ok(size + options().serialized_size(epochs)?),
                    None => Ok(size),
                })
                .and_then(|size| {
                    Ok(size
                        + options().serialized_size(&active.image.state.offload())?
                        + options().serialized_size(&active.image.state.recorded())?
                        + options().serialized_size(
                            &active.image.state.checkpoint_custody().ok().flatten(),
                        )?
                        + options().serialized_size(&active.image.state.recoveries())?
                        + options().serialized_size(&frontier)?)
                })
                .map_err(io::Error::other)?;
            transfer.grow(
                active
                    .image
                    .state
                    .snapshot_bytes()
                    .saturating_add(metadata)
                    .saturating_add(HEADER_BYTES),
            )?;
            let path = inner
                .directory
                .join(format!("outgoing-{}", uuid::Uuid::new_v4()));
            let mut temporary = Temporary {
                path,
                transfer,
                _pin: Some(inner.lifetime.clone()),
            };
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .read(true)
                .open(&temporary.path)?;
            write_image(
                &mut file,
                &inner.genesis,
                &active.meta,
                &active.image,
                with_epochs,
                with_recoveries,
                |reason| inner.quarantine_corrupt(reason),
            )?;
            temporary.transfer.account(&file.metadata()?);
            file.rewind()?;
            let digest = sha256(&file)?;
            file.rewind()?;
            let digest = {
                let mut wire = inner.wire.lock();
                wire.retain(|_, digest| digest.strong_count() != 0);
                // A finalization between two builds of the same image changes
                // its format and so its bytes: share only an equal digest.
                let digest = wire
                    .get(&active.meta.snapshot_id)
                    .and_then(Weak::upgrade)
                    .filter(|shared| **shared == digest)
                    .unwrap_or_else(|| Arc::new(digest));
                wire.insert(active.meta.snapshot_id.clone(), Arc::downgrade(&digest));
                digest
            };
            Ok(WireFile {
                file: tokio::fs::File::from_std(file),
                temporary,
                digest: Some(digest),
                _source: Some(Box::new(active)),
            })
        });
        Some(openraft::Snapshot {
            meta: meta.raft(),
            snapshot: Box::new(snapshot),
        })
    }

    fn ensure_running(&self) -> io::Result<()> {
        if self.stopped.load(Ordering::Relaxed) {
            Err(io::Error::other("snapshot publication stopped"))
        } else {
            Ok(())
        }
    }

    /// Records the voters an applied recovery fenced by identity, with the
    /// revision it installed, unless the recovery was refused.
    fn exclude_applied(&self, outcome: &Outcome, fenced: Vec<uuid::Uuid>, revision: u64) {
        if matches!(outcome, Outcome::Refused(_)) {
            return;
        }
        let mut excluded = self.excluded.write();
        for keeper in fenced {
            let floor = excluded.entry(keeper).or_default();
            *floor = (*floor).max(revision);
        }
    }

    fn apply(&self, entries: Vec<Entry>) -> io::Result<Vec<Outcome>> {
        let mut image = self.applied.write();
        let mut outcomes = Vec::with_capacity(entries.len());
        for entry in entries {
            #[cfg(test)]
            let observation = self.disk.trace.as_ref().map(|_| {
                let command = match &entry.payload {
                    EntryPayload::Normal(command) => Some(command.body()),
                    _ => None,
                };
                let catalog = match command {
                    Some(Command::Append { at, payload, .. })
                        if self.genesis.stream == super::super::CATALOG_STREAM =>
                    {
                        super::super::keeper::trace_catalog_change(payload)
                            .map(|change| super::super::trace::catalog(&change, at.0))
                    }
                    _ => None,
                };
                let offload = match command {
                    Some(Command::Offloaded {
                        lineage, through, ..
                    }) => Some((*lineage, through.0, image.state.offload_view())),
                    _ => None,
                };
                let marker = match command {
                    Some(Command::RecoveryEntry { at, entry, .. }) => {
                        crate::stream::consensus::legacy::RecoveryEntry::decode(entry).map(|marker| {
                            serde_json::json!({
                                "at": at.0, "fenceHead": marker.fence.head.0,
                                "epoch": marker.configuration_epoch, "loss": marker.loss_point.0,
                            })
                        })
                    }
                    _ => None,
                };
                (
                    serde_json::json!({
                        "entry": super::super::trace::entry(entry.log_id, &entry.payload),
                        "previous": super::super::trace::cut(image.applied),
                    }),
                    catalog,
                    offload,
                    marker,
                )
            });
            let outcome = match entry.payload {
                EntryPayload::Blank => Outcome::Unit,
                EntryPayload::Normal(command) => match command.into_body() {
                    Command::Stage(stage) => {
                        image.stage(stage, &self.genesis, &self.placement, false)
                    }
                    Command::StageOwned(stage) => {
                        image.stage(stage, &self.genesis, &self.placement, true)
                    }
                    Command::Recover(stage) => {
                        let fenced = recovery_fenced(&stage);
                        let revision = stage.source.saturating_add(1);
                        let outcome = image.recover(stage, None, &self.genesis, &self.placement);
                        self.exclude_applied(&outcome, fenced, revision);
                        outcome
                    }
                    Command::RecoverRecorded {
                        stage,
                        record,
                        exact,
                    } => {
                        let fenced = recovery_fenced(&stage);
                        let revision = stage.source.saturating_add(1);
                        let outcome = image.recover(
                            stage,
                            Some(crate::stream::consensus::state::Recorded { record, exact }),
                            &self.genesis,
                            &self.placement,
                        );
                        self.exclude_applied(&outcome, fenced, revision);
                        outcome
                    }
                    Command::Admitted(..) => return Err(invalid("nested application ticket")),
                    command => {
                        let segment = self
                            .disk
                            .log(self.genesis.stream, |log| {
                                let stored = log.entries.get(&entry.log_id.index)?;
                                if stored.log_id != entry.log_id {
                                    return None;
                                }
                                log.segments.get(&stored.log_id.index).cloned()
                            })
                            .ok_or_else(|| invalid("applied command has no durable WAL segment"))?;
                        image.apply_application(command, &self.genesis, segment)?
                    }
                },
                EntryPayload::Membership(membership) => {
                    image.verify_transition(&membership, &self.placement, &self.genesis)?;
                    if let [voters] = membership.get_joint_config().as_slice() {
                        let voters = voters
                            .iter()
                            .copied()
                            .map(uuid::Uuid::from_u128)
                            .collect::<Vec<_>>();
                        let voters = Voters::new(&voters)
                            .filter(|voters| self.genesis.admits_voter_width(*voters))
                            .ok_or_else(|| invalid("invalid finalized voter configuration"))?;
                        if image
                            .configuration
                            .is_none_or(|current| current.voters != voters)
                        {
                            image.previous_revision =
                                image.configuration.map(|current| current.revision);
                            let revision = if image.stage_intent {
                                image
                                    .stage
                                    .as_ref()
                                    .and_then(|stage| stage.source.checked_add(1))
                                    .ok_or_else(|| {
                                        invalid("finalized move lacks its target revision")
                                    })?
                            } else {
                                entry.log_id.index
                            };
                            image.stage = None;
                            image.stage_intent = false;
                            image.configuration = Some(Configuration { revision, voters });
                        }
                    }
                    image.membership = Membership::new(Some(entry.log_id), membership);
                    Outcome::Unit
                }
            };
            image.applied = Some(entry.log_id);
            #[cfg(test)]
            if let (Some(trace), Some((entry, catalog, offload, marker))) =
                (&self.disk.trace, observation)
            {
                let stream = self.genesis.stream;
                let mut events = vec![super::super::trace::event("Apply", stream, entry)];
                if matches!(&outcome, Outcome::At(_)) {
                    events.extend(catalog);
                    if let (Some((lineage, requested, Some(before))), Some(after)) =
                        (offload, image.state.offload_view())
                    {
                        events.push(super::super::trace::event("Offload", stream, serde_json::json!({
                            "lineage": lineage, "requested": requested,
                            "beforeLineage": before.offload.lineage, "afterLineage": after.offload.lineage,
                            "beforeThrough": before.offload.through.0, "afterThrough": after.offload.through.0,
                            "head": before.head.0, "floor": after.logical_floor.0, "localFloor": after.local_floor.0,
                        })));
                    }
                    if let Some(marker) = marker {
                        events.push(super::super::trace::event("RecoveryMarker", stream, marker));
                    }
                }
                trace.batch(events);
            }
            outcomes.push(outcome);
        }
        drop(image);
        self.changed.send_replace(());
        Ok(outcomes)
    }
}

impl RaftSnapshotBuilder<RaftTypes> for Builder {
    type SnapshotData = Box<SnapshotFile>;

    async fn build_snapshot(&mut self) -> io::Result<Snapshot> {
        #[cfg(test)]
        {
            let mut paused = self.inner.snapshot_paused.subscribe();
            paused.wait_for(|paused| !*paused).await.unwrap();
        }
        let inner = self.inner.clone();
        let source = inner.clone();
        let image = self.image.clone();
        let meta = SnapshotMeta {
            last_log_id: image.applied,
            last_membership: image.membership.clone(),
            snapshot_id: if image.stage_intent {
                format!("{STAGED_IMAGE}{}", uuid::Uuid::new_v4())
            } else {
                uuid::Uuid::new_v4().to_string()
            },
        };
        let _publish = inner.publishing.lock().await;
        let previous = inner.snapshot.lock().clone();
        // Slices this stream's selected snapshot names may have moved. A
        // rebuild then writes every page again, which the scratch for a
        // full page set covers, so the new snapshot names only their new
        // copies and the segments they left can go.
        let moved = inner.disk.objects.last_move(inner.genesis.stream);
        if moved.is_none()
            && previous
                .as_ref()
                .is_some_and(|prior| prior.meta.last_log_id >= meta.last_log_id)
        {
            return inner
                .current_snapshot()
                .ok_or_else(|| invalid("selected image disappeared"));
        }
        let previous = match previous {
            Some(prior) if moved.is_none() => prior.dependencies,
            _ => index::Dependencies::default(),
        };
        // Epoch runs in the root are an N format: until the cluster version
        // is finalized the root stays `LKRIDX01`, which N-1 opens.
        let with_epochs = inner
            .disk
            .write_version_allows(crate::stream::consensus::CLUSTER_VERSION_V2);
        // The recovery summary in the root is an N format too
        // (`CLUSTER_VERSION_RETRY_RECOVERY`).
        let with_recoveries = inner
            .disk
            .write_version_allows(crate::stream::consensus::CLUSTER_VERSION_RETRY_RECOVERY);
        let scratch = inner.disk.space.scratch(index::SCRATCH).await?;
        let authentication = index::authentication_reservation(&image);
        let authentication_reservation = (authentication > 0)
            .then(|| inner.disk.space.reserve_authentication(authentication))
            .transpose()?;
        let temporary = inner
            .directory
            .join(format!("building-{}", meta.snapshot_id));
        let target = temporary.clone();
        let mut image = image;
        let (active, scratch) = blocking(move || {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&target)?;
            let dependencies = index::build(
                &mut file,
                &source.disk.objects,
                &source.genesis,
                &meta,
                &mut image,
                &previous,
                with_epochs,
                with_recoveries,
            )?;
            let selected = prepare_selection(file, &meta)?;
            Ok((
                ActiveSnapshot {
                    meta,
                    selected,
                    image,
                    dependencies,
                },
                scratch,
            ))
        })
        .await?;
        let (reserved, _worker) = scratch;
        // Synced objects are now accounted by the filesystem. Keep the
        // serialized worker until selection, but do not book them twice.
        drop((reserved, authentication_reservation));
        inner.select(&temporary, active.selected, false).await?;
        #[cfg(test)]
        if let Some(trace) = &inner.disk.trace {
            trace.event(
                "BuildSnapshot",
                inner.genesis.stream,
                super::super::trace::cut(active.meta.last_log_id),
            );
        }
        if let (Some(tree), Some(built)) = (
            &mut inner.applied.write().authenticated,
            &active.image.authenticated,
        ) {
            tree.adopt(built);
        }
        inner.installed(active);
        if let Some(moved) = moved {
            inner
                .disk
                .objects
                .release_moved(inner.genesis.stream, moved);
        }
        crate::stream::consensus::metrics::count(&inner.disk.metrics.snapshots_built);
        inner
            .current_snapshot()
            .ok_or_else(|| invalid("built image disappeared"))
    }
}

fn prepare_selection(mut file: File, meta: &SnapshotMeta) -> io::Result<Selected> {
    let log_id = meta
        .last_log_id
        .ok_or_else(|| invalid("snapshot has no included log"))?;
    file.rewind()?;
    let digest = sha256(&file)?;
    sync_file(&file)?;
    Ok(Selected { log_id, digest })
}

fn read_selected(
    mut file: File,
    directory: &Path,
    genesis: &Genesis,
    selected: Selected,
    objects: &super::objects::Objects,
) -> io::Result<(SnapshotMeta, Image, index::Dependencies)> {
    if sha256(&file)? != selected.digest {
        return Err(invalid("snapshot does not match trusted WAL evidence"));
    }
    file.rewind()?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic)?;
    file.rewind()?;
    if index::indexed(&magic) {
        return index::open(file, directory, selected, genesis, objects);
    }
    let (meta, image, stored) = read_image(file, genesis, selected.digest, u64::MAX, objects)?;
    if meta.last_log_id != Some(selected.log_id) {
        return Err(invalid("snapshot has the wrong included log"));
    }
    Ok((meta, image, index::Dependencies::legacy(selected.digest, stored)))
}

/// A replica's state after applying its whole local log, including entries
/// it never saw committed. An operator recovery commits exactly that log.
pub(in crate::stream::consensus) struct Replayed {
    pub configuration: Option<Configuration>,
    pub uniform: bool,
    pub head: crate::stream::consensus::legacy::Result<Lsn>,
    pub epoch: Epoch,
    /// Offload progress, and the logical floor.
    pub offload: Option<crate::stream::consensus::state::OffloadView>,
}

/// Read-only inspection of one stream's snapshot and replayed suffix state.
pub(super) struct StreamStateView {
    pub snapshot_applied: Option<LogId>,
    pub applied: Option<LogId>,
    pub voters: Vec<uuid::Uuid>,
    pub joint_voters: Option<Vec<uuid::Uuid>>,
    pub learners: Vec<uuid::Uuid>,
    pub configuration: Option<Configuration>,
    pub fence: Option<(super::super::Fence, String)>,
    pub recovering: bool,
    /// The recorded recovery waiting for its typed entry, else the last
    /// typed entry this copy retains.
    pub recovery: Option<RecoveryView>,
    pub head: Option<Lsn>,
    pub floor: Option<Lsn>,
    pub stream_state: &'static str,
    pub retained_records: u64,
    pub retained_bytes: u64,
}

/// A recorded recovery, as `inspect` reports it.
pub(super) struct RecoveryView {
    pub fence: crate::stream::consensus::legacy::RecoveryFence,
    pub configuration_epoch: u64,
    pub loss_point: Lsn,
    pub exact: bool,
    pub source: crate::stream::consensus::legacy::RecoverySource,
    pub time_unix_ms: u64,
    /// Whether the typed entry is written: false while the fence waits for
    /// it.
    pub written: bool,
}

/// Inspects a single stream's snapshot and WAL suffix strictly read-only,
/// returning `Err` if startup would quarantine the replica.
pub(super) fn inspect_stream_readonly(
    data: &Path,
    objects: &super::objects::Objects,
    genesis: &Genesis,
    log: &super::Log,
    placement: &Placement,
) -> io::Result<StreamStateView> {
    if !placement.structural_genesis(genesis)
        || log.entries.values().any(|entry| match &entry.payload {
            EntryPayload::Membership(membership) => {
                !placement.structural_membership(genesis.stream, membership)
            }
            EntryPayload::Normal(command) => match command.body() {
                Command::Stage(stage) | Command::StageOwned(stage) => {
                    !placement.structural_stage(stage) || stage.stream != genesis.stream
                }
                Command::Recover(stage) | Command::RecoverRecorded { stage, .. } => {
                    !placement.structural_stage(stage)
                        || stage.stream != genesis.stream
                        || !stage.recovery()
                }
                Command::Admitted(..) => true,
                _ => false,
            },
            _ => false,
        })
    {
        return Err(invalid("persisted stream placement is invalid"));
    }
    let generation = log
        .ownership
        .generation()
        .ok_or_else(|| invalid("replica is detached"))?;
    let directory =
        crate::stream::consensus::ownership::directory(data, genesis.stream, generation);
    let mut image = if let Some(selected) = log.snapshot {
        let (_, image, _) = read_selected(
            File::open(selected.path(&directory))?,
            &directory,
            genesis,
            selected,
            objects,
        )?;
        image.verify_placement(placement, genesis)?;
        image
    } else {
        Image::new(genesis)
    };
    let snapshot_applied = image.applied;
    if log.purged.is_some_and(|purged| {
        snapshot_applied.is_none_or(|id| {
            id < purged || id.index < purged.index || (id.index == purged.index && id != purged)
        })
    }) {
        return Err(invalid("purged log lacks a durable snapshot"));
    }
    for entry in log.entries.values() {
        if snapshot_applied.is_some_and(|applied| entry.log_id.index <= applied.index) {
            continue;
        }
        match entry.payload.clone() {
            EntryPayload::Blank => (),
            EntryPayload::Normal(command) => match command.into_body() {
                Command::Stage(stage) => {
                    image.stage(stage, genesis, placement, false);
                }
                Command::StageOwned(stage) => {
                    image.stage(stage, genesis, placement, true);
                }
                Command::Recover(stage) => {
                    image.recover(stage, None, genesis, placement);
                }
                Command::RecoverRecorded {
                    stage,
                    record,
                    exact,
                } => {
                    image.recover(
                        stage,
                        Some(crate::stream::consensus::state::Recorded { record, exact }),
                        genesis,
                        placement,
                    );
                }
                Command::Admitted(..) => return Err(invalid("nested application ticket")),
                command => {
                    let segment = log
                        .segments
                        .get(&entry.log_id.index)
                        .cloned()
                        .ok_or_else(|| invalid("applied command has no durable WAL segment"))?;
                    image.apply_application(command, genesis, segment)?;
                }
            },
            EntryPayload::Membership(membership) => {
                image.verify_transition(&membership, placement, genesis)?;
                if let [voters] = membership.get_joint_config().as_slice() {
                    let voters = voters
                        .iter()
                        .copied()
                        .map(uuid::Uuid::from_u128)
                        .collect::<Vec<_>>();
                    let voters = Voters::new(&voters)
                        .filter(|voters| genesis.admits_voter_width(*voters))
                        .ok_or_else(|| invalid("invalid finalized voter configuration"))?;
                    if image
                        .configuration
                        .is_none_or(|current| current.voters != voters)
                    {
                        image.previous_revision =
                            image.configuration.map(|current| current.revision);
                        let revision = if image.stage_intent {
                            image
                                .stage
                                .as_ref()
                                .and_then(|stage| stage.source.checked_add(1))
                                .ok_or_else(|| {
                                    invalid("finalized move lacks its target revision")
                                })?
                        } else {
                            entry.log_id.index
                        };
                        image.stage = None;
                        image.stage_intent = false;
                        image.configuration = Some(Configuration { revision, voters });
                    }
                }
                image.membership = Membership::new(Some(entry.log_id), membership);
            }
        }
        image.applied = Some(entry.log_id);
    }
    let membership = image.membership.membership();
    let configs = membership.get_joint_config();
    let voters = configs
        .first()
        .map(|set| set.iter().copied().map(uuid::Uuid::from_u128).collect())
        .unwrap_or_default();
    let joint_voters = configs
        .get(1)
        .map(|set| set.iter().copied().map(uuid::Uuid::from_u128).collect());
    let all_voters = membership
        .voter_ids()
        .collect::<std::collections::BTreeSet<_>>();
    let learners = membership
        .nodes()
        .map(|(id, _)| *id)
        .filter(|id| !all_voters.contains(id))
        .map(uuid::Uuid::from_u128)
        .collect();
    let (stream_state, head, floor) = match image.state.head() {
        Ok(head) => ("live", Some(head), Some(image.state.retained_floor())),
        Err(JournalError::Deleted) => ("deleted", None, None),
        Err(JournalError::NotFound) => ("absent", None, None),
        Err(_) => ("unknown", None, None),
    };
    let (retained_records, retained_bytes) = image.state.retained_stats();
    let recovery = match image.state.recorded_recovery() {
        Some((fence, recorded)) => Some(RecoveryView {
            fence,
            configuration_epoch: recorded.record.epoch,
            loss_point: recorded.record.loss_point,
            exact: recorded.exact,
            source: recorded.record.source,
            time_unix_ms: recorded.record.time_unix_ms,
            written: false,
        }),
        None => image
            .state
            .last_recovery_entry()?
            .map(|(_, entry)| RecoveryView {
                fence: entry.fence,
                configuration_epoch: entry.configuration_epoch,
                loss_point: entry.loss_point,
                exact: entry.exact,
                source: entry.source,
                time_unix_ms: entry.time_unix_ms,
                written: true,
            }),
    };
    Ok(StreamStateView {
        snapshot_applied,
        applied: image.applied,
        voters,
        joint_voters,
        learners,
        configuration: image.configuration,
        fence: image
            .state
            .writer()
            .map(|(fence, owner)| (fence, owner.to_owned())),
        recovering: image.state.recovering(),
        recovery,
        head,
        floor,
        stream_state,
        retained_records,
        retained_bytes,
    })
}

/// Replays a stopped keeper's copy of the stream from its snapshot through
/// the log entries before index `until`, `u64::MAX` for the whole log.
pub(in crate::stream::consensus) async fn replay(
    disk: &Disk,
    genesis: Genesis,
    placement: Placement,
    until: u64,
) -> io::Result<Replayed> {
    let machine = StateMachine::open(disk, genesis, placement).await?;
    let inner = machine.inner.clone();
    blocking(move || {
        let applied = inner.applied.read().applied;
        let entries = inner.disk.log(inner.genesis.stream, |log| {
            log.entries
                .range(..until)
                .map(|(_, entry)| entry)
                .filter(|entry| applied.is_none_or(|applied| entry.log_id.index > applied.index))
                .cloned()
                .collect::<Vec<_>>()
        });
        inner.apply(entries)?;
        let image = inner.applied.read();
        Ok(Replayed {
            configuration: image.configuration,
            uniform: image.membership.membership().get_joint_config().len() == 1,
            head: image.state.head(),
            epoch: image
                .state
                .writer()
                .map_or(Epoch(0), |(fence, _)| fence.epoch),
            offload: image.state.offload_view(),
        })
    })
    .await
}

pub(in crate::stream::consensus) fn repair_snapshot(
    disk: &Disk,
    stream: StreamId,
    backup: &Path,
    placement: &Placement,
) -> io::Result<()> {
    let genesis = disk
        .genesis(stream)
        .ok_or_else(|| invalid("stream is not installed on this keeper"))?;
    let selected = disk
        .log(stream, |log| log.snapshot)
        .ok_or_else(|| invalid("stream has no trusted snapshot selection"))?;
    let generation = disk
        .ownership(stream)
        .and_then(|owner| owner.generation())
        .ok_or_else(|| invalid("replica is detached"))?;
    let directory = crate::stream::consensus::ownership::directory(&disk.path, stream, generation);
    fs::create_dir_all(&directory)?;
    sync_directory(&disk.path)?;
    let temporary = directory.join(format!("building-repair-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut source = File::open(backup)?;
        let _space = disk.space.reserve(
            source
                .metadata()?
                .len()
                .saturating_add(disk.space.allocation_unit()),
        )?;
        let mut target = OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .open(&temporary)?;
        io::copy(&mut source, &mut target)?;
        target.rewind()?;
        let (_, image, _) = read_selected(
            target.try_clone()?,
            &directory,
            &genesis,
            selected,
            &disk.objects,
        )?;
        image.verify_placement(placement, &genesis)?;
        sync_file(&target)?;
        fs::rename(&temporary, selected.path(&directory))?;
        sync_directory(&directory)?;
        let _ = disk.clear_quarantine(stream)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)
        .and_then(|result| result)
}

/// The voters an operator recovery `stage` fences by identity: those of the
/// configuration it leaves that the recovered one does not name. None for
/// an ordinary move.
pub(in crate::stream::consensus) fn recovery_fenced(stage: &Stage) -> Vec<uuid::Uuid> {
    if !stage.recovery() {
        return Vec::new();
    }
    stage
        .old
        .iter()
        .copied()
        .filter(|voter| {
            crate::stream::consensus::decisions::recovery_excludes(
                true,
                stage.target.contains(voter),
            )
        })
        .collect()
}

/// Images without the epochs of their records. Written until the cluster
/// version is finalized, since N-1 reads only this format; a copy installed
/// from one judges a repeated identical append by its bytes alone.
const MAGIC: &[u8; 8] = b"LKRIMG03";
/// Images that also carry the epoch runs of their records, after the
/// metadata and before the records. An N format, written only once the
/// cluster version is finalized.
const MAGIC_WITH_EPOCHS: &[u8; 8] = b"LKRIMG04";
/// Images that also carry offload progress after the epoch runs. Written
/// only for a stream that offloaded, which needs the finalized
/// `CLUSTER_VERSION_OFFLOAD`, so N-1 receivers never meet it.
const MAGIC_WITH_OFFLOAD: &[u8; 8] = b"LKRIMG05";
/// Images that also carry a recorded recovery after the offload progress.
/// Written only while a recorded recovery's fence stands, which needs the
/// finalized `CLUSTER_VERSION_RECOVERY_ENTRY`.
const MAGIC_WITH_RECOVERY: &[u8; 8] = b"LKRIMG06";
const MAGIC_WITH_CUSTODY: &[u8; 8] = b"LKRIMG07";
/// Images that also carry the stream's recovery summary: after the offload
/// progress, the recorded recovery and the checkpoint custody, each as an
/// option, then the summary. Written only for a stream that had an operator
/// recovery once the cluster finalized `CLUSTER_VERSION_RETRY_RECOVERY`.
const MAGIC_WITH_RECOVERIES: &[u8; 8] = b"LKRIMG08";
const MAGIC_WITH_AUTHENTICATION: &[u8; 8] = b"LKRIMG09";
const STAGED_IMAGE: &str = "lk-stage-";
const HEADER_BYTES: u64 = 12;

// The checksum covers the serialized snapshot body. Use streaming IO so that
// snapshot transfer never needs a second serialized copy in memory.
fn write_image(
    file: &mut File,
    genesis: &Genesis,
    meta: &SnapshotMeta,
    image: &Image,
    with_epochs: bool,
    with_recoveries: bool,
    quarantine: impl Fn(&str),
) -> io::Result<()> {
    let offload = image.state.offload();
    let recorded = image.state.recorded();
    let custody = image.state.checkpoint_custody().ok().flatten();
    if custody.is_some() && recorded.is_some() {
        return Err(invalid(
            "immutable checkpoint custody cannot carry a recovery fence",
        ));
    }
    let recoveries = image.state.recoveries().filter(|_| with_recoveries);
    let with_recovery = recorded.is_some();
    let with_offload = with_recovery
        || image.authenticated.is_some()
        || custody.is_some()
        || recoveries.is_some()
        || offload != crate::stream::consensus::state::Offload::default();
    let with_epochs = with_epochs || with_offload;
    file.write_all(if image.authenticated.is_some() {
        MAGIC_WITH_AUTHENTICATION
    } else if recoveries.is_some() {
        MAGIC_WITH_RECOVERIES
    } else if custody.is_some() {
        MAGIC_WITH_CUSTODY
    } else if with_recovery {
        MAGIC_WITH_RECOVERY
    } else if with_offload {
        MAGIC_WITH_OFFLOAD
    } else if with_epochs {
        MAGIC_WITH_EPOCHS
    } else {
        MAGIC
    })?;
    file.write_all(&[0; 4])?;
    let mut crc = crc32fast::Hasher::new();
    {
        let mut buffer = BufWriter::new(&mut *file);
        let mut writer = HashWriter {
            writer: &mut buffer,
            crc: &mut crc,
            position: HEADER_BYTES,
        };
        options()
            .serialize_into(&mut writer, &(genesis, meta, image))
            .map_err(io::Error::other)?;
        if with_epochs {
            options()
                .serialize_into(&mut writer, &image.state.epoch_runs())
                .map_err(io::Error::other)?;
        }
        if with_offload {
            options()
                .serialize_into(&mut writer, &offload)
                .map_err(io::Error::other)?;
        }
        if let Some(tree) = &image.authenticated {
            options()
                .serialize_into(&mut writer, &(&custody, authenticated::frontier(tree)?))
                .map_err(io::Error::other)?;
        } else if let Some(recoveries) = &recoveries {
            options()
                .serialize_into(&mut writer, &(&recorded, &custody, recoveries))
                .map_err(io::Error::other)?;
        } else {
            if let Some(recorded) = &recorded {
                options()
                    .serialize_into(&mut writer, recorded)
                    .map_err(io::Error::other)?;
            }
            if let Some(custody) = &custody {
                options()
                    .serialize_into(&mut writer, custody)
                    .map_err(io::Error::other)?;
            }
        }
        for payload in image.state.records() {
            let bytes = payload
                .load()
                .inspect_err(|error| quarantine(&error.to_string()))?;
            let len = bytes.len() as u32 | payload.kind().flag();
            let crc = crc32fast::hash(&bytes);
            writer.write_all(&len.to_be_bytes())?;
            writer.write_all(&crc.to_be_bytes())?;
            writer.write_all(&bytes)?;
        }
        buffer.flush()?;
    }
    file.seek(SeekFrom::Start(MAGIC.len() as u64))?;
    file.write_all(&crc.finalize().to_be_bytes())?;
    Ok(())
}

/// Reads an image file. An authenticated image names its tree's frontier,
/// whose subtrees must be stored, or fetched, before the tree is read.
fn read_image(
    mut file: File,
    genesis: &Genesis,
    digest: [u8; 32],
    max_records: u64,
    objects: &super::objects::Objects,
) -> io::Result<(SnapshotMeta, Image, Option<authenticated::Stored>)> {
    file.rewind()?;
    let size = file.metadata()?.len();
    let extent = Arc::new(Mutex::new(file.try_clone()?));
    let mut file = BufReader::new(file);
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    let with_authentication = &header[..8] == MAGIC_WITH_AUTHENTICATION;
    let (with_epochs, with_offload, with_recovery, with_custody, with_recoveries) =
        match &header[..8] {
            magic if magic == MAGIC => (false, false, false, false, false),
            magic if magic == MAGIC_WITH_EPOCHS => (true, false, false, false, false),
            magic if magic == MAGIC_WITH_OFFLOAD => (true, true, false, false, false),
            magic if magic == MAGIC_WITH_RECOVERY => (true, true, true, false, false),
            magic if magic == MAGIC_WITH_CUSTODY => (true, true, false, true, false),
            magic if magic == MAGIC_WITH_RECOVERIES => (true, true, false, false, true),
            magic if magic == MAGIC_WITH_AUTHENTICATION => (true, true, false, false, false),
            _ => return Err(invalid("invalid snapshot format")),
        };
    let mut crc = crc32fast::Hasher::new();
    let mut reader = HashReader {
        reader: &mut file,
        crc: &mut crc,
        position: HEADER_BYTES,
    };
    let (found, meta, mut image): (Genesis, SnapshotMeta, Image) = options()
        .with_limit(MAX_MESSAGE)
        .deserialize_from(&mut reader)
        .map_err(io::Error::other)?;
    let epochs: EpochRuns = if with_epochs {
        options()
            .with_limit(MAX_MESSAGE)
            .deserialize_from(&mut reader)
            .map_err(io::Error::other)?
    } else {
        EpochRuns::default()
    };
    let offload: crate::stream::consensus::state::Offload = if with_offload {
        options()
            .with_limit(MAX_MESSAGE)
            .deserialize_from(&mut reader)
            .map_err(io::Error::other)?
    } else {
        Default::default()
    };
    type Summarized = (
        Option<crate::stream::consensus::state::Recorded>,
        Option<crate::stream::consensus::legacy::CheckpointCustody>,
        Recoveries,
    );
    let summarized: Option<Summarized> = if with_recoveries {
        Some(
            options()
                .with_limit(MAX_MESSAGE)
                .deserialize_from(&mut reader)
                .map_err(io::Error::other)?,
        )
    } else {
        None
    };
    let recorded: Option<crate::stream::consensus::state::Recorded> = if with_recovery {
        Some(
            options()
                .with_limit(MAX_MESSAGE)
                .deserialize_from(&mut reader)
                .map_err(io::Error::other)?,
        )
    } else {
        None
    };
    let custody: Option<crate::stream::consensus::legacy::CheckpointCustody> = if with_custody {
        Some(
            options()
                .with_limit(MAX_MESSAGE)
                .deserialize_from(&mut reader)
                .map_err(io::Error::other)?,
        )
    } else {
        None
    };
    let mut stored = None;
    let custody = if with_authentication {
        let (custody, frontier): (Option<crate::stream::consensus::legacy::CheckpointCustody>, authenticated::Frontier) =
            options()
                .with_limit(MAX_MESSAGE.saturating_add(authenticated::MAX_FRONTIER_BYTES))
                .deserialize_from(&mut reader)
                .map_err(io::Error::other)?;
        let (tree, opened) = authenticated::open_frontier(objects, genesis.stream, frontier)?;
        image.authenticated = Some(tree);
        stored = Some(opened);
        custody
    } else {
        custody
    };
    let (recorded, custody, recoveries) = match summarized {
        Some((recorded, custody, recoveries)) => (recorded, custody, Some(recoveries)),
        None => (recorded, custody, None),
    };
    image.stage_intent = meta.snapshot_id.starts_with(STAGED_IMAGE);
    if &found != genesis
        || image.applied != meta.last_log_id
        || image.membership != meta.last_membership
    {
        return Err(invalid("invalid snapshot contents"));
    }
    let count = image.state.record_count()?;
    if count > max_records
        || count > quota_with_headroom(genesis.quota_bytes)
        || count > size.saturating_sub(reader.position) / 8
    {
        return Err(invalid("invalid snapshot record count"));
    }
    let mut records = VecDeque::new();
    let mut buffer = [0; 64 * 1024];
    for _ in 0..count {
        let mut frame = [0; 8];
        reader.read_exact(&mut frame)?;
        let len = u32::from_be_bytes(frame[..4].try_into().unwrap());
        let (kind, len) = RecordKind::split(len)
            .filter(|(kind, len)| kind.fits(*len as usize))
            .ok_or_else(|| invalid("invalid snapshot record length"))?;
        let crc = u32::from_be_bytes(frame[4..].try_into().unwrap());
        records.push_back(Payload::Snapshot {
            file: extent.clone(),
            digest,
            offset: reader.position,
            len,
            crc,
            kind,
        });
        let mut remaining = len as usize;
        let mut payload = crc32fast::Hasher::new();
        while remaining > 0 {
            let count = remaining.min(buffer.len());
            reader.read_exact(&mut buffer[..count])?;
            payload.update(&buffer[..count]);
            remaining -= count;
        }
        if payload.finalize() != crc {
            return Err(invalid("invalid snapshot record checksum"));
        }
    }
    if reader.position != size || crc.finalize().to_be_bytes() != header[8..] {
        return Err(invalid("invalid snapshot checksum or length"));
    }
    image.state.restore_records(records, genesis.quota_bytes)?;
    image.state.restore_epochs(epochs)?;
    image.state.restore_offload(offload)?;
    image.state.restore_recorded(recorded)?;
    if let Some(custody) = custody {
        image.state.restore_checkpoint_custody(custody)?;
    }
    image.state.restore_recoveries(recoveries)?;
    image.validate_authenticated(genesis)?;
    Ok((meta, image, stored))
}

struct HashWriter<'a, W> {
    writer: &'a mut W,
    crc: &'a mut crc32fast::Hasher,
    position: u64,
}

impl<W: Write> Write for HashWriter<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = self.writer.write(data)?;
        self.crc.update(&data[..count]);
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

struct HashReader<'a, R> {
    reader: &'a mut R,
    crc: &'a mut crc32fast::Hasher,
    position: u64,
}

impl<R: Read> Read for HashReader<'_, R> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let count = self.reader.read(data)?;
        self.crc.update(&data[..count]);
        self.position += count as u64;
        Ok(count)
    }
}
