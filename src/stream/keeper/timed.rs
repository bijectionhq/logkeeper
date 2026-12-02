//! Keeper-local original stages are durable shadow writes. They never increase
//! the accepted tail. Only an appended `Timed` entry whose samples verify under
//! the chain's attestation keys enters the log (section 6.3).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

use bytes::Bytes;

use super::{
    Limits,
    durability::sync_directory,
    rules,
    state::{ExtentReader, Stream},
    wal::directories,
};
use crate::stream::{
    clock::ClockSample,
    codec::invalid,
    timed::{
        EVIDENCE_BYTES, MAX_TIMED_PAYLOAD, ORIGIN_BYTES, SAMPLE_BYTES, TimedOrigin, TimedOriginal,
        TimedOriginalClock, TimedSample,
    },
    wire::*,
};

const STAGE_MAGIC: &[u8; 8] = b"LKSTAGED";
const STAGE_HEADER_BYTES: usize = STAGE_MAGIC.len() + ORIGIN_BYTES;

mod pack;

#[derive(Clone, Copy)]
enum Location {
    Legacy(Option<TimedSample>),
    Pack(u64),
}

#[derive(Clone, Copy)]
struct ActiveStage {
    origin: TimedOrigin,
    ballot: Epoch,
    location: Location,
}

pub(super) struct Staging {
    origin: TimedOrigin,
    ballot: Epoch,
    payload: Bytes,
    attestation: [u8; 32],
}

impl Staging {
    pub fn stream(&self) -> StreamId {
        self.origin.original.stream
    }

    pub fn bytes(&self) -> usize {
        self.payload.len() + pack::STAGE_OVERHEAD + usize::from(self.ballot != self.origin.original.epoch) * 8
    }

    fn sample(
        &self,
        keeper: KeeperId,
        clock: &dyn TimedOriginalClock,
        upper: Option<i64>,
    ) -> Option<TimedSample> {
        let upper_micros = upper?;
        if !self.origin.timely(upper_micros) {
            return None;
        }
        let signature = clock.sign(&self.origin.statement(keeper, upper_micros))?;
        let sample = TimedSample {
            upper_micros,
            signature,
        };
        self.origin
            .verifies(keeper, sample, &self.attestation)
            .then_some(sample)
    }
}

pub(super) struct Stages {
    root: PathBuf,
    originals: HashMap<StreamId, ActiveStage>,
    packs: BTreeMap<u64, pack::Pack>,
    next_pack: u64,
    reclaim: BTreeSet<u64>,
    retired_packs: HashMap<StreamId, BTreeSet<u64>>,
    retired_legacy: Vec<StreamId>,
}

