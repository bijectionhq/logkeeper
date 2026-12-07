use std::collections::VecDeque;
use std::io;
use std::sync::Arc;

use logkeeper_contract::SealAdvance;
use parking_lot::Mutex;

pub(crate) const RETENTION_US: i64 = 60_000_000;
pub(crate) const SHARD_BYTES: usize = 64 << 20;

/// The checkpoint index can expire, seek and charge entries without decoding seals.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdvanceMeta {
    pub(crate) sequence: u64,
    pub(crate) accepted_at_us: i64,
    pub(crate) retained_at_us: i64,
    pub(crate) charge: usize,
}

impl AdvanceMeta {
    pub(crate) fn new(entry: &SealAdvance, accepted_at_us: i64, retained_at_us: i64) -> Self {
        // Charge the full genesis even when multiple entries share it.
        Self {
            sequence: entry.sequence,
            accepted_at_us,
            retained_at_us,
            charge: 512 + entry.genesis.bytes().len(),
        }
    }
}

type LoadEntries = dyn Fn() -> io::Result<Vec<SealAdvance>> + Send + Sync;

struct LazyEntries {
    high: u64,
    load: Box<LoadEntries>,
    cached: Mutex<Option<Vec<SealAdvance>>>,
}

enum Payload {
    Resident(SealAdvance),
    Checkpoint(Arc<LazyEntries>),
}

/// One selected outbox record. Loading can outlive the published-state lock.
pub(super) struct RetainedAdvance {
    pub(super) meta: AdvanceMeta,
    payload: Payload,
}

impl RetainedAdvance {
    pub(super) fn load(self) -> io::Result<SealAdvance> {
        match self.payload {
            Payload::Resident(entry) => Ok(entry),
            Payload::Checkpoint(disk) => {
                let mut cached = disk.cached.lock();
                if cached.is_none() {
                    *cached = Some((disk.load)()?);
                }
                let entries = cached.as_ref().expect("loaded entries");
                entries.binary_search_by_key(&self.meta.sequence, |entry| entry.sequence).ok()
                    .map(|index| entries[index].clone())
                    .ok_or_else(missing_advance)
            }
        }
    }
}

fn missing_advance() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "missing indexed advance")
}

#[derive(Clone)]
pub(crate) struct AdvanceShard {
    pub(crate) floor: u64,
    pub(crate) last_at: i64,
    pub(crate) index: VecDeque<AdvanceMeta>,
    bytes: usize,
    disk: Option<Arc<LazyEntries>>,
    fresh: VecDeque<SealAdvance>,
}

impl AdvanceShard {
    pub(crate) fn new(at_us: i64) -> Self {
        Self { floor: 0, last_at: at_us, index: VecDeque::new(), bytes: 0, disk: None, fresh: VecDeque::new() }
    }

    pub(crate) fn restore(
        floor: u64, last_at: i64, index: VecDeque<AdvanceMeta>,
        load: impl Fn() -> io::Result<Vec<SealAdvance>> + Send + Sync + 'static,
    ) -> Self {
        let bytes = index.iter().map(|meta| meta.charge).sum();
        let mut shard = Self { floor, index, bytes, ..Self::new(last_at) };
        if !shard.index.is_empty() {
            shard.disk = Some(Arc::new(LazyEntries {
                high: shard.high(), load: Box::new(load), cached: Mutex::new(None),
            }));
        }
        shard
    }

    pub(crate) fn high(&self) -> u64 {
        self.index.back().map_or(self.floor, |meta| meta.sequence)
    }

    pub(super) fn push(&mut self, entry: SealAdvance, at_us: i64) {
        self.last_at = self.last_at.max(at_us);
        let meta = AdvanceMeta::new(&entry, at_us, self.last_at);
        self.bytes += meta.charge;
        self.index.push_back(meta);
        self.fresh.push_back(entry);
    }

    pub(crate) fn entry(&self, sequence: u64) -> io::Result<SealAdvance> {
        self.select(sequence)?.load()
    }

    pub(super) fn select(&self, sequence: u64) -> io::Result<RetainedAdvance> {
        let index = self.index.binary_search_by_key(&sequence, |meta| meta.sequence)
            .map_err(|_| missing_advance())?;
        let payload = if let Some(disk) = self.disk.as_ref().filter(|disk| sequence <= disk.high) {
            Payload::Checkpoint(Arc::clone(disk))
        } else {
            let index = self.fresh.binary_search_by_key(&sequence, |entry| entry.sequence)
                .map_err(|_| missing_advance())?;
            Payload::Resident(self.fresh[index].clone())
        };
        Ok(RetainedAdvance { meta: self.index[index], payload })
    }

    pub(super) fn deadline(&self) -> Option<i64> {
        self.index.front().map_or(self.last_at, |meta| meta.retained_at_us).checked_add(RETENTION_US)
    }

    pub(super) fn retired(&self, now_us: i64) -> bool {
        self.index.is_empty() && self.deadline().is_some_and(|at| at <= now_us)
    }

    pub(super) fn evict(&mut self, now_us: i64, byte_limit: usize, mut removed: impl FnMut(u64)) {
        while !self.index.is_empty()
            && (self.bytes > byte_limit || self.deadline().is_some_and(|at| at <= now_us))
        {
            let meta = self.index.pop_front().expect("over retention");
            self.floor = meta.sequence;
            self.bytes -= meta.charge;
            if self.fresh.front().is_some_and(|entry| entry.sequence == self.floor) {
                self.fresh.pop_front();
            }
            removed(self.floor);
        }
        if self.disk.as_ref().is_some_and(|disk| disk.high <= self.floor) {
            self.disk = None;
        }
    }
}
