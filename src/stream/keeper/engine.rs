//! Runtime executor for planned v6 WAL groups.

use std::{
    collections::HashSet,
    fs::File,
    io::{self, BufWriter},
    path::Path,
};

#[cfg(test)]
use super::store_id::StoreMount;
use super::{
    checkpoint::{open_checkpoint06, publish_checkpoint06},
    gate::{Effect, Event, Gate, Token},
    plan::RoundPlan,
    wal::{Delivery, Round, WalIo},
    wal_replay::Entry06,
};
#[cfg(test)]
use journal_history::KeeperId;
use journal_history::StreamId;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) struct Engine {
    pub wal: WalIo,
    gate: Gate,
    in_flight: bool,
    checkpoint_sequence: u64,
}

impl Engine {
    /// Bring the durable image up to the published frontier. A body-damaged
    /// stream is recorded as Gone before the engine is returned to the caller.
    /// The keeper opens through `KernelKeeper`, which mounts its own WAL.
    #[cfg(test)]
    pub async fn open<I>(
        identity: &Path,
        data: &Path,
        keeper: KeeperId,
        mount: StoreMount,
        load: impl FnOnce(Option<File>) -> io::Result<(I, HashSet<StreamId>)>,
        apply: impl FnMut(&mut I, StreamId, Entry06) -> io::Result<()>,
    ) -> io::Result<(Self, I)> {
        let wal = WalIo::open(identity, data, keeper, mount)?;
        Self::recover(wal, data, load, apply).await
    }

    async fn recover<I>(
        mut wal: WalIo,
        data: &Path,
        load: impl FnOnce(Option<File>) -> io::Result<(I, HashSet<StreamId>)>,
        mut apply: impl FnMut(&mut I, StreamId, Entry06) -> io::Result<()>,
    ) -> io::Result<(Self, I)> {
        let (first, rows) = match open_checkpoint06(data)? {
            Some((first, rows)) => (first, Some(rows)),
            None => (0, None),
        };
        let (mut image, known_gone) = load(rows)?;
        let losses = wal.recover(first, known_gone, |stream, entry| {
            apply(&mut image, stream, entry)
        })?;
        let mut engine = Self::recovered(wal);
        engine.checkpoint_sequence = first;
        if !losses.is_empty() {
            let mut plan = RoundPlan::<()>::default();
            plan.entries.extend(
                losses
                    .into_iter()
                    .map(|stream| (stream, Entry06::encode_lose())),
            );
            engine.run_round(plan, |_| Ok(())).await?;
        }
        Ok((engine, image))
    }

    fn recovered(wal: WalIo) -> Self {
        let gate = Gate::recovered(wal.cover());
        Self {
            wal,
            gate,
            in_flight: false,
            checkpoint_sequence: 0,
        }
    }

    /// Run one planned round. A logical round may span segments. Replies and
    /// the signing callback are held until its complete final group.
    pub async fn run_round<R>(
        &mut self,
        plan: RoundPlan<R>,
        after_sync: impl FnOnce(&mut [Option<Delivery<R>>]) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.in_flight {
            return self
                .fail(invalid("LKKEEP06 WAL round did not complete"))
                .await;
        }
        self.in_flight = true;
        let (mut groups, mut deliveries) = match plan.into_groups() {
            Ok(plan) => plan,
            Err(error) => return self.fail(error).await,
        };
        let mut after_sync = Some(after_sync);
        loop {
            let (end, round) = match self.wal.next_group(&mut groups) {
                Ok(group) => group,
                Err(error) => return self.fail(error).await,
            };
            let last = groups.is_empty();
            let held = if last {
                (0..deliveries.len())
                    .map(|index| (Token(index), end))
                    .collect()
            } else {
                Vec::new()
            };
            if last && round.len() == 0 {
                if end != self.gate.published() {
                    return self
                        .fail(invalid("LKKEEP06 read or reply at an unpublished cover"))
                        .await;
                }
                if let Err(error) = after_sync.take().expect("final group")(&mut deliveries) {
                    return self.fail(error).await;
                }
            }
            let mut effect = self.gate.advance_in_place(Event::Planned { end, held });
            while let Some(next) = effect {
                let stopped = matches!(next, Effect::Stop);
                let Some(event) = self.wal.execute(next, &round, &mut deliveries).await else {
                    if stopped {
                        return Err(invalid("keeper storage halted"));
                    }
                    break;
                };
                if last
                    && matches!(event, Event::Synced(_))
                    && let Err(error) = after_sync.take().expect("final group")(&mut deliveries)
                {
                    return self.fail(error).await;
                }
                effect = self.gate.advance_in_place(event);
            }
            if last {
                self.in_flight = false;
                return Ok(());
            }
        }
    }

    pub async fn checkpoint(
        &mut self,
        write_rows: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.in_flight {
            return self
                .fail(invalid("LKKEEP06 checkpoint intersects a WAL round"))
                .await;
        }
        self.in_flight = true;
        let boundary = match self.wal.checkpoint_boundary() {
            Ok(boundary) => boundary,
            Err(error) => return self.fail(error).await,
        };
        self.gate = Gate::recovered(self.wal.cover());
        if let Err(error) = publish_checkpoint06(
            self.wal.root(),
            boundary,
            write_rows,
            || self.wal.retire(boundary),
            #[cfg(feature = "testing")]
            self.wal.effects(),
        )
        .await
        {
            return self.fail(error).await;
        }
        self.in_flight = false;
        self.checkpoint_sequence = boundary;
        Ok(())
    }

    pub async fn fail(&mut self, error: io::Error) -> io::Result<()> {
        self.in_flight = true;
        if let Some(effect) = self.gate.advance_in_place(self.wal.failed(error)) {
            self.wal
                .execute::<()>(effect, &Round::default(), &mut [])
                .await;
        }
        Err(invalid("keeper storage halted"))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs::OpenOptions,
        io::{Seek, SeekFrom, Write},
    };

    use bytes::Bytes;
    use tokio::sync::oneshot;

    use super::*;
    use crate::stream::keeper::{
        life::FixtureLife as Life,
        wal::{FRAME_OVERHEAD, Output},
    };

    type Images = HashMap<StreamId, Life<Vec<Bytes>>>;
    const LOST: StreamId = StreamId(1);
    const NEIGHBOUR: StreamId = StreamId(2);

    fn empty(rows: Option<File>) -> io::Result<(Images, HashSet<StreamId>)> {
        assert!(rows.is_none());
        Ok((Images::new(), HashSet::new()))
    }

    fn apply(images: &mut Images, stream: StreamId, entry: Entry06) -> io::Result<()> {
        let life = images.entry(stream).or_default();
        match (life, entry) {
            (life, Entry06::Lose) => life.lose(),
            (Life::Live(log), Entry06::Operation(bytes)) => log.push(bytes),
            (life, Entry06::Operation(bytes)) => life.apply(Life::Live(vec![bytes])),
            (_, Entry06::Maintenance(_)) => return Err(invalid("fixture logs no maintenance")),
        }
        Ok(())
    }