impl Stages {
    pub fn open(
        path: &Path,
        streams: &HashMap<StreamId, Stream>,
        create: bool,
    ) -> io::Result<Self> {
        let root = path.join("timed-original");
        if create {
            directories(&root)?;
        }
        let mut stages = Self {
            root,
            originals: HashMap::new(),
            packs: BTreeMap::new(),
            next_pack: 0,
            reclaim: BTreeSet::new(),
            retired_packs: HashMap::new(),
            retired_legacy: Vec::new(),
        };
        let files = match fs::read_dir(&stages.root) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(stages),
            Err(error) => return Err(error),
        };
        for file in files {
            let path = file?.path();
            match path.extension().and_then(|ext| ext.to_str()) {
                Some("tmp") => fs::remove_file(path)?,
                Some("stage") => {
                    let (origin, sample) = read_legacy(&path)?;
                    let stream = origin.original.stream;
                    if path != stages.legacy_path(stream) {
                        return Err(invalid("invalid original stage file"));
                    }
                    if is_live(origin.original, origin.original.epoch, streams.get(&stream)) {
                        stages.insert(origin, origin.original.epoch, Location::Legacy(sample))?;
                    } else {
                        stages.retired_legacy.push(stream);
                    }
                }
                Some("batch") => {
                    let number = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| u64::from_str_radix(stem, 16).ok())
                        .filter(|&number| path == stages.pack_path(number))
                        .ok_or_else(|| invalid("invalid timed stage pack name"))?;
                    let mut pack = pack::Pack::open(&path)?;
                    for stream in pack.streams() {
                        let slot = pack.slot(stream);
                        let origin = slot.origin();
                        if is_live(origin.original, slot.ballot, streams.get(&stream)) {
                            stages.insert(origin, slot.ballot, Location::Pack(number))?;
                        } else {
                            pack.remove(stream);
                            stages.reclaim.insert(number);
                        }
                    }
                    stages.packs.insert(number, pack);
                    stages.next_pack = stages.next_pack.max(
                        number
                            .checked_add(1)
                            .ok_or_else(|| invalid("timed stage pack sequence exhausted"))?,
                    );
                }
                _ => return Err(invalid("unexpected timed stage file")),
            }
        }
        stages.reap()?;
        sync_directory(&stages.root)?;
        Ok(stages)
    }

    fn insert(&mut self, origin: TimedOrigin, ballot: Epoch, location: Location) -> io::Result<()> {
        if self
            .originals
            .insert(origin.original.stream, ActiveStage { origin, ballot, location })
            .is_some()
        {
            return Err(invalid("multiple live timed stages for one stream"));
        }
        Ok(())
    }

    fn legacy_path(&self, stream: StreamId) -> PathBuf {
        self.root.join(format!("{:032x}.stage", stream.0))
    }

    fn pack_path(&self, number: u64) -> PathBuf {
        self.root.join(format!("{number:016x}.batch"))
    }

    pub fn retire(&mut self, id: StreamId, stream: &Stream) {
        if let Some(stage) = self
            .originals
            .get(&id)
            .copied()
            .filter(|stage| !is_live(stage.origin.original, stage.ballot, Some(stream)))
        {
            self.originals.remove(&id);
            match stage.location {
                Location::Legacy(_) => self.retired_legacy.push(id),
                Location::Pack(number) => {
                    let pack = self.packs.get_mut(&number).expect("known timed stage pack");
                    pack.remove(id);
                    self.retired_packs.entry(id).or_default().insert(number);
                    if pack.should_compact() {
                        self.reclaim.insert(number);
                    }
                }
            }
        }
        if stream.deleted
            && let Some(packs) = self.retired_packs.get(&id)
        {
            self.reclaim.extend(packs);
        }
    }

    pub fn reap(&mut self) -> io::Result<()> {
        let mut removed = false;
        for stream in std::mem::take(&mut self.retired_legacy) {
            fs::remove_file(self.legacy_path(stream))?;
            removed = true;
        }
        for number in std::mem::take(&mut self.reclaim) {
            let path = self.pack_path(number);
            let pack = self.packs.get_mut(&number).expect("known timed stage pack");
            let retired = std::mem::take(&mut pack.retired);
            if pack.is_empty() {
                fs::remove_file(path)?;
                self.packs.remove(&number);
                removed = true;
            } else {
                pack.compact(&path)?;
            }
            for id in retired {
                if let Some(packs) = self.retired_packs.get_mut(&id) {
                    packs.remove(&number);
                    if packs.is_empty() {
                        self.retired_packs.remove(&id);
                    }
                }
            }
        }
        if removed {
            sync_directory(&self.root)?;
        }
        Ok(())
    }

    pub(super) fn blocks_publication(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> bool {
        self.originals.get(&stream).is_some_and(|stage| {
            let original = stage.origin.original;
            stage.ballot == epoch && original.at <= through
        })
    }

    pub fn blocks(&self, request: &Request) -> bool {
        let Request::Append {
            stream,
            epoch,
            at,
            entries,
            ..
        } = request
        else {
            return false;
        };
        let Some(stage) = self.originals.get(stream) else {
            return false;
        };
        let original = stage.origin.original;
        if stage.ballot != *epoch {
            return false;
        }
        // Only the staged original's own entry may take its position.
        let mut next = *at;
        for entry in entries {
            let records = match entry {
                Entry::Records(records) => records.len() as u64,
                Entry::Timed { evidence, .. } => {
                    if next == original.at {
                        return evidence.origin.original != original;
                    }
                    1
                }
                Entry::Link(_) => 0,
            };
            if next <= original.at && original.at.0 < next.0.saturating_add(records) {
                return true;
            }
            next = Lsn(next.0.saturating_add(records));
        }
        false
    }

    pub(in crate::stream::keeper) fn prepare(
        &self,
        keeper: KeeperId,
        origin: TimedOrigin,
        ballot: Epoch,
        payload: Bytes,
        attestation: [u8; 32],
    ) -> Result<Staging, Reply> {
        let original = origin.original;
        if !original.matches(&payload) {
            return Err(Reply::Refused(Refusal::Unauthorized));
        }
        if let Some(stage) = self.originals.get(&original.stream) {
            if stage.origin != origin || stage.ballot != ballot {
                return Err(Reply::Refused(Refusal::Unauthorized));
            }
            let sample = match stage.location {
                Location::Legacy(sample) => sample,
                Location::Pack(number) => self.packs[&number].slot(original.stream).sample,
            };
            return Err(sample
                .filter(|&sample| origin.verifies(keeper, sample, &attestation))
                .map_or(Reply::Refused(Refusal::Unauthorized), Reply::OriginalSample));
        }
        Ok(Staging {
            origin,
            ballot,
            payload,
            attestation,
        })
    }

    pub fn allocate(&mut self, requests: Vec<Staging>) -> io::Result<StageBatch> {
        let number = self.next_pack;
        self.next_pack = number
            .checked_add(1)
            .ok_or_else(|| invalid("timed stage pack sequence exhausted"))?;
        Ok(StageBatch {
            number,
            path: self.pack_path(number),
            requests,
        })
    }

    pub fn install(&mut self, written: WrittenBatch) -> io::Result<Vec<Reply>> {
        let WrittenBatch {
            number,
            pack,
            replies,
        } = written;
        if let Some(pack) = pack {
            for stream in pack.streams() {
                let slot = pack.slot(stream);
                self.insert(slot.origin(), slot.ballot, Location::Pack(number))?;
            }
            self.packs.insert(number, pack);
        }
        Ok(replies)
    }

    #[cfg(test)]
    pub fn persist_group(
        &mut self,
        keeper: KeeperId,
        clock: &dyn TimedOriginalClock,
        requests: Vec<Staging>,
    ) -> io::Result<Vec<Reply>> {
        let batch = self.allocate(requests)?;
        self.install(batch.write(keeper, clock)?)
    }

    #[cfg(test)]
    pub fn write(
        &mut self,
        keeper: KeeperId,
        origin: TimedOrigin,
        payload: Bytes,
        clock: &dyn TimedOriginalClock,
        attestation: &[u8; 32],
    ) -> io::Result<Reply> {
        match self.prepare(keeper, origin, origin.original.epoch, payload, *attestation) {
            Ok(request) => Ok(self
                .persist_group(keeper, clock, vec![request])?
                .pop()
                .unwrap()),
            Err(reply) => Ok(reply),
        }
    }
}

