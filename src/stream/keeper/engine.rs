//! Runtime executor for planned v6 WAL groups.

use std::{
    collections::HashSet,
    fs::File,
    io::{self, BufWriter},
    path::Path,
};

use super::{
    checkpoint::{open_checkpoint06, publish_checkpoint06},
    gate::{Effect, Event, Gate, Token},
    plan::RoundPlan,
    store_id::StoreMount,
    wal::{Delivery, Round, WalIo},
    wal_replay::Entry06,
};
use crate::stream::{
    codec::invalid,
    wire::{KeeperId, StreamId},
};

pub(super) struct Engine {
    pub wal: WalIo,
    gate: Gate,
    in_flight: bool,
    checkpoint_sequence: u64,
}

impl Engine {
    /// Bring the durable image up to the published frontier. A body-damaged
    /// stream is recorded as Gone before the engine is returned to the caller.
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
                if last && matches!(event, Event::Synced(_)) {
                    if let Err(error) = after_sync.take().expect("final group")(&mut deliveries) {
                        return self.fail(error).await;
                    }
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

#[cfg(not(feature = "testing"))]
pub(crate) use kernel_path::{Caller, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs};
#[cfg(feature = "testing")]
pub use kernel_path::{Caller, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs};

mod kernel_path {
    use std::{
        collections::{HashMap, HashSet},
        io,
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    use journal_history::{
        Digest, KeeperId, Lsn, Signer, StreamId,
        attest::{Certificate, Leaf, RosterEntry, merkle, stamp::Stamp},
        kernel::{Entry, LinkKind},
        merkle::Frontier,
    };
    use tokio::{
        sync::{mpsc, oneshot},
        task::JoinHandle,
        time::{Instant, sleep_until},
    };

    use super::Engine;
    use crate::stream::{
        codec::invalid,
        keeper::{
            attest::{self, HistoryKeyring, RoundShare},
            checkpoint::{load_images, snapshot_bytes, snapshot_images},
            kernel::{KReply, Life, Record, service_refusal},
            ledger::{LeafCoverage, LeafFill, Ledger06, may_discard},
            life::Image,
            plan::{
                AfterSync, KernelPlan, RoundInput, Work, apply_replayed, chain_source, live_image,
                node_reply, path_source, pending_leaf_budget, plan_round, read_source,
                reserve_admits, run_plan,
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

    pub struct KernelKeeperConfig {
        pub keeper: KeeperId,
        pub key: [u8; 32],
        pub reserve_bytes: u64,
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
        fn synced_records(&self, _stream: StreamId, _records: Vec<(Lsn, bytes::Bytes)>) {}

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
            _entries: &[Entry<Record<bytes::Bytes>>],
        ) -> Vec<Certificate> {
            Vec::new()
        }
    }

    #[derive(Clone)]
    pub struct KernelKeeper {
        work: mpsc::Sender<Work>,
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
        pub(crate) async fn enroll_scheduled(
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
        pub(crate) async fn reopen_scheduled(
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

        /// Damage the signature on a stopped keeper's stored head and write
        /// the normal checkpoint. The statement and kernel image stay intact.
        #[cfg(feature = "testing")]
        pub(crate) async fn forge_certified_head(
            identity: &Path,
            data: &Path,
            keeper: KeeperId,
            stream: StreamId,
        ) -> io::Result<()> {
            let (mut storage, mut images) = Engine::open(
                identity,
                data,
                keeper,
                StoreMount::Reopen,
                load_images,
                |images, stream, entry| apply_replayed(keeper, images, stream, entry),
            )
            .await?;
            let store = &mut images
                .get_mut(&stream)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such stored stream"))?
                .store
                .certified;
            let mut proof = store.head().cloned().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "no stored certified head")
            })?;
            if proof.shares.is_empty() {
                return Err(invalid("stored certified head has no signatures"));
            }
            for share in &mut proof.shares {
                share.signature[0] ^= 0x80;
            }
            store.forge_head(proof);
            storage
                .checkpoint(|rows| snapshot_images(&images, rows))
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
            let (mut storage, mut images) =
                Engine::recover(wal, data, load_images, |images, stream, entry| {
                    apply_replayed(config.keeper, images, stream, entry)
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
                    &mut activity,
                    lost,
                    round_input(&config, 0, 0),
                    |_, _| unreachable!(),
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
            let engine = Runtime {
                config,
                clock,
                storage,
                ledger,
                outputs,
                images,
                activity,
                cache,
                inline_plans: false,
            };
            #[cfg(feature = "testing")]
            if schedule.is_some() {
                let mut engine = engine;
                engine.inline_plans = true;
                return Ok((Self { work }, tokio::spawn(engine.run(incoming))));
            }
            let handle = tokio::runtime::Handle::current();
            let join = tokio::task::spawn_blocking(move || handle.block_on(engine.run(incoming)));
            Ok((Self { work }, join))
        }

        pub async fn call(
            &self,
            caller: Caller,
            request: Request,
        ) -> Result<Reply, TransportError> {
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
        activity: ActivityImage,
        cache: Cache,
        inline_plans: bool,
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
        async fn run(mut self, mut incoming: mpsc::Receiver<Work>) -> io::Result<()> {
            let mut waiting = Vec::<WaitingRead>::new();
            let mut batch = Vec::with_capacity(MAX_ROUND_WORK);
            let mut newly_received = Vec::with_capacity(MAX_ROUND_WORK);
            loop {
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
                            () = sleep_until(deadline) => continue,
                        },
                        None => {
                            incoming
                                .recv_many(&mut newly_received, MAX_ROUND_WORK)
                                .await
                        }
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
                    &mut self.activity,
                    losses.into_iter().chain(batch.drain(..)),
                    input,
                    |images, request| {
                        dispatch(
                            images,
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
                    self.storage
                        .checkpoint(|rows| snapshot_images(&self.images, rows))
                        .await?;
                    let load = || -> io::Result<Images> {
                        let (_, rows) = crate::stream::keeper::checkpoint::open_checkpoint06(
                            self.storage.wal.root(),
                        )?
                        .ok_or_else(|| {
                            invalid("LKKEEP06 checkpoint index vanished after publication")
                        })?;
                        let (packed, _) = load_images(Some(rows))?;
                        Ok(packed)
                    };
                    self.images = match load() {
                        Ok(images) => images,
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
        match ledger.coverage(stream, image.retained_leaves())? {
            LeafCoverage::Complete => Ok(LedgerCheck::Intact),
            LeafCoverage::Missing { through }
                if matches!(image.meta, Life::Live(_)) && !image.ensemble().contains(&keeper) =>
            {
                // The published learner image can reconstruct the exact missing
                // suffix. Its current Accept must retry after the repair.
                let values = image.retained_leaves().skip(through as usize).collect();
                ledger.fill(&LeafFill {
                    stream,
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
        storage
            .run_round(plan.round, |deliveries| {
                #[cfg(feature = "testing")]
                for stream in dirty {
                    capture_records(outputs, stream, &images[&stream])?;
                }
                if let Some(keys) = outputs.history_keys() {
                    return sign_round(keeper, &keys.0, plan.sign, deliveries, cache);
                }
                #[cfg(feature = "testing")]
                for job in plan.sign {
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
            .await
    }

    #[cfg(feature = "testing")]
    fn capture_records(outputs: &dyn Outputs, stream: StreamId, image: &Image) -> io::Result<()> {
        let mut at = Lsn(0);
        let mut records = Vec::new();
        for (index, entry) in image.entries.iter().enumerate() {
            if matches!(entry, Entry::Record(_)) {
                at.0 += 1;
                if let Some(payload) = image.payload(index)? {
                    records.push((at, payload));
                }
            }
        }
        outputs.synced_records(stream, records);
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
            if image.genesis().is_none() {
                continue;
            }
            let chain = image.history_chain()?;
            let head = chain.head;
            let cutting_link = chain.committed_link;
            let cached = cache.shares.entry(stream).or_default();
            let signed = cached.signed_through(&chain, keeper, keys);
            let want_head = cached.observed(&chain).is_empty();
            if want_head || signed < cutting_link {
                let mut frontier = Frontier::default();
                let mut roots = HashMap::new();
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
                                .entry(frontier.size())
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

    pub(super) fn dispatch(
        images: &Images,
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
            } => list(images, cursor, member, max),
            Request::Read {
                stream, from, max, ..
            } => read(images.get(&stream), from, max)?,
            Request::Chain { stream, from } => {
                let (image, genesis) = match chain_source(images.get(&stream)) {
                    Ok(source) => source,
                    Err(status) => {
                        return Ok(Output::Reply(Reply::Refused(service_refusal(status))));
                    }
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
                let image = match live_image(images.get(&stream)) {
                    Ok(image) => image,
                    Err(status) => {
                        return Ok(Output::Reply(Reply::Refused(service_refusal(status))));
                    }
                };
                let start = usize::try_from(from.0.saturating_sub(1)).unwrap_or(usize::MAX);
                let leaves = committed_leaves(image)
                    .skip(start)
                    .take(max.min(LIST_MAX) as usize)
                    .collect();
                Reply::Leaves { leaves }
            }
            Request::Path { stream, at, size } => {
                let image = match path_source(images.get(&stream), at, size) {
                    Ok(image) => image,
                    Err(status) => {
                        return Ok(Output::Reply(Reply::Refused(service_refusal(status))));
                    }
                };
                let index = (at.0 - 1) as usize;
                let mut record = None;
                let hashes = committed_leaves(image)
                    .take(size.0 as usize)
                    .enumerate()
                    .map(|(i, leaf)| {
                        if i == index {
                            record = Some(leaf.clone());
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
            Request::Kernel { .. } => unreachable!("planned by the kernel"),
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
            .committed()
            .iter()
            .any(|entry| matches!(entry, Entry::Link(link) if matches!(link.kind, LinkKind::End)))
    }

    fn read(image: Option<&Image>, from: Lsn, max: u32) -> io::Result<Reply> {
        let (image, floor) = match read_source(image, from) {
            Ok(source) => source,
            Err(status) => return Ok(Reply::Refused(service_refusal(status))),
        };
        let head = image.committed_cut().0;
        let ended = ended(image);
        let mut at = Lsn(0);
        let mut bytes = 0;
        let mut records = Vec::new();
        for (index, entry) in image.committed().iter().enumerate() {
            let Entry::Record(record) = entry else {
                continue;
            };
            at.0 += 1;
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
            records.push((at, persisted));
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
                    Life::Departed(_) => CopyStatus::Departed,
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

#[cfg(test)]
mod kernel_tests {
    use std::{io, sync::Arc};

    use bytes::Bytes;
    use journal_history::{
        Digest, JournalId, KeeperId, Lsn, StreamId,
        attest::{Certificate, RosterEntry, stamp::Stamp},
        kernel::{
            Ballot, Entry, Genesis, Guard, Link, LinkKind, Member, Params, QUIET_MIN_MS, Tenure,
        },
    };

    use super::{Caller, KernelKeeper, KernelKeeperConfig, Outputs};
    use crate::stream::{
        keeper::{
            kernel::{IdentityClass, JoinRole, KReply, KRequest, Life, Record},
            ledger::Ledger06,
            life::{Image, Store},
            sigma::StoredEntry,
        },
        kwire::{CopyStatus, Reply, Request},
    };

    struct NoOutputs;
    impl Outputs for NoOutputs {
        fn stamp(&self, challenge: Digest) -> Option<Stamp> {
            let signer = journal_history::Signer::from_seed(&[4; 32]);
            Some(Stamp::sign(&signer, challenge, KeeperId(1), 10, 11))
        }
        fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
            None
        }
    }

    fn config() -> KernelKeeperConfig {
        KernelKeeperConfig {
            keeper: KeeperId(1),
            key: [1; 32],
            reserve_bytes: 4096,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_refuses_a_data_mount_that_cannot_full_sync() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let identity = root.path().join("identity");
        let data = root.path().join("data");
        let (keeper, run) =
            KernelKeeper::enroll(&identity, &data, config(), Arc::new(NoOutputs)).await?;
        drop(keeper);
        run.await.unwrap()?;

        // Keep the enrolled store and WAL intact. The descriptor on the
        // data mount now models a device that refuses the full flush.
        let lock = data.join("LOCK");
        std::fs::remove_file(&lock)?;
        std::os::unix::fs::symlink("/dev/null", &lock)?;
        let error =
            match KernelKeeper::reopen(&identity, &data, config(), Arc::new(NoOutputs)).await {
                Err(error) => error,
                Ok(_) => panic!("keeper opened without a working full sync on its data mount"),
            };
        assert!(
            error
                .to_string()
                .contains(&format!("full sync probe failed for {}", data.display())),
            "{error}"
        );
        Ok(())
    }

    fn caller() -> Caller {
        Caller {
            identity: [7; 32],
            class: IdentityClass::Writer,
        }
    }

    fn genesis() -> Genesis {
        Genesis {
            journal: JournalId(1),
            creator: [7; 32],
            nonce: 42,
            roster_at: Lsn(1),
            params: Params {
                n: 3,
                quiet_ms: QUIET_MIN_MS,
                quota_bytes: 4096,
                max_record_bytes: 1024,
                max_batch_bytes: 1024,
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

    #[test]
    fn one_history_signature_covers_the_committed_cuts_of_multiple_streams() -> io::Result<()> {
        use journal_history::{LinkIndex, Signer, attest::Leaf, merkle::Frontier};
        use tokio::sync::oneshot;

        use super::kernel_path::{Cache, dispatch, sign_round};
        use crate::stream::keeper::{
            attest::HistoryKeyring,
            kernel::Sigma,
            plan::AfterSync,
            sigma::Images,
            wal::{Delivery, Output},
        };

        let root = tempfile::tempdir()?;
        let path = root.path().join("history.pk8");
        let (signer, key) = Signer::generate();
        std::fs::write(&path, key)?;
        let keys = HistoryKeyring::open(&[path], &[0; 32])?;
        let seal = Link {
            epoch: 1,
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: 1,
                tenure: Tenure::Writer,
            },
        };
        let mut jobs = Vec::new();
        let mut images = Images::default();
        let mut deliveries = Vec::new();
        let mut streams = Vec::new();
        for nonce in [42, 43] {
            let mut genesis = genesis();
            genesis.nonce = nonce;
            genesis.members[0].0.key = signer.public_key();
            let stream = genesis.stream_id().unwrap();
            let image = Image {
                meta: Life::Live(Sigma {
                    genesis,
                    promised: None,
                    synced: None,
                    cut: 2,
                    floor: Lsn(1),
                }),
                entries: vec![
                    Entry::Link(seal.clone()),
                    Entry::Record(Record::Payload(Bytes::from_static(b"committed"))),
                ],
                ..Image::default()
            };
            jobs.push(AfterSync::Observe {
                delivery: deliveries.len(),
                stream,
                image: image.clone(),
            });
            images.insert(stream, image);
            streams.push(stream);
            deliveries.push(Some(Delivery {
                done: oneshot::channel().0,
                output: Output::Reply(Reply::kernel(KReply::Observed {
                    len: 2,
                    cut: 2,
                    floor: Lsn(1),
                    promised: None,
                    synced: None,
                    ended: false,
                    retained_bytes: 9,
                    idle_ms: 0,
                    links: vec![seal.clone()],
                })),
            }));
        }

        let mut cache = Cache::default();
        sign_round(KeeperId(1), &keys, jobs, &mut deliveries, &mut cache)?;
        let mut signature = None;
        let mut indices = std::collections::BTreeSet::new();
        for (stream, delivery) in streams.into_iter().zip(deliveries) {
            let Output::Reply(Reply::Kernel { shares, .. }) = delivery.unwrap().output else {
                panic!("expected a held Observe");
            };
            assert_eq!(shares.len(), 1);
            assert_eq!(shares[0].statement.stream, stream);
            assert_eq!(shares[0].statement.root, Leaf::new(b"committed").hash());
            assert_eq!(shares[0].statement.size, 1);
            let share = &shares[0].shares[0];
            assert_eq!(share.round_size, 4);
            assert_eq!(*signature.get_or_insert(share.signature), share.signature);
            assert!(indices.insert(share.index));
            let request = Request::Chain {
                stream,
                from: LinkIndex(0),
            };
            let Output::Reply(Reply::Chain { links, .. }) =
                dispatch(&images, request, Arc::new(NoOutputs), &cache, false)?
            else {
                panic!("expected a Chain reply");
            };
            assert_eq!(links.len(), 1);
            assert_eq!(links[0].root, Frontier::default().root());
            assert_eq!(links[0].shares[0].signature, share.signature);
            assert!(indices.insert(links[0].shares[0].index));
        }
        Ok(())
    }

    async fn call(
        keeper: &KernelKeeper,
        stream: StreamId,
        request: KRequest<Bytes>,
    ) -> KReply<Bytes> {
        match keeper
            .call(caller(), Request::kernel(stream, request))
            .await
            .unwrap()
        {
            Reply::Kernel { kernel, .. } => kernel,
            other => panic!("expected a kernel reply, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stamp_dispatch_uses_no_stream() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let identity = root.path().join("identity");
        let (keeper, run) =
            KernelKeeper::enroll(&identity, &data, config(), Arc::new(NoOutputs)).await?;
        let challenge = [81; 32];
        let client = Caller {
            identity: [8; 32],
            class: IdentityClass::Client,
        };
        let reply = keeper
            .call(client, Request::Stamp { challenge })
            .await
            .unwrap();
        let Reply::Stamp(stamp) = reply else {
            panic!("expected a node stamp")
        };
        assert_eq!(stamp.challenge, challenge);
        assert_eq!((stamp.lower_micros, stamp.upper_micros), (10, 11));
        assert_eq!(stamp.keeper, KeeperId(1));
        drop(keeper);
        run.await.unwrap()
    }

    #[tokio::test]
    async fn join_rejects_genesis_hash_mismatch() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (keeper, run) = KernelKeeper::enroll(
            &root.path().join("identity"),
            &root.path().join("data"),
            config(),
            Arc::new(NoOutputs),
        )
        .await?;
        let genesis = genesis();
        let stream = genesis.stream_id().unwrap();
        let mut other = genesis.clone();
        other.nonce += 1;
        let wrong_stream = other.stream_id().unwrap();
        let join = KRequest::Join {
            genesis,
            role: JoinRole::Create,
        };
        assert_eq!(
            call(&keeper, wrong_stream, join.clone()).await,
            KReply::InvalidLink
        );
        assert_eq!(call(&keeper, stream, join).await, KReply::Joined);
        let reply = keeper
            .call(
                caller(),
                Request::List {
                    cursor: None,
                    member: KeeperId(0),
                    max: 10,
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(reply, Reply::Listed(listed) if listed.len() == 1 && listed[0].stream == stream)
        );
        drop(keeper);
        run.await.unwrap()
    }

    #[tokio::test]
    async fn learner_ledger_gap_refuses_accept_until_repaired() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let (keeper, run) = KernelKeeper::enroll(
            &root.path().join("identity"),
            &data,
            KernelKeeperConfig {
                keeper: KeeperId(4),
                key: [4; 32],
                ..config()
            },
            Arc::new(NoOutputs),
        )
        .await?;
        let genesis = genesis();
        let stream = genesis.stream_id().unwrap();
        assert_eq!(
            call(
                &keeper,
                stream,
                KRequest::Join {
                    genesis,
                    role: JoinRole::Learn
                }
            )
            .await,
            KReply::Joined
        );
        let b = Ballot {
            epoch: 1,
            identity: [7; 32],
            proposal: 1,
            tenure: Tenure::Writer,
        };
        assert!(matches!(
            call(
                &keeper,
                stream,
                KRequest::Promise {
                    b,
                    guard: Guard::None
                }
            )
            .await,
            KReply::Promised { .. }
        ));
        let leaf = [17; 32];
        let entries = vec![
            Entry::Link(Link {
                epoch: 1,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: 1,
                    tenure: Tenure::Writer,
                },
            }),
            Entry::Record(Record::Leaf(leaf)),
        ];
        assert_eq!(
            call(
                &keeper,
                stream,
                KRequest::Accept {
                    b,
                    start: 0,
                    entries,
                    cut: 2,
                    floor: Lsn(2)
                }
            )
            .await,
            KReply::Accepted { len: 2 }
        );
        std::fs::OpenOptions::new()
            .write(true)
            .open(
                data.join("leaves-v6")
                    .join(format!("{:032x}.leaf", stream.0)),
            )?
            .set_len(0)?;
        let ledger = Ledger06::open(&data)?;
        assert!(!ledger.compare(stream, [leaf])?);
        let bytes = Bytes::from_static(b"after the gap");
        let accept = KRequest::Accept {
            b,
            start: 2,
            entries: vec![Entry::Record(Record::Payload(bytes))],
            cut: 3,
            floor: Lsn(2),
        };
        assert_eq!(call(&keeper, stream, accept.clone()).await, KReply::Busy);
        assert!(ledger.compare(stream, [leaf])?);
        let observe = KRequest::Observe {
            b: None,
            after_link: journal_history::LinkIndex(0),
        };
        assert!(matches!(
            call(&keeper, stream, observe).await,
            KReply::Observed { cut: 2, .. }
        ));
        assert_eq!(
            call(&keeper, stream, accept).await,
            KReply::Accepted { len: 3 }
        );
        drop(keeper);
        run.await.unwrap()
    }

    #[tokio::test]
    async fn control_nd5() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let identity = root.path().join("identity");
        let (keeper, run) =
            KernelKeeper::enroll(&identity, &data, config(), Arc::new(NoOutputs)).await?;
        let genesis = genesis();
        let stream = genesis.stream_id().unwrap();
        assert_eq!(
            call(
                &keeper,
                stream,
                KRequest::Join {
                    genesis,
                    role: JoinRole::Create
                }
            )
            .await,
            KReply::Joined
        );
        let b = Ballot {
            epoch: 1,
            identity: [7; 32],
            proposal: 1,
            tenure: Tenure::Writer,
        };
        assert!(matches!(
            call(
                &keeper,
                stream,
                KRequest::Promise {
                    b,
                    guard: Guard::None
                }
            )
            .await,
            KReply::Promised { .. }
        ));
        let digest: Digest = [17; 32];
        let entries = vec![
            Entry::Link(Link {
                epoch: 1,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: 1,
                    tenure: Tenure::Writer,
                },
            }),
            Entry::Record(Record::Leaf(digest)),
        ];
        let accepted = call(
            &keeper,
            stream,
            KRequest::Accept {
                b,
                start: 0,
                entries,
                cut: 2,
                floor: Lsn(2),
            },
        )
        .await;
        assert_eq!(accepted, KReply::Accepted { len: 2 });
        assert!(Ledger06::open(&data)?.compare(stream, [digest])?);
        assert!(!Ledger06::open(&data)?.compare(stream, [digest, digest])?);
        drop(keeper);
        run.await.unwrap()?;
        let (keeper, run) =
            KernelKeeper::reopen(&identity, &data, config(), Arc::new(NoOutputs)).await?;
        assert!(matches!(
            call(
                &keeper,
                stream,
                KRequest::Observe {
                    b: None,
                    after_link: journal_history::LinkIndex(0)
                }
            )
            .await,
            KReply::Observed {
                floor: Lsn(2),
                cut: 2,
                ..
            }
        ));
        drop(keeper);
        run.await.unwrap()
    }

    #[test]
    fn snapshot_preserves_life_and_retained_record_bytes() -> io::Result<()> {
        use crate::stream::codec::MAX_FRAME_BYTES;
        use crate::stream::keeper::{
            checkpoint::{load_images, snapshot_bytes, snapshot_images},
            kernel::{DepartedChain, Sigma},
            sigma::Images,
        };
        use std::io::Seek;
        let g = genesis();
        let stream = g.stream_id().unwrap();
        let mut departed_genesis = g.clone();
        departed_genesis.nonce += 1;
        let gone = StreamId(12);
        let departed = departed_genesis.stream_id().unwrap();
        let b = Ballot {
            epoch: 1,
            identity: [7; 32],
            proposal: 1,
            tenure: Tenure::Writer,
        };
        let link = Link {
            epoch: b.epoch,
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: b.proposal,
                tenure: b.tenure,
            },
        };
        let retained = Bytes::from(vec![0x42; MAX_FRAME_BYTES + 1]);
        let original = Image {
            meta: Life::Live(Sigma {
                genesis: g,
                promised: Some(b),
                synced: Some(b),
                cut: 2,
                floor: Lsn(1),
            }),
            entries: vec![
                Entry::Link(link.clone()),
                Entry::Record(Record::Payload(retained.clone())),
            ],
            ..Image::default()
        };
        let departed_image = Image {
            meta: Life::Departed(DepartedChain {
                links: vec![link],
                committed_links: journal_history::LinkIndex(1),
            }),
            store: Store {
                departed_genesis: Some(departed_genesis),
                ..Store::default()
            },
            ..Image::default()
        };
        let mut missing = Image::default();
        missing.lose();
        let images = Images::from([
            (stream, original),
            (departed, departed_image),
            (gone, missing),
        ]);
        let mut file = tempfile::tempfile()?;
        snapshot_images(&images, &mut file)?;
        assert_eq!(snapshot_bytes(&images)?, file.metadata()?.len());
        file.rewind()?;
        let (opened, lost) = load_images(Some(file))?;
        assert_eq!(lost.len(), 1);
        assert!(lost.contains(&gone));
        for (stream, before) in images {
            assert_eq!(opened[&stream].meta, before.meta);
            assert!(opened[&stream].entries == before.entries);
            assert_eq!(opened[&stream].genesis(), before.genesis());
        }
        assert!(opened[&stream].payload(1)? == Some(retained));
        Ok(())
    }

    #[test]
    fn snapshot_preserves_link_evidence_and_accept_keeps_the_highest_stored_head() -> io::Result<()>
    {
        use std::io::Seek;

        use journal_history::{
            LinkIndex,
            attest::{CertifiedLink, Committed},
        };

        use crate::stream::{
            keeper::{
                checkpoint::{load_images, snapshot_images},
                kernel::{Delta, Sigma},
                sigma::Images,
            },
            kwire::Certified,
        };

        let genesis = genesis();
        let stream = genesis.stream_id().unwrap();
        let ballot = Ballot {
            epoch: 1,
            identity: genesis.creator,
            proposal: 1,
            tenure: Tenure::Writer,
        };
        let mut image = Image {
            meta: Life::Live(Sigma {
                genesis,
                promised: Some(ballot),
                synced: Some(ballot),
                cut: 2,
                floor: Lsn(1),
            }),
            entries: vec![
                Entry::Link(Link {
                    epoch: 1,
                    at: Lsn(0),
                    kind: LinkKind::Seal {
                        proposal: ballot.proposal,
                        tenure: ballot.tenure,
                    },
                }),
                Entry::Record(Record::Payload(Bytes::from_static(b"record"))),
            ],
            ..Image::default()
        };
        let chain = image.history_chain()?;
        let index = LinkIndex(1);
        let head = |size| Certificate {
            statement: Committed {
                stream,
                size,
                root: [8; 32],
                link: index,
                digest: chain.digest(index).unwrap(),
            },
            shares: Vec::new(),
        };
        let link = CertifiedLink {
            link: chain.link(index).unwrap().clone(),
            root: [3; 32],
            shares: Vec::new(),
        };
        let accept = || Delta::Accept {
            start: 2,
            entries: Vec::new(),
            synced: Some(ballot),
            cut: 2,
            floor: Lsn(1),
        };
        image.apply(
            accept(),
            Some(Certified {
                head: head(2),
                links: vec![link.clone()],
            }),
        )?;
        assert!(image.store.certified.head().is_none());

        let mut file = tempfile::tempfile()?;
        snapshot_images(&Images::from([(stream, image)]), &mut file)?;
        file.rewind()?;
        let (mut reopened, _) = load_images(Some(file))?;
        let image = reopened.get_mut(&stream).unwrap();
        assert_eq!(
            image.store.certified.links().collect::<Vec<_>>(),
            vec![&link]
        );
        assert!(image.store.certified.head().is_none());

        for size in [1, 0] {
            image.apply(
                accept(),
                Some(Certified {
                    head: head(size),
                    links: Vec::new(),
                }),
            )?;
        }
        assert_eq!(image.store.certified.head(), Some(&head(1)));
        assert_eq!(
            image.store.certified.links().collect::<Vec<_>>(),
            vec![&link]
        );
        Ok(())
    }

    #[test]
    fn page_checks_pack_after_an_earlier_publication_in_the_round() -> io::Result<()> {
        use super::kernel_path::{Cache, dispatch};
        use crate::stream::{
            keeper::{
                checkpoint::{load_images, snapshot_images},
                kernel::Sigma,
                plan::{RoundInput, Work, plan_round},
                sigma::{ActivityImage, Images},
                wal::Output,
                wal_replay::Entry06,
            },
            kwire::Refusal,
        };
        use std::io::{Read, Seek, SeekFrom, Write};
        use tokio::sync::oneshot;

        let genesis = genesis();
        let stream = genesis.stream_id().unwrap();
        let b = Ballot {
            epoch: 1,
            identity: caller().identity,
            proposal: 1,
            tenure: Tenure::Writer,
        };
        let image = Image {
            meta: Life::Live(Sigma {
                genesis,
                promised: Some(b),
                synced: Some(b),
                cut: 1,
                floor: Lsn(1),
            }),
            entries: vec![
                Entry::Link(Link {
                    epoch: b.epoch,
                    at: Lsn(0),
                    kind: LinkKind::Seal {
                        proposal: b.proposal,
                        tenure: b.tenure,
                    },
                }),
                Entry::Record(Record::Payload(Bytes::from_static(b"retained"))),
            ],
            ..Image::default()
        };
        let mut file = tempfile::tempfile()?;
        snapshot_images(&Images::from([(stream, image)]), &mut file)?;
        file.rewind()?;
        let (mut images, _) = load_images(Some(file.try_clone()?))?;
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        file.seek(SeekFrom::End(-1))?;
        file.write_all(&[last[0] ^ 1])?;

        let mut activity = ActivityImage::recovered([stream], 0);
        activity.record(stream, 7, true);
        let (publish, _) = oneshot::channel();
        let (page, _) = oneshot::channel();
        let plan = plan_round(
            &mut images,
            &mut activity,
            [
                Work::Request {
                    caller: caller(),
                    request: Request::kernel(
                        stream,
                        KRequest::Accept {
                            b,
                            start: 2,
                            entries: Vec::new(),
                            cut: 2,
                            floor: Lsn(1),
                        },
                    ),
                    response: publish,
                },
                Work::Request {
                    caller: caller(),
                    request: Request::Read {
                        stream,
                        from: Lsn(1),
                        max: 1,
                        wait_ms: 0,
                    },
                    response: page,
                },
            ],
            RoundInput {
                now: 10,
                free: 0,
                reserve: 1,
                keeper: KeeperId(1),
                key: [1; 32],
                learner_gaps: Default::default(),
                #[cfg(feature = "testing")]
                outputs: None,
                sample_idle_once_per_round: false,
            },
            |images, request| {
                dispatch(
                    images,
                    request,
                    Arc::new(NoOutputs),
                    &Cache::default(),
                    false,
                )
            },
        )?;
        let held = |index: usize| &plan.round.deliveries[index].as_ref().unwrap().output;
        assert!(matches!(
            held(0),
            Output::Reply(Reply::Kernel {
                kernel: KReply::Accepted { len: 2 },
                ..
            })
        ));
        assert!(matches!(
            held(1),
            Output::Reply(Reply::Refused(Refusal::NotFound))
        ));
        assert!(matches!(images[&stream].meta, Life::Gone));
        assert_eq!(activity.idle_ms(stream, 10), 3);
        assert_eq!(plan.round.entries.len(), 2);
        let (route, bytes) = plan.round.entries.back().unwrap();
        assert_eq!(*route, stream);
        assert!(matches!(Entry06::decode(bytes.clone())?, Entry06::Lose));
        Ok(())
    }

    #[test]
    fn control_nd14() {
        // Exhaustive patterns cease to compile if activity is introduced in
        // either part of this durable image.
        let Image {
            meta,
            entries,
            packed,
            store,
        } = Image::default();
        let Store {
            certified,
            departed_genesis,
        } = store;
        assert!(matches!(meta, Life::Absent));
        assert!(entries.is_empty() && packed.is_empty());
        assert!(certified.head().is_none() && certified.links().next().is_none());
        assert!(departed_genesis.is_none());
    }

    #[tokio::test]
    async fn control_nd16() -> io::Result<()> {
        use crate::stream::kwire::Refusal;

        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let identity = root.path().join("identity");
        let (keeper, run) =
            KernelKeeper::enroll(&identity, &data, config(), Arc::new(NoOutputs)).await?;
        let g = genesis();
        let stream = g.stream_id().unwrap();
        let observe = || {
            Request::kernel(
                stream,
                KRequest::Observe {
                    b: None,
                    after_link: journal_history::LinkIndex(0),
                },
            )
        };
        assert!(matches!(
            keeper.call(caller(), observe()).await.unwrap(),
            Reply::Refused(Refusal::NotFound)
        ));
        assert_eq!(
            call(
                &keeper,
                stream,
                KRequest::Join {
                    genesis: g.clone(),
                    role: JoinRole::Create
                }
            )
            .await,
            KReply::Joined
        );
        keeper.report_loss(stream).await.unwrap();
        assert!(matches!(
            keeper.call(caller(), observe()).await.unwrap(),
            Reply::Kernel {
                kernel: KReply::Gone,
                ..
            }
        ));
        assert_eq!(
            call(
                &keeper,
                stream,
                KRequest::Join {
                    genesis: g.clone(),
                    role: JoinRole::Create
                }
            )
            .await,
            KReply::Gone
        );
        assert!(
            matches!(keeper.call(caller(), Request::List { cursor: None, member: KeeperId(1), max: 1 }).await.unwrap(),
            Reply::Listed(listed) if listed[0].stream == stream && listed[0].status == CopyStatus::Gone)
        );
        drop(keeper);
        run.await.unwrap()?;
        let (keeper, run) =
            KernelKeeper::reopen(&identity, &data, config(), Arc::new(NoOutputs)).await?;
        assert_eq!(
            call(
                &keeper,
                stream,
                KRequest::Join {
                    genesis: g,
                    role: JoinRole::Create
                }
            )
            .await,
            KReply::Gone
        );
        drop(keeper);
        run.await.unwrap()
    }
}

#[cfg(all(test, unix))]
#[test]
fn control_nd19() {
    let device = std::fs::File::open("/dev/null").unwrap();
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the live device handle owns this descriptor throughout the call.
        assert_eq!(unsafe { libc::fsync(device.as_raw_fd()) }, 0);
    }
    assert!(super::durability::sync_full(&device).is_err());
}
