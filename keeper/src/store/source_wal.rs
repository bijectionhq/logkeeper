//! Source-assigned advance sequences. This WAL indexes the segment WAL's
//! retained evidence. It is read and written by forwarding, after Append.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use logkeeper_contract::{AdvanceStream, Digest32, MAX_ADVANCES, root_digest};
use parking_lot::Mutex;

use crate::advances::{OutboxAdvance, OutboxPosition, OutboxRead, SourceAdvance, SourceIncarnation};

use super::durability::sync_directory;
use super::format::{Frame, corrupt, ensure_dir, frame, publish, read_frame, required_frame};

const HEAD_TAG: &[u8; 8] = b"LKSRC001";
const PAGE_TAG: &[u8; 8] = b"LKSRP001";
const STRIPES: usize = 64;
const PAGE: u64 = 128;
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
    Entries { entries: Vec<SourceAdvance>, next: SourcePosition },
    Gap { floor: SourcePosition },
}

/// The per-stream commit point. A page may be ahead of this record after
/// a crash. Only assignments through `high` can have been returned.
#[derive(Default)]
struct Head {
    high: u64,
    floor: u64,
    floor_offset: u64,
    offset: u64,
    next_unlink: u64,
}

pub(super) struct SourceWals {
    dir: PathBuf,
    failed: [Mutex<bool>; STRIPES],
}

impl SourceWals {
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
        Ok(Self { dir, failed: std::array::from_fn(|_| Mutex::new(false)) })
    }

    pub(super) fn read(
        &self, stream: &AdvanceStream, after: Option<&SourcePosition>, limit: usize,
        read_outbox: &ReadOutbox<'_>,
    ) -> io::Result<SourcePage> {
        let digest = stream_digest(stream);
        let mut failed = self.failed[usize::from(digest[0]) % STRIPES].lock();
        if *failed {
            return Err(io::Error::other("source WAL write failed, reopen keeper"));
        }
        let origin = match read_outbox(None, 0)? {
            OutboxRead::Page { next, .. } => next,
            OutboxRead::Gap { floor } => floor,
        };
        if after.is_some_and(|after| after.source.keeper != origin.source || after.stream != *stream) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source position belongs to another stream"));
        }
        let mut wal = StreamWal { dir: &self.dir, digest, origin, failed: &mut failed, read_outbox };
        wal.read(after, limit.min(MAX_ADVANCES as usize))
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
    failed: &'a mut bool,
    read_outbox: &'a ReadOutbox<'a>,
}