pub(super) struct StageBatch {
    number: u64,
    path: PathBuf,
    requests: Vec<Staging>,
}

pub(super) struct WrittenBatch {
    number: u64,
    pack: Option<pack::Pack>,
    replies: Vec<Reply>,
}

impl StageBatch {
    pub fn write(
        self,
        keeper: KeeperId,
        clock: &dyn TimedOriginalClock,
    ) -> io::Result<WrittenBatch> {
        let Self {
            number,
            path,
            requests,
        } = self;
        let mut replies = vec![Reply::Refused(Refusal::Unauthorized); requests.len()];
        let (indices, accepted): (Vec<_>, Vec<_>) = requests
            .into_iter()
            .enumerate()
            .filter(|(_, request)| clock.authorize(&request.origin.original))
            .unzip();
        let pack = if accepted.is_empty() {
            None
        } else {
            let mut pack = pack::Pack::stage(&path, &accepted)?;
            let originals: Vec<_> = accepted
                .iter()
                .map(|request| request.origin.original)
                .collect();
            // The samples attest only to already durable payloads, and each
            // witness still binds one original and its own cutoff.
            let bounds = clock.sync_upper_micros_group(&originals);
            if bounds.len() != accepted.len() {
                return Err(invalid("clock result does not cover the staged originals"));
            }
            for ((request, index), bound) in accepted.iter().zip(indices).zip(bounds) {
                let sample = request.sample(keeper, clock, bound);
                pack.attach(request.stream(), sample);
                replies[index] =
                    sample.map_or(Reply::Refused(Refusal::Unauthorized), Reply::OriginalSample);
            }
            pack.publish(&path)?;
            Some(pack)
        };
        Ok(WrittenBatch {
            number,
            pack,
            replies,
        })
    }
}