    #[tokio::test]
    async fn control_nd6() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let identity = root.path().join("identity");
        let data = root.path().join("data");
        let keeper = KeeperId(1);
        let (mut engine, _) =
            Engine::open(&identity, &data, keeper, StoreMount::Enroll, empty, apply).await?;
        let mut plan = RoundPlan::default();
        plan.entries
            .push_back((LOST, Bytes::from_static(&[1, 0x71])));
        plan.entries
            .push_back((NEIGHBOUR, Bytes::from_static(&[1, 0x72])));
        let (done, reply) = oneshot::channel();
        plan.hold(done, Output::Reply(()));
        engine.run_round(plan, |_| Ok(())).await?;
        reply.await.unwrap();
        drop(engine);

        let path = data.join("segments/00000000000000000000.seg");
        let mut segment = OpenOptions::new().write(true).open(path)?;
        segment.seek(SeekFrom::Start(FRAME_OVERHEAD as u64 + 1))?;
        segment.write_all(&[0x76])?;
        segment.sync_all()?;
        drop(segment);

        let (engine, images) =
            Engine::open(&identity, &data, keeper, StoreMount::Reopen, empty, apply).await?;
        assert!(matches!(images[&LOST], Life::Gone));
        assert!(matches!(&images[&NEIGHBOUR], Life::Live(bytes) if bytes[0].as_ref() == [0x72]));
        assert!(engine.wal.cover().sequence > 0);
        assert_eq!(engine.wal.cover().end, FRAME_OVERHEAD as u64 + 1);
        drop(engine);
        let (engine, images) =
            Engine::open(&identity, &data, keeper, StoreMount::Reopen, empty, apply).await?;
        assert!(images[&LOST].is_gone());
        assert_eq!(
            engine.wal.cover().end,
            0,
            "explicit loss avoids repeating the recovery write"
        );
        Ok(())
    }

    #[tokio::test]
    async fn control_nd15() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let identity = root.path().join("identity");
        let data = root.path().join("data");
        let (mut engine, _) = Engine::open(
            &identity,
            &data,
            KeeperId(1),
            StoreMount::Enroll,
            empty,
            apply,
        )
        .await?;
        let mut plan = RoundPlan::default();
        plan.entries.push_back((LOST, Entry06::encode_lose()));
        let (done, mut reply) = oneshot::channel();
        plan.hold(done, Output::Reply(1));
        let segment = data.join("segments/00000000000000000000.seg");
        engine
            .run_round(plan, |deliveries| {
                assert!(segment.metadata()?.len() > 0);
                assert!(matches!(
                    reply.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
                deliveries[0].as_mut().unwrap().output = Output::Reply(2);
                Ok(())
            })
            .await?;
        assert_eq!(reply.await.unwrap(), 2);
        Ok(())
    }
}

#[cfg(test)]
mod crash_tests {
    use std::{
        collections::VecDeque,
        fs,
        io::{Read, Write},
    };

    use bytes::Bytes;

    use super::*;
    use crate::stream::keeper::{
        checkpoint::{CheckpointEvent, CheckpointMachine},
        life::FixtureLife as Life,
        plan::leaves_cover,
        wal::{FRAME_OVERHEAD, Groups, SEGMENT_BYTES},
        wal_layout::{replayable_prefix, round_end},
    };

    #[test]
    fn control_nd3() {
        let published = 90;
        assert!(!replayable_prefix(91, published, false));
        assert!(replayable_prefix(91, published, true));
        assert!(!replayable_prefix(89, published, true));
    }

    #[tokio::test]
    async fn control_nd9() -> io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let data = scratch.path().join("data");
        let identity = scratch.path().join("identity");
        let keeper = KeeperId(1);
        let stream = StreamId(1);
        let mut wal = WalIo::open(&identity, &data, keeper, StoreMount::Enroll)?;
        wal.limit_segment_for_test(128);
        let mut raw = vec![3; 256];
        raw[0] = 1;
        let mut groups = Groups::new(VecDeque::from([(stream, Bytes::from(raw))]))?;
        let mut gate = Gate::recovered(wal.cover());
        let (end, round) = wal.next_group(&mut groups)?;
        assert!(!groups.is_empty());
        let mut effect = gate.advance_in_place(Event::Planned {
            end,
            held: Vec::new(),
        });
        while let Some(next) = effect {
            let event = wal.execute::<()>(next, &round, &mut []).await.unwrap();
            effect = gate.advance_in_place(event);
        }
        assert_eq!(wal.cover().end, 128);
        drop(wal);
        let (engine, applied) = Engine::open(
            &identity,
            &data,
            keeper,
            StoreMount::Reopen,
            |_| Ok((0, HashSet::new())),
            |calls, _, _| {
                *calls += 1;
                Ok(())
            },
        )
        .await?;
        assert_eq!(applied, 0);
        assert_eq!(engine.wal.cover().sequence, 1);
        Ok(())
    }

    #[tokio::test]
    async fn operation_larger_than_one_wal_segment_replays_once() -> io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let identity = scratch.path().join("identity");
        let data = scratch.path().join("data");
        let keeper = KeeperId(1);
        let stream = StreamId(1);
        let (mut engine, ()) = Engine::open(
            &identity,
            &data,
            keeper,
            StoreMount::Enroll,
            |_| Ok(((), HashSet::new())),
            |_, _, _| unreachable!(),
        )
        .await?;
        let len = SEGMENT_BYTES as usize + 8 * 1024;
        let mut bytes = vec![0x71; len];
        bytes[0] = 1;
        bytes[len - 1] = 0x72;
        let mut plan = RoundPlan::<()>::default();
        plan.entries.push_back((stream, Bytes::from(bytes)));
        engine.run_round(plan, |_| Ok(())).await?;
        assert!(engine.wal.cover().sequence > 0);
        drop(engine);

        let (_, applied) = Engine::open(
            &identity,
            &data,
            keeper,
            StoreMount::Reopen,
            |_| Ok((0, HashSet::new())),
            |applied, route, entry| {
                let Entry06::Operation(payload) = entry else {
                    panic!("expected a complete operation");
                };
                assert_eq!(route, stream);
                assert_eq!(payload.len(), len - 1);
                assert_eq!(payload[payload.len() - 1], 0x72);
                assert!(payload[..payload.len() - 1].iter().all(|&b| b == 0x71));
                *applied += 1;
                Ok(())
            },
        )
        .await?;
        assert_eq!(applied, 1);
        Ok(())
    }

    #[test]
    fn control_nd10() -> io::Result<()> {
        use CheckpointEvent::*;
        let mut checkpoint = CheckpointMachine::default();
        checkpoint.advance(Start)?;
        checkpoint.advance(Written)?;
        checkpoint.advance(Synced)?;
        assert!(checkpoint.advance(Published).is_err());
        assert!(checkpoint.advance(Retired).is_err());
        checkpoint.advance(Renamed)?;
        assert!(checkpoint.advance(Retired).is_err());
        assert_eq!(checkpoint.advance(Published)?, CheckpointMachine::Retiring);
        assert_eq!(checkpoint.advance(Retired)?, CheckpointMachine::Idle);
        Ok(())
    }

    #[test]
    fn control_nd11() {
        assert!(!leaves_cover(8, 7));
        assert!(leaves_cover(8, 8));
    }

    #[test]
    fn control_nd17() {
        let frame = FRAME_OVERHEAD + 1;
        assert_eq!(round_end(0, frame, 100), Some(frame as u64));
        assert!(round_end(100 - frame as u64, frame + 1, 100).is_none());
    }

    #[tokio::test]
    async fn a_published_gone_row_survives_wal_retirement() -> io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let identity = scratch.path().join("identity");
        let data = scratch.path().join("data");
        let keeper = KeeperId(1);
        let stream = StreamId(1);
        let apply = |life: &mut Life<()>, _, entry| {
            assert!(matches!(entry, Entry06::Lose));
            life.lose();
            Ok(())
        };
        let (mut engine, _) = Engine::open(
            &identity,
            &data,
            keeper,
            StoreMount::Enroll,
            |_| Ok((Life::Absent, HashSet::new())),
            apply,
        )
        .await?;
        let mut plan = RoundPlan::<()>::default();
        plan.entries.push_back((stream, Entry06::encode_lose()));
        engine.run_round(plan, |_| Ok(())).await?;
        engine.checkpoint(|rows| rows.write_all(&[2])).await?;
        assert!(!data.join("segments/00000000000000000000.seg").exists());
        drop(engine);
        let load = |rows: Option<File>| {
            let mut rows = rows.unwrap();
            let mut bytes = Vec::new();
            rows.read_to_end(&mut bytes)?;
            assert_eq!(bytes, [2]);
            Ok((Life::Gone, HashSet::from([stream])))
        };
        let (engine, life) =
            Engine::open(&identity, &data, keeper, StoreMount::Reopen, load, apply).await?;
        assert!(life.is_gone());
        drop(engine);
        fs::OpenOptions::new()
            .append(true)
            .open(data.join("rows-0000000000000001.v6"))?
            .write_all(&[0])?;
        assert!(open_checkpoint06(&data).is_err());
        Ok(())
    }
}

