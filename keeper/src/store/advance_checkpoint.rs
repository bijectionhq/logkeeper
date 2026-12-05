use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

use logkeeper_contract::{
    BATCH_SEAL_BYTES, BatchSeal, CellId, FeedKey, PoolId, Scope, SealAdvance, SegmentGenesis,
    SegmentId, root_digest,
};
use logkeeper_proto::seal_verifies;

use crate::advances::{AdvanceFeed, AdvanceShard, SHARD_BYTES, ShardKey, TimedAdvance, scope_of};

use super::format::{Frame, corrupt, frame, publish, read_frame, required_frame};

const MAGIC: &[u8; 8] = b"LKADV001";

pub(super) fn save(dir: &Path, cut: u64, key: &ShardKey, shard: &AdvanceShard) -> io::Result<()> {
    let identity = encode_key(key);
    publish(dir, &name(&identity), |file| {
        let mut out = BufWriter::new(file);
        out.write_all(MAGIC)?;
        let mut header = cut.to_be_bytes().to_vec();
        header.extend_from_slice(&shard.floor.to_be_bytes());
        header.extend_from_slice(&(shard.entries.len() as u32).to_be_bytes());
        header.extend_from_slice(&identity);
        frame(&mut out, &header)?;
        let mut seen = HashSet::new();
        for timed in &shard.entries {
            let entry = &timed.entry;
            let mut bytes = entry.sequence.to_be_bytes().to_vec();
            bytes.extend_from_slice(&timed.at_us.to_be_bytes());
            bytes.extend_from_slice(&entry.segment.0.to_be_bytes());
            entry.seal.put(&mut bytes);
            if seen.insert(entry.segment) {
                bytes.extend_from_slice(&entry.genesis.bytes());
            }
            frame(&mut out, &bytes)?;
        }
        out.flush()
    })
}

pub(super) fn load(dir: &Path, cut: u64, feed: &mut AdvanceFeed) -> io::Result<HashMap<ShardKey, u64>> {
    let mut covered = HashMap::new();
    for file in fs::read_dir(dir)? {
        let file = file?;
        let filename = file.file_name();
        let filename = filename.to_str().ok_or_else(|| corrupt("invalid advance shard name"))?;
        if filename.ends_with(".tmp") {
            continue;
        }
        let mut input = BufReader::new(File::open(file.path())?);
        let mut found = [0; 8];
        if input.read_exact(&mut found).is_err() || &found != MAGIC {
            return Err(corrupt("unsupported advance shard format"));
        }
        let header = required_frame(&mut input)?;
        let fixed = header.get(..20).ok_or_else(|| corrupt("invalid advance shard header"))?;
        let generation = u64::from_be_bytes(fixed[..8].try_into().expect("fixed width"));
        let floor = u64::from_be_bytes(fixed[8..16].try_into().expect("fixed width"));
        let count = u32::from_be_bytes(fixed[16..].try_into().expect("fixed width")) as usize;
        let key = decode_key(&header[20..]).filter(|key| filename == name(&encode_key(key)))
            .ok_or_else(|| corrupt("invalid advance shard identity"))?;
        if generation == 0 || count > SHARD_BYTES / 512 || (floor == 0 && count == 0) {
            return Err(corrupt("invalid advance shard bounds"));
        }
        let shard = read_entries(&mut input, &key, floor, count)?;
        if generation > cut {
            covered.insert(key.clone(), generation);
        }
        feed.restore_shard(key, shard);
    }
    Ok(covered)
}

fn read_entries(input: &mut impl Read, key: &ShardKey, floor: u64, count: usize) -> io::Result<AdvanceShard> {
    let mut shard = AdvanceShard { floor, ..AdvanceShard::default() };
    let mut segments: HashMap<SegmentId, Arc<SegmentGenesis>> = HashMap::new();
    for _ in 0..count {
        let bytes = required_frame(input)?;
        let fixed = bytes.get(..32).ok_or_else(|| corrupt("invalid advance shard entry"))?;
        let sequence = u64::from_be_bytes(fixed[..8].try_into().expect("fixed width"));
        let at_us = i64::from_be_bytes(fixed[8..16].try_into().expect("fixed width"));
        let segment = SegmentId(u128::from_be_bytes(fixed[16..].try_into().expect("fixed width")));
        let (seal, genesis) = bytes[32..].split_at_checked(BATCH_SEAL_BYTES)
            .ok_or_else(|| corrupt("missing advance seal"))?;
        let seal = BatchSeal::decode(seal).ok_or_else(|| corrupt("invalid advance seal"))?;
        let genesis = match segments.entry(segment) {
            Entry::Occupied(entry) if genesis.is_empty() => Arc::clone(entry.get()),
            Entry::Occupied(_) => return Err(corrupt("duplicate advance genesis")),
            Entry::Vacant(entry) => {
                let genesis = SegmentGenesis::decode(genesis)
                    .filter(|genesis| genesis.id() == segment && genesis.well_formed()
                        && scope_of(genesis) == key.0 && genesis.feed_key == key.1)
                    .ok_or_else(|| corrupt("invalid advance genesis"))?;
                Arc::clone(entry.insert(Arc::new(genesis)))
            }
        };
        if !seal_verifies(&genesis, segment, &seal) {
            return Err(corrupt("invalid checkpoint advance signature"));
        }
        let entry = SealAdvance {
            sequence, segment, db: genesis.db.clone(), feed_key: key.1.clone(), seal, genesis,
        };
        if !shard.push(TimedAdvance::new(at_us, entry)) || shard.bytes > SHARD_BYTES {
            return Err(corrupt("invalid advance shard entry order or size"));
        }
    }
    if !matches!(read_frame(input)?, Frame::Eof) {
        return Err(corrupt("trailing advance checkpoint data"));
    }
    Ok(shard)
}

fn encode_key((scope, key): &ShardKey) -> Vec<u8> {
    let mut bytes = Vec::new();
    for part in [scope.cell.as_str().as_bytes(), scope.pool.as_str().as_bytes(), key.as_bytes()] {
        bytes.push(part.len() as u8);
        bytes.extend_from_slice(part);
    }
    bytes
}

fn decode_key(mut bytes: &[u8]) -> Option<ShardKey> {
    fn part<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (&len, rest) = input.split_first()?;
        let (part, tail) = rest.split_at_checked(len as usize)?;
        *input = tail;
        Some(part)
    }
    let cell = CellId::new(std::str::from_utf8(part(&mut bytes)?).ok()?)?;
    let pool = PoolId::new(std::str::from_utf8(part(&mut bytes)?).ok()?)?;
    let key = FeedKey::new(part(&mut bytes)?.to_vec())?;
    (bytes.is_empty() && !pool.is_reserved()).then_some((Scope { cell, pool }, key))
}

fn name(key: &[u8]) -> String {
    let digest = root_digest(key);
    format!("{:032x}{:032x}.snap",
        u128::from_be_bytes(digest[..16].try_into().expect("fixed width")),
        u128::from_be_bytes(digest[16..].try_into().expect("fixed width")))
}
