//! Source-assigned advance sequences. This WAL indexes the segment WAL's
//! retained evidence. It is read and written by forwarding, after Append.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use logkeeper_contract::{
    AdvanceStream, Digest32, MAX_ADVANCES, Scope, SourceAdvance, SourceIncarnation,
};
use parking_lot::Mutex;

use crate::advances::{OutboxAdvance, OutboxPosition, OutboxRead};

use super::durability::sync_directory;
use super::format::{Frame, corrupt, ensure_dir, frame, publish, read_frame, required_frame};

use super::source_routes::{Bounds, SourceRoutes, stream_digest};

const SOURCE_HEAD_MAGIC: &[u8; 8] = &super::format::store_magic(b"LKSRC::");
const PAGE_TAG: &[u8; 8] = &super::format::store_magic(b"LKSRP::");
type CheckAssignment<'a> = dyn Fn() -> io::Result<()> + 'a;

const STRIPES: usize = 64;
const PAGE: u64 = 128;
const ASSIGNMENT_BYTES: usize = 16;
const UNLINK_BATCH: u64 = 16;

type ReadOutbox<'a> = dyn Fn(Option<&OutboxPosition>, usize) -> io::Result<OutboxRead> + 'a;

/// Exclusive position in one source keeper incarnation's stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePosition {
    pub source: SourceIncarnation,
    pub stream: AdvanceStream,
    pub sequence: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SourcePage {
    Entries {
        entries: Vec<SourceAdvance>,
        next: SourcePosition,
    },
    Gap {
        floor: SourcePosition,
    },
}

/// All observations before this source time are covered by the numbered
/// prefix, including any earlier observations named by its discard floor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceWatermark {
    pub through: SourcePosition,
    pub at_us: i64,
}

/// A durable floor and a numbered prefix covering one sampled source cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceBackfill {
    pub marker: Option<logkeeper_contract::SourceMarker>,
    pub floor: SourcePosition,
    pub watermark: SourceWatermark,
}

/// One decided scope position and time, reusable across its stream drains.
#[derive(Clone, Debug)]
pub struct SourceCut {
    pub(super) source: SourceIncarnation,
    pub(super) scope: Scope,
    pub(super) offset: u64,
    pub(super) at_us: i64,
}

/// The per-stream commit point. A page may be ahead of this record after
/// a crash. Only assignments through `high` can have been returned.
struct Head {
    high: u64,
    floor: u64,
    floor_offset: u64,
    offset: u64,
    next_unlink: u64,
    time_floor: i64,
    marker: u64,
}

