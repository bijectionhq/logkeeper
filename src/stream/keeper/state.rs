use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
};

use bytes::{Bytes, BytesMut};
use journal_history::{LinkKind, OpeningLookup, OpeningOwner, OpeningRecord, OpeningSplit, StreamGenesis};
use tokio::{sync::watch, time::Instant};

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
    pin: parking_lot::Mutex<Weak<ReadExtent>>,
}

impl Extent {
    pub fn new(sequence: u64, path: PathBuf) -> Self {
        Self {
            sequence,
            path,
            pin: Default::default(),
        }
    }

    // Capture under the record's payload lock, before the checkpoint can
    // move the record and retire its old pack.
    fn pin(self: &Arc<Self>) -> Arc<ReadExtent> {
        let mut cached = self.pin.lock();
        if let Some(pin) = cached.upgrade() {
            return pin;
        }
        let pin = Arc::new(ReadExtent {
            extent: self.clone(),
            retired: OnceLock::new(),
        });
        *cached = Arc::downgrade(&pin);
        pin
    }

    /// After installing the replacement locations, preserve access for plans
    /// that captured the old extent. Keep their inode through unlink.
    pub fn retire(&self) -> io::Result<()> {
        let pin = self.pin.lock().upgrade();
        if let Some(pin) = pin {
            let _ = pin.retired.set(File::open(&self.path)?);
        }
        std::fs::remove_file(&self.path)
    }
}

struct ReadExtent {
    extent: Arc<Extent>,
    retired: OnceLock<File>,
}

impl ReadExtent {
    fn open(&self) -> io::Result<File> {
        // A failed lookup can race retirement. The checkpoint installs the
        // open file before unlinking the name.
        File::open(&self.extent.path).or_else(|error| match self.retired.get() {
            Some(file) if error.kind() == io::ErrorKind::NotFound => file.try_clone(),
            _ => Err(error),
        })
    }
}

pub(super) const EXTENT_COPY_BYTES: usize = 64 * 1024;

/// Keep one file open across sequential record reads, independent of stream count.
#[derive(Default)]
pub(super) struct ExtentReader(Option<(Arc<Extent>, File)>);

impl ExtentReader {
    fn file(&mut self, extent: &Arc<Extent>) -> io::Result<&mut File> {
        self.file_with(extent, || File::open(&extent.path))
    }