pub use kernel_path::{
    Caller, CommittedView, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs, SegmentSource,
    Snapshot,
};

mod kernel_path {
    use std::{
        collections::{HashMap, HashSet},
        io,
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    use crate::stream::Body;
    use journal_history::{
        Digest, JournalId, KeeperId, Lsn, Signer, StreamId,
        attest::{Certificate, Leaf, RosterEntry, merkle, stamp::Stamp},
        kernel::{CellId, Entry, ForgetFacts, LinkKind, Maintenance},
        merkle::Frontier,
    };
    use tokio::{
        sync::{mpsc, oneshot},
        task::JoinHandle,
        time::{Instant, sleep_until},
    };

    use super::{Engine, invalid};
    use crate::stream::{
        keeper::{
            attest::{self, HistoryKeyring, RoundShare},
            checkpoint::{load_images, snapshot_bytes, snapshot_images},
            kernel::{KReply, Life, Record, service_refusal},
            ledger::{LeafCoverage, LeafFill, Ledger06, may_discard},
            life::Image,
            plan::{
                AfterSync, KernelPlan, LedgerForget, RoundInput, Work, apply_replayed,
                chain_source, live_image, node_reply, path_source, pending_leaf_budget,
                plan_round, read_source, readable_image, reserve_admits, run_plan,
            },
            round::authenticated::Shares,
            sigma::{ActivityImage, Images, record_leaf},
            store_id::StoreMount,
            wal::{Delivery, Output, WalIo},
        },
        kwire::{CopyStatus, LIST_MAX, ListedStream, Reply, Request, TransportError},
    };

    pub use crate::stream::keeper::plan::Caller;
    #[cfg(feature = "testing")]
    use crate::stream::{keeper::wal::ScheduledIo, testing::dst::Io};

    const WORK_QUEUE: usize = 1024;
    const MAX_ROUND_WORK: usize = 32;
    const CHECKPOINT_SEGMENTS: u64 = 4;
    const CHECKPOINT_METADATA_BYTES: u64 = 16 * 1024;
    const READ_DATA_BYTES: usize = 60 * 1024 * 1024;
    /// Segments whose forgetting a `Forget` request scheduled, waiting for
    /// the archive driver.
    const SCHEDULED_FORGETS: usize = 4096;

    pub struct KernelKeeperConfig {
        pub keeper: KeeperId,
        pub key: [u8; 32],
        /// The journal whose roster enrolled this keeper. Its pool manager
        /// may raise `create_floor` and request forgetting.
        pub journal: JournalId,
        /// The cell this keeper's certificate names: its stewards may mark
        /// segments for shedding (`Shed`).
        pub cell: CellId,
        pub reserve_bytes: u64,
        /// `Q_cell`: `Join` refuses a genesis whose `q_W` is below it
        /// (`QuietFloor`). A cell constant with `Q_cell ≥ Λ/(1−ρ)`, checked
        /// as a deploy gate (SPEC P1, R-BREAK-4).
        pub q_cell_ms: u64,
    }

    /// The mounted history signing keys belong to the node, beside its data.
    pub struct HistoryKeys(HistoryKeyring);

    impl HistoryKeys {
        pub fn open(paths: &[PathBuf], tls_key: &[u8]) -> io::Result<Self> {
            HistoryKeyring::open(paths, tls_key).map(Self)
        }

        pub fn newest(&self) -> &Signer {
            self.0.newest()
        }
    }

    /// The transport supplies node outputs and the history signing keys.
    pub trait Outputs: Send + Sync + 'static {
        fn stamp(&self, challenge: Digest) -> Option<Stamp>;

        fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])>;

        fn history_keys(&self) -> Option<&HistoryKeys> {
            None
        }

        /// A fixture can withhold an accepted request's certificate store write.
        #[cfg(feature = "testing")]
        fn allow_store(
            &self,
            _stream: StreamId,
            _attachment: &crate::stream::kwire::Certified,
        ) -> bool {
            true
        }

        #[cfg(feature = "testing")]
        fn capture_synced_media(&self) -> bool {
            false
        }

        #[cfg(feature = "testing")]
        fn synced_records(
            &self,
            _stream: StreamId,
            _records: Vec<(Lsn, journal_contract::Record)>,
        ) {
        }

        /// Freeze the planner's activity view for the ND21 simulation.
        #[cfg(test)]
        fn sample_idle_once_per_round(&self) -> bool {
            false
        }

        /// Local test fixtures can inject a signer without mounting keys.
        #[cfg(feature = "testing")]
        fn sign(
            &self,
            _stream: StreamId,
            _genesis: &journal_history::kernel::Genesis,
            _entries: &[Entry<Record<crate::stream::Body>>],
        ) -> Vec<Certificate> {
            Vec::new()
        }
    }

    /// The committed state of one live segment, for archive uploads and
    /// confirmation (IMPLEMENTATION §4.2). Lane C defines its shape; this
    /// keeper fills it. Positions are virtual.
    pub use crate::stream::archive::CommittedView;

    /// Read-only view of committed state for uploads and confirmation.
    pub trait SegmentSource: Send + Sync {
        fn committed(&self, stream: StreamId) -> Option<CommittedView>;
        /// Committed leaves of records in `(from, to]`, retained ones only.
        fn leaves(&self, stream: StreamId, from: Lsn, to: Lsn) -> io::Result<Vec<Leaf>>;
        /// Committed record bodies in `(from, to]` that are at or above the
        /// floor, each with its masking class.
        fn records(&self, stream: StreamId, from: Lsn, to: Lsn) -> io::Result<Vec<(Lsn, Body)>>;
        /// The stored certificate covering `through`, if any.
        fn certificate(&self, stream: StreamId, through: Lsn) -> Option<Certificate>;
        /// Every segment the snapshot holds.
        fn streams(&self) -> Vec<StreamId>;
    }

    /// A point-in-time copy of the keeper's live images.
    pub struct Snapshot {
        images: HashMap<StreamId, Image>,
    }

    impl SegmentSource for Snapshot {
        fn committed(&self, stream: StreamId) -> Option<CommittedView> {
            let image = self.images.get(&stream)?;
            let Life::Live(state) = &image.meta else {
                return None;
            };
            let links = image.committed_links().cloned().collect::<Vec<_>>();
            let terminal = links
                .iter()
                .find(|link| matches!(link.kind, LinkKind::Extend { .. } | LinkKind::End { .. }))
                .cloned();
            let certified = image
                .store
                .certified
                .head()
                .map_or(state.genesis.base, |head| Lsn(head.statement.size));
            Some(CommittedView {
                genesis: state.genesis.clone(),
                base: state.genesis.base,
                cut: image.committed_cut().0,
                floor: state.floor,
                forgotten: image.first_position(),
                certified,
                links,
                terminal,
            })
        }

        fn leaves(&self, stream: StreamId, from: Lsn, to: Lsn) -> io::Result<Vec<Leaf>> {
            let image = self
                .images
                .get(&stream)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such segment"))?;
            if from < image.first_position() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "leaves below the forgotten prefix",
                ));
            }
            Ok(image
                .committed_records()
                .filter(|(at, _, _)| *at > from && *at <= to)
                .map(|(_, _, record)| Leaf {
                    payload_sha256: record_leaf(record),
                })
                .collect())
        }

        fn records(&self, stream: StreamId, from: Lsn, to: Lsn) -> io::Result<Vec<(Lsn, Body)>> {
            let image = self
                .images
                .get(&stream)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such segment"))?;
            let mut records = Vec::new();
            for (at, index, record) in image.committed_records() {
                if at <= from || at > to {
                    continue;
                }
                if matches!(record, Record::Payload(_))
                    && let Some(payload) = image.payload(index)?
                {
                    records.push((at, payload));
                }
            }
            Ok(records)
        }

        fn certificate(&self, stream: StreamId, through: Lsn) -> Option<Certificate> {
            let head = self.images.get(&stream)?.store.certified.head()?.clone();
            (head.statement.size >= through.0).then_some(head)
        }

        fn streams(&self) -> Vec<StreamId> {
            self.images.keys().copied().collect()
        }
    }

    #[derive(Clone)]
    pub struct KernelKeeper {
        work: mpsc::Sender<Work>,
        snapshots: mpsc::Sender<oneshot::Sender<Snapshot>>,
        scheduled: Arc<tokio::sync::Mutex<mpsc::Receiver<StreamId>>>,
    }

    impl KernelKeeper {
        /// Commission fresh state for a newly issued keeper identity.
        pub async fn enroll(
            identity: &Path,
            data: &Path,
            config: KernelKeeperConfig,
            outputs: Arc<dyn Outputs>,
        ) -> io::Result<(Self, JoinHandle<io::Result<()>>)> {
            Self::open(
                identity,
                data,
                config,
                outputs,
                StoreMount::Enroll,
                #[cfg(feature = "testing")]
                None,
            )
            .await
        }

        /// Reopen existing state. This entry point requires enrollment on both
        /// mounts, even when both directories have been wiped.
        pub async fn reopen(
            identity: &Path,
            data: &Path,
            config: KernelKeeperConfig,
            outputs: Arc<dyn Outputs>,
        ) -> io::Result<(Self, JoinHandle<io::Result<()>>)> {
            Self::open(
                identity,
                data,
                config,
                outputs,
                StoreMount::Reopen,
                #[cfg(feature = "testing")]
                None,
            )
            .await
        }

        #[cfg(feature = "testing")]
        pub async fn enroll_scheduled(
            identity: &Path,
            data: &Path,
            config: KernelKeeperConfig,
            outputs: Arc<dyn Outputs>,
            io: Io,
        ) -> io::Result<(Self, JoinHandle<io::Result<()>>)> {
            Self::open(
                identity,
                data,
                config,
                outputs,
                StoreMount::Enroll,
                Some(io),
            )
            .await
        }

        #[cfg(feature = "testing")]
        pub async fn reopen_scheduled(
            identity: &Path,
            data: &Path,
            config: KernelKeeperConfig,
            outputs: Arc<dyn Outputs>,
            io: Io,
        ) -> io::Result<(Self, JoinHandle<io::Result<()>>)> {
            Self::open(
                identity,
                data,
                config,
                outputs,
                StoreMount::Reopen,
                Some(io),
            )
            .await
        }

        async fn open(
            identity: &Path,
            data: &Path,
            config: KernelKeeperConfig,
            outputs: Arc<dyn Outputs>,
            mount: StoreMount,
            #[cfg(feature = "testing")] schedule: Option<Io>,
        ) -> io::Result<(Self, JoinHandle<io::Result<()>>)> {
            let wal = WalIo::open(identity, data, config.keeper, mount)?;
            #[cfg(feature = "testing")]
            let wal = {
                let mut wal = wal;
                if let Some(io) = schedule.as_ref() {
                    wal.schedule(ScheduledIo::new(config.keeper, io.clone()));
                }
                wal
            };
            let (mut storage, (mut images, mut create_floor)) =
                Engine::recover(wal, data, load_images, |state, stream, entry| {
                    apply_replayed(config.keeper, state, stream, entry)
                })
                .await?;
            let ledger = Ledger06::open(data)?;
            let mut lost = Vec::new();
            for (&stream, state) in &images {
                if !state.material_complete()
                    || matches!(
                        check_ledger(&ledger, config.keeper, stream, state)?,
                        LedgerCheck::Lost
                    )
                {
                    lost.push(Work::Lose(stream));
                }
            }
            let clock = Instant::now();
            let mut activity = ActivityImage::recovered(
                images.iter().filter_map(|(&stream, image)| {
                    matches!(image.meta, Life::Live(_)).then_some(stream)
                }),
                0,
            );
            let mut cache = Cache::default();
            if !lost.is_empty() {
                let plan = plan_round(
                    &mut images,
                    &mut create_floor,
                    &mut activity,
                    lost,
                    round_input(&config, 0, 0),
                    |_, _, _| unreachable!(),
                )?;
                execute_plan(
                    &mut storage,
                    &ledger,
                    plan,
                    #[cfg(feature = "testing")]
                    &images,
                    config.keeper,
                    &*outputs,
                    &mut cache,
                )
                .await?;
            }
            #[cfg(feature = "testing")]
            if outputs.capture_synced_media() {
                for (&stream, image) in &images {
                    capture_records(&*outputs, stream, image)?;
                }
            }
            let (work, incoming) = mpsc::channel(WORK_QUEUE);
            let (snapshots, snapshot_requests) = mpsc::channel(8);
            let (schedule_forget, scheduled) = mpsc::channel(SCHEDULED_FORGETS);
            let engine = Runtime {
                config,
                clock,
                storage,
                ledger,
                outputs,
                images,
                create_floor,
                activity,
                cache,
                inline_plans: false,
                snapshot_requests,
                schedule_forget,
            };
            let keeper = Self {
                work,
                snapshots,
                scheduled: Arc::new(tokio::sync::Mutex::new(scheduled)),
            };
            #[cfg(feature = "testing")]
            if schedule.is_some() {
                let mut engine = engine;
                engine.inline_plans = true;
                return Ok((keeper, tokio::spawn(engine.run(incoming))));
            }
            let handle = tokio::runtime::Handle::current();
            let join = tokio::task::spawn_blocking(move || handle.block_on(engine.run(incoming)));
            Ok((keeper, join))
        }

        /// Decide one request from an authenticated caller. The transport
        /// derives `caller` from the mTLS peer certificate (I5).
        pub async fn call(
            &self,
            caller: Caller,
            request: Request,
        ) -> Result<Reply, TransportError> {
            // The transport server decides a first segment's root before it
            // gets here (`transport::serve_connection`); without an archive
            // store `Create` is a plain `Join`.
            let request = match request {
                Request::Create {
                    stream, genesis, ..
                } => Request::kernel(
                    stream,
                    crate::stream::keeper::kernel::KRequest::Join { genesis },
                ),
                // Segments are served beside the kernel (`log::store`), by
                // the transport; a kernel keeper alone holds none.
                Request::Segment { .. } => {
                    return Ok(Reply::Refused(
                        crate::stream::keeper::kernel::service_refusal(
                            crate::stream::keeper::kernel::ServiceStatus::Unavailable,
                        ),
                    ));
                }
                request => request,
            };
            let (response, receive) = oneshot::channel();
            self.work
                .send(Work::Request {
                    caller,
                    request,
                    response,
                })
                .await
                .map_err(|_| TransportError::Unreachable)?;
            receive.await.map_err(|_| TransportError::Unreachable)
        }

        /// A local scrub or read checksum finding selects only its stream for
        /// loss. There is no wire variant for this work.
        pub async fn report_loss(&self, stream: StreamId) -> Result<(), TransportError> {
            self.work
                .send(Work::Lose(stream))
                .await
                .map_err(|_| TransportError::Unreachable)
        }

        /// A copy of the committed state, for the archive driver.
        pub async fn source(&self) -> Result<Snapshot, TransportError> {
            let (response, receive) = oneshot::channel();
            self.snapshots
                .send(response)
                .await
                .map_err(|_| TransportError::Unreachable)?;
            receive.await.map_err(|_| TransportError::Unreachable)
        }

        /// Apply a keeper action outside `step`: WAL first, then `σ`. The
        /// kernel re-checks admissibility (`forget_*_admits`) against the
        /// current image with `facts`, which the driver gathered itself (I8).
        /// The reply is `Forgot` with what the copy holds afterwards.
        pub async fn apply_maintenance(
            &self,
            action: Maintenance,
            facts: ForgetFacts,
        ) -> Result<Reply, TransportError> {
            let (response, receive) = oneshot::channel();
            self.work
                .send(Work::Maintain {
                    action,
                    facts,
                    response: Some(response),
                })
                .await
                .map_err(|_| TransportError::Unreachable)?;
            receive.await.map_err(|_| TransportError::Unreachable)
        }

        /// The next segment a `Forget` request scheduled for checking.
        pub async fn next_scheduled_forget(&self) -> Option<StreamId> {
            self.scheduled.lock().await.recv().await
        }
    }

    #[derive(Default)]
    pub(super) struct Cache {
        shares: HashMap<StreamId, Shares>,
        #[cfg(feature = "testing")]
        test_heads: HashMap<StreamId, (usize, Vec<Certificate>)>,
    }

    struct Runtime {
        config: KernelKeeperConfig,
        clock: Instant,
        storage: Engine,
        ledger: Ledger06,
        outputs: Arc<dyn Outputs>,
        images: Images,
        create_floor: Lsn,
        activity: ActivityImage,
        cache: Cache,
        inline_plans: bool,
        snapshot_requests: mpsc::Receiver<oneshot::Sender<Snapshot>>,
        schedule_forget: mpsc::Sender<StreamId>,
    }

    struct WaitingRead {
        work: Work,
        stream: StreamId,
        from: Lsn,
        deadline: Instant,
    }

    fn empty_live_page(images: &Images, stream: StreamId, from: Lsn) -> bool {
        let Ok(image) = live_image(images.get(&stream)) else {
            return false;
        };
        let Life::Live(state) = &image.meta else {
            return false;
        };
        from >= state.floor && from > image.committed_cut().0 && !ended(image)
    }

    impl Runtime {
        fn snapshot(&self) -> Snapshot {
            Snapshot {
                images: self
                    .images
                    .iter()
                    .filter(|(_, image)| matches!(image.meta, Life::Live(_)))
                    .map(|(&stream, image)| (stream, image.clone()))
                    .collect(),
            }
        }

        async fn run(mut self, mut incoming: mpsc::Receiver<Work>) -> io::Result<()> {
            let mut waiting = Vec::<WaitingRead>::new();
            let mut batch = Vec::with_capacity(MAX_ROUND_WORK);
            let mut newly_received = Vec::with_capacity(MAX_ROUND_WORK);
            loop {
                while let Ok(response) = self.snapshot_requests.try_recv() {
                    let _ = response.send(self.snapshot());
                }
                let now = Instant::now();
                let mut pending = Vec::with_capacity(waiting.len());
                for read in waiting.drain(..) {
                    if read.deadline <= now
                        || !empty_live_page(&self.images, read.stream, read.from)
                    {
                        batch.push(read.work);
                    } else {
                        pending.push(read);
                    }
                }
                waiting = pending;
                if batch.is_empty() {
                    let count = match waiting.iter().map(|read| read.deadline).min() {
                        Some(deadline) => tokio::select! {
                            count = incoming.recv_many(&mut newly_received, MAX_ROUND_WORK) => count,
                            Some(response) = self.snapshot_requests.recv() => {
                                let _ = response.send(self.snapshot());
                                continue;
                            }
                            () = sleep_until(deadline) => continue,
                        },
                        None => tokio::select! {
                            count = incoming.recv_many(&mut newly_received, MAX_ROUND_WORK) => count,
                            Some(response) = self.snapshot_requests.recv() => {
                                let _ = response.send(self.snapshot());
                                continue;
                            }
                        },
                    };
                    if count == 0 {
                        return Ok(());
                    }
                    for work in newly_received.drain(..) {
                        match &work {
                            Work::Request {
                                request:
                                    Request::Read {
                                        stream,
                                        from,
                                        max,
                                        wait_ms,
                                    },
                                ..
                            } if *max != 0
                                && *wait_ms != 0
                                && waiting.len() < WORK_QUEUE
                                && empty_live_page(&self.images, *stream, *from) =>
                            {
                                let (stream, from) = (*stream, *from);
                                let deadline =
                                    Instant::now() + Duration::from_millis(u64::from(*wait_ms));
                                waiting.push(WaitingRead {
                                    work,
                                    stream,
                                    from,
                                    deadline,
                                });
                            }
                            _ => batch.push(work),
                        }
                    }
                    if batch.is_empty() {
                        continue;
                    }
                }
                let now = self.clock.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                let mut inspected = HashSet::new();
                let mut losses = Vec::new();
                let mut learner_gaps = HashSet::new();
                for work in &batch {
                    let Work::Request { request, .. } = work else {
                        continue;
                    };
                    let id = match request {
                        Request::Kernel { stream, .. }
                        | Request::Read { stream, .. }
                        | Request::Chain { stream, .. }
                        | Request::Leaves { stream, .. }
                        | Request::Path { stream, .. } => *stream,
                        _ => continue,
                    };
                    let Some(image) = self.images.get(&id) else {
                        continue;
                    };
                    if inspected.insert(id) {
                        match check_ledger(&self.ledger, self.config.keeper, id, image) {
                            Ok(LedgerCheck::Intact) => (),
                            Ok(LedgerCheck::Repaired) => {
                                learner_gaps.insert(id);
                            }
                            Ok(LedgerCheck::Lost) => losses.push(Work::Lose(id)),
                            Err(error) => return self.storage.fail(error).await,
                        }
                    }
                }
                let free = match self.storage.wal.free_bytes() {
                    Ok(free) => free,
                    Err(error) => return self.storage.fail(error).await,
                };
                let mut input = round_input(&self.config, now, free);
                input.learner_gaps = learner_gaps;
                #[cfg(feature = "testing")]
                {
                    input.outputs = Some(Arc::clone(&self.outputs));
                }
                #[cfg(test)]
                {
                    input.sample_idle_once_per_round = self.outputs.sample_idle_once_per_round();
                }
                let plan = match plan_round(
                    &mut self.images,
                    &mut self.create_floor,
                    &mut self.activity,
                    losses.into_iter().chain(batch.drain(..)),
                    input,
                    |images, caller, request| {
                        dispatch(
                            images,
                            caller,
                            request,
                            Arc::clone(&self.outputs),
                            &self.cache,
                            self.inline_plans,
                        )
                    },
                ) {
                    Ok(plan) => plan,
                    Err(error) => return self.storage.fail(error).await,
                };
                for stream in &plan.schedule {
                    // A full queue only delays a forget: the driver's own
                    // pass checks every segment again.
                    let _ = self.schedule_forget.try_send(*stream);
                }
                execute_plan(
                    &mut self.storage,
                    &self.ledger,
                    plan,
                    #[cfg(feature = "testing")]
                    &self.images,
                    self.config.keeper,
                    &*self.outputs,
                    &mut self.cache,
                )
                .await?;
                if self
                    .storage
                    .wal
                    .cover()
                    .sequence
                    .saturating_sub(self.storage.checkpoint_sequence)
                    >= CHECKPOINT_SEGMENTS
                {
                    match self.snapshot_fits() {
                        Ok(true) => (),
                        Ok(false) => continue,
                        Err(error) => return self.storage.fail(error).await,
                    }
                    let create_floor = self.create_floor;
                    self.storage
                        .checkpoint(|rows| snapshot_images(&self.images, create_floor, rows))
                        .await?;
                    let load = || -> io::Result<(Images, Lsn)> {
                        let (_, rows) = crate::stream::keeper::checkpoint::open_checkpoint06(
                            self.storage.wal.root(),
                        )?
                        .ok_or_else(|| {
                            invalid("LKKEEP06 checkpoint index vanished after publication")
                        })?;
                        let (packed, _) = load_images(Some(rows))?;
                        Ok(packed)
                    };
                    (self.images, self.create_floor) = match load() {
                        Ok(state) => state,
                        Err(error) => return self.storage.fail(error).await,
                    };
                }
            }
        }

        fn snapshot_fits(&self) -> io::Result<bool> {
            let free = self
                .storage
                .wal
                .free_bytes()?
                .saturating_sub(pending_leaf_budget(&self.images));
            let reserve = self.config.reserve_bytes;
            if free.saturating_sub(reserve) < CHECKPOINT_METADATA_BYTES {
                return Ok(false);
            }
            let bytes = snapshot_bytes(&self.images)?.saturating_add(CHECKPOINT_METADATA_BYTES);
            Ok(reserve_admits(true, free, reserve, bytes))
        }
    }

    enum LedgerCheck {
        Intact,
        Repaired,
        Lost,
    }

    fn check_ledger(
        ledger: &Ledger06,
        keeper: KeeperId,
        stream: StreamId,
        image: &Image,
    ) -> io::Result<LedgerCheck> {
        let forgotten = image.forgotten.records;
        match ledger.coverage(stream, forgotten, image.retained_leaves())? {
            LeafCoverage::Complete => Ok(LedgerCheck::Intact),
            LeafCoverage::Missing { through }
                if matches!(image.meta, Life::Live(_)) && !image.ensemble().contains(&keeper) =>
            {
                // The published learner image can reconstruct the exact missing
                // suffix. Its current Accept must retry after the repair.
                let values = image
                    .retained_leaves()
                    .skip(through.saturating_sub(forgotten) as usize)
                    .collect();
                ledger.fill(&LeafFill {
                    stream,
                    forgotten,
                    previous: through,
                    values,
                })?;
                Ok(LedgerCheck::Repaired)
            }
            _ => Ok(LedgerCheck::Lost),
        }
    }

    fn round_input(config: &KernelKeeperConfig, now: u64, free: u64) -> RoundInput {
        RoundInput {
            now,
            free,
            reserve: config.reserve_bytes,
            keeper: config.keeper,
            key: config.key,
            journal: config.journal,
            cell: config.cell.clone(),
            q_cell_ms: config.q_cell_ms,
            learner_gaps: HashSet::new(),
            #[cfg(feature = "testing")]
            outputs: None,
            #[cfg(test)]
            sample_idle_once_per_round: false,
        }
    }

    async fn execute_plan(
        storage: &mut Engine,
        ledger: &Ledger06,
        plan: KernelPlan,
        #[cfg(feature = "testing")] images: &Images,
        keeper: KeeperId,
        outputs: &dyn Outputs,
        cache: &mut Cache,
    ) -> io::Result<()> {
        for fill in &plan.fills {
            let through = fill.previous + fill.values.len() as u64;
            match ledger.fill(fill) {
                Ok(durable) if may_discard(through, durable) => (),
                Ok(_) => {
                    return storage
                        .fail(invalid("LKKEEP06 floor exceeds durable leaf coverage"))
                        .await;
                }
                Err(error) => return storage.fail(error).await,
            }
        }
        #[cfg(feature = "testing")]
        let dirty = if outputs.capture_synced_media() {
            plan.round
                .entries
                .iter()
                .map(|(stream, _)| *stream)
                .collect::<std::collections::BTreeSet<_>>()
        } else {
            Default::default()
        };
        let forgets = plan.forgets;
        let sign = plan.sign;
        storage
            .run_round(plan.round, |deliveries| {
                #[cfg(feature = "testing")]
                for stream in dirty {
                    if let Some(image) = images.get(&stream) {
                        capture_records(outputs, stream, image)?;
                    }
                }
                if let Some(keys) = outputs.history_keys() {
                    return sign_round(keeper, &keys.0, sign, deliveries, cache);
                }
                #[cfg(feature = "testing")]
                for job in sign {
                    let (stream, image, delivery) = signing_view(job);
                    let entries = image.committed();
                    let cut = entries.len();
                    let Some(genesis) = image.genesis() else {
                        continue;
                    };
                    let entry = cache
                        .test_heads
                        .entry(stream)
                        .or_insert_with(|| (cut, outputs.sign(stream, genesis, entries)));
                    if entry.0 != cut {
                        *entry = (cut, outputs.sign(stream, genesis, entries));
                    }
                    if let Some(index) = delivery {
                        attach_observed(deliveries, index, entry.1.clone())?;
                    }
                }
                Ok(())
            })
            .await?;
        // The forget entries are durable: the ledger may shrink now. A crash
        // before this leaves extra ledger words, which `coverage` skips.
        for forget in forgets {
            let result = match forget {
                LedgerForget::Leaves { stream, records } => ledger.forget(stream, records),
                LedgerForget::Segment(stream) => {
                    cache.shares.remove(&stream);
                    ledger.remove(stream)
                }
            };
            if let Err(error) = result {
                return storage.fail(error).await;
            }
        }
        Ok(())
    }

    #[cfg(feature = "testing")]
    fn capture_records(outputs: &dyn Outputs, stream: StreamId, image: &Image) -> io::Result<()> {
        let mut records = Vec::new();
        let first = image.first_position().0;
        let mut at = Lsn(first);
        for (index, entry) in image.entries.iter().enumerate() {
            if matches!(entry, Entry::Record(_)) {
                at.0 += 1;
                if let Some(record) = image.payload(index)? {
                    records.push((at, record));
                }
            }
        }
        outputs.synced_records(stream, records);
        Ok(())
    }

    #[cfg(all(test, feature = "testing"))]
    #[test]
    fn synced_media_keeps_the_masking_bit() -> io::Result<()> {
        use journal_contract::Record as Body;
        use std::sync::Mutex;

        #[derive(Default)]
        struct Capture(Mutex<Vec<(Lsn, Body)>>);

        impl Outputs for Capture {
            fn stamp(&self, _challenge: Digest) -> Option<Stamp> {
                None
            }

            fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
                None
            }

            fn synced_records(&self, _stream: StreamId, records: Vec<(Lsn, Body)>) {
                *self.0.lock().unwrap() = records;
            }
        }

        let bytes = bytes::Bytes::from_static(b"record");
        let plain = Body::plain(bytes.clone());
        let masking = Body::masking(bytes);
        let image = Image {
            entries: vec![
                Entry::Record(Record::Payload(plain.clone())),
                Entry::Record(Record::Payload(masking.clone())),
            ],
            ..Image::default()
        };
        let capture = Capture::default();
        capture_records(&capture, StreamId(10), &image)?;
        assert_eq!(
            capture.0.into_inner().unwrap(),
            vec![(Lsn(1), plain), (Lsn(2), masking)]
        );
        Ok(())
    }

    fn signing_view(job: AfterSync) -> (StreamId, Image, Option<usize>) {
        match job {
            AfterSync::Observe {
                delivery,
                stream,
                image,
            } => (stream, image, Some(delivery)),
            AfterSync::Committed { stream, image } => (stream, image, None),
        }
    }

    pub(super) fn sign_round(
        keeper: KeeperId,
        keys: &HistoryKeyring,
        jobs: Vec<AfterSync>,
        deliveries: &mut [Option<Delivery<Reply>>],
        cache: &mut Cache,
    ) -> io::Result<()> {
        let mut items = Vec::new();
        let mut views = Vec::new();
        for job in jobs {
            let (stream, image, delivery) = signing_view(job);
            let Some(genesis) = image.genesis() else {
                continue;
            };
            let base = genesis.base.0;
            let chain = image.history_chain()?;
            let head = chain.head;
            let cutting_link = chain.committed_link;
            let cached = cache.shares.entry(stream).or_default();
            let signed = cached.signed_through(&chain, keeper, keys);
            let want_head = cached.observed(&chain).is_empty();
            if want_head || signed < cutting_link {
                // The segment tree continues from the forgotten frontier.
                // Roots are keyed by virtual position.
                let mut frontier: Frontier = image.forgotten.frontier.clone();
                let mut roots = HashMap::new();
                roots.insert(base + frontier.size(), frontier.root());
                for entry in image.committed() {
                    match entry {
                        Entry::Record(record) => frontier.push(
                            Leaf {
                                payload_sha256: record_leaf(record),
                            }
                            .hash(),
                        ),
                        Entry::Link(_) => {
                            roots
                                .entry(base + frontier.size())
                                .or_insert_with(|| frontier.root());
                        }
                    }
                }
                roots.entry(head.0).or_insert_with(|| frontier.root());
                let root_at = |lsn: Lsn| Ok(roots.get(&lsn.0).copied());
                items.extend(attest::statements(
                    &chain, keeper, keys, signed, want_head, root_at,
                )?);
            }
            views.push((chain, delivery));
        }
        let signed = attest::sign_round(keeper, keys, &items);
        for (chain, delivery) in views {
            let cached = cache.shares.entry(chain.stream).or_default();
            cached.keep(
                &chain,
                signed
                    .iter()
                    .filter(|share| share.certificate.statement.stream == chain.stream)
                    .map(|share| RoundShare {
                        certificate: share.certificate.clone(),
                        governs: share.governs,
                    }),
            );
            if let Some(index) = delivery {
                attach_observed(deliveries, index, cached.observed(&chain))?;
            }
        }
        Ok(())
    }

    fn attach_observed(
        deliveries: &mut [Option<Delivery<Reply>>],
        index: usize,
        signed: Vec<Certificate>,
    ) -> io::Result<()> {
        let Some(delivery) = deliveries.get_mut(index).and_then(Option::as_mut) else {
            return Err(invalid("missing LKKEEP06 attestation delivery"));
        };
        let Output::Reply(Reply::Kernel {
            kernel: KReply::Observed { .. },
            shares,
        }) = &mut delivery.output
        else {
            return Err(invalid("LKKEEP06 attestation delivery is not an Observe"));
        };
        *shares = signed;
        Ok(())
    }

    fn refused(status: crate::stream::keeper::kernel::ServiceStatus) -> Output<Reply> {
        Output::Reply(Reply::Refused(service_refusal(status)))
    }

    pub(super) fn dispatch(
        images: &Images,
        caller: &Caller,
        request: Request,
        outputs: Arc<dyn Outputs>,
        cache: &Cache,
        inline_plans: bool,
    ) -> io::Result<Output<Reply>> {
        let reply = match request {
            Request::Stamp { challenge } => {
                return Ok(run_plan(inline_plans, move || {
                    node_reply(outputs.stamp(challenge), Reply::Stamp)
                }));
            }
            Request::Enrollment => {
                return Ok(run_plan(inline_plans, move || {
                    node_reply(outputs.enrollment(), |(entry, possession)| {
                        Reply::Enrollment { entry, possession }
                    })
                }));
            }
            Request::List {
                cursor,
                member,
                max,
            } => {
                // Listing exposes every segment on the keeper: the pool
                // manager, repairers and keepers only.
                if matches!(caller.role, journal_history::kernel::Role::Node) {
                    return Ok(refused(
                        crate::stream::keeper::kernel::ServiceStatus::Unauthorized,
                    ));
                }
                list(images, cursor, member, max)
            }
            Request::Read {
                stream, from, max, ..
            } => read(images.get(&stream), caller, from, max)?,
            Request::Chain { stream, from } => {
                let (image, genesis) = match chain_source(images.get(&stream), caller) {
                    Ok(source) => source,
                    Err(status) => return Ok(refused(status)),
                };
                let store = &image.store.certified;
                let links = cache.shares.get(&stream).map_or_else(
                    || {
                        store
                            .links()
                            .filter(|link| link.link.index > from)
                            .cloned()
                            .collect()
                    },
                    |shares| shares.links(store, from),
                );
                Reply::Chain {
                    genesis: genesis.clone(),
                    links,
                    certified: store.head().cloned(),
                }
            }
            Request::Leaves { stream, from, max } => {
                let image = match readable_image(images.get(&stream), caller) {
                    Ok(image) => image,
                    Err(status) => return Ok(refused(status)),
                };
                // `from` is the virtual position of the first leaf wanted.
                if from <= image.first_position() {
                    return Ok(refused(crate::stream::keeper::kernel::ServiceStatus::Trimmed(
                        Lsn(image.first_position().0 + 1),
                    )));
                }
                let leaves = image
                    .committed_records()
                    .filter(|(at, _, _)| *at >= from)
                    .take(max.min(LIST_MAX) as usize)
                    .map(|(_, _, record)| Leaf {
                        payload_sha256: record_leaf(record),
                    })
                    .collect();
                Reply::Leaves { leaves }
            }
            Request::Path { stream, at, size } => {
                let image = match path_source(images.get(&stream), caller, at, size) {
                    Ok(image) => image,
                    Err(status) => return Ok(refused(status)),
                };
                // Per-segment tree: leaf `i` is the record at `base + i + 1`.
                // A path needs every leaf, so the forgotten prefix must be
                // empty (`path_source` checked `at` is retained).
                if image.forgotten.records != 0 {
                    return Ok(refused(crate::stream::keeper::kernel::ServiceStatus::Trimmed(
                        Lsn(image.first_position().0 + 1),
                    )));
                }
                let base = image.first_position().0;
                let index = (at.0 - base - 1) as usize;
                let tree_size = (size.0 - base) as usize;
                let mut record = None;
                let hashes = committed_leaves(image)
                    .take(tree_size)
                    .enumerate()
                    .map(|(i, leaf)| {
                        if i == index {
                            record = Some(leaf);
                        }
                        leaf.hash()
                    })
                    .collect::<Vec<_>>();
                let path = merkle::path::<merkle::Sha256Tree>(&hashes, index)
                    .expect("index within checked committed size");
                Reply::Path {
                    leaf: record.expect("index within checked committed size"),
                    path,
                }
            }
            Request::Kernel { .. }
            | Request::RaiseCreateFloor { .. }
            | Request::Forget { .. }
            | Request::Shed { .. }
            | Request::Create { .. }
            | Request::Segment { .. } => {
                unreachable!("planned by the kernel")
            }
        };
        Ok(Output::Reply(reply))
    }

    fn committed_leaves(image: &Image) -> impl Iterator<Item = Leaf> + '_ {
        image.committed().iter().filter_map(|entry| match entry {
            Entry::Record(record) => Some(Leaf {
                payload_sha256: record_leaf(record),
            }),
            Entry::Link(_) => None,
        })
    }

    fn ended(image: &Image) -> bool {
        image
            .committed_links()
            .any(|link| matches!(link.kind, LinkKind::End { .. }))
    }

    /// Records from virtual position `from`, within this segment.
    fn read(image: Option<&Image>, caller: &Caller, from: Lsn, max: u32) -> io::Result<Reply> {
        let (image, floor) = match read_source(image, caller, from) {
            Ok(source) => source,
            Err(status) => return Ok(Reply::Refused(service_refusal(status))),
        };
        let head = image.committed_cut().0;
        let ended = ended(image);
        let mut bytes = 0;
        let mut records = Vec::new();
        for (at, index, record) in image.committed_records() {
            if at < from {
                continue;
            }
            if records.len() >= max.min(LIST_MAX) as usize {
                break;
            }
            let Record::Payload(payload) = record else {
                return Err(invalid("LKKEEP06 retained page lacks its bytes"));
            };
            bytes += payload.len();
            if !records.is_empty() && bytes > READ_DATA_BYTES {
                break;
            }
            let persisted = image
                .payload(index)?
                .ok_or_else(|| invalid("LKKEEP06 retained page lacks its bytes"))?;
            records.push((at, persisted.bytes));
        }
        Ok(Reply::Records {
            floor,
            records,
            head,
            ended,
        })
    }

    fn list(images: &Images, cursor: Option<StreamId>, member: KeeperId, max: u32) -> Reply {
        let mut ids = images
            .keys()
            .filter(|id| cursor.is_none_or(|cursor| id.0 > cursor.0))
            .collect::<Vec<_>>();
        ids.sort_unstable_by_key(|id| id.0);
        let streams = ids
            .into_iter()
            .filter_map(|&stream| {
                let image = &images[&stream];
                let status = match image.meta {
                    Life::Live(_) => CopyStatus::Live,
                    Life::Gone => CopyStatus::Gone,
                    Life::Absent => return None,
                };
                let ensemble = image.ensemble();
                (member.0 == 0 || ensemble.contains(&member) || status != CopyStatus::Live)
                    .then_some(ListedStream {
                        stream,
                        status,
                        ensemble,
                    })
            })
            .take(max.min(LIST_MAX) as usize)
            .collect();
        Reply::Listed(streams)
    }
}