impl Default for Head {
    fn default() -> Self {
        Self {
            high: 0,
            floor: 0,
            floor_offset: 0,
            offset: 0,
            next_unlink: 0,
            time_floor: i64::MIN,
            marker: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct Assignment {
    offset: u64,
    at_us: i64,
}

pub(super) struct SourceWals {
    dir: PathBuf,
    failed: [Mutex<bool>; STRIPES],
    routes: SourceRoutes,
}

impl SourceWals {
    pub(super) fn synchronize<T>(
        &self,
        scope: &Scope,
        source: SourceIncarnation,
        operation: impl FnOnce() -> T,
    ) -> T {
        self.routes.synchronize(&self.dir, scope, source, operation)
    }

    pub(super) fn initialize(store: &Path) -> io::Result<()> {
        ensure_dir(&store.join("advance-source"))
    }

    pub(super) fn open(store: &Path) -> io::Result<Self> {
        let dir = store.join("advance-source");
        if !dir.is_dir() {
            return Err(corrupt("missing source WAL directory"));
        }
        // A complete head rename from an unknown write must be durable
        // before any sequences recovered from it can be returned.
        sync_directory(&dir)?;
        Ok(Self {
            dir,
            failed: std::array::from_fn(|_| Mutex::new(false)),
            routes: SourceRoutes::default(),
        })
    }

    pub(super) fn read(
        &self,
        stream: &AdvanceStream,
        source: SourceIncarnation,
        after: Option<&SourcePosition>,
        limit: usize,
        read_outbox: &ReadOutbox<'_>,
        check: &CheckAssignment<'_>,
    ) -> io::Result<SourcePage> {
        self.with_stream(stream, source, after, read_outbox, check, |wal| {
            wal.read(after, limit.min(MAX_ADVANCES as usize))
        })
    }

    pub(super) fn watermark(
        &self,
        through: &SourcePosition,
        offset: u64,
        at_us: i64,
        read_outbox: &ReadOutbox<'_>,
        check: &CheckAssignment<'_>,
    ) -> io::Result<Option<SourceWatermark>> {
        self.with_stream(
            &through.stream,
            through.source,
            Some(through),
            read_outbox,
            check,
            |wal| wal.watermark(through, offset, at_us),
        )
    }

    pub(super) fn prepare_backfill(
        &self,
        stream: &AdvanceStream,
        cut: &SourceCut,
        read_outbox: &ReadOutbox<'_>,
        check: &CheckAssignment<'_>,
    ) -> io::Result<Option<SourceBackfill>> {
        self.with_stream(stream, cut.source, None, read_outbox, check, |wal| {
            wal.prepare_backfill(cut)
        })
    }

    pub(super) fn apply_transition(
        &self,
        transition: &logkeeper_contract::RangeTransition,
        source: SourceIncarnation,
        cut: impl FnOnce() -> io::Result<(u64, i64)>,
    ) -> io::Result<()> {
        self.routes.apply(&self.dir, transition, source, cut)
    }

    fn with_stream<T>(
        &self,
        stream: &AdvanceStream,
        source: SourceIncarnation,
        after: Option<&SourcePosition>,
        read_outbox: &ReadOutbox<'_>,
        check: &CheckAssignment<'_>,
        operation: impl FnOnce(&mut StreamWal<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        let digest = stream_digest(stream);
        let mut failed = self.failed[usize::from(digest[0]) % STRIPES].lock();
        if *failed {
            return Err(io::Error::other("source WAL write failed, reopen keeper"));
        }
        let origin = match read_outbox(None, 0)? {
            OutboxRead::Page { next, .. } => next,
            OutboxRead::Gap { floor } => floor,
        };
        if source.keeper != origin.source || after.is_some_and(|after| after.stream != *stream) {
            return Err(io::Error::other(crate::store::advance_error::AdvanceStoreError::Invalid(
                "source position belongs to another stream",
            )));
        }
        self.routes
            .with_bounds(&self.dir, stream, source, |bounds| {
                let mut wal = StreamWal {
                    dir: &self.dir,
                    digest,
                    origin,
                    source,
                    failed: &mut failed,
                    read_outbox,
                    check,
                    bounds,
                };
                operation(&mut wal)
            })
    }

    #[cfg(test)]
    pub(super) fn hold(&self, stream: &AdvanceStream) -> parking_lot::MutexGuard<'_, bool> {
        self.failed[usize::from(stream_digest(stream)[0]) % STRIPES].lock()
    }
}

struct StreamWal<'a> {
    dir: &'a Path,
    digest: Digest32,
    origin: OutboxPosition,
    source: SourceIncarnation,
    failed: &'a mut bool,
    read_outbox: &'a ReadOutbox<'a>,
    check: &'a CheckAssignment<'a>,
    bounds: Bounds,
}

impl StreamWal<'_> {
    fn prepare_backfill(&mut self, cut: &SourceCut) -> io::Result<Option<SourceBackfill>> {
        let mut head = self.head()?;
        self.advance_floor(&mut head)?;
        self.reclaim(&mut head)?;
        let (offset, time) = self
            .bounds
            .through
            .map_or((cut.offset, cut.at_us), |cut| (cut.offset, cut.at_us));
        if head.offset < offset {
            self.stage(&mut head, MAX_ADVANCES as usize)?;
        }
        if head.offset < offset {
            return Ok(None);
        }
        let at_us = self.close_time(&mut head, time)?;
        let marker = if let Some(closed) = self.bounds.through {
            if head.marker == 0 {
                (self.check)()?;
                head.marker = head
                    .high
                    .checked_add(1)
                    .ok_or_else(|| corrupt("source marker sequence exhausted"))?;
                self.save_head(&head)?;
            }
            Some(logkeeper_contract::SourceMarker {
                predecessor: self.origin.stream.clone(),
                source: self.source,
                sequence: head.marker,
                view: closed.view,
            })
        } else {
            None
        };
        Ok(Some(SourceBackfill {
            marker,
            floor: self.position(head.floor),
            watermark: SourceWatermark {
                through: self.position(head.high),
                at_us,
            },
        }))
    }

    fn read(&mut self, after: Option<&SourcePosition>, limit: usize) -> io::Result<SourcePage> {
        let mut head = self.head()?;
        self.advance_floor(&mut head)?;
        self.reclaim(&mut head)?;
        let sequence = after.map_or(0, |after| after.sequence);
        if after.is_some_and(|after| after.source != self.source)
            || sequence < head.floor
            || sequence > head.high
        {
            return Ok(SourcePage::Gap {
                floor: self.position(head.floor),
            });
        }
        if limit == 0 {
            return Ok(SourcePage::Entries {
                entries: Vec::new(),
                next: self.position(sequence),
            });
        }

        if sequence < head.high {
            return self.replay(&head, sequence, limit);
        }
        self.stage(&mut head, limit)
    }

    fn watermark(
        &mut self,
        through: &SourcePosition,
        offset: u64,
        at_us: i64,
    ) -> io::Result<Option<SourceWatermark>> {
        let mut head = self.head()?;
        self.advance_floor(&mut head)?;
        if through.source != self.source
            || through.sequence != head.high
            || offset > head.offset
            || self.bounds.through.is_some()
        {
            return Ok(None);
        }
        let at_us = self.close_time(&mut head, at_us)?;
        Ok(Some(SourceWatermark {
            through: through.clone(),
            at_us,
        }))
    }

    fn close_time(&mut self, head: &mut Head, at_us: i64) -> io::Result<i64> {
        if at_us > head.time_floor {
            head.time_floor = at_us;
            self.save_head(head)?;
        }
        Ok(head.time_floor)
    }

    fn replay(&self, head: &Head, after: u64, limit: usize) -> io::Result<SourcePage> {
        let last = head.high.min(after.saturating_add(limit as u64));
        let offset = if after == head.floor {
            head.floor_offset
        } else {
            self.assignment(after)?.offset
        };
        let (observations, _) = self.observations(offset, (last - after) as usize)?;
        let expected = self.assignments(after + 1, last)?;
        if observations.len() != expected.len()
            || observations
                .iter()
                .zip(&expected)
                .any(|(entry, assignment)| entry.evidence.sequence != assignment.offset)
        {
            return Err(outbox_moved());
        }
        if observations
            .iter()
            .zip(&expected)
            .any(|(entry, assignment)| assignment.at_us < entry.accepted_at_us)
        {
            return Err(corrupt("source assignment precedes segment WAL acceptance"));
        }
        Ok(self.page(after, observations, expected))
    }

    fn stage(&mut self, head: &mut Head, limit: usize) -> io::Result<SourcePage> {
        if self
            .bounds
            .through
            .is_some_and(|cut| head.offset >= cut.offset)
        {
            return Ok(self.page(head.high, Vec::new(), Vec::new()));
        }
        (self.check)()?;
        let (observations, through) = self.observations(head.offset, limit)?;
        if observations.is_empty() {
            if through > head.offset {
                head.offset = through;
                self.save_head(head)?;
            }
            return Ok(self.page(head.high, observations, Vec::new()));
        }
        let after = head.high;
        let last = after
            .checked_add(observations.len() as u64)
            .ok_or_else(|| corrupt("source advance sequence exhausted"))?;
        let assignments: Vec<_> = observations
            .iter()
            .map(|entry| Assignment {
                offset: entry.evidence.sequence,
                at_us: entry.accepted_at_us.max(head.time_floor),
            })
            .collect();
        (self.check)()?;
        self.write_assignments(after, head.floor, &assignments)?;
        (self.check)()?;
        head.high = last;
        head.offset = through;
        self.save_head(head)?;
        Ok(self.page(after, observations, assignments))
    }

    fn advance_floor(&mut self, head: &mut Head) -> io::Result<()> {
        let raw_floor = self
            .bounds
            .through
            .map_or(self.origin.offset, |cut| self.origin.offset.min(cut.offset));
        if raw_floor <= head.floor_offset {
            return Ok(());
        }
        if raw_floor > head.offset {
            (self.check)()?;
            // Some WAL observations expired before they could be assigned.
            // Reserve a position for the gap, so retrying the previous tail
            // after a lost reply must still observe it.
            head.high = head
                .high
                .checked_add(1)
                .ok_or_else(|| corrupt("source advance sequence exhausted at retention gap"))?;
            head.floor = head.high;
            head.offset = raw_floor;
        } else {
            let mut first = head.floor;
            let mut last = head.high;
            while first < last {
                let middle = first + (last - first).div_ceil(2);
                if self.assignment(middle)?.offset <= raw_floor {
                    first = middle;
                } else {
                    last = middle - 1;
                }
            }
            head.floor = first;
        }
        head.floor_offset = raw_floor;
        self.save_head(head)
    }

    fn reclaim(&mut self, head: &mut Head) -> io::Result<()> {
        let end = (head.floor / PAGE).min(head.next_unlink.saturating_add(UNLINK_BATCH));
        if end == head.next_unlink {
            return Ok(());
        }
        for page in head.next_unlink..end {
            match fs::remove_file(self.dir.join(self.page_name(page))) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        head.next_unlink = end;
        // Publishing the new unlink position also flushes the removals.
        self.save_head(head)
    }

    fn observations(&self, offset: u64, limit: usize) -> io::Result<(Vec<OutboxAdvance>, u64)> {
        let position = OutboxPosition {
            offset,
            ..self.origin.clone()
        };
        match (self.read_outbox)(Some(&position), limit)? {
            OutboxRead::Page { mut entries, next } => {
                let through = self
                    .bounds
                    .through
                    .map_or(next.offset, |cut| next.offset.min(cut.offset));
                entries
                    .truncate(entries.partition_point(|entry| entry.evidence.sequence <= through));
                Ok((entries, through))
            }
            OutboxRead::Gap { .. } => Err(outbox_moved()),
        }
    }

    fn page(
        &self,
        after: u64,
        observations: Vec<OutboxAdvance>,
        assignments: Vec<Assignment>,
    ) -> SourcePage {
        let next = self.position(after + observations.len() as u64);
        let mut sequence = after;
        let entries = observations
            .into_iter()
            .zip(assignments)
            .map(|(observation, assignment)| {
                sequence += 1;
                SourceAdvance {
                    source: next.source,
                    src_seq: sequence,
                    accepted_at_us: assignment.at_us,
                    evidence: observation.evidence,
                }
            })
            .collect();
        SourcePage::Entries { entries, next }
    }

    fn position(&self, sequence: u64) -> SourcePosition {
        SourcePosition {
            source: self.source,
            stream: self.origin.stream.clone(),
            sequence,
        }
    }

    fn head(&self) -> io::Result<Head> {
        let Some(bytes) = self.load(&self.head_name(), SOURCE_HEAD_MAGIC)? else {
            (self.check)()?;
            return Ok(Head {
                offset: self.bounds.after,
                floor_offset: self.bounds.after,
                ..Head::default()
            });
        };
        let (words, tail) = bytes.as_chunks::<8>();
        let words: [[u8; 8]; 7] = words
            .try_into()
            .map_err(|_| corrupt("invalid source WAL head"))?;
        let [
            high,
            floor,
            floor_offset,
            offset,
            next_unlink,
            time_floor,
            marker,
        ] = words.map(u64::from_be_bytes);
        if !tail.is_empty()
            || floor > high
            || floor_offset > offset
            || next_unlink > floor / PAGE
            || offset < self.bounds.after
            || self.bounds.through.is_some_and(|cut| offset > cut.offset)
            || (marker != 0
                && (high.checked_add(1) != Some(marker) || self.bounds.through.is_none()))
        {
            return Err(corrupt("invalid source WAL head bounds"));
        }
        Ok(Head {
            high,
            floor,
            floor_offset,
            offset,
            next_unlink,
            time_floor: time_floor as i64,
            marker,
        })
    }

    fn save_head(&mut self, head: &Head) -> io::Result<()> {
        let bytes: Vec<_> = [
            head.high,
            head.floor,
            head.floor_offset,
            head.offset,
            head.next_unlink,
            head.time_floor as u64,
            head.marker,
        ]
        .into_iter()
        .flat_map(u64::to_be_bytes)
        .collect();
        self.save(&self.head_name(), SOURCE_HEAD_MAGIC, &bytes)
    }

    fn assignment(&self, sequence: u64) -> io::Result<Assignment> {
        let bytes = self.read_page((sequence - 1) / PAGE)?;
        assignment(&bytes, (sequence - 1) % PAGE)
    }

    fn assignments(&self, mut first: u64, last: u64) -> io::Result<Vec<Assignment>> {
        let mut assignments = Vec::with_capacity((last - first + 1) as usize);
        loop {
            let page = (first - 1) / PAGE;
            let bytes = self.read_page(page)?;
            let end = last.min(page.saturating_add(1).saturating_mul(PAGE));
            for sequence in first..=end {
                assignments.push(assignment(&bytes, (sequence - 1) % PAGE)?);
            }
            if end == last {
                return Ok(assignments);
            }
            first = end + 1;
        }
    }

    fn read_page(&self, page: u64) -> io::Result<Vec<u8>> {
        self.load(&self.page_name(page), PAGE_TAG)?
            .filter(|bytes| {
                bytes.len() == PAGE as usize * ASSIGNMENT_BYTES + 8 && word(&bytes[..8]) == page
            })
            .ok_or_else(|| corrupt("missing or invalid source WAL page"))
    }

    fn write_assignments(
        &mut self,
        mut high: u64,
        floor: u64,
        mut assignments: &[Assignment],
    ) -> io::Result<()> {
        while !assignments.is_empty() {
            let page = high / PAGE;
            let index = (high % PAGE) as usize;
            let mut bytes = if high > floor && index != 0 {
                self.read_page(page)?
            } else {
                let mut bytes = vec![0; PAGE as usize * ASSIGNMENT_BYTES + 8];
                bytes[..8].copy_from_slice(&page.to_be_bytes());
                bytes
            };
            let (batch, remaining) =
                assignments.split_at(assignments.len().min(PAGE as usize - index));
            for (slot, assignment) in bytes[8 + ASSIGNMENT_BYTES * index..]
                .chunks_exact_mut(ASSIGNMENT_BYTES)
                .zip(batch)
            {
                slot[..8].copy_from_slice(&assignment.offset.to_be_bytes());
                slot[8..].copy_from_slice(&assignment.at_us.to_be_bytes());
            }
            self.save(&self.page_name(page), PAGE_TAG, &bytes)?;
            high += batch.len() as u64;
            assignments = remaining;
        }
        Ok(())
    }

    fn head_name(&self) -> String {
        format!("{}.head", self.prefix())
    }

    fn page_name(&self, page: u64) -> String {
        format!("{}-{page:016x}.page", self.prefix())
    }

    fn prefix(&self) -> String {
        format!(
            "{:032x}{:032x}-{:032x}",
            u128::from_be_bytes(self.digest[..16].try_into().expect("fixed width")),
            u128::from_be_bytes(self.digest[16..].try_into().expect("fixed width")),
            self.source.incarnation
        )
    }

    fn binding(&self) -> Vec<u8> {
        let mut bytes = self.digest.to_vec();
        bytes.extend_from_slice(&self.origin.source.0.to_be_bytes());
        bytes.extend_from_slice(&self.origin.incarnation.to_be_bytes());
        bytes.extend_from_slice(&self.source.incarnation.to_be_bytes());
        bytes
    }

    fn load(&self, name: &str, tag: &[u8; 8]) -> io::Result<Option<Vec<u8>>> {
        let mut file = match File::open(self.dir.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut found = [0; 8];
        file.read_exact(&mut found).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                corrupt("unsupported source WAL format")
            } else {
                error
            }
        })?;
        if &found != tag {
            return Err(corrupt("unsupported source WAL format"));
        }
        let body = required_frame(&mut file)?;
        let bytes = body
            .strip_prefix(self.binding().as_slice())
            .ok_or_else(|| corrupt("source WAL belongs to another incarnation or stream"))?;
        if !matches!(read_frame(&mut file)?, Frame::Eof) {
            return Err(corrupt("trailing source WAL data"));
        }
        Ok(Some(bytes.to_vec()))
    }

