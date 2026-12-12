//! Durable source WAL fences between predecessor and successor ranges.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use logkeeper_contract::{
    AdvanceStream, Digest32, RangeTransition, Scope, SourceIncarnation, root_digest,
};
use parking_lot::Mutex;

use super::advance_error::AdvanceStoreError;
use super::format::{corrupt, publish};

const MAGIC: &[u8] = &super::format::store_magic(b"LKBOUND");
const ENTRY: usize = 32 + 8 * 4;

#[derive(Clone, Copy, Default)]
pub(super) struct Bounds {
    pub(super) after: u64,
    pub(super) through: Option<Boundary>,
}

#[derive(Clone, Copy)]
pub(super) struct Boundary {
    pub(super) offset: u64,
    pub(super) at_us: i64,
    pub(super) view: u64,
}

#[derive(Default)]
struct Plan {
    view: u64,
    cut: u64,
    transition: Digest32,
    streams: BTreeMap<Digest32, Bounds>,
    failed: bool,
}

#[derive(Default)]
pub(super) struct SourceRoutes {
    plans: Mutex<HashMap<Digest32, Arc<Mutex<Option<Plan>>>>>,
}

impl SourceRoutes {
    pub(super) fn synchronize<T>(
        &self,
        directory: &Path,
        scope: &Scope,
        source: SourceIncarnation,
        operation: impl FnOnce() -> T,
    ) -> T {
        let (slot, _) = self.slot(directory, scope, source);
        let _held = slot.lock();
        operation()
    }

    pub(super) fn with_bounds<T>(
        &self,
        directory: &Path,
        stream: &AdvanceStream,
        source: SourceIncarnation,
        number: impl FnOnce(Bounds) -> io::Result<T>,
    ) -> io::Result<T> {
        let (slot, path) = self.slot(directory, &stream.scope, source);
        let mut slot = slot.lock();
        let plan = load(&mut slot, &path)?;
        let bounds = plan
            .streams
            .get(&stream_digest(stream))
            .copied()
            .unwrap_or_default();
        // Freeze waits for every assignment already in this source scope.
        // Segment WAL publication uses a separate lock.
        number(bounds)
    }