    fn file_with(
        &mut self,
        extent: &Arc<Extent>,
        open: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<&mut File> {
        if !self
            .0
            .as_ref()
            .is_some_and(|(cached, _)| Arc::ptr_eq(cached, extent))
        {
            self.0 = Some((Arc::clone(extent), open()?));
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

/// One retained record's pack location, pinned like a page plan's so that the
/// scrubber can check it off the WAL thread across a concurrent checkpoint.
pub(super) struct PackedRecord {
    pub at: Lsn,
    pub epoch: Epoch,
    pub timed: bool,
    extent: Arc<ReadExtent>,
    offset: u64,
    len: u32,
    crc: u32,
}

impl PackedRecord {
    pub fn len(&self) -> u32 {
        self.len
    }

    pub fn path(&self) -> &Path {
        &self.extent.extent.path
    }

    /// The record's bytes, or `InvalidData` when they differ from their checksum.
    pub fn read(&self, reader: &mut ExtentReader) -> io::Result<Bytes> {
        let mut bytes = vec![0; self.len as usize];
        let file = reader.file_with(&self.extent.extent, || self.extent.open())?;
        read_at(file, &mut bytes, self.offset)?;
        if !check_extent(self.crc, &bytes) {
            return Err(invalid("stream extent checksum mismatch"));
        }
        Ok(Bytes::from(bytes))
    }
}

// Keep shared backing small even when one reply outlives the other slices.
const PAGE_RUN_RECORDS: usize = 256;

struct ExtentRun {
    extent: Arc<ReadExtent>,
    offset: u64,
    end: u64,
    records: Vec<(Lsn, u32, u32)>,
}

impl ExtentRun {
    fn can_extend(&self, extent: &Arc<Extent>, offset: u64, end: u64) -> bool {
        Arc::ptr_eq(&self.extent.extent, extent)
            && offset == self.end
            && end - self.offset <= EXTENT_COPY_BYTES as u64
            && self.records.len() < PAGE_RUN_RECORDS
    }

    fn read(self, reader: &mut ExtentReader, output: &mut Vec<(Lsn, Bytes)>) -> io::Result<()> {
        let mut bytes = vec![0; (self.end - self.offset) as usize];
        let file = reader.file_with(&self.extent.extent, || self.extent.open())?;
        read_at(file, &mut bytes, self.offset)?;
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

// A page can stop early and continue at the next LSN. These caps bound
// foreground metadata work and the descriptors a queued read can pin.
const PAGE_RECORDS: u32 = 4096;
const PAGE_QUANTUM_BYTES: usize = 4 * 1024 * 1024;
const PAGE_EXTENTS: usize = 16;

enum PagePayload {
    Pending(Lsn, Bytes),
    Run(ExtentRun),
}

pub(super) struct PagePlan {
    floor: Lsn,
    head: Lsn,
    recover: Option<StreamId>,
    payloads: Vec<PagePayload>,
    timed: Vec<(Lsn, Epoch)>,
    links: Vec<Link>,
    bytes: usize,
}

impl PagePlan {
    pub fn charge(&self) -> usize {
        // Recover's encoder can hold a second copy through socket egress.
        self.bytes
            + if self.recover.is_some() {
                self.bytes.min(PAGE_BYTES)
            } else {
                0
            }
    }

    pub fn read(self, reader: &mut ExtentReader) -> io::Result<Reply> {
        let mut records = Vec::new();
        for payload in self.payloads {
            match payload {
                PagePayload::Pending(at, bytes) => {
                    records.push((at, Bytes::copy_from_slice(&bytes)))
                }
                PagePayload::Run(run) => run.read(reader, &mut records)?,
            }
        }
        let mut timed = self.timed.into_iter().peekable();
        let Some(stream) = self.recover else {
            for (at, bytes) in &mut records {
                if timed.next_if(|(timed, _)| timed == at).is_some() {
                    if bytes.len() < EVIDENCE_BYTES {
                        return Err(invalid("short retained timed record"));
                    }
                    *bytes = bytes.slice(EVIDENCE_BYTES..);
                }
            }
            return Ok(Reply::Records {
                floor: self.floor,
                head: self.head,
                records,
            });
        };
        let mut links = self.links.into_iter().peekable();
        let mut entries = Vec::new();
        let mut run = Vec::new();
        for (at, bytes) in records {
            while let Some(link) = links.next_if(|link| link.at < at) {
                push_records(&mut entries, &mut run);
                entries.push(Entry::Link(link));
            }
            if let Some((_, epoch)) = timed.next_if(|(timed, _)| *timed == at) {
                push_records(&mut entries, &mut run);
                let (evidence, payload) = original(bytes, stream, at, epoch)?;
                entries.push(Entry::Timed {
                    evidence: Arc::new(evidence),
                    payload,
                });
            } else {
                run.push(bytes);
            }
        }
        push_records(&mut entries, &mut run);
        entries.extend(links.map(Entry::Link));
        Ok(Reply::Entries {
            floor: self.floor,
            head: self.head,
            entries,
        })
    }
}

fn push_records(entries: &mut Vec<Entry>, run: &mut Vec<Bytes>) {
    if !run.is_empty() {
        entries.push(Entry::Records(std::mem::take(run)));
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
        original(self.read(reader)?, stream, at, self.epoch)
    }
}

pub(super) fn original(
    bytes: Bytes,
    stream: StreamId,
    at: Lsn,
    epoch: Epoch,
) -> io::Result<(TimedEvidence, Bytes)> {
    let evidence = bytes
        .get(..EVIDENCE_BYTES)
        .and_then(TimedEvidence::decode)
        .ok_or_else(|| invalid("damaged retained timed evidence"))?;
    let original = evidence.origin.original;
    let payload = bytes.slice(EVIDENCE_BYTES..);
    if original.stream != stream
        || original.at != at
        || original.epoch != epoch
        || !original.matches(&payload)
    {
        return Err(invalid("timed evidence differs from the retained record"));
    }
    Ok((evidence, payload))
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
                    cursor = cursor.checked_add(1)?;
                    items.push(Item::Record {
                        at: Lsn(cursor),
                        stored: record.clone(),
                        evidence: None,
                    });
                    recorded = true;
                }
            }
            Entry::Timed { evidence, payload } => {
                cursor = cursor.checked_add(1)?;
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
        && evidence.verify(ensemble)
}

/// Committed positions whose stored bytes this keeper found damaged and has
/// not restored. Not persisted: the scrub finds them again after a restart.
#[derive(Default)]
pub(super) struct Damage(BTreeSet<Lsn>);

impl Damage {
    /// Mark `at`, up to [`DAMAGED_PER_STREAM`] positions.
    pub fn mark(&mut self, at: Lsn) {
        if self.0.len() < DAMAGED_PER_STREAM {
            self.0.insert(at);
        }
    }

    pub fn clear(&mut self, at: Lsn) {
        self.0.remove(&at);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn positions(&self) -> Vec<Lsn> {
        self.0.iter().copied().collect()
    }

    fn drop_below(&mut self, floor: Lsn) {
        self.0 = self.0.split_off(&floor);
    }

    fn drop_from(&mut self, from: Lsn) {
        self.0.split_off(&from);
    }
}

pub(super) struct Stream {
    pub view: wire::StreamView,
    /// `None` only before the `Create` or `Join` that makes the copy applies.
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
    /// The durable cut at the end of the previous journal round, used as the
    /// baseline for round statements.
    pub signed: (Lsn, LinkIndex),
    pub damaged: Damage,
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
    if let Some(state) = state
        && match request {
            Request::Seal { .. } => state.chain.as_ref().and_then(Chain::grant).is_some(),
            Request::Prepare { epoch, .. } => epoch.0 == 0 || state.opening_namespace()
                || state.chain.as_ref().is_none_or(|chain| chain.journal() || chain.closed_cut().is_some() && chain.grant().is_none()),
            _ => false,
        }
    {
        return Ok(Decision::Reply(Reply::Refused(Refusal::Unauthorized)));
    }
    if let Some(state) = state
        && let Some(grant) = state.chain.as_ref().and_then(Chain::grant)
        && !state.view.promised.as_ref().is_some_and(|(_, principal, proposal)| {
            principal == identity && grant.holds(journal_history::grant_identity(identity, *proposal))
        })
        && (matches!(request, Request::Trim { .. } | Request::MarkReplay { .. })
            || rules::installs_floor(&state.view, request))
    {
        return Ok(Decision::Reply(Reply::Refused(Refusal::Unauthorized)));
    }
    let (plan, retained_bytes) = match state {
        Some(state) => (
            state.plan(keeper, request, identity, reader)?,
            state.retained_charge(request),
        ),
        None => (None, 0),
    };
    let identical = match &plan {
        Some(Ok(plan)) => plan.identical,
        _ => true,
    };
    let view = rules::StreamView {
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
            (Some(state), Request::Seal { chain_head, .. } | Request::Prepare { chain_head, .. }) => state.stale(*chain_head),
            _ => None,
        },
        certified: state.is_some_and(|state| state.learns(request)),
    };
    let mut limits = *limits;
    if state.is_some_and(Stream::opening_namespace)
        && let Request::Append { entries, .. } = request
        && entries.iter().any(|entry| match entry {
            Entry::Records(records) => records.iter().any(|bytes| !OpeningSplit::is_record(bytes)),
            _ => false,
        })
    {
        // Leave room for the terminal split even when a claim exhausts this range.
        limits.stream_quota_bytes = limits.stream_quota_bytes.saturating_sub(1024);
    }
    if let Some(state) = state.filter(|state| !state.deleted)
        && state.advances_closed_floor(request, identity)
    {
        return Ok(Decision::Reply(Reply::Refused(Refusal::Conflict { head: state.view.head })));
    }
    let decision = rules::decide(&view, request, &limits);
    Ok(match (decision, state) {
        (Decision::Reply(Reply::Checked(mut checked)), Some(state)) => {
            checked.idle_ms = state.idle_ms();
            checked.retained_bytes = (checked.head == state.view.tail).then_some(state.bytes);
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
        Request::Create { genesis, roster } => {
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
            let member = Chain::new(genesis.clone(), roster.clone())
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
                    tip.push(link.clone()).expect("verified authority");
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
                roster: chain.roster().to_vec(),
            },
        })),
        _ if state.is_some_and(|state| state.departed) => refuse(Refusal::Departed),
        Request::Trim { .. } if state.is_some_and(Stream::opening_namespace) => refuse(Refusal::Unauthorized),
        _ => None,
    }
}

/// The authority's stream links, after checking each certificate along the
/// chain from its genesis. A keeper holds no anchor: the journal links and the
/// genesis keys against the roster are the verifier's to check.
fn verify_authority(stream: StreamId, authority: &Authority) -> Option<Vec<CertifiedLink>> {
    if authority.genesis.stream_id() != stream || journal_history::verify_opening(&authority.genesis, None).is_err() {
        return None;
    }
    match journal_history::StreamGenesis::parse(&authority.genesis) {
        Ok(fields) => {
            if fields.roster_link.0 != authority.journal.len() as u64 {
                return None;
            }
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
                bookmark: None,
                replay: None,
                retained_bytes: None,
                chain_tail: LinkIndex(0),
                chain_head: LinkIndex(0),
                certified: None,
                ledger_complete: true,
                idle_ms: 0,
                can_finish_publication: false,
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
            damaged: Damage::default(),
        }
    }
}

impl Stream {
    /// The ensemble governing the next entry: the one the chain names after
    /// its tail.
    pub fn ensemble(&self) -> Option<[KeeperId; 3]> {
        let chain = self.chain.as_ref()?;
        Some(chain.ensemble(chain.tail()).map(|member| member.keeper))
    }

    /// A copy whose ensemble excludes this keeper.
    pub fn learner(&self, keeper: KeeperId) -> bool {
        !self.ensemble().is_some_and(|ensemble| ensemble.contains(&keeper))
    }

    /// A survivor copy `logkeeper keeper forget` reclaimed: its records are
    /// dropped although its chain still names this keeper. A `Discard` drops
    /// only a copy the chain no longer names, so the mark needs no state.
    pub fn lost(&self, keeper: KeeperId) -> bool {
        self.departed
            && self.chain.as_ref().is_some_and(|chain| {
                chain
                    .ensemble(chain.tail())
                    .iter()
                    .any(|member| member.keeper == keeper)
            })
    }

    pub fn idle_ms(&self) -> u64 {
        u64::try_from(self.touched.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    #[cfg(test)]
    pub fn age(&mut self, by: std::time::Duration) {
        self.touched = self.touched.checked_sub(by).expect("aged within the clock");
    }

    /// The links this keeper committed after the caller's chain head, when
    /// one of them moves the ensemble the caller would seal.
    fn stale(&self, requested: LinkIndex) -> Option<Vec<CertifiedLink>> {
        let chain = self.chain.as_ref()?;
        let newer = chain.after(requested, self.view.chain_head);
        let moved = newer
            .iter()
            .any(|link| matches!(link.link.kind, LinkKind::Reconfigure { .. }));
        chain::stale(requested.0, self.view.chain_head.0, moved).then_some(newer)
    }

    /// Whether `request` carries a certified head or link shares this keeper
    /// does not hold yet.
    fn learns(&self, request: &Request) -> bool {
        let (Request::Seal { certified, .. } | Request::Prepare { certified, .. }
        | Request::Sync { certified, .. }
        | Request::Append { certified, .. }) = request
        else {
            return false;
        };
        let Some(certified) = certified else {
            return false;
        };
        newer_head(self.view.certified.as_ref(), &certified.head)
            || certified
                .links
                .iter()
                .any(|link| self.chain.as_ref().is_some_and(|chain| chain.adds(link)))
    }

    #[cfg(test)]
    pub fn page(
        &self,
        from: Lsn,
        max: u32,
        through: Lsn,
        reader: &mut ExtentReader,
    ) -> io::Result<Reply> {
        self.plan_page(from, max, through, None)?.read(reader)
    }

    #[cfg(test)]
    pub fn recover(
        &self,
        stream: StreamId,
        from: Lsn,
        max: u32,
        through: Lsn,
        reader: &mut ExtentReader,
    ) -> io::Result<Reply> {
        self.plan_page(from, max, through, Some(stream))?
            .read(reader)
    }

    /// Capture the page at this point in the round. Checkpoints can move
    /// records as soon as their old locations have been pinned.
    pub fn plan_page(
        &self,
        from: Lsn,
        max: u32,
        through: Lsn,
        recover: Option<StreamId>,
    ) -> io::Result<PagePlan> {
        let mut page = PagePlan {
            floor: self.view.floor,
            head: if recover.is_some() {
                self.view.head
            } else {
                through
            },
            recover,
            payloads: Vec::new(),
            timed: Vec::new(),
            links: Vec::new(),
            bytes: 0,
        };
        let mut pins = HashMap::new();
        let mut end = Lsn(from.0.saturating_sub(1));
        if from <= through && max != 0 {
            let count = (through.0 - from.0 + 1).min(u64::from(max.min(PAGE_RECORDS)));
            let offset = (from.0 - self.view.floor.0) as usize;
            for (index, record) in self
                .records
                .range(offset..offset + count as usize)
                .enumerate()
            {
                let at = Lsn(from.0 + index as u64);
                let payload = record.payload.read();
                let charge = 20 + payload.len();
                if page.bytes + charge > PAGE_BYTES
                    || (page.bytes != 0 && page.bytes + charge > PAGE_QUANTUM_BYTES)
                {
                    break;
                }
                match &*payload {
                    Payload::Pending(bytes) => {
                        page.payloads.push(PagePayload::Pending(at, bytes.clone()));
                    }
                    Payload::Extent {
                        extent,
                        offset,
                        len,
                        crc,
                    } => {
                        if pins.len() == PAGE_EXTENTS && !pins.contains_key(&extent.sequence) {
                            break;
                        }
                        let end = offset
                            .checked_add(u64::from(*len))
                            .ok_or_else(|| invalid("invalid stream extent range"))?;
                        if let Some(PagePayload::Run(run)) = page.payloads.last_mut()
                            && run.can_extend(extent, *offset, end)
                        {
                            run.end = end;
                            run.records.push((at, *len, *crc));
                        } else {
                            let pin = pins.entry(extent.sequence).or_insert_with(|| extent.pin());
                            page.payloads.push(PagePayload::Run(ExtentRun {
                                extent: pin.clone(),
                                offset: *offset,
                                end,
                                records: vec![(at, *len, *crc)],
                            }));
                        }
                    }
                }
                page.bytes += charge;
                end = at;
                if record.timed {
                    page.timed.push((at, record.epoch));
                }
            }
        }
        if recover.is_some()
            && let Some(chain) = &self.chain
        {
            let links = chain.links();
            let first = links.partition_point(|link| link.link.at.0 < from.0.saturating_sub(1));
            let limit = links.partition_point(|link| {
                link.link.at < end || (end >= through && link.link.at <= through)
            });
            let mut link_bytes = 0;
            for link in &links[first..limit.max(first)] {
                let link = &link.link;
                let extra = match &link.kind {
                    LinkKind::Seal { identity, .. } | LinkKind::Close { identity, .. } | LinkKind::Stabilize { identity, .. } => identity.as_str().len(),
                    LinkKind::Reconfigure { admission, .. } => {
                        size_of_val(admission.path.as_slice())
                    }
                    LinkKind::Enroll { zone, .. } => zone.len(),
                    LinkKind::Delete | LinkKind::Retire { .. } | LinkKind::Grant(_) => 0,
                };
                link_bytes += size_of::<Entry>() + extra;
                if link_bytes > PAGE_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "oversized recovery links",
                    ));
                }
                page.links.push(link.clone());
            }
            page.bytes += link_bytes;
        }
        Ok(page)
    }

    /// Pin the packed records among the `max` retained positions from `from`,
    /// and the position after them. Records still pending in the WAL are skipped.
    /// `None` when nothing is retained at or after `from`.
    pub(super) fn packed(&self, from: Lsn, max: usize) -> Option<(Vec<PackedRecord>, Lsn)> {
        let first = from.max(self.view.floor);
        let skip = usize::try_from(first.0 - self.view.floor.0).ok()?;
        if skip >= self.records.len() {
            return None;
        }
        let mut packed = Vec::new();
        let mut scanned = 0;
        for record in self.records.iter().skip(skip).take(max) {
            let at = Lsn(first.0 + scanned);
            scanned += 1;
            let payload = record.payload.read();
            if let Payload::Extent {
                extent,
                offset,
                len,
                crc,
            } = &*payload
            {
                packed.push(PackedRecord {
                    at,
                    epoch: record.epoch,
                    timed: record.timed,
                    extent: extent.pin(),
                    offset: *offset,
                    len: *len,
                    crc: *crc,
                });
            }
        }
        Some((packed, Lsn(first.0 + scanned)))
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

    fn opening_namespace(&self) -> bool {
        self.chain.as_ref().is_some_and(|chain| StreamGenesis::is_namespace(chain.genesis()))
    }

    fn valid_opening(
        &self, at: Lsn, bytes: &Bytes, accepted: &HashMap<Lsn, &Bytes>, staged_prefix: Option<usize>, reader: &mut ExtentReader,
    ) -> io::Result<bool> {
        let Some(owner) = self.chain.as_ref().and_then(|chain| OpeningOwner::from_genesis(chain.genesis()).ok()) else {
            return Ok(false);
        };
        let mut read = |position| -> io::Result<Option<Bytes>> {
            if let Some(record) = accepted.get(&position) {
                return Ok(Some((*record).clone()));
            }
            let staged = self.staging.as_ref().and_then(|staging| {
                let offset = usize::try_from(position.0.checked_sub(staging.from.0)?).ok()?;
                (offset < staged_prefix?).then(|| staging.records.get(offset)).flatten()
            });
            staged.or_else(|| self.record(position)).map(|record| record.read(reader)).transpose()
        };
        let head = Lsn(at.0 - 1);
        let previous = read(head)?;
        let root = match previous.as_ref() {
            None if head.0 == 0 => None,
            Some(bytes) => {
                let Ok(previous) = OpeningRecord::decode(head, bytes) else {
                    return Ok(false);
                };
                Some((head, previous.digest()))
            }
            None => return Ok(false),
        };
        match OpeningSplit::decode(bytes) {
            Ok(Some(split)) => return Ok(split.matches(self.stream_id(), &owner, root)),
            Ok(None) => (),
            Err(_) => return Ok(false),
        }
        let Ok(proposed) = OpeningRecord::decode(at, bytes) else { return Ok(false); };
        if !owner.owns(proposed.key()) || owner.verify_witnesses(&proposed).is_err() {
            return Ok(false);
        }
        let mut lookup = OpeningLookup::new(proposed.key(), head);
        if previous.as_ref().is_some_and(|bytes| lookup.read(bytes).is_err()) {
            return Ok(false);
        }
        while let Some(position) = lookup.next_position() {
            let Some(record) = read(position)? else { return Ok(false); };
            if lookup.read(&record).is_err() { return Ok(false); }
        }
        Ok(lookup.insert_with_witnesses(proposed.placement().clone(), proposed.witnesses().to_vec())
            .is_ok_and(|record| record.bytes() == bytes.as_ref()))
    }

    fn advances_closed_floor(&self, request: &Request, identity: &Identity) -> bool {
        let (epoch, requested) = match request {
            Request::Trim { epoch, through, .. } => (*epoch, through.0.saturating_add(1)),
            Request::Sync { epoch, floor, .. } if rules::installs_floor(&self.view, request) => {
                (*epoch, floor.0)
            }
            _ => return false,
        };
        self.view.synced == Some(epoch)
            && rules::promised(&self.view, epoch, identity)
            && self.chain.as_ref().and_then(Chain::closed_cut)
                .is_some_and(|(_, floor)| requested > floor.0)
    }

    /// Check an Append's or Sync's entries against the held history and chain.
    fn plan(
        &self,
        keeper: KeeperId,
        request: &Request,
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
                self.plan_append(keeper, *epoch, last, &items, *head, *chain_head, reader)
                    .map(Some)
            }
            Request::Sync {
                epoch,
                from,
                floor,
                entries,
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
                    *epoch, *from, *floor, last, &items, *head, *chain_head, reader,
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
        reader: &mut ExtentReader,
    ) -> io::Result<Result<Plan, Refusal>> {
        let view = &self.view;
        let conflict = Refusal::Conflict { head: view.head };
        let gap = Refusal::Gap { head: view.head };
        let Some(base) = &self.chain else {
            return Ok(Err(Refusal::Unauthorized));
        };
        let promise = view.promised.as_ref().expect("promised append");
        let actor = base.grant().is_some().then(|| journal_history::grant_identity(&promise.1, promise.2));
        let mut scratch: Option<Chain> = None;
        let mut tail = view.tail;
        let mut extends = false;
        let mut lens = Vec::new();
        let opening_namespace = self.opening_namespace();
        let mut openings = HashMap::new();
        // The held records a retry repeats, which must all be identical.
        let mut held: Option<(Lsn, bool)> = None;
        for item in items {
            let chain = scratch.as_ref().unwrap_or(base);
            match item {
                Item::Record { at, stored, evidence } => {
                    let logical = match chain.grant() {
                        Some(grant) if actor.is_some_and(|actor| grant.holds(actor)) => grant.generation,
                        Some(_) => return Ok(Err(Refusal::Unauthorized)),
                        None => epoch,
                    };
                    if *at <= tail && !extends {
                        let same = self.same_record(*at, logical, evidence.is_some(), stored, reader)?;
                        held = Some((*at, held.is_none_or(|(_, identical)| identical) && same));
                        continue;
                    }
                    if at.0 != tail.0 + 1 {
                        return Ok(Err(gap));
                    }
                    if chain.delete().is_some() {
                        return Ok(Err(Refusal::Deleted));
                    }
                    if chain.closed_cut().is_some() {
                        return Ok(Err(conflict));
                    }
                    if opening_namespace {
                        if evidence.is_some() || !self.valid_opening(*at, stored, &openings, None, reader)? {
                            return Ok(Err(Refusal::Unauthorized));
                        }
                        openings.insert(*at, stored);
                    }
                    if let Some(evidence) = evidence
                        && !timed_entry_valid(
                            chain.stream(),
                            *at,
                            logical,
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
                    if opening_namespace && link.kind == LinkKind::Delete { return Ok(Err(Refusal::Unauthorized)); }
                    if link.index <= chain.tail() && !extends {
                        if chain.link(link.index).is_none_or(|held| held.link != *link) {
                            return Ok(Err(conflict));
                        }
                        continue;
                    }
                    if matches!(link.kind, LinkKind::Close { .. })
                        || !chain::follows(chain, link, tail)
                        || chain.closed_cut().is_some_and(|(closed, _)| link.at != closed)
                    {
                        return Ok(Err(conflict));
                    }
                    let seal = match &link.kind {
                        LinkKind::Seal { proposal, identity } | LinkKind::Stabilize { proposal, identity } => {
                            Some((*identity == promise.1, *proposal == promise.2))
                        }
                        LinkKind::Grant(transition) => {
                            if Some(transition.actor) != actor
                                || transition.floor != view.floor || transition.bookmark != view.bookmark
                            {
                                return Ok(Err(conflict));
                            }
                            None
                        }
                        // Placement maintenance follows the physical ballot and
                        // still needs the incoming member's exact admission.
                        LinkKind::Reconfigure { .. } => None,
                        LinkKind::Delete if chain.closed_cut().is_some() => None,
                        _ => {
                            if chain.grant().is_some_and(|grant| !actor.is_some_and(|actor| grant.holds(actor))) {
                                return Ok(Err(Refusal::Unauthorized));
                            }
                            None
                        }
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
                    if scratch.get_or_insert_with(|| base.clone()).push(CertifiedLink {
                        link: link.clone(),
                        shares: Vec::new(),
                    }).is_err() {
                        return Ok(Err(conflict));
                    }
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

    #[allow(clippy::too_many_arguments)]
    fn plan_sync(
        &self,
        epoch: Epoch,
        from: Lsn,
        floor: Lsn,
        last: Lsn,
        items: &[Item],
        head: Lsn,
        chain_head: LinkIndex,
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
        let opening_namespace = self.opening_namespace();
        if opening_namespace && (floor != Lsn(1)
            || links.iter().any(|link| matches!(link.kind, LinkKind::Delete | LinkKind::Close { .. } | LinkKind::Stabilize { .. } | LinkKind::Grant(_))))
        {
            return Ok(Err(Refusal::Unauthorized));
        }
        let Some(chain) = &self.chain else {
            return Ok(Err(Refusal::Unauthorized));
        };
        let staged = self.kept_links(from, floor);
        let Some(image) = merge(chain, view.chain_head, staged, &links, epoch) else {
            return Ok(Err(conflict));
        };
        if let Some((closed, retained_floor)) = image.closed_cut()
            && (last > closed || self.staged_floor(floor).max(view.floor) > retained_floor)
        {
            return Ok(Err(conflict));
        }
        let promise = view.promised.as_ref().expect("promised sync");
        if links.iter().any(|link| {
            matches!(&link.kind, LinkKind::Close { identity, proposal, .. } | LinkKind::Stabilize { identity, proposal }
                if link.epoch == epoch && (*identity != promise.1 || *proposal != promise.2))
        }) {
            return Ok(Err(Refusal::Unauthorized));
        }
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
        let mut openings = HashMap::new();
        let start = rules::sync_start(from.0, floor.0, view.floor.0, view.head.0);
        let staged_prefix = self.staging.as_ref()
            .and_then(|staging| rules::staged_prefix(staging.from.0, staging.records.len(), start));
        for item in items {
            let Item::Record { at, stored, evidence } = item else {
                continue;
            };
            let Some(record_epoch) = image.epoch_of(*at, image.tail()) else {
                return Ok(Err(conflict));
            };
            if record_epoch > epoch {
                return Ok(Err(conflict));
            }
            if opening_namespace && at.0 >= start {
                if evidence.is_some() || !self.valid_opening(*at, stored, &openings, staged_prefix, reader)? {
                    return Ok(Err(Refusal::Unauthorized));
                }
                openings.insert(*at, stored);
            }
            if let Some(evidence) = evidence {
                let ensemble = image.ensemble_at(*at);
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
        let cut = cut(&image, head, chain_head, last.max(view.tail));
        Ok(Ok(Plan {
            tail: last,
            chain_tail: image.tail(),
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

    pub(super) fn staged_floor(&self, floor: Lsn) -> Lsn {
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
        self.damaged.drop_below(floor);
        self.view.floor = floor;
        self.view.replay = self
            .view
            .replay
            .filter(|mark| mark.covers(floor, self.view.tail));
    }

    fn truncate(&mut self, from: Lsn) {
        let keep = rules::retained_offset(self.view.floor.0, self.records.len(), from.0);
        for record in self.records.drain(keep..) {
            self.bytes -= rules::record_charge(record.len());
        }
        self.damaged.drop_from(from);
        self.view.tail = Lsn(from.0 - 1);
    }

    fn push(&mut self, at: Lsn, record: Record) -> io::Result<()> {
        if !super::wal_replay::next_record_at(self.view.tail.0, at.0) {
            return Err(invalid("record does not follow the keeper tail"));
        }
        self.bytes += rules::record_charge(record.len());
        self.records.push_back(record);
        self.view.tail = at;
        Ok(())
    }

    fn push_link(&mut self, link: Link) -> io::Result<()> {
        let chain = self.chain.as_mut().expect("a chained copy");
        chain.push(CertifiedLink {
            link,
            shares: Vec::new(),
        })?;
        self.view.chain_tail = chain.tail();
        Ok(())
    }

    /// Replace the history from the staged position. A staged floor can skip the
    /// whole history. The keeper keeps its committed links and takes the chosen
    /// history's links after them.
    fn install(&mut self, staging: Staging, head: Lsn) -> io::Result<()> {
        if staging.from.0 > self.view.tail.0 + 1 {
            self.discard_before(Lsn(self.view.tail.0 + 1));
            self.view.floor = staging.from;
            self.view.tail = Lsn(staging.from.0 - 1);
        } else {
            self.truncate(staging.from);
        }
        for record in staging.records {
            let at = Lsn(self.view.tail.0.checked_add(1)
                .ok_or_else(|| invalid("keeper tail cannot advance"))?);
            self.push(at, record)?;
        }
        self.discard_before(staging.floor);
        self.view.head = head;
        if let Some(chain) = self.chain.as_mut() {
            chain.truncate(self.view.chain_head);
            for link in staging.links {
                if link.link.index > chain.tail() {
                    chain.push(link)?;
                }
            }
            self.view.chain_tail = chain.tail();
        }
        Ok(())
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
        self.damaged = Damage::default();
        self.staging = None;
        self.bytes = 0;
        self.view.floor = Lsn(self.view.tail.0 + 1);
        self.view.bookmark = None;
        self.view.replay = None;
    }

    /// Apply an admitted WAL entry. Replay uses the identical transition.
    pub fn apply(
        &mut self,
        _keeper: KeeperId,
        request: Request,
        identity: Option<Identity>,
    ) -> io::Result<Reply> {
        if !matches!(
            request,
            Request::Create { .. }
                | Request::Join { .. }
                | Request::Discard { .. }
        ) {
            self.touched = Instant::now();
        }
        if rules::installs_floor(&self.view, &request)
            && let Request::Sync {
                floor,
                bookmark,
                head,
                certified,
                ..
            } = request
        {
            if floor > self.view.floor {
                self.discard_before(floor);
                self.view.bookmark = bookmark;
            }
            self.view.tail = self.view.tail.max(head);
            self.publish(head, self.view.chain_head, certified);
            return Ok(synced(self.view.tail));
        }
        match request {
            Request::Create { genesis, roster } => {
                let chain =
                    Chain::new(genesis, roster).ok_or_else(|| invalid("invalid stream genesis"))?;
                self.chain = Some(chain);
                Ok(Reply::Created)
            }
            Request::Join { authority, .. } => {
                let joined = self.chain.is_none();
                let chain = match self.chain.as_mut() {
                    Some(chain) => chain,
                    None => {
                        let roster =
                            if journal_history::StreamGenesis::parse(&authority.genesis).is_ok() {
                                authority.journal.clone()
                            } else {
                                Vec::new()
                            };
                        self.chain.insert(
                            Chain::new(authority.genesis.clone(), roster)
                                .ok_or_else(|| invalid("invalid stream genesis"))?,
                        )
                    }
                };
                adopt(chain, self.view.chain_head, stream_links(authority))?;
                self.view.chain_tail = chain.tail();
                self.view.chain_head = chain.tail();
                if joined {
                    self.touched = Instant::now();
                }
                Ok(Reply::Joined)
            }
            Request::Discard { authority, .. } => {
                let chain = self.chain.as_mut().ok_or_else(|| invalid("discard without a chain"))?;
                adopt(chain, self.view.chain_head, stream_links(authority))?;
                self.view.chain_tail = chain.tail();
                self.view.chain_head = chain.tail();
                self.departed = true;
                self.records.clear();
                self.damaged = Damage::default();
                self.staging = None;
                self.bytes = 0;
                self.view.promised = None;
                self.view.synced = None;
                self.view.floor = Lsn(self.view.tail.0 + 1);
                self.view.bookmark = None;
                self.view.replay = None;
                Ok(Reply::Discarded)
            }
            Request::Seal { epoch, proposal, certified, .. }
            | Request::Prepare { epoch, proposal, certified, .. } => {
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
                bookmark,
                replay,
                entries,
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
                    let epoch = image
                        .as_ref()
                        .and_then(|image| image.epoch_of(at, image.tail()))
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
                    let advance = staging.floor > self.view.floor;
                    self.install(staging, head)?;
                    if advance {
                        self.view.bookmark = bookmark;
                    }
                    self.view.synced = Some(epoch);
                    self.publish(head, chain_head, certified);
                    if !self.deleted {
                        self.view.replay = self
                            .view
                            .retained()
                            .with_replay(replay, self.view.tail)
                            .replay;
                    }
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
                for item in items {
                    match item {
                        Item::Record { at, stored, evidence } if at > self.view.tail => {
                            let logical = self.chain.as_ref().and_then(Chain::grant)
                                .map_or(epoch, |grant| grant.generation);
                            self.push(
                                at,
                                Record::new(logical, Payload::Pending(stored))
                                    .with_timed(evidence.is_some()),
                            )?;
                        }
                        Item::Link(link)
                            if self
                                .chain
                                .as_ref()
                                .is_some_and(|chain| link.index > chain.tail()) =>
                        {
                            self.push_link(link)?;
                        }
                        _ => {}
                    }
                }
                self.publish(head, chain_head, certified);
                Ok(Reply::Appended {
                    tail: self.view.tail,
                    chain_tail: self.view.chain_tail,
                    shares: Vec::new(),
                    admission: None,
                })
            }
            Request::Trim {
                through, bookmark, ..
            } => {
                let floor = Lsn(through.0 + 1);
                if floor > self.view.floor {
                    self.discard_before(floor);
                    self.view.bookmark = bookmark;
                }
                Ok(Reply::Trimmed {
                    floor: self.view.floor,
                    bookmark: self.view.bookmark,
                })
            }
            Request::MarkReplay { through, at, .. } => {
                let mark = wire::ReplayBookmark { through, at };
                self.view.replay = self
                    .view
                    .retained()
                    .with_replay(Some(mark), self.view.head)
                    .replay;
                Ok(Reply::Checked(self.view.clone()))
            }
            _ => Err(invalid("nonmutation in stream WAL")),
        }
    }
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
        && chain.closed_cut().is_none_or(|(closed, _)| head <= closed)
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
fn adopt(chain: &mut Chain, committed: LinkIndex, links: Vec<CertifiedLink>) -> io::Result<()> {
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
                chain.push(link)?;
            }
        }
    }
    Ok(())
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
        image.push(link.clone()).ok()?;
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
            || image.closed_cut().is_some_and(|(closed, _)| link.at != closed)
            || (matches!(link.kind, LinkKind::Close { floor, .. }
                if image.journal() || image.closed_cut().is_some() || floor.0 == 0
                    || floor.0 - 1 > link.at.0
                    || image.link(image.tail()).is_some_and(|previous| previous.link.epoch >= link.epoch)))
            || (!image.journal()
                && matches!(link.kind, LinkKind::Enroll { .. } | LinkKind::Retire { .. }))
        {
            return None;
        }
        image
            .push(CertifiedLink {
                link: (*link).clone(),
                shares: Vec::new(),
            })
            .ok()?;
    }
    Some(image)
}

/// Use the singleton append and staged Sync reducer for the interim timed
/// requests (P7 removes them): each carries one timed entry.
fn range_charge(records: &VecDeque<Record>, from: Lsn, first: Lsn, end: Lsn) -> u64 {
    let offset = |at: Lsn| rules::retained_offset(from.0, records.len(), at.0);
    let end = offset(end);
    let start = offset(first).min(end);
    rules::quota_charge(end - start, |i| records[start + i].len())
}
