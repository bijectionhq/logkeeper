use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

use logkeeper_contract::{BatchSeal, Digest32, Lsn, MAX_APPEND_RECORDS, SegmentId, chain_step};
use logkeeper_proto::{Fencing, SegReply, wire};

use crate::advances::AdvanceFeed;
use crate::advances::{AdvanceSnapshot, ShardImage, ShardKey};
use crate::core::{Live, Slot};

use super::change::Published;
use super::format::{Frame, corrupt, frame, publish, read_frame, required_frame};
use super::{advance_checkpoint, durability};

const CUT_MAGIC: &[u8; 8] = &super::format::store_magic(b"LKCUT::");
const SLOT_MAGIC: &[u8; 8] = &super::format::store_magic(b"LKSLOT:");
const PAGE_BYTES: usize = 1 << 20;

pub(super) type SlotCuts = HashMap<SegmentId, u64>;

pub(super) struct Cuts {
    pub(super) cut: u64,
    pub(super) has_manifest: bool,
    pub(super) slots: SlotCuts,
    pub(super) advances: HashMap<ShardKey, u64>,
}

pub(super) struct Checkpoint {
    pub cut: u64,
    pub floor: u64,
    pub slots: Vec<(SegmentId, Option<Slot>)>,
    pub advance_generation: u128,
    pub advances: AdvanceSnapshot,
}

impl Checkpoint {
    pub(super) fn load(dir: &Path, state: &mut Published) -> io::Result<Cuts> {
        let Published { segments, advances } = state;
        let manifest = read_cut(dir, advances)?;
        let (cut, floor) = manifest.unwrap_or_default();
        let advances =
            advance_checkpoint::load(&dir.join("advances"), cut, manifest.is_some(), advances)?;
        segments.restore_genesis_floor(floor);
        let mut cuts = HashMap::new();
        for entry in fs::read_dir(dir.join("slots"))? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| corrupt("invalid slot file name"))?;
            if name.ends_with(".tmp") {
                continue;
            }
            let id = name
                .strip_suffix(".snap")
                .and_then(|hex| u128::from_str_radix(hex, 16).ok())
                .map(SegmentId)
                .filter(|id| name == slot_name(*id))
                .ok_or_else(|| corrupt("invalid slot file name"))?;
            let (generation, slot) = read_slot(&entry.path(), id)?;
            if generation > cut {
                cuts.insert(id, generation);
            }
            if let Some(slot) = slot {
                segments.restore_slot(id, slot);
            } else if generation <= cut {
                // A crash after publication may leave only this deletion marker.
                fs::remove_file(entry.path())?;
            }
        }
        Ok(Cuts {
            cut,
            has_manifest: manifest.is_some(),
            slots: cuts,
            advances,
        })
    }

    pub(super) fn save(self, dir: &Path) -> io::Result<()> {
        let slots = dir.join("slots");
        for (id, slot) in &self.slots {
            publish(&slots, &slot_name(*id), |file| {
                write_slot(&mut BufWriter::new(file), self.cut, slot.as_ref())
            })?;
        }
        let advances = dir.join("advances");
        // A scope floor can be published ahead of the cut. Replay skips a
        // key only when its own image or removal marker covers the WAL.
        for (scope, floor) in &self.advances.floors {
            advance_checkpoint::save_floor(&advances, scope, *floor)?;
        }
        for (key, image) in &self.advances.shards {
            advance_checkpoint::save(&advances, self.cut, key, image)?;
        }
        // Every image must be durable before this cut can hide any WAL.
        publish(dir, "checkpoint", |file| {
            let mut body = self.cut.to_be_bytes().to_vec();
            body.extend_from_slice(&self.floor.to_be_bytes());
            body.extend_from_slice(&self.advance_generation.to_be_bytes());
            file.write_all(CUT_MAGIC)?;
            frame(file, &body)
        })?;
        for (id, slot) in self.slots {
            if slot.is_none() {
                fs::remove_file(slots.join(slot_name(id)))?;
            }
        }
        durability::sync_directory(&slots)?;
        for (key, image) in &self.advances.shards {
            if matches!(image, ShardImage::Removed(_)) {
                advance_checkpoint::remove(&advances, key)?;
            }
        }
        durability::sync_directory(&advances)
    }
}

fn slot_name(id: SegmentId) -> String {
    format!("{:032x}.snap", id.0)
}