impl StreamWal<'_> {
    fn read(&mut self, after: Option<&SourcePosition>, limit: usize) -> io::Result<SourcePage> {
        let mut head = self.head()?;
        self.advance_floor(&mut head)?;
        self.reclaim(&mut head)?;
        let sequence = after.map_or(0, |after| after.sequence);
        if after.is_some_and(|after| after.source.incarnation != self.origin.incarnation)
            || sequence < head.floor || sequence > head.high
        {
            return Ok(SourcePage::Gap { floor: self.position(head.floor) });
        }
        if limit == 0 {
            return Ok(SourcePage::Entries { entries: Vec::new(), next: self.position(sequence) });
        }

        if sequence < head.high {
            return self.replay(&head, sequence, limit);
        }
        self.stage(&mut head, limit)
    }

    fn replay(&self, head: &Head, after: u64, limit: usize) -> io::Result<SourcePage> {
        let last = head.high.min(after.saturating_add(limit as u64));
        let offset = if after == head.floor { head.floor_offset } else { self.offset(after)? };
        let (observations, _) = self.observations(offset, (last - after) as usize)?;
        let expected = self.offsets(after + 1, last)?;
        if observations.len() != expected.len() || observations.iter().zip(expected).any(|(entry, offset)| {
            entry.evidence.sequence != offset
        }) {
            return Err(outbox_moved());
        }
        Ok(self.page(after, observations))
    }

    fn stage(&mut self, head: &mut Head, limit: usize) -> io::Result<SourcePage> {
        let (observations, through) = self.observations(head.offset, limit)?;
        if observations.is_empty() {
            if through > head.offset {
                head.offset = through;
                self.save_head(head)?;
            }
            return Ok(self.page(head.high, observations));
        }
        let after = head.high;
        let last = after.checked_add(observations.len() as u64)
            .ok_or_else(|| corrupt("source advance sequence exhausted"))?;
        let offsets: Vec<_> = observations.iter().map(|entry| entry.evidence.sequence).collect();
        self.write_offsets(after, head.floor, &offsets)?;
        head.high = last;
        head.offset = through;
        self.save_head(head)?;
        Ok(self.page(after, observations))
    }

    fn advance_floor(&mut self, head: &mut Head) -> io::Result<()> {
        let raw_floor = self.origin.offset;
        if raw_floor <= head.floor_offset {
            return Ok(());
        }
        if raw_floor > head.offset {
            // Some WAL observations expired before they could be assigned.
            // Reserve a position for the gap, so retrying the previous tail
            // after a lost reply must still observe it.
            head.high = head.high.checked_add(1)
                .ok_or_else(|| corrupt("source advance sequence exhausted at retention gap"))?;
            head.floor = head.high;
            head.offset = raw_floor;
        } else {
            let mut first = head.floor;
            let mut last = head.high;
            while first < last {
                let middle = first + (last - first).div_ceil(2);
                if self.offset(middle)? <= raw_floor {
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
        let position = OutboxPosition { offset, ..self.origin.clone() };
        match (self.read_outbox)(Some(&position), limit)? {
            OutboxRead::Page { entries, next } => Ok((entries, next.offset)),
            OutboxRead::Gap { .. } => Err(outbox_moved()),
        }
    }

    fn page(&self, after: u64, observations: Vec<OutboxAdvance>) -> SourcePage {
        let next = self.position(after + observations.len() as u64);
        let mut sequence = after;
        let entries = observations.into_iter().map(|observation| {
            sequence += 1;
            SourceAdvance {
                source: next.source,
                src_seq: sequence,
                accepted_at_us: observation.accepted_at_us,
                evidence: observation.evidence,
            }
        }).collect();
        SourcePage::Entries { entries, next }
    }

    fn position(&self, sequence: u64) -> SourcePosition {
        SourcePosition {
            source: SourceIncarnation { keeper: self.origin.source, incarnation: self.origin.incarnation },
            stream: self.origin.stream.clone(),
            sequence,
        }
    }

    fn head(&self) -> io::Result<Head> {
        let Some(bytes) = self.load(&self.head_name(), HEAD_TAG)? else { return Ok(Head::default()); };
        let (words, tail) = bytes.as_chunks::<8>();
        let words: [[u8; 8]; 5] = words.try_into().map_err(|_| corrupt("invalid source WAL head"))?;
        let [high, floor, floor_offset, offset, next_unlink] = words.map(u64::from_be_bytes);
        if !tail.is_empty() || floor > high || floor_offset > offset || next_unlink > floor / PAGE {
            return Err(corrupt("invalid source WAL head bounds"));
        }
        Ok(Head { high, floor, floor_offset, offset, next_unlink })
    }

    fn save_head(&mut self, head: &Head) -> io::Result<()> {
        let bytes: Vec<_> = [head.high, head.floor, head.floor_offset, head.offset, head.next_unlink]
            .into_iter().flat_map(u64::to_be_bytes).collect();
        self.save(&self.head_name(), HEAD_TAG, &bytes)
    }

    fn offset(&self, sequence: u64) -> io::Result<u64> {
        let bytes = self.read_page((sequence - 1) / PAGE)?;
        offset(&bytes, (sequence - 1) % PAGE)
    }

    fn offsets(&self, mut first: u64, last: u64) -> io::Result<Vec<u64>> {
        let mut offsets = Vec::with_capacity((last - first + 1) as usize);
        loop {
            let page = (first - 1) / PAGE;
            let bytes = self.read_page(page)?;
            let end = last.min(page.saturating_add(1).saturating_mul(PAGE));
            for sequence in first..=end {
                offsets.push(offset(&bytes, (sequence - 1) % PAGE)?);
            }
            if end == last {
                return Ok(offsets);
            }
            first = end + 1;
        }
    }

    fn read_page(&self, page: u64) -> io::Result<Vec<u8>> {
        self.load(&self.page_name(page), PAGE_TAG)?
            .filter(|bytes| bytes.len() == PAGE as usize * 8 + 8 && word(&bytes[..8]) == page)
            .ok_or_else(|| corrupt("missing or invalid source WAL page"))
    }

    fn write_offsets(&mut self, mut high: u64, floor: u64, mut offsets: &[u64]) -> io::Result<()> {
        while !offsets.is_empty() {
            let page = high / PAGE;
            let index = (high % PAGE) as usize;
            let mut bytes = if high > floor && index != 0 {
                self.read_page(page)?
            } else {
                let mut bytes = vec![0; PAGE as usize * 8 + 8];
                bytes[..8].copy_from_slice(&page.to_be_bytes());
                bytes
            };
            let (batch, remaining) = offsets.split_at(offsets.len().min(PAGE as usize - index));
            for (slot, &offset) in bytes[8 + 8 * index..].chunks_exact_mut(8).zip(batch) {
                slot.copy_from_slice(&offset.to_be_bytes());
            }
            self.save(&self.page_name(page), PAGE_TAG, &bytes)?;
            high += batch.len() as u64;
            offsets = remaining;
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
        format!("{:032x}{:032x}",
            u128::from_be_bytes(self.digest[..16].try_into().expect("fixed width")),
            u128::from_be_bytes(self.digest[16..].try_into().expect("fixed width")))
    }

    fn binding(&self) -> Vec<u8> {
        let mut bytes = self.digest.to_vec();
        bytes.extend_from_slice(&self.origin.source.0.to_be_bytes());
        bytes.extend_from_slice(&self.origin.incarnation.to_be_bytes());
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
        let bytes = body.strip_prefix(self.binding().as_slice())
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

fn stream_digest(stream: &AdvanceStream) -> Digest32 {
    let mut bytes = b"logkeeper/source-advance-wal/v1\0".to_vec();
    for part in [stream.scope.cell.as_str().as_bytes(), stream.scope.pool.as_str().as_bytes(), stream.range.start.as_bytes()] {
        bytes.push(part.len() as u8);
        bytes.extend_from_slice(part);
    }
    bytes.push(u8::from(stream.range.end.is_some()));
    if let Some(end) = &stream.range.end {
        bytes.push(end.as_bytes().len() as u8);
        bytes.extend_from_slice(end.as_bytes());
    }
    root_digest(&bytes)
}

fn word(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(bytes.try_into().expect("fixed width"))
}

fn offset(bytes: &[u8], index: u64) -> io::Result<u64> {
    let first = 8 + index as usize * 8;
    let offset = word(&bytes[first..first + 8]);
    if offset == 0 {
        return Err(corrupt("missing source WAL offset"));
    }
    Ok(offset)
}

fn outbox_moved() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "source WAL retention advanced during read")
}

#[cfg(test)]
mod tests;
