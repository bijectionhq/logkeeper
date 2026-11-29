use std::{
    collections::VecDeque,
    fs::File,
    io,
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use bytes::{Bytes, BytesMut};
use journal_history::LinkKind;
use tokio::sync::watch;

use super::{
    chain::{self, Chain},
    checkpoint_bytes::check_extent,
    rules::{self, Decision, Limits, Plan},
    wal_layout::checksum_matches,
};
use crate::stream::{
    codec::{PAGE_BYTES, invalid},
    timed::{EVIDENCE_BYTES, MAX_TIMED_PAYLOAD, TimedEvidence},
    wire::{self, *},
};

pub(super) struct Extent {
    pub sequence: u64,
    pub path: PathBuf,
}

pub(super) const EXTENT_COPY_BYTES: usize = 64 * 1024;

/// Keep one file open across sequential record reads, independent of stream count.
#[derive(Default)]
pub(super) struct ExtentReader(Option<(Arc<Extent>, File)>);

impl ExtentReader {
    fn file(&mut self, extent: &Arc<Extent>) -> io::Result<&mut File> {
        if !self
            .0
            .as_ref()
            .is_some_and(|(cached, _)| Arc::ptr_eq(cached, extent))
        {
            self.0 = Some((Arc::clone(extent), File::open(&extent.path)?));
        }
        Ok(&mut self.0.as_mut().expect("extent is open").1)
    }

    pub fn copy_checked(
        &mut self,
        extent: &Arc<Extent>,
        mut offset: u64,
        len: u32,
        expected_crc: u32,
        buffer: &mut [u8; EXTENT_COPY_BYTES],
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        let end = offset
            .checked_add(u64::from(len))
            .ok_or_else(|| invalid("invalid stream extent range"))?;
        let file = self.file(extent)?;
        let mut crc = crc32fast::Hasher::new();
        while offset < end {
            let chunk_len = (end - offset).min(buffer.len() as u64) as usize;
            let chunk = &mut buffer[..chunk_len];
            read_at(file, chunk, offset)?;
            crc.update(chunk);
            output.write_all(chunk)?;
            offset += chunk_len as u64;
        }
        if !checksum_matches(expected_crc, crc.finalize()) {
            return Err(invalid("stream extent checksum mismatch"));
        }
        Ok(())
    }
}

// Keep shared backing small even when one reply outlives the other slices.
const PAGE_RUN_RECORDS: usize = 256;

struct ExtentRun {
    extent: Arc<Extent>,
    offset: u64,
    end: u64,
    records: Vec<(Lsn, u32, u32)>,
}

impl ExtentRun {
    fn can_extend(&self, extent: &Arc<Extent>, offset: u64, end: u64) -> bool {
        Arc::ptr_eq(&self.extent, extent)
            && offset == self.end
            && end - self.offset <= EXTENT_COPY_BYTES as u64
            && self.records.len() < PAGE_RUN_RECORDS
    }

    fn read(self, reader: &mut ExtentReader, output: &mut Vec<(Lsn, Bytes)>) -> io::Result<()> {
        let mut bytes = vec![0; (self.end - self.offset) as usize];
        read_at(reader.file(&self.extent)?, &mut bytes, self.offset)?;
        let bytes = Bytes::from(bytes);
        let mut start = 0;
        for (lsn, len, crc) in self.records {
            let end = start + len as usize;
            let payload = bytes.slice(start..end);
            if !check_extent(crc, &payload) {
                return Err(invalid("stream extent checksum mismatch"));
            }
            output.push((lsn, payload));
            start = end;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn read_at(file: &mut File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(bytes, offset)
}

#[cfg(not(unix))]
fn read_at(file: &mut File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}

pub(super) enum Payload {
    Pending(Bytes),
    Extent {
        extent: Arc<Extent>,
        offset: u64,
        len: u32,
        crc: u32,
    },
}

impl Payload {
    pub fn len(&self) -> usize {
        match self {
            Self::Pending(bytes) => bytes.len(),
            Self::Extent { len, .. } => *len as usize,
        }
    }

    fn read(&self, reader: &mut ExtentReader) -> io::Result<Bytes> {
        match self {
            Self::Pending(bytes) => Ok(bytes.clone()),
            Self::Extent {
                extent,
                offset,
                len,
                crc,
            } => {
                let mut bytes = vec![0; *len as usize];
                read_at(reader.file(extent)?, &mut bytes, *offset)?;
                if !check_extent(*crc, &bytes) {
                    return Err(invalid("stream extent checksum mismatch"));
                }
                Ok(Bytes::from(bytes))
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Record {
    pub epoch: Epoch,
    pub timed: bool,
    // A checkpoint can move the same record even if a later Sync installed it
    // in a different position in the keeper's state.
    pub payload: Arc<parking_lot::RwLock<Payload>>,
}

impl Record {
    pub fn new(epoch: Epoch, payload: Payload) -> Self {
        Self {
            epoch,
            timed: false,
            payload: Arc::new(parking_lot::RwLock::new(payload)),
        }
    }

    pub fn with_timed(mut self, timed: bool) -> Self {
        self.timed = timed;
        self
    }

    pub fn len(&self) -> usize {
        self.payload.read().len()
    }

    pub(super) fn read(&self, reader: &mut ExtentReader) -> io::Result<Bytes> {
        self.payload.read().read(reader)
    }

    pub(super) fn original(
        &self,
        reader: &mut ExtentReader,
        stream: StreamId,
        at: Lsn,
    ) -> io::Result<(TimedEvidence, Bytes)> {
        let bytes = self.read(reader)?;
        let evidence = bytes
            .get(..EVIDENCE_BYTES)
            .and_then(TimedEvidence::decode)
            .ok_or_else(|| invalid("damaged retained timed evidence"))?;
        let original = evidence.origin.original;
        let payload = bytes.slice(EVIDENCE_BYTES..);
        if original.stream != stream
            || original.at != at
            || original.epoch != self.epoch
            || !original.matches(&payload)
        {
            return Err(invalid("timed evidence differs from the retained record"));
        }
        Ok((evidence, payload))
    }
}

/// The records and links of an incomplete Sync. The keeper's view changes only
/// when the Sync completes.
pub(super) struct Staging {
    pub from: Lsn,
    pub floor: Lsn,
    pub records: VecDeque<Record>,
    /// The chosen history's links after this keeper's committed chain head.
    pub links: Vec<CertifiedLink>,
}

impl Staging {
    pub fn tail(&self) -> Lsn {
        Lsn(self.from.0 - 1 + self.records.len() as u64)
    }
}

/// One positioned item of an entry list: a record at its LSN in its stored
/// form, or a link.
#[derive(Clone)]
pub(super) enum Item {
    Record {
        at: Lsn,
        stored: Bytes,
        evidence: Option<Arc<TimedEvidence>>,
    },
    Link(Link),
}

/// The number of records in `entries`.
pub(super) fn record_count(entries: &[Entry]) -> usize {
    entries
        .iter()
        .map(|entry| match entry {
            Entry::Records(records) => records.len(),
            Entry::Timed { .. } => 1,
            Entry::Link(_) => 0,
        })
        .sum()
}

/// Position the entries of a request whose first record is at `from`. A link
/// before any record may sit below `from`; a later link sits at the record
/// before it. Link positions never decrease. Callers check `from` and the
/// record count with [`rules::last`] first.
pub(super) fn items(entries: &[Entry], from: Lsn) -> Option<Vec<Item>> {
    let mut cursor = from.0.checked_sub(1)?;
    let mut items = Vec::new();
    let mut recorded = false;
    let mut at = 0;
    for entry in entries {
        match entry {
            Entry::Records(records) => {
                for record in records {
                    cursor += 1;
                    items.push(Item::Record {
                        at: Lsn(cursor),
                        stored: record.clone(),
                        evidence: None,
                    });
                    recorded = true;
                }
            }
            Entry::Timed { evidence, payload } => {
                cursor += 1;
                items.push(Item::Record {
                    at: Lsn(cursor),
                    stored: timed_bytes(evidence, payload),
                    evidence: Some(evidence.clone()),
                });
                recorded = true;
            }
            Entry::Link(link) => {
                if link.at.0 < at || link.at.0 > cursor || (recorded && link.at.0 != cursor) {
                    return None;
                }
                at = link.at.0;
                items.push(Item::Link(link.clone()));
            }
        }
    }
    Some(items)
}

/// A timed original in its stored form: the evidence, then the payload.
fn timed_bytes(evidence: &TimedEvidence, payload: &Bytes) -> Bytes {
    let mut stored = BytesMut::with_capacity(EVIDENCE_BYTES + payload.len());
    stored.extend_from_slice(&evidence.encode());
    stored.extend_from_slice(payload);
    stored.freeze()
}

/// Whether a timed entry at `at` under `epoch` carries evidence that binds its
/// payload and position, staged on two members of `ensemble` whose chain
/// attestation keys verify its samples (section 6.3).
fn timed_entry_valid(
    stream: StreamId,
    at: Lsn,
    epoch: Epoch,
    stored: &Bytes,
    evidence: &TimedEvidence,
    ensemble: &journal_history::Ensemble,
) -> bool {
    let original = evidence.origin.original;
    let payload = &stored[EVIDENCE_BYTES..];
    original.stream == stream
        && original.at == at
        && original.epoch == epoch
        && payload.len() <= MAX_TIMED_PAYLOAD
        && original.matches(payload)
        && evidence.origin.ensemble[..2]
            .iter()
            .all(|keeper| ensemble.iter().any(|member| member.keeper == *keeper))
        && evidence.proof(&super::timed::ChainKeys(*ensemble)).is_some()
}

/// Answer `Request::List`: copies whose current ensemble contains `member`, in
/// ascending order after the exclusive cursor. A learner or departed copy lists
/// an ensemble without this keeper. Tombstones are omitted.
pub(super) fn list<'a>(
    streams: impl IntoIterator<Item = (&'a StreamId, &'a Stream)>,
    after: StreamId,
    member: KeeperId,
    max: u32,
) -> Reply {
    let max = max.min(wire::LIST_MAX) as usize;
    let mut found: Vec<_> = streams
        .into_iter()
        .filter(|(id, stream)| {
            **id > after && !stream.deleted && stream.view.ensemble.contains(&member)
        })
        .map(|(id, stream)| (*id, stream.view.ensemble))
        .collect();
    if found.len() > max {
        if max > 0 {
            found.select_nth_unstable_by_key(max - 1, |(id, _)| *id);
        }
        found.truncate(max);
    }
    found.sort_unstable_by_key(|(id, _)| *id);
    Reply::Listed { streams: found }
}

pub(super) struct Stream {
    pub view: wire::StreamView,
    /// `None` only for an interim `CreateCopy` copy, which has no genesis.
    pub chain: Option<Chain>,
    pub deleted: bool,
    /// A `Discard` dropped the records and leaves; only the chain remains.
    pub departed: bool,
    pub records: VecDeque<Record>,
    pub staging: Option<Staging>,
    pub bytes: u64,
    pub changed: watch::Sender<()>,
    /// When the promised proposer last changed this copy. Not persisted: a
    /// restart counts as a change.
    pub touched: Instant,
    /// The committed cut this keeper last made round statements for.
    pub signed: (Lsn, LinkIndex),
}

/// The public history keys this keeper holds, newest last.
pub(super) type Keys<'a> = &'a [[u8; 32]];

#[allow(clippy::too_many_arguments)]
pub(super) fn decide(
    state: Option<&Stream>,
    keeper: KeeperId,
    keys: Keys<'_>,
    request: &Request,
    identity: &Identity,
    seal_allowed: bool,
    limits: &Limits,
    reader: &mut ExtentReader,
) -> io::Result<Decision> {
    if let Some(decision) = decide_chain(state, keeper, keys, request) {
        return Ok(decision);
    }
    let normalized = normalize_original(request)?;
    let request = normalized.as_ref().unwrap_or(request);
    let (plan, retained_bytes) = match state {
        Some(state) => (
            state.plan(keeper, request, normalized.is_none(), identity, reader)?,
            state.retained_charge(request),
        ),
        None => (None, 0),
    };
    let identical = match &plan {
        Some(Ok(plan)) => plan.identical,
        _ => true,
    };
    let view = rules::StreamView {
        keeper,
        durable: state.map(|state| &state.view),
        deleted: state.is_some_and(|state| state.deleted),
        staged: state
            .and_then(|state| state.staging.as_ref())
            .map(|staging| (staging.floor, staging.tail())),
        identity,
        seal_allowed,
        identical,
        retained_bytes,
        plan,
        stale: match (state, request) {
            (Some(state), Request::Seal { chain_head, .. }) => state.stale(*chain_head),
            _ => None,
        },
        certified: state.is_some_and(|state| state.learns(request)),
    };
    let decision = rules::decide(&view, request, limits);
    Ok(match (decision, state) {
        (Decision::Reply(Reply::Checked(mut checked)), Some(state)) => {
            checked.idle_ms = state.idle_ms();
            Decision::Reply(Reply::Checked(checked))
        }
        (Decision::Reply(Reply::Sealed { mut view, shares }), Some(state)) => {
            view.idle_ms = state.idle_ms();
            Decision::Reply(Reply::Sealed { view, shares })
        }
        (decision, _) => decision,
    })
}

/// Decide the requests that concern the chain itself: `Create`, `Join`,
/// `Discard` and `Chain`, and refuse anything else on a departed copy.
fn decide_chain(
    state: Option<&Stream>,
    keeper: KeeperId,
    keys: Keys<'_>,
    request: &Request,
) -> Option<Decision> {
    let refuse = |refusal| Some(Decision::Reply(Reply::Refused(refusal)));
    match request {
        Request::Create { genesis } => {
            if let Some(state) = state {
                return if state.departed {
                    refuse(Refusal::Departed)
                } else if state.deleted {
                    refuse(Refusal::Deleted)
                } else if state.chain.as_ref().is_some_and(|chain| chain.genesis() == genesis) {
                    Some(Decision::Reply(Reply::Created))
                } else {
                    refuse(Refusal::Unauthorized)
                };
            }
            // A genesis member creates the stream only under a key it holds.
            let member = Chain::new(genesis.clone())
                .and_then(|chain| chain.member(LinkIndex(0), keeper));
            if rules::may_create(
                member.is_some(),
                member.is_some_and(|member| keys.contains(&member.key)),
                false,
                false,
            ) {
                Some(Decision::Persist)
            } else {
                refuse(Refusal::Unauthorized)
            }
        }
        Request::Join { stream, authority } | Request::Discard { stream, authority } => {
            let Some(links) = verify_authority(*stream, authority) else {
                return refuse(Refusal::Unauthorized);
            };
            let discard = matches!(request, Request::Discard { .. });
            let Some(state) = state else {
                return if discard {
                    refuse(Refusal::NotFound)
                } else {
                    Some(Decision::Persist)
                };
            };
            if state.deleted {
                return refuse(Refusal::Deleted);
            }
            if state.departed {
                return if discard {
                    Some(Decision::Reply(Reply::Discarded))
                } else {
                    refuse(Refusal::Departed)
                };
            }
            let Some(chain) = &state.chain else {
                return refuse(Refusal::Unauthorized);
            };
            let committed = state.view.chain_head;
            if (links.len() as u64) < committed.0 {
                return refuse(Refusal::Stale {
                    links: chain.after(LinkIndex(links.len() as u64), committed),
                });
            }
            // The authority's links are committed, so they extend this keeper's
            // committed chain.
            if chain.genesis() != &authority.genesis
                || links
                    .iter()
                    .take(committed.0 as usize)
                    .zip(chain.links())
                    .any(|(theirs, ours)| theirs.link != ours.link)
            {
                return refuse(Refusal::Unauthorized);
            }
            if discard {
                let mut tip = chain.clone();
                tip.truncate(committed);
                for link in &links[committed.0 as usize..] {
                    tip.push(link.clone());
                }
                if !rules::may_discard(
                    tip.member(tip.tail(), keeper).is_some(),
                    links.len() as u64,
                    committed.0,
                ) {
                    return refuse(Refusal::Unauthorized);
                }
            }
            Some(Decision::Persist)
        }
        Request::Chain { from, .. } => Some(Decision::Reply(match state {
            None => Reply::Refused(Refusal::NotFound),
            Some(Stream { chain: None, .. }) => Reply::Refused(Refusal::NotFound),
            Some(Stream {
                chain: Some(chain),
                view,
                ..
            }) => Reply::Chain {
                genesis: chain.genesis().clone(),
                links: chain.after(*from, view.chain_head),
            },
        })),
        _ if state.is_some_and(|state| state.departed) => refuse(Refusal::Departed),
        _ => None,
    }
}

/// The authority's stream links, after checking each certificate along the
/// chain from its genesis. A keeper holds no anchor: the journal links and the
/// genesis keys against the roster are the verifier's to check.
fn verify_authority(stream: StreamId, authority: &Authority) -> Option<Vec<CertifiedLink>> {
    if authority.genesis.stream_id() != stream {
        return None;
    }
    match journal_history::StreamGenesis::parse(&authority.genesis) {
        Ok(fields) => {
            let mut chain = journal_history::Chain::new(
                fields.journal,
                stream,
                &authority.genesis,
                fields.ensemble,
            );
            for link in &authority.links {
                chain.extend(link).ok()?;
            }
            Some(authority.links.clone())
        }
        // The journal stream: its links are the authority's journal links.
        Err(_) => {
            let anchor = journal_history::Anchor::from_bytes(authority.genesis.as_bytes()).ok()?;
            let mut chain = journal_history::JournalChain::new(&anchor);
            for link in &authority.journal {
                chain.extend(link).ok()?;
            }
            authority.links.is_empty().then(|| authority.journal.clone())
        }
    }
}

impl Default for Stream {
    fn default() -> Self {
        Self {
            view: wire::StreamView {
                promised: None,
                synced: None,
                tail: Lsn(0),
                head: Lsn(0),
                floor: Lsn(1),
                chain_tail: LinkIndex(0),
                chain_head: LinkIndex(0),
                certified: None,
                ledger_complete: true,
                idle_ms: 0,
                runs: Vec::new(),
                ensemble: [KeeperId(0); 3],
            },
            chain: None,
            deleted: false,
            departed: false,
            records: VecDeque::new(),
            staging: None,
            bytes: 0,
            changed: watch::channel(()).0,
            touched: Instant::now(),
            signed: (Lsn(0), LinkIndex(0)),
        }
    }
}

impl Stream {
    /// A copy whose ensemble excludes this keeper.
    pub fn learner(&self, keeper: KeeperId) -> bool {
        !self.view.ensemble.contains(&keeper)
    }

    pub fn idle_ms(&self) -> u64 {
        u64::try_from(self.touched.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    #[cfg(test)]
    pub fn age(&mut self, by: std::time::Duration) {
        self.touched = self.touched.checked_sub(by).expect("aged within the clock");
    }

    /// The links this keeper committed after the caller's chain head, when it
    /// has committed more than the caller knows.
    fn stale(&self, requested: LinkIndex) -> Option<Vec<CertifiedLink>> {
        let chain = self.chain.as_ref()?;
        chain::stale(requested.0, self.view.chain_head.0)
            .then(|| chain.after(requested, self.view.chain_head))
    }

    /// Whether `request` carries a certified head or link shares this keeper
    /// does not hold yet.
    fn learns(&self, request: &Request) -> bool {
        let (Request::Seal { certified, .. }
        | Request::Sync { certified, .. }
        | Request::Append { certified, .. }) = request
        else {
            return false;
        };
        let Some(certified) = certified else {
            return false;
        };
        newer_head(self.view.certified.as_ref(), &certified.head)
            || certified.links.iter().any(|link| {
                self.chain.as_ref().is_some_and(|chain| {
                    chain.link(link.link.index).is_some_and(|held| {
                        held.link == link.link && held.shares.len() < link.shares.len()
                    })
                })
            })
    }

    pub fn page(
        &self,
        from: Lsn,
        max: u32,
        through: Lsn,
        reader: &mut ExtentReader,
    ) -> io::Result<Reply> {
        let (records, _) = self.records_from(from, max, through, reader)?;
        Ok(Reply::Records {
            floor: self.view.floor,
            records,
            head: self.view.head,
        })
    }

    /// Accepted entries from `from` through `through`: records, timed records
    /// and the links positioned after record `from - 1`. A page that ends
    /// before `through` leaves the links after its last record to the next.
    pub(super) fn recover(
        &self,
        stream: StreamId,
        from: Lsn,
        max: u32,
        through: Lsn,
        reader: &mut ExtentReader,
    ) -> io::Result<Reply> {
        let (records, timed) = self.records_from(from, max, through, reader)?;
        let end = records.last().map_or(Lsn(from.0.saturating_sub(1)), |(lsn, _)| *lsn);
        let complete = end >= through;
        let links: Vec<&Link> = self
            .chain
            .iter()
            .flat_map(|chain| chain.links())
            .map(|link| &link.link)
            .filter(|link| {
                link.at.0 + 1 >= from.0 && (link.at < end || (complete && link.at <= through))
            })
            .collect();
        let mut entries = Vec::new();
        let mut links = links.into_iter().peekable();
        let mut run = Vec::new();
        for (lsn, payload) in records {
            while let Some(link) = links.next_if(|link| link.at < lsn) {
                if !run.is_empty() {
                    entries.push(Entry::Records(std::mem::take(&mut run)));
                }
                entries.push(Entry::Link(link.clone()));
            }
            if timed.contains(&lsn) {
                if !run.is_empty() {
                    entries.push(Entry::Records(std::mem::take(&mut run)));
                }
                let (evidence, payload) = self
                    .record(lsn)
                    .expect("recovered record is retained")
                    .original(reader, stream, lsn)?;
                entries.push(Entry::Timed {
                    evidence: Arc::new(evidence),
                    payload,
                });
            } else {
                run.push(payload);
            }
        }
        if !run.is_empty() {
            entries.push(Entry::Records(run));
        }
        entries.extend(links.map(|link| Entry::Link(link.clone())));
        Ok(Reply::Entries {
            floor: self.view.floor,
            entries,
            head: self.view.head,
        })
    }

    /// Records from `from` through `through`, at most `max` and one page of
    /// bytes, and the positions of the timed ones.
    fn records_from(
        &self,
        from: Lsn,
        max: u32,
        through: Lsn,
        reader: &mut ExtentReader,
    ) -> io::Result<(Vec<(Lsn, Bytes)>, Vec<Lsn>)> {
        let mut bytes = 0;
        let mut records = Vec::new();
        let mut timed = Vec::new();
        let mut run: Option<ExtentRun> = None;
        if from <= through && max != 0 {
            let count = (through.0 - from.0 + 1).min(u64::from(max));
            let offset = (from.0 - self.view.floor.0) as usize;
            for (index, record) in self
                .records
                .range(offset..offset + count as usize)
                .enumerate()
            {
                let lsn = Lsn(from.0 + index as u64);
                let payload = record.payload.read();
                bytes += 20 + payload.len();
                if bytes > PAGE_BYTES {
                    break;
                }
                if record.timed {
                    if let Some(run) = run.take() {
                        run.read(reader, &mut records)?;
                    }
                    let bytes = payload.read(reader)?;
                    if bytes.len() < EVIDENCE_BYTES {
                        return Err(invalid("short retained timed record"));
                    }
                    records.push((lsn, bytes.slice(EVIDENCE_BYTES..)));
                    timed.push(lsn);
                    continue;
                }
                match &*payload {
                    Payload::Pending(bytes) => {
                        if let Some(run) = run.take() {
                            run.read(reader, &mut records)?;
                        }
                        records.push((lsn, bytes.clone()));
                    }
                    Payload::Extent { extent, offset, len, crc } => {
                        let end = offset.checked_add(u64::from(*len))
                            .ok_or_else(|| invalid("invalid stream extent range"))?;
                        if let Some(current) = run.as_mut().filter(|run| run.can_extend(extent, *offset, end)) {
                            current.end = end;
                            current.records.push((lsn, *len, *crc));
                        } else {
                            if let Some(run) = run.take() {
                                run.read(reader, &mut records)?;
                            }
                            // Open while the current record still guards the pack name.
                            // The reader holds this file until the run has been read.
                            reader.file(extent)?;
                            run = Some(ExtentRun {
                                extent: Arc::clone(extent),
                                offset: *offset,
                                end,
                                records: vec![(lsn, *len, *crc)],
                            });
                        }
                    }
                }
            }
        }
        if let Some(run) = run {
            run.read(reader, &mut records)?;
        }
        Ok((records, timed))
    }

    pub(super) fn record(&self, at: Lsn) -> Option<&Record> {
        let offset = rules::retained_index(self.view.floor.0, self.records.len(), at.0)?;
        self.records.get(offset)
    }

    /// Whether a request's record at `at` equals the retained one.
    fn same_record(
        &self,
        at: Lsn,
        epoch: Epoch,
        timed: bool,
        stored: &Bytes,
        reader: &mut ExtentReader,
    ) -> io::Result<bool> {
        let Some(record) = self.record(at) else {
            return Ok(false);
        };
        Ok(record.epoch == epoch
            && record.timed == timed
            && stored.len() == record.len()
            && *stored == record.read(reader)?)
    }

    /// Check an Append's or Sync's entries against the held history and chain.
    /// `check_timed` is false for an interim timed request whose evidence the
    /// configured verifier already checked.
    fn plan(
        &self,
        keeper: KeeperId,
        request: &Request,
        check_timed: bool,
        identity: &Identity,
        reader: &mut ExtentReader,
    ) -> io::Result<Option<Result<Plan, Refusal>>> {
        let conflict = Refusal::Conflict {
            head: self.view.head,
        };
        match request {
            Request::Append {
                epoch,
                at,
                entries,
                head,
                chain_head,
                ..
            } => {
                if !rules::promised(&self.view, *epoch, identity) || *at < self.view.floor {
                    return Ok(None);
                }
                let Some(last) = rules::last(*at, record_count(entries))
                    .filter(|_| at.0 <= self.view.tail.0 + 1)
                else {
                    return Ok(Some(Err(Refusal::Gap {
                        head: self.view.head,
                    })));
                };
                let Some(items) = items(entries, *at) else {
                    return Ok(Some(Err(conflict)));
                };
                self.plan_append(keeper, *epoch, last, &items, *head, *chain_head, check_timed, reader)
                    .map(Some)
            }
            Request::Sync {
                epoch,
                from,
                floor,
                entries,
                runs,
                head,
                chain_head,
                ..
            } => {
                if !rules::promised(&self.view, *epoch, identity) || *from < self.view.floor {
                    return Ok(None);
                }
                let Some(last) = rules::last(*from, record_count(entries)) else {
                    return Ok(Some(Err(Refusal::Gap {
                        head: self.view.head,
                    })));
                };
                let Some(items) = items(entries, *from) else {
                    return Ok(Some(Err(conflict)));
                };
                self.plan_sync(
                    *epoch, *from, *floor, last, &items, runs, *head, *chain_head, check_timed, reader,
                )
                    .map(Some)
            }
            _ => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_append(
        &self,
        keeper: KeeperId,
        epoch: Epoch,
        last: Lsn,
        items: &[Item],
        head: Lsn,
        chain_head: LinkIndex,
        check_timed: bool,
        reader: &mut ExtentReader,
    ) -> io::Result<Result<Plan, Refusal>> {
        let view = &self.view;
        let conflict = Refusal::Conflict { head: view.head };
        let gap = Refusal::Gap { head: view.head };
        let Some(base) = &self.chain else {
            // An interim copy without a chain takes records only.
            if items.iter().any(|item| matches!(item, Item::Link(_))) {
                return Ok(Err(Refusal::Unauthorized));
            }
            return self.plan_records(epoch, last, items, head, check_timed, reader);
        };
        let promise = view.promised.as_ref().expect("promised append");
        let mut scratch: Option<Chain> = None;
        let mut tail = view.tail;
        let mut extends = false;
        let mut lens = Vec::new();
        // The held records a retry repeats, which must all be identical.
        let mut held: Option<(Lsn, bool)> = None;
        for item in items {
            let chain = scratch.as_ref().unwrap_or(base);
            match item {
                Item::Record { at, stored, evidence } => {
                    if *at <= tail && !extends {
                        let same = self.same_record(*at, epoch, evidence.is_some(), stored, reader)?;
                        held = Some((*at, held.is_none_or(|(_, identical)| identical) && same));
                        continue;
                    }
                    if at.0 != tail.0 + 1 {
                        return Ok(Err(gap));
                    }
                    if chain.delete().is_some() {
                        return Ok(Err(Refusal::Deleted));
                    }
                    if let Some(evidence) = evidence
                        && check_timed
                        && !timed_entry_valid(
                            chain.stream(),
                            *at,
                            epoch,
                            stored,
                            evidence,
                            &chain.ensemble(chain.tail()),
                        )
                    {
                        return Ok(Err(Refusal::Unauthorized));
                    }
                    extends = true;
                    tail = *at;
                    lens.push(stored.len());
                }
                Item::Link(link) => {
                    if link.index <= chain.tail() && !extends {
                        if chain.link(link.index).is_none_or(|held| held.link != *link) {
                            return Ok(Err(conflict));
                        }
                        continue;
                    }
                    if !chain::follows(chain, link, tail) {
                        return Ok(Err(conflict));
                    }
                    let seal = match &link.kind {
                        LinkKind::Seal { proposal, identity } => {
                            Some((*identity == promise.1, *proposal == promise.2))
                        }
                        _ => None,
                    };
                    if !chain::link_under_promise(
                        link.epoch.0,
                        promise.0.0,
                        seal.is_some(),
                        seal.is_some_and(|(identity, _)| identity),
                        seal.is_some_and(|(_, proposal)| proposal),
                    ) || !chain::valid_reconfigure(chain, link)
                    {
                        return Ok(Err(Refusal::Unauthorized));
                    }
                    extends = true;
                    scratch
                        .get_or_insert_with(|| base.clone())
                        .push(CertifiedLink {
                            link: link.clone(),
                            shares: Vec::new(),
                        });
                }
            }
        }
        let _ = (keeper, last);
        if let Some((last_held, identical)) = held
            && !rules::append_retry(true, last_held.0, view.tail.0, identical)
        {
            return Ok(Err(conflict));
        }
        let chain = scratch.as_ref().unwrap_or(base);
        Ok(Ok(Plan {
            tail,
            chain_tail: chain.tail(),
            extends,
            lens,
            identical: true,
            cut: cut(chain, head, chain_head, tail),
            synced_links: true,
        }))
    }

    /// Records only, for an interim copy without a chain.
    fn plan_records(
        &self,
        epoch: Epoch,
        last: Lsn,
        items: &[Item],
        head: Lsn,
        check_timed: bool,
        reader: &mut ExtentReader,
    ) -> io::Result<Result<Plan, Refusal>> {
        let view = &self.view;
        let mut lens = Vec::new();
        let mut extends = false;
        for item in items {
            let Item::Record { at, stored, evidence } = item else {
                unreachable!("checked by the caller");
            };
            if *at <= view.tail {
                let same = self.same_record(*at, epoch, evidence.is_some(), stored, reader)?;
                if extends || !rules::append_retry(true, at.0, view.tail.0, same) {
                    return Ok(Err(Refusal::Conflict { head: view.head }));
                }
                continue;
            }
            if at.0 != view.tail.0 + 1 + lens.len() as u64 {
                return Ok(Err(Refusal::Gap { head: view.head }));
            }
            if evidence.is_some() && check_timed {
                return Ok(Err(Refusal::Unauthorized));
            }
            extends = true;
            lens.push(stored.len());
        }
        let tail = view.tail.max(last);
        Ok(Ok(Plan {
            tail,
            chain_tail: LinkIndex(0),
            extends,
            lens,
            identical: true,
            cut: head <= tail,
            synced_links: true,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_sync(
        &self,
        epoch: Epoch,
        from: Lsn,
        floor: Lsn,
        last: Lsn,
        items: &[Item],
        runs: &[EpochRun],
        head: Lsn,
        chain_head: LinkIndex,
        check_timed: bool,
        reader: &mut ExtentReader,
    ) -> io::Result<Result<Plan, Refusal>> {
        let view = &self.view;
        let conflict = Refusal::Conflict { head: view.head };
        let links: Vec<&Link> = items
            .iter()
            .filter_map(|item| match item {
                Item::Link(link) => Some(link),
                Item::Record { .. } => None,
            })
            .collect();
        let image = match &self.chain {
            Some(chain) => {
                let staged = self.kept_links(from, floor);
                match merge(chain, view.chain_head, staged, &links, epoch) {
                    Some(image) => Some(image),
                    None => return Ok(Err(conflict)),
                }
            }
            None if links.is_empty() => None,
            None => return Ok(Err(Refusal::Unauthorized)),
        };
        // An already synced copy accepts only a retry of its own history.
        let synced_links = view.synced != Some(epoch)
            || links.iter().all(|link| {
                self.chain
                    .as_ref()
                    .and_then(|chain| chain.link(link.index))
                    .is_some_and(|held| held.link == **link)
            });
        let through = if view.synced == Some(epoch) {
            view.tail
        } else {
            view.head
        };
        let mut identical = true;
        let mut lens = Vec::new();
        for item in items {
            let Item::Record { at, stored, evidence } = item else {
                continue;
            };
            let Some(record_epoch) = record_epoch(*at, runs, image.as_ref()) else {
                return Ok(Err(conflict));
            };
            if record_epoch > epoch {
                return Ok(Err(conflict));
            }
            if let (Some(evidence), true) = (evidence, check_timed) {
                let ensemble = match image.as_ref() {
                    Some(image) => image.ensemble(image.tail()),
                    None => return Ok(Err(Refusal::Unauthorized)),
                };
                if !timed_entry_valid(self.stream_id(), *at, record_epoch, stored, evidence, &ensemble) {
                    return Ok(Err(Refusal::Unauthorized));
                }
            }
            if *at <= through
                && *at >= view.floor
                && !self.same_record(*at, record_epoch, evidence.is_some(), stored, reader)?
            {
                identical = false;
            }
            lens.push(stored.len());
        }
        if !runs.is_empty() && !rules::valid_runs(epoch, from, last, runs) {
            return Ok(Err(conflict));
        }
        let cut = image
            .as_ref()
            .map_or(true, |image| cut(image, head, chain_head, last.max(view.tail)));
        Ok(Ok(Plan {
            tail: last,
            chain_tail: image.as_ref().map_or(LinkIndex(0), Chain::tail),
            extends: true,
            lens,
            identical,
            cut,
            synced_links,
        }))
    }

    /// The staged links a Sync chunk from `from` keeps: those of a staging it
    /// continues, none for a staging it restarts.
    fn kept_links(&self, from: Lsn, floor: Lsn) -> &[CertifiedLink] {
        let Some(staging) = &self.staging else {
            return &[];
        };
        let floor = self.staged_floor(floor);
        let start = rules::sync_start(from.0, floor.0, self.view.floor.0, self.view.head.0);
        match rules::staged_prefix(staging.from.0, staging.records.len(), start) {
            Some(_) => &staging.links,
            None => &[],
        }
    }

    fn stream_id(&self) -> StreamId {
        self.chain.as_ref().map_or(StreamId(0), Chain::stream)
    }

    /// The charge already used by the records that the request will keep.
    fn retained_charge(&self, request: &Request) -> u64 {
        let Request::Sync { from, floor, .. } = request else {
            return self.bytes;
        };
        let floor = self.staged_floor(*floor);
        let start = rules::sync_start(from.0, floor.0, self.view.floor.0, self.view.head.0);
        self.image_charge(self.view.floor.max(floor), Lsn(start))
    }

    fn staged_floor(&self, floor: Lsn) -> Lsn {
        self.staging
            .as_ref()
            .map_or(floor, |staging| staging.floor.max(floor))
    }

    /// The charge of the positions in `[first, end)` of the history an incomplete Sync builds.
    fn image_charge(&self, first: Lsn, end: Lsn) -> u64 {
        let Some(staging) = &self.staging else {
            return range_charge(&self.records, self.view.floor, first, end);
        };
        rules::add_charge(
            range_charge(&self.records, self.view.floor, first, end.min(staging.from)),
            range_charge(&staging.records, staging.from, first, end),
        )
    }

    fn discard_before(&mut self, floor: Lsn) {
        if floor <= self.view.floor {
            return;
        }
        let count = rules::retained_offset(self.view.floor.0, self.records.len(), floor.0);
        for record in self.records.drain(..count) {
            self.bytes -= rules::record_charge(record.len());
        }
        let count = self.view.runs.partition_point(|run| run.last < floor);
        self.view.runs.drain(..count);
        if let Some(first) = self.view.runs.first_mut() {
            first.first = first.first.max(floor);
        }
        self.view.floor = floor;
    }

    fn truncate(&mut self, from: Lsn) {
        let keep = rules::retained_offset(self.view.floor.0, self.records.len(), from.0);
        for record in self.records.drain(keep..) {
            self.bytes -= rules::record_charge(record.len());
        }
        let keep = self.view.runs.partition_point(|run| run.first < from);
        self.view.runs.truncate(keep);
        if let Some(last) = self.view.runs.last_mut() {
            last.last = last.last.min(Lsn(from.0 - 1));
        }
        self.view.tail = Lsn(from.0 - 1);
    }

    fn push(&mut self, record: Record) {
        let lsn = Lsn(self.view.tail.0 + 1);
        match self.view.runs.last_mut() {
            Some(run) if run.epoch == record.epoch => run.last = lsn,
            _ => self.view.runs.push(EpochRun {
                epoch: record.epoch,
                first: lsn,
                last: lsn,
            }),
        }
        self.bytes += rules::record_charge(record.len());
        self.records.push_back(record);
        self.view.tail = lsn;
    }

    fn push_link(&mut self, link: Link) {
        let chain = self.chain.as_mut().expect("a chained copy");
        chain.push(CertifiedLink {
            link,
            shares: Vec::new(),
        });
        self.view.chain_tail = chain.tail();
    }

    /// Replace the history from the staged position. A staged floor can skip the
    /// whole history. The keeper keeps its committed links and takes the chosen
    /// history's links after them.
    fn install(&mut self, staging: Staging, head: Lsn) {
        if staging.from.0 > self.view.tail.0 + 1 {
            self.discard_before(Lsn(self.view.tail.0 + 1));
            self.view.floor = staging.from;
            self.view.tail = Lsn(staging.from.0 - 1);
        } else {
            self.truncate(staging.from);
        }
        for record in staging.records {
            self.push(record);
        }
        self.discard_before(staging.floor);
        self.view.head = head;
        if let Some(chain) = self.chain.as_mut() {
            chain.truncate(self.view.chain_head);
            for link in staging.links {
                if link.link.index > chain.tail() {
                    chain.push(link);
                }
            }
            self.view.chain_tail = chain.tail();
        }
    }

    /// The ensemble the chain names after its tail.
    fn chain_ensemble(&self) -> Option<[KeeperId; 3]> {
        let chain = self.chain.as_ref()?;
        Some(chain.ensemble(chain.tail()).map(|member| member.keeper))
    }

    /// Follow a link that changed the chain's ensemble. Interim (P6 and P9
    /// delete `Replace`): a link that names the same ensemble, such as a
    /// writer's `Seal`, keeps the ensemble a replacement installed.
    fn govern_change(&mut self, before: Option<[KeeperId; 3]>) {
        if self.chain_ensemble() != before {
            self.govern();
        }
    }

    /// The ensemble governing the next entry, from the chain.
    fn govern(&mut self) {
        if let Some(chain) = &self.chain {
            self.view.ensemble = chain.ensemble(chain.tail()).map(|member| member.keeper);
        }
    }

    /// Commit through `(head, chain_head)` and keep newer certificates. A
    /// committed `Delete` erases the records and keeps the chain as a tombstone.
    fn publish(&mut self, head: Lsn, chain_head: LinkIndex, certified: Option<Certified>) {
        self.view.head = self.view.head.max(head);
        self.view.chain_head = self.view.chain_head.max(chain_head);
        if let Some(certified) = certified {
            if newer_head(self.view.certified.as_ref(), &certified.head) {
                self.view.certified = Some(certified.head);
            }
            if let Some(chain) = self.chain.as_mut() {
                for link in &certified.links {
                    chain.certify(link);
                }
            }
        }
        if self
            .chain
            .as_ref()
            .and_then(Chain::delete)
            .is_some_and(|delete| delete <= self.view.chain_head)
        {
            self.erase();
        }
    }

    /// Drop the records and keep the chain and view: a tombstone.
    fn erase(&mut self) {
        self.deleted = rules::tombstone(self.deleted, true);
        self.records.clear();
        self.staging = None;
        self.bytes = 0;
        self.view.runs.clear();
        self.view.floor = Lsn(self.view.tail.0 + 1);
    }

    /// Apply an admitted WAL entry. Replay uses the identical transition.
    pub fn apply(
        &mut self,
        _keeper: KeeperId,
        request: Request,
        identity: Option<Identity>,
    ) -> io::Result<Reply> {
        let normalized = normalize_original(&request)?;
        let request = normalized.unwrap_or(request);
        if !matches!(
            request,
            Request::Create { .. }
                | Request::CreateCopy { .. }
                | Request::Join { .. }
                | Request::Discard { .. }
                | Request::Replace { .. }
        ) {
            self.touched = Instant::now();
        }
        if rules::installs_floor(&self.view, &request)
            && let Request::Sync {
                floor,
                head,
                certified,
                ..
            } = request
        {
            self.discard_before(floor);
            self.view.tail = self.view.tail.max(head);
            self.publish(head, self.view.chain_head, certified);
            return Ok(synced(self.view.tail));
        }
        match request {
            Request::Create { genesis } => {
                let chain = Chain::new(genesis).ok_or_else(|| invalid("invalid stream genesis"))?;
                self.chain = Some(chain);
                self.govern();
                Ok(Reply::Created)
            }
            Request::Join { authority, .. } => {
                let joined = self.chain.is_none();
                let chain = match self.chain.as_mut() {
                    Some(chain) => chain,
                    None => self.chain.insert(
                        Chain::new(authority.genesis.clone()).ok_or_else(|| invalid("invalid stream genesis"))?,
                    ),
                };
                adopt(chain, self.view.chain_head, stream_links(authority));
                self.view.chain_tail = chain.tail();
                self.view.chain_head = chain.tail();
                if joined {
                    self.touched = Instant::now();
                }
                self.govern();
                Ok(Reply::Joined)
            }
            Request::Discard { authority, .. } => {
                let chain = self.chain.as_mut().ok_or_else(|| invalid("discard without a chain"))?;
                adopt(chain, self.view.chain_head, stream_links(authority));
                self.view.chain_tail = chain.tail();
                self.view.chain_head = chain.tail();
                self.govern();
                self.departed = true;
                self.records.clear();
                self.staging = None;
                self.bytes = 0;
                self.view.runs.clear();
                self.view.promised = None;
                self.view.synced = None;
                self.view.floor = Lsn(self.view.tail.0 + 1);
                Ok(Reply::Discarded)
            }
            Request::CreateCopy { ensemble, .. } => {
                self.view.ensemble = ensemble;
                Ok(Reply::Created)
            }
            Request::Seal {
                epoch,
                proposal,
                certified,
                ..
            } => {
                self.staging = None;
                self.view.promised = Some((
                    epoch,
                    identity.ok_or_else(|| invalid("missing seal identity"))?,
                    proposal,
                ));
                self.publish(self.view.head, self.view.chain_head, certified);
                Ok(Reply::Sealed {
                    view: self.view.clone(),
                    shares: Vec::new(),
                })
            }
            Request::Sync {
                epoch,
                from,
                floor,
                entries,
                runs,
                head,
                chain_head,
                complete,
                certified,
                ..
            } => {
                let items = items(&entries, from).ok_or_else(|| invalid("invalid Sync entries"))?;
                let floor = self.staged_floor(floor);
                let start = Lsn(rules::sync_start(
                    from.0,
                    floor.0,
                    self.view.floor.0,
                    self.view.head.0,
                ));
                let mut staging = self
                    .staging
                    .take()
                    .and_then(|mut staging| {
                        let keep =
                            rules::staged_prefix(staging.from.0, staging.records.len(), start.0)?;
                        staging.records.truncate(keep);
                        Some(staging)
                    })
                    .unwrap_or_else(|| Staging {
                        from: start,
                        floor,
                        records: VecDeque::new(),
                        links: Vec::new(),
                    });
                staging.floor = floor;
                let links: Vec<&Link> = items
                    .iter()
                    .filter_map(|item| match item {
                        Item::Link(link) => Some(link),
                        Item::Record { .. } => None,
                    })
                    .collect();
                let image = match &self.chain {
                    Some(chain) => {
                        let image = merge(chain, self.view.chain_head, &staging.links, &links, epoch)
                            .ok_or_else(|| invalid("unlinked Sync entries"))?;
                        staging.links = image.after(self.view.chain_head, image.tail());
                        Some(image)
                    }
                    None => None,
                };
                for item in items {
                    let Item::Record { at, stored, evidence } = item else {
                        continue;
                    };
                    let epoch = record_epoch(at, &runs, image.as_ref())
                        .ok_or_else(|| invalid("a synced record without an epoch"))?;
                    if at < start {
                        continue;
                    }
                    staging.records.push_back(
                        Record::new(epoch, Payload::Pending(stored))
                            .with_timed(evidence.is_some()),
                    );
                }
                if complete {
                    let before = self.chain_ensemble();
                    self.install(staging, head);
                    self.view.synced = Some(epoch);
                    self.publish(head, chain_head, certified);
                    self.govern_change(before);
                } else {
                    self.staging = Some(staging);
                    self.publish(self.view.head, self.view.chain_head, certified);
                }
                Ok(synced(self.view.tail))
            }
            Request::Append {
                epoch,
                at,
                entries,
                head,
                chain_head,
                certified,
                ..
            } => {
                let items = items(&entries, at).ok_or_else(|| invalid("invalid Append entries"))?;
                let before = self.chain_ensemble();
                for item in items {
                    match item {
                        Item::Record { at, stored, evidence } if at > self.view.tail => {
                            self.push(
                                Record::new(epoch, Payload::Pending(stored))
                                    .with_timed(evidence.is_some()),
                            );
                        }
                        Item::Link(link)
                            if self
                                .chain
                                .as_ref()
                                .is_some_and(|chain| link.index > chain.tail()) =>
                        {
                            self.push_link(link);
                        }
                        _ => {}
                    }
                }
                self.govern_change(before);
                self.publish(head, chain_head, certified);
                Ok(Reply::Appended {
                    tail: self.view.tail,
                    chain_tail: self.view.chain_tail,
                    shares: Vec::new(),
                    admission: None,
                })
            }
            Request::Trim { through, .. } => {
                self.discard_before(Lsn(through.0 + 1));
                Ok(Reply::Trimmed {
                    floor: self.view.floor,
                })
            }
            Request::Replace { to, .. } => {
                (self.view.ensemble, _) = rules::install_ensemble(to);
                Ok(Reply::Replaced)
            }
            _ => Err(invalid("nonmutation in stream WAL")),
        }
    }
}

/// The writer epoch of a synced record: from the Sync's runs while the
/// interim proposer sends them, otherwise from the last `Seal` link before it.
fn record_epoch(at: Lsn, runs: &[EpochRun], image: Option<&Chain>) -> Option<Epoch> {
    if runs.is_empty() {
        return image.and_then(|image| image.epoch_of(at, image.tail()));
    }
    runs.iter()
        .find(|run| rules::epoch_run_contains(run.first.0, run.last.0, at.0))
        .map(|run| run.epoch)
}

/// A `Synced` reply before the round adds its shares.
fn synced(tail: Lsn) -> Reply {
    Reply::Synced {
        tail,
        shares: Vec::new(),
        admission: None,
    }
}

/// Whether `head` is newer than the stored certified head.
fn newer_head(stored: Option<&Certificate>, head: &Certificate) -> bool {
    let Some(new) = head.statement.head() else {
        return false;
    };
    stored
        .and_then(|stored| stored.statement.head())
        .is_none_or(|old| (new.size, new.link) > (old.size, old.link))
}

/// Whether `(head, chain_head)` is a publication cut of `chain` with records
/// through `tail` (section 3.1).
fn cut(chain: &Chain, head: Lsn, chain_head: LinkIndex, tail: Lsn) -> bool {
    let Some(at) = chain.at(chain_head) else {
        return false;
    };
    let next = chain.next_at(chain_head);
    head <= tail
        && chain::publication_cut(
            head.0,
            chain_head.0,
            chain.tail().0,
            at.0,
            next.is_some(),
            next.map_or(0, |at| at.0),
        )
}

/// An authority's links of its own stream: the journal links for the journal
/// stream, whose genesis is the anchor.
fn stream_links(authority: Authority) -> Vec<CertifiedLink> {
    if journal_history::StreamGenesis::parse(&authority.genesis).is_ok() {
        authority.links
    } else {
        authority.journal
    }
}

/// Adopt an authority's committed links: shares for the links this keeper
/// committed, and the links after its committed chain head, replacing
/// uncommitted ones that differ.
fn adopt(chain: &mut Chain, committed: LinkIndex, links: Vec<CertifiedLink>) {
    for link in links {
        let index = link.link.index;
        match chain.link(index) {
            Some(held) if held.link == link.link => {
                chain.certify(&link);
            }
            // Committed links are the authority's own; only their shares are new.
            _ if index <= committed => {}
            _ => {
                chain.truncate(LinkIndex(index.0 - 1));
                chain.push(link);
            }
        }
    }
}

/// The chain a Sync builds: this keeper's committed links, then the chosen
/// history's links, staged first and then from `links`. A link at or below the
/// committed chain head must be the held one; a later one replaces whatever
/// the image holds at its index. Links install after checking their linkage:
/// index, previous digest, non-decreasing position, no link after a `Delete`,
/// roster kinds only in the journal stream, and no epoch above the Sync's.
fn merge(
    chain: &Chain,
    committed: LinkIndex,
    staged: &[CertifiedLink],
    links: &[&Link],
    epoch: Epoch,
) -> Option<Chain> {
    let mut image = chain.clone();
    image.truncate(committed);
    for link in staged {
        image.push(link.clone());
    }
    for link in links {
        if link.index <= image.tail() {
            let held = &image.link(link.index)?.link;
            if held == *link {
                continue;
            }
            if !chain::may_replace_link(link.index.0, committed.0, false) {
                return None;
            }
            image.truncate(LinkIndex(link.index.0 - 1));
        }
        let previous = image.at(image.tail())?;
        if link.index.0 != image.tail().0 + 1
            || image.digest(image.tail()) != Some(link.previous)
            || link.stream != image.stream()
            || link.at < previous
            || link.epoch > epoch
            || image.delete().is_some()
            || (!image.journal()
                && matches!(link.kind, LinkKind::Enroll { .. } | LinkKind::Retire { .. }))
        {
            return None;
        }
        image.push(CertifiedLink {
            link: (*link).clone(),
            shares: Vec::new(),
        });
    }
    Some(image)
}

/// Use the singleton append and staged Sync reducer for the interim timed
/// requests (P7 removes them): each carries one timed entry.
fn normalize_original(request: &Request) -> io::Result<Option<Request>> {
    let (stream, evidence, payload) = match request {
        Request::AppendOriginal {
            stream,
            evidence,
            payload,
            ..
        }
        | Request::SyncOriginal {
            stream,
            evidence,
            payload,
            ..
        } => (*stream, evidence, payload),
        _ => return Ok(None),
    };
    let original = evidence.origin.original;
    if original.stream != stream || !original.valid() || payload.len() > MAX_TIMED_PAYLOAD {
        return Err(invalid("invalid timed keeper record"));
    }
    let entries = vec![Entry::Timed {
        evidence: evidence.clone(),
        payload: payload.clone(),
    }];
    Ok(Some(match request {
        Request::AppendOriginal { head, .. } => Request::Append {
            stream,
            epoch: original.epoch,
            at: original.at,
            entries,
            head: *head,
            chain_head: LinkIndex(0),
            certified: None,
        },
        Request::SyncOriginal {
            epoch, floor, head, ..
        } => Request::Sync {
            stream,
            epoch: *epoch,
            floor: *floor,
            from: original.at,
            entries,
            leaves: Vec::new(),
            head: *head,
            chain_head: LinkIndex(0),
            complete: false,
            certified: None,
            runs: vec![EpochRun {
                epoch: original.epoch,
                first: original.at,
                last: original.at,
            }],
        },
        _ => unreachable!(),
    }))
}

fn range_charge(records: &VecDeque<Record>, from: Lsn, first: Lsn, end: Lsn) -> u64 {
    let offset = |at: Lsn| rules::retained_offset(from.0, records.len(), at.0);
    let end = offset(end);
    let start = offset(first).min(end);
    rules::quota_charge(end - start, |i| records[start + i].len())
}