fn read_cut(dir: &Path, advances: &mut AdvanceFeed) -> io::Result<Option<(u64, u64)>> {
    let mut file = match File::open(dir.join("checkpoint")) {
        Ok(file) => BufReader::new(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    read_magic(&mut file, CUT_MAGIC, "unsupported checkpoint format")?;
    let body = required_frame(&mut file)?;
    let fields: [u8; 32] = body
        .try_into()
        .map_err(|_| corrupt("invalid checkpoint cut"))?;
    advances.set_generation(u128::from_be_bytes(
        fields[16..].try_into().expect("fixed width"),
    ));
    require_eof(&mut file)?;
    Ok(Some((word(&fields[..8]), word(&fields[8..16]))))
}

fn write_slot(out: &mut impl Write, cut: u64, slot: Option<&Slot>) -> io::Result<()> {
    out.write_all(SLOT_MAGIC)?;
    let mut header = cut.to_be_bytes().to_vec();
    match slot {
        None => {
            header.push(0);
            frame(out, &header)?;
        }
        Some(Slot::Tombstone {
            issued_ms,
            accepted,
            chain,
            commit,
            last_masking,
        }) => {
            header.push(1);
            for word in [*issued_ms, accepted.0, commit.0, last_masking.0] {
                header.extend_from_slice(&word.to_be_bytes());
            }
            header.extend_from_slice(chain);
            frame(out, &header)?;
        }
        Some(Slot::Live(live)) => {
            header.push(2);
            header.extend_from_slice(&live.base_chain);
            frame(out, &header)?;
            frame(out, &live.genesis.bytes())?;
            let state = SegReply::State(live.state());
            frame(out, &wire::encode_reply(&state))?;
            for chunk in live.trimmed_commits.chunks(MAX_APPEND_RECORDS) {
                frame(out, chunk.as_flattened())?;
            }
            frame(out, &[])?;
            for (_, seal) in live.seals.range(..live.base) {
                let mut bytes = Vec::new();
                seal.put(&mut bytes);
                frame(out, &bytes)?;
            }
            frame(out, &[])?;
            let mut records = live.records.iter().enumerate().peekable();
            while records.peek().is_some() {
                let mut bytes = 0;
                let mut entries = Vec::new();
                let mut seals = Vec::new();
                while bytes < PAGE_BYTES
                    && let Some((i, record)) = records.next()
                {
                    let at = Lsn(live.base.0 + i as u64);
                    bytes += record.bytes.len() + 192;
                    entries.push((at, record.clone()));
                    seals.extend(live.seals.get(&at).copied());
                }
                let SegReply::State(state) = state.clone() else {
                    unreachable!()
                };
                let page = SegReply::Records {
                    state,
                    chain: [0; 32],
                    records: entries,
                    seals,
                    plain_prefix: Vec::new(),
                };
                frame(out, &wire::encode_reply(&page))?;
            }
        }
    }
    // An explicit footer distinguishes complete images from truncated ones.
    frame(out, &[])?;
    out.flush()
}

fn read_slot(path: &Path, id: SegmentId) -> io::Result<(u64, Option<Slot>)> {
    let mut input = BufReader::new(File::open(path)?);
    read_magic(&mut input, SLOT_MAGIC, "unsupported slot checkpoint format")?;
    let header = required_frame(&mut input)?;
    let (generation, kind) = header
        .split_at_checked(8)
        .ok_or_else(|| corrupt("invalid slot header"))?;
    let generation = word(generation);
    if generation == 0 {
        return Err(corrupt("invalid slot generation"));
    }
    let slot = match kind {
        [0] => None,
        [1, fields @ ..] if fields.len() == 64 => Some(Slot::Tombstone {
            issued_ms: word(&fields[..8]),
            accepted: Lsn(word(&fields[8..16])),
            commit: Lsn(word(&fields[16..24])),
            last_masking: Lsn(word(&fields[24..32])),
            chain: fields[32..].try_into().expect("fixed width"),
        }),
        [2, base_chain @ ..] if base_chain.len() == 32 => {
            let slot = read_live(&mut input, id, base_chain.try_into().expect("fixed width"))?;
            require_eof(&mut input)?;
            return Ok((generation, Some(slot)));
        }
        _ => return Err(corrupt("invalid checkpoint slot tag")),
    };
    if !required_frame(&mut input)?.is_empty() {
        return Err(corrupt("invalid checkpoint footer"));
    }
    require_eof(&mut input)?;
    Ok((generation, slot))
}

fn read_live(input: &mut impl Read, id: SegmentId, base_chain: [u8; 32]) -> io::Result<Slot> {
    let genesis = logkeeper_contract::SegmentGenesis::decode(&required_frame(input)?)
        .filter(|g| g.well_formed() && g.id() == id && g.format == logkeeper_contract::LOG_FORMAT)
        .ok_or_else(|| corrupt("invalid checkpoint genesis"))?;
    let Some(SegReply::State(state)) = wire::decode_reply(&required_frame(input)?) else {
        return Err(corrupt("invalid checkpoint segment state"));
    };
    if state.base < genesis.base
        || state.base.0 - 1 > state.accepted.0
        || matches!(state.fencing, Fencing::Fenced(Some(_)))
    {
        return Err(corrupt("invalid checkpoint range"));
    }
    let mut chain = base_chain;
    let mut next = state.base.0;
    let mut records = VecDeque::new();
    let mut chains = VecDeque::new();
    let mut trimmed_commits: Vec<Digest32> = Vec::new();
    let trimmed_count = state.base.0 - genesis.base.0;
    loop {
        let page = required_frame(input)?;
        if page.is_empty() {
            break;
        }
        let (commits, rest) = page.as_chunks::<32>();
        if !rest.is_empty()
            || commits.len() > MAX_APPEND_RECORDS
            || trimmed_commits.len() as u64 + commits.len() as u64 > trimmed_count
        {
            return Err(corrupt("invalid trimmed commitment page"));
        }
        trimmed_commits.extend_from_slice(commits);
    }
    if trimmed_commits.len() as u64 != trimmed_count {
        return Err(corrupt("missing trimmed commitments"));
    }
    let mut seals = BTreeMap::new();
    loop {
        let page = required_frame(input)?;
        if page.is_empty() {
            break;
        }
        let seal = BatchSeal::decode(&page).ok_or_else(|| corrupt("invalid trimmed seal"))?;
        if seal.last >= state.base || seals.insert(seal.last, seal).is_some() {
            return Err(corrupt("invalid trimmed seal range"));
        }
    }
    loop {
        let page = required_frame(input)?;
        if page.is_empty() {
            break;
        }
        let Some(SegReply::Records {
            records: entries,
            seals: page_seals,
            ..
        }) = wire::decode_reply(&page)
        else {
            return Err(corrupt("invalid checkpoint record page"));
        };
        let start = next;
        for (at, record) in entries {
            if at.0 != next || at > state.accepted {
                return Err(corrupt("noncontiguous checkpoint records"));
            }
            chain = chain_step(&chain, &record);
            records.push_back(record);
            chains.push_back(chain);
            next = next
                .checked_add(1)
                .ok_or_else(|| corrupt("checkpoint position overflow"))?;
        }
        for seal in page_seals {
            if !(start..next).contains(&seal.last.0) || seals.insert(seal.last, seal).is_some() {
                return Err(corrupt("checkpoint seal outside its page"));
            }
        }
    }
    if next - 1 != state.accepted.0 {
        return Err(corrupt("checkpoint records end before accepted"));
    }
    let live = Live {
        id,
        genesis: Arc::new(genesis),
        records,
        trimmed_commits,
        chains,
        base_chain,
        seals,
        tip: state.tip,
        signed: state.signed,
        base: state.base,
        accepted: state.accepted,
        commit: state.commit,
        fenced: state.is_fenced(),
        last_masking: state.last_masking,
        last_heard: 0,
        created: 0,
    };
    let mut through = live.genesis.predecessor_end();
    for seal in live.seals.values() {
        if !live.verifies(seal)
            || !seal.span_valid(live.genesis.base)
            || seal.previous_last > through
        {
            return Err(corrupt("invalid checkpoint commitment coverage"));
        }
        live.check_plain(seal, Lsn(0), &[])
            .map_err(|_| corrupt("checkpoint plaintext root mismatch"))?;
        through = seal.last;
    }
    if through != live.accepted {
        return Err(corrupt("missing checkpoint plaintext seal"));
    }
    live.check_state_plain()
        .map_err(|_| corrupt("checkpoint state plaintext root mismatch"))?;
    Ok(Slot::Live(Box::new(live)))
}

fn read_magic(input: &mut impl Read, magic: &[u8; 8], error: &str) -> io::Result<()> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            corrupt(error)
        } else {
            e
        }
    })?;
    if &bytes != magic {
        return Err(corrupt(error));
    }
    Ok(())
}

fn require_eof(input: &mut impl Read) -> io::Result<()> {
    match read_frame(input)? {
        Frame::Eof => Ok(()),
        _ => Err(corrupt("trailing checkpoint data")),
    }
}

fn word(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(bytes.try_into().expect("fixed width"))
}
