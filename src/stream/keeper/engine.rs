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
        mut apply: impl FnMut(&mut I, StreamId, Entry06) -> io::Result<()>,
    ) -> io::Result<(Self, I)> {
        let mut wal = WalIo::open(identity, data, keeper, mount)?;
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
            let mut effect = self.gate.advance(Event::Planned { end, held });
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
                effect = self.gate.advance(event);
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
        if let Some(effect) = self.gate.advance(self.wal.failed(error)) {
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
        let mut effect = gate.advance(Event::Planned {
            end,
            held: Vec::new(),
        });
        while let Some(next) = effect {
            let event = wal.execute::<()>(next, &round, &mut []).await.unwrap();
            effect = gate.advance(event);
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