pub(super) struct StageWriter {
    submit: Option<std::sync::mpsc::SyncSender<StageJob>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

struct StageJob {
    batch: StageBatch,
    result: tokio::sync::oneshot::Sender<io::Result<WrittenBatch>>,
}

impl StageWriter {
    pub fn spawn(
        keeper: KeeperId,
        clock: std::sync::Arc<dyn TimedOriginalClock>,
    ) -> io::Result<Self> {
        let (submit, jobs) = std::sync::mpsc::sync_channel::<StageJob>(1);
        let worker = std::thread::Builder::new()
            .name("keeper-timed-stage".into())
            .spawn(move || {
                while let Ok(StageJob { batch, result }) = jobs.recv() {
                    let written = batch.write(keeper, clock.as_ref());
                    let failed = written.is_err();
                    let _ = result.send(written);
                    if failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            submit: Some(submit),
            worker: Some(worker),
        })
    }

    pub fn submit(
        &self,
        batch: StageBatch,
    ) -> io::Result<tokio::sync::oneshot::Receiver<io::Result<WrittenBatch>>> {
        let (result, ready) = tokio::sync::oneshot::channel();
        self.submit
            .as_ref()
            .expect("timed stage worker is running")
            .try_send(StageJob { batch, result })
            .map_err(|_| {
                io::Error::other("timed stage worker did not accept its reserved batch")
            })?;
        Ok(ready)
    }
}

impl Drop for StageWriter {
    fn drop(&mut self) {
        drop(self.submit.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn is_live(original: TimedOriginal, ballot: Epoch, stream: Option<&Stream>) -> bool {
    stream.is_some_and(|state| {
        !state.deleted
            && original.at > state.view.tail
            && state
                .view
                .promised
                .as_ref()
                .is_some_and(|(epoch, identity, proposal)| {
                    *epoch == ballot && state.chain.as_ref().and_then(super::chain::Chain::grant)
                        .is_none_or(|grant| grant.generation == original.epoch
                            && grant.holds(journal_history::grant_identity(identity, *proposal)))
                })
    })
}

fn read_legacy(path: &Path) -> io::Result<(TimedOrigin, Option<TimedSample>)> {
    let bad = || invalid("invalid original stage file");
    let mut file = File::open(path)?;
    let mut header = [0; STAGE_HEADER_BYTES];
    file.read_exact(&mut header)?;
    let origin = header
        .strip_prefix(STAGE_MAGIC)
        .and_then(TimedOrigin::decode)
        .ok_or_else(bad)?;
    let mut rest = Vec::new();
    file.take((MAX_TIMED_PAYLOAD + SAMPLE_BYTES + 1) as u64)
        .read_to_end(&mut rest)?;
    if rest.len() <= MAX_TIMED_PAYLOAD && origin.original.matches(&rest) {
        return Ok((origin, None));
    }
    let payload_length = rest.len().checked_sub(SAMPLE_BYTES).ok_or_else(bad)?;
    let (payload, sample) = rest.split_at(payload_length);
    if payload.len() > MAX_TIMED_PAYLOAD || !origin.original.matches(payload) {
        return Err(bad());
    }
    Ok((origin, TimedSample::decode(sample)))
}

pub(super) fn prepare(
    stages: &Stages,
    clock: Option<&dyn TimedOriginalClock>,
    keeper: KeeperId,
    state: Option<&Stream>,
    identity: &Identity,
    original: TimedOriginal,
    payload: Bytes,
    limits: &Limits,
) -> Result<Staging, Reply> {
    let refused = |refusal| Err(Reply::Refused(refusal));
    if clock.is_none() {
        return refused(Refusal::Unauthorized);
    }
    let Some(state) = state else {
        return refused(Refusal::NotFound);
    };
    if state.deleted {
        return refused(Refusal::Deleted);
    }
    let view = &state.view;
    let Some((epoch, owner, proposal)) = &view.promised else {
        return refused(Refusal::NotSynced);
    };
    // The staging members are the first two of the governing ensemble, and
    // this keeper signs with the attestation key that ensemble names for it.
    let Some(chain) = &state.chain else {
        return refused(Refusal::Unauthorized);
    };
    let logical = match chain.grant() {
        Some(grant) if grant.holds(journal_history::grant_identity(owner, *proposal)) => grant.generation,
        Some(_) => return refused(Refusal::Unauthorized),
        None => *epoch,
    };
    if logical != original.epoch || owner != identity {
        return refused(Refusal::Fenced { promised: logical });
    }
    let ensemble = chain.ensemble(chain.tail());
    let staging = [ensemble[0].keeper, ensemble[1].keeper];
    if view.synced != Some(*epoch) || !staging.contains(&keeper) {
        return refused(Refusal::NotSynced);
    }
    let Some(attestation) = ensemble
        .iter()
        .find(|member| member.keeper == keeper)
        .and_then(|member| member.attestation)
    else {
        return refused(Refusal::Unauthorized);
    };
    if original.at < view.floor {
        return refused(Refusal::BelowFloor { floor: view.floor });
    }
    if original.at.0 != view.tail.0 + 1 || view.head != view.tail {
        return refused(Refusal::Gap { head: view.head });
    }
    let max = (limits.max_record_bytes as usize)
        .saturating_sub(EVIDENCE_BYTES)
        .min(MAX_TIMED_PAYLOAD);
    if limits.max_record_bytes as usize <= EVIDENCE_BYTES || payload.len() > max {
        return refused(Refusal::TooLarge { max: max as u32 });
    }
    if rules::add_charge(
        state.bytes,
        rules::record_charge(EVIDENCE_BYTES + payload.len()),
    ) > limits.stream_quota_bytes
    {
        return refused(Refusal::Full { floor: view.floor });
    }
    let origin = TimedOrigin { original, staging };
    stages.prepare(keeper, origin, *epoch, payload, attestation)
}

/// A keeper fails closed when it reopens timed evidence that does not verify
/// under the chain, including a staged successor copy awaiting installation.
pub(super) fn verify_retained(
    streams: &HashMap<StreamId, Stream>,
    reader: &mut ExtentReader,
) -> io::Result<()> {
    for (&id, stream) in streams {
        let retained = stream
            .records
            .iter()
            .enumerate()
            .map(|(i, record)| (Lsn(stream.view.floor.0 + i as u64), record));
        let staged = stream.staging.iter().flat_map(|stage| {
            stage
                .records
                .iter()
                .enumerate()
                .map(move |(i, record)| (Lsn(stage.from.0 + i as u64), record))
        });
        for (at, record) in retained.chain(staged).filter(|(_, record)| record.timed) {
            let chain = stream
                .chain
                .as_ref()
                .ok_or_else(|| invalid("retained timed evidence has no stream chain"))?;
            let (evidence, _) = record.original(reader, id, at)?;
            if !evidence.verify(&chain.ensemble_at(at)) {
                return Err(invalid("retained timed evidence does not verify"));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct ClockQuery {
    keeper: KeeperId,
    stream: StreamId,
    challenge: [u8; 32],
    attestation: [u8; 32],
}

impl ClockQuery {
    pub(super) fn prepare(keeper: KeeperId, state: Option<&Stream>, stream: StreamId, challenge: [u8; 32]) -> Result<Self, Refusal> {
        let attestation = Self::attestation(keeper, state)?;
        Ok(Self { keeper, stream, challenge, attestation })
    }

    fn attestation(keeper: KeeperId, state: Option<&Stream>) -> Result<[u8; 32], Refusal> {
        let state = state.ok_or(Refusal::NotFound)?;
        if state.deleted {
            return Err(Refusal::Deleted);
        }
        state.chain.as_ref().and_then(|chain| {
            chain.ensemble(chain.tail()).iter()
                .find(|member| member.keeper == keeper)
                .and_then(|member| member.attestation)
        }).ok_or(Refusal::Unauthorized)
    }

    pub(super) fn sample(self, clock: &dyn TimedOriginalClock) -> Reply {
        let Self { keeper, stream, challenge, attestation } = self;
        let Some((lower_micros, upper_micros)) = clock.bounds_micros(stream, &challenge)
            .filter(|(lower, upper)| ClockSample::valid_bounds(*lower, *upper)) else {
            return Reply::Refused(Refusal::Unauthorized);
        };
        let statement = ClockSample::statement(stream, keeper, &challenge, lower_micros, upper_micros);
        let Some(signature) = clock.sign(&statement) else {
            return Reply::Refused(Refusal::Unauthorized);
        };
        let sample = ClockSample { lower_micros, upper_micros, signature };
        if !sample.verifies(stream, keeper, &challenge, &attestation) {
            return Reply::Refused(Refusal::Unauthorized);
        }
        Reply::ClockSample(sample)
    }

    pub(super) fn finish(self, streams: &HashMap<StreamId, Stream>, reply: Reply) -> Reply {
        match Self::attestation(self.keeper, streams.get(&self.stream)) {
            Ok(current) if current == self.attestation => reply,
            Ok(_) => Reply::Refused(Refusal::Unauthorized),
            Err(refusal) => Reply::Refused(refusal),
        }
    }
}