    fn save(&mut self, name: &str, tag: &[u8; 8], bytes: &[u8]) -> io::Result<()> {
        let mut body = self.binding();
        body.extend_from_slice(bytes);
        let result = publish(self.dir, name, |file| {
            file.write_all(tag)?;
            frame(file, &body)
        });
        if result.is_err() {
            *self.failed = true;
        }
        result
    }
}

fn word(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(bytes.try_into().expect("fixed width"))
}

fn assignment(bytes: &[u8], index: u64) -> io::Result<Assignment> {
    let first = 8 + index as usize * ASSIGNMENT_BYTES;
    let offset = word(&bytes[first..first + 8]);
    if offset == 0 {
        return Err(corrupt("missing source WAL offset"));
    }
    let at_us = word(&bytes[first + 8..first + ASSIGNMENT_BYTES]) as i64;
    Ok(Assignment { offset, at_us })
}

fn outbox_moved() -> io::Error {
    io::Error::other(crate::store::advance_error::AdvanceStoreError::Busy(
        "source WAL retention advanced during read",
    ))
}

#[cfg(test)]
mod tests;

#[cfg(fuzzing)]
pub(super) fn fuzz_assignments(bytes: &[u8]) {
    for index in 0..(bytes.len() / ASSIGNMENT_BYTES) as u64 {
        let _ = assignment(bytes, index);
    }
}