    pub(super) fn apply(
        &self,
        directory: &Path,
        transition: &RangeTransition,
        source: SourceIncarnation,
        sample: impl FnOnce() -> io::Result<(u64, i64)>,
    ) -> io::Result<()> {
        if !transition.valid() {
            return Err(io::Error::other(AdvanceStoreError::Invalid(
                "invalid range transition",
            )));
        }
        let (slot, path) = self.slot(directory, &transition.scope, source);
        let mut slot = slot.lock();
        let plan = load(&mut slot, &path)?;
        let digest = transition_digest(transition);
        if transition.view == plan.view {
            return if digest == plan.transition {
                Ok(())
            } else {
                Err(corrupt("conflicting range transition"))
            };
        }
        if transition.view < plan.view {
            return if transition.predecessors.iter().all(|stream| {
                plan.streams
                    .get(&stream_digest(stream))
                    .and_then(|bounds| bounds.through)
                    .is_some_and(|closed| closed.view == transition.view)
            }) {
                Ok(())
            } else {
                Err(corrupt("range transition regressed"))
            };
        }
        let (cut, at_us) = sample()?;
        if cut < plan.cut {
            return Err(corrupt("source range cut regressed"));
        }
        let mut streams = plan.streams.clone();
        for stream in &transition.predecessors {
            let bounds = streams.entry(stream_digest(stream)).or_default();
            if bounds.through.is_some() || bounds.after > cut {
                return Err(corrupt("range already fenced"));
            }
            bounds.through = Some(Boundary {
                offset: cut,
                at_us,
                view: transition.view,
            });
        }
        for stream in &transition.successors {
            if streams
                .insert(
                    stream_digest(stream),
                    Bounds {
                        after: cut,
                        through: None,
                    },
                )
                .is_some()
            {
                return Err(corrupt("range identity was already opened"));
            }
        }
        let next = Plan {
            view: transition.view,
            cut,
            transition: digest,
            streams,
            failed: false,
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("generated source route name");
        if let Err(error) = publish(directory, name, |file| next.write(file)) {
            // The new route may have been renamed before its directory sync failed.
            // Keep every source assignment fenced until recovery selects one plan.
            plan.failed = true;
            return Err(error);
        }
        *plan = next;
        Ok(())
    }

    fn slot(
        &self,
        directory: &Path,
        scope: &Scope,
        source: SourceIncarnation,
    ) -> (Arc<Mutex<Option<Plan>>>, PathBuf) {
        let mut key = Vec::new();
        for name in [scope.cell.as_str(), scope.pool.as_str()] {
            key.push(name.len() as u8);
            key.extend_from_slice(name.as_bytes());
        }
        key.extend_from_slice(&source.keeper.0.to_be_bytes());
        key.extend_from_slice(&source.incarnation.to_be_bytes());
        let digest = root_digest(&key);
        let name = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        (
            self.plans.lock().entry(digest).or_default().clone(),
            directory.join(format!("range-{name}")),
        )
    }
}

impl Plan {
    fn write(&self, file: &mut File) -> io::Result<()> {
        file.write_all(MAGIC)?;
        file.write_all(&self.view.to_be_bytes())?;
        file.write_all(&self.cut.to_be_bytes())?;
        file.write_all(&self.transition)?;
        for (stream, bounds) in &self.streams {
            file.write_all(stream)?;
            file.write_all(&bounds.after.to_be_bytes())?;
            let (offset, at_us, view) = bounds
                .through
                .map_or((0, 0, 0), |cut| (cut.offset, cut.at_us, cut.view));
            file.write_all(&offset.to_be_bytes())?;
            file.write_all(&at_us.to_be_bytes())?;
            file.write_all(&view.to_be_bytes())?;
        }
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.strip_prefix(MAGIC)?;
        let (head, records) = bytes.split_at_checked(48)?;
        let view = u64::from_be_bytes(head[..8].try_into().ok()?);
        let cut = u64::from_be_bytes(head[8..16].try_into().ok()?);
        let transition = head[16..].try_into().ok()?;
        let (records, rest) = records.as_chunks::<ENTRY>();
        if !rest.is_empty() || view <= 1 {
            return None;
        }
        let mut streams = BTreeMap::new();
        for record in records {
            let stream = record[..32].try_into().ok()?;
            let after = u64::from_be_bytes(record[32..40].try_into().ok()?);
            let upper = u64::from_be_bytes(record[40..48].try_into().ok()?);
            let at_us = i64::from_be_bytes(record[48..56].try_into().ok()?);
            let closed = u64::from_be_bytes(record[56..].try_into().ok()?);
            let through = match closed {
                0 if upper == 0 && at_us == 0 => None,
                2.. if closed <= view && upper >= after && upper <= cut => Some(Boundary {
                    offset: upper,
                    at_us,
                    view: closed,
                }),
                _ => return None,
            };
            if after > cut || streams.insert(stream, Bounds { after, through }).is_some() {
                return None;
            }
        }
        Some(Self {
            view,
            cut,
            transition,
            streams,
            failed: false,
        })
    }
}

fn load<'a>(slot: &'a mut Option<Plan>, path: &Path) -> io::Result<&'a mut Plan> {
    if slot.is_none() {
        let plan = match fs::read(path) {
            Ok(bytes) => Plan::decode(&bytes)
                .ok_or_else(|| corrupt("unsupported or invalid source range plan"))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Plan::default(),
            Err(error) => return Err(error),
        };
        *slot = Some(plan);
    }
    let plan = slot.as_mut().expect("loaded range plan");
    if plan.failed {
        return Err(io::Error::other("source range cut failed, reopen keeper"));
    }
    Ok(plan)
}

fn transition_digest(transition: &RangeTransition) -> Digest32 {
    let mut bytes = vec![transition.predecessors.len() as u8];
    for stream in transition.predecessors.iter().chain(&transition.successors) {
        bytes.extend_from_slice(&stream_digest(stream));
    }
    root_digest(&bytes)
}

pub(super) fn stream_digest(stream: &AdvanceStream) -> Digest32 {
    let mut bytes = b"logkeeper/source-advance-wal/v1\0".to_vec();
    for part in [
        stream.scope.cell.as_str().as_bytes(),
        stream.scope.pool.as_str().as_bytes(),
        stream.range.start.as_bytes(),
    ] {
        bytes.push(part.len() as u8);
        bytes.extend_from_slice(part);
    }
    bytes.push(u8::from(stream.range.end.is_some()));
    if let Some(end) = &stream.range.end {
        bytes.push(end.as_bytes().len() as u8);
        bytes.extend_from_slice(end.as_bytes());
    }
    bytes.extend_from_slice(&stream.birth.to_be_bytes());
    root_digest(&bytes)
}
