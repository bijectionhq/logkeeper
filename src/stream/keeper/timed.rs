//! Keeper-local original stages are durable shadow writes. They never increase
//! the accepted tail. Only an appended `Timed` entry whose samples verify under
//! the chain's attestation keys enters the log (section 6.3).

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use bytes::Bytes;

use super::{
    Limits,
    durability::sync_directory,
    rules,
    state::{ExtentReader, Stream},
    wal::{atomic_file, directories},
};
use crate::stream::{
    clock::ClockSample,
    codec::invalid,
    timed::{
        EVIDENCE_BYTES, MAX_TIMED_PAYLOAD, ORIGIN_BYTES, SAMPLE_BYTES, TimedOrigin,
        TimedOriginal, TimedOriginalClock, TimedSample,
    },
    wire::*,
};

const STAGE_MAGIC: &[u8; 8] = b"LKSTAGED";
const STAGE_HEADER_BYTES: usize = STAGE_MAGIC.len() + ORIGIN_BYTES;

pub(super) struct Stages {
    root: PathBuf,
    originals: HashMap<StreamId, TimedOriginal>,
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
        };
        let files = match fs::read_dir(&stages.root) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(stages),
            Err(error) => return Err(error),
        };
        for file in files {
            let path = file?.path();
            if path.extension().is_some_and(|ext| ext == "tmp") {
                fs::remove_file(path)?;
                continue;
            }
            let mut header = [0; STAGE_HEADER_BYTES];
            File::open(&path)?.read_exact(&mut header)?;
            let origin = header
                .strip_prefix(STAGE_MAGIC)
                .and_then(TimedOrigin::decode)
                .filter(|origin| path == stages.path(origin.original.stream))
                .ok_or_else(|| invalid("invalid original stage file"))?;
            let original = origin.original;
            stages.originals.insert(original.stream, original);
        }
        let ids: Vec<_> = stages.originals.keys().copied().collect();
        for id in ids {
            stages.retire(id, streams.get(&id))?;
        }
        sync_directory(&stages.root)?;
        Ok(stages)
    }

    fn path(&self, stream: StreamId) -> PathBuf {
        self.root.join(format!("{:032x}.stage", stream.0))
    }

    /// Retire a stage only after the superseding journal change is durable.
    pub fn retire(&mut self, id: StreamId, stream: Option<&Stream>) -> io::Result<()> {
        let Some(original) = self.originals.get(&id) else {
            return Ok(());
        };
        if stream.is_some_and(|state| {
            !state.deleted
                && original.at > state.view.tail
                && state
                    .view
                    .promised
                    .as_ref()
                    .is_some_and(|(epoch, ..)| *epoch == original.epoch)
        }) {
            return Ok(());
        }
        fs::remove_file(self.path(id))?;
        sync_directory(&self.root)?;
        self.originals.remove(&id);
        Ok(())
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
        let Some(original) = self.originals.get(stream) else {
            return false;
        };
        if original.epoch != *epoch {
            return false;
        }
        // Only the staged original's own entry may take its position.
        let mut next = *at;
        for entry in entries {
            let records = match entry {
                Entry::Records(records) => records.len() as u64,
                Entry::Timed { evidence, .. } => {
                    if next == original.at {
                        return evidence.origin.original != *original;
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

    pub fn write(
        &mut self,
        keeper: KeeperId,
        origin: TimedOrigin,
        payload: Bytes,
        clock: &dyn TimedOriginalClock,
        attestation: &[u8; 32],
    ) -> io::Result<Reply> {
        let original = origin.original;
        let path = self.path(original.stream);
        let mut header = [0; STAGE_HEADER_BYTES];
        header[..STAGE_MAGIC.len()].copy_from_slice(STAGE_MAGIC);
        header[STAGE_MAGIC.len()..].copy_from_slice(&origin.encode());
        if let Some(prior) = self.originals.get(&original.stream) {
            if *prior != original {
                return Ok(Reply::Refused(Refusal::Unauthorized));
            }
            let mut stored = Vec::new();
            File::open(&path)?
                .take((header.len() + payload.len() + SAMPLE_BYTES + 1) as u64)
                .read_to_end(&mut stored)?;
            let witness = stored
                .strip_prefix(header.as_slice())
                .and_then(|bytes| bytes.strip_prefix(payload.as_ref()))
                .and_then(TimedSample::decode);
            // A crash after the first sync can leave the bytes without a bound.
            // Recovery must never sample that write again.
            return Ok(match witness {
                Some(sample) if origin.verifies(keeper, sample, attestation) => {
                    Reply::OriginalSample(sample)
                }
                _ => Reply::Refused(Refusal::Unauthorized),
            });
        }
        if !clock.authorize(&original) {
            return Ok(Reply::Refused(Refusal::Unauthorized));
        }
        atomic_file(&path, |file| {
            file.write_all(&header)?;
            file.write_all(&payload)
        })?;
        self.originals.insert(original.stream, original);

        let Some(upper_micros) = clock
            .sync_upper_micros(&original)
            .filter(|upper| origin.timely(*upper))
        else {
            return Ok(Reply::Refused(Refusal::Unauthorized));
        };
        let Some(signature) = clock.sign(&origin.statement(keeper, upper_micros)) else {
            return Ok(Reply::Refused(Refusal::Unauthorized));
        };
        let sample = TimedSample {
            upper_micros,
            signature,
        };
        if !origin.verifies(keeper, sample, attestation) {
            return Ok(Reply::Refused(Refusal::Unauthorized));
        }
        // Publish the witness only after the exact stage was synced and sampled.
        // Both files at the atomic replacement boundary hold the original bytes.
        atomic_file(&path, |file| {
            file.write_all(&header)?;
            file.write_all(&payload)?;
            file.write_all(&sample.encode())
        })?;
        Ok(Reply::OriginalSample(sample))
    }
}

pub(super) fn stage(
    stages: &mut Stages,
    clock: Option<&dyn TimedOriginalClock>,
    keeper: KeeperId,
    state: Option<&Stream>,
    identity: &Identity,
    original: TimedOriginal,
    payload: Bytes,
    limits: &Limits,
) -> io::Result<Reply> {
    let refused = |refusal| Ok(Reply::Refused(refusal));
    let Some(clock) = clock else {
        return refused(Refusal::Unauthorized);
    };
    let Some(state) = state else {
        return refused(Refusal::NotFound);
    };
    if state.deleted {
        return refused(Refusal::Deleted);
    }
    let view = &state.view;
    let Some((epoch, owner, _)) = &view.promised else {
        return refused(Refusal::NotSynced);
    };
    if *epoch != original.epoch || owner != identity {
        return refused(Refusal::Fenced { promised: *epoch });
    }
    // The staging members are the first two of the governing ensemble, and
    // this keeper signs with the attestation key that ensemble names for it.
    let Some(chain) = &state.chain else {
        return refused(Refusal::Unauthorized);
    };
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
    if !original.matches(&payload) {
        return refused(Refusal::Unauthorized);
    }
    let origin = TimedOrigin { original, staging };
    stages.write(keeper, origin, payload, clock, &attestation)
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

/// Answer `SampleClock` from the commissioned clock mount, signed with the
/// attestation key the stream's governing ensemble names for this keeper.
pub(super) fn sample_clock(
    clock: Option<&dyn TimedOriginalClock>,
    keeper: KeeperId,
    state: Option<&Stream>,
    stream: StreamId,
    challenge: &[u8; 32],
) -> Reply {
    let refused = Reply::Refused;
    let Some(clock) = clock else {
        return refused(Refusal::Unauthorized);
    };
    let Some(state) = state else {
        return refused(Refusal::NotFound);
    };
    if state.deleted {
        return refused(Refusal::Deleted);
    }
    let Some(attestation) = state.chain.as_ref().and_then(|chain| {
        chain
            .ensemble(chain.tail())
            .iter()
            .find(|member| member.keeper == keeper)
            .and_then(|member| member.attestation)
    }) else {
        return refused(Refusal::Unauthorized);
    };
    let Some((lower_micros, upper_micros)) = clock
        .bounds_micros(stream, challenge)
        .filter(|(lower, upper)| ClockSample::valid_bounds(*lower, *upper))
    else {
        return refused(Refusal::Unauthorized);
    };
    let statement = ClockSample::statement(stream, keeper, challenge, lower_micros, upper_micros);
    let Some(signature) = clock.sign(&statement) else {
        return refused(Refusal::Unauthorized);
    };
    let sample = ClockSample {
        lower_micros,
        upper_micros,
        signature,
    };
    if !sample.verifies(stream, keeper, challenge, &attestation) {
        return refused(Refusal::Unauthorized);
    }
    Reply::ClockSample(sample)
}
