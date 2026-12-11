use std::collections::{HashMap, HashSet, VecDeque, hash_map::Entry};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

use logkeeper_contract::{
    BATCH_SEAL_BYTES, BatchSeal, CellId, FeedKey, PoolId, Scope, SealAdvance, SegmentGenesis,
    SegmentId, root_digest,
};
use logkeeper_proto::seal_verifies;

use crate::advances::{
    AdvanceFeed, AdvanceMeta, AdvanceShard, SHARD_BYTES, ShardImage, ShardKey, scope_of,
};

use super::durability::sync_directory;
use super::format::{Frame, corrupt, frame, publish, read_frame, required_frame};

const MAGIC: &[u8; 8] = &super::format::store_magic(b"LKADV::");
const FLOOR_MAGIC: &[u8; 8] = &super::format::store_magic(b"LKAFLO:");
const LIVE: u8 = 0;
const REMOVED: u8 = 1;
const INDEX_RECORD_BYTES: usize = 28;

struct Header {
    generation: u64,
    kind: u8,
    floor: u64,
    last_at: i64,
    key: ShardKey,
}

pub(super) fn save_floor(dir: &Path, scope: &Scope, floor: u64) -> io::Result<()> {
    let identity = encode_scope(scope);
    publish(dir, &name(&identity, "floor"), |file| {
        let mut bytes = floor.to_be_bytes().to_vec();
        bytes.extend_from_slice(&identity);
        file.write_all(FLOOR_MAGIC)?;
        frame(file, &bytes)
    })
}

pub(super) fn save(dir: &Path, cut: u64, key: &ShardKey, image: &ShardImage) -> io::Result<()> {
    let identity = encode_key(key);
    publish(dir, &name(&identity, "snap"), |file| {
        let mut out = BufWriter::new(file);
        out.write_all(MAGIC)?;
        let (kind, floor, last_at) = match image {
            ShardImage::Live(shard) => (LIVE, shard.floor, shard.last_at),
            ShardImage::Removed(floor) => (REMOVED, *floor, 0),
        };
        let mut header = cut.to_be_bytes().to_vec();
        header.push(kind);
        header.extend_from_slice(&floor.to_be_bytes());
        header.extend_from_slice(&last_at.to_be_bytes());
        header.extend_from_slice(&identity);
        frame(&mut out, &header)?;
        if let ShardImage::Live(shard) = image {
            write_entries(&mut out, shard)?;
        }
        out.flush()
    })
}

pub(super) fn remove(dir: &Path, key: &ShardKey) -> io::Result<()> {
    fs::remove_file(dir.join(name(&encode_key(key), "snap")))
}

fn write_entries(out: &mut impl Write, shard: &AdvanceShard) -> io::Result<()> {
    let mut index = Vec::with_capacity(shard.index.len() * INDEX_RECORD_BYTES);
    for meta in &shard.index {
        index.extend_from_slice(&meta.sequence.to_be_bytes());
        index.extend_from_slice(&meta.accepted_at_us.to_be_bytes());
        index.extend_from_slice(&meta.retained_at_us.to_be_bytes());
        index.extend_from_slice(&(meta.charge as u32).to_be_bytes());
    }
    frame(out, &index)?;
    let mut seen = HashSet::new();
    for meta in &shard.index {
        // Loading also fills the cache shared with the published shard before
        // publish replaces the file backing any of its surviving entries.
        let entry = shard.entry(meta.sequence)?;
        let mut bytes = meta.sequence.to_be_bytes().to_vec();
        bytes.extend_from_slice(&meta.accepted_at_us.to_be_bytes());
        bytes.extend_from_slice(&meta.retained_at_us.to_be_bytes());
        bytes.extend_from_slice(&entry.segment.0.to_be_bytes());
        entry.seal.put(&mut bytes);
        if seen.insert(entry.segment) {
            bytes.extend_from_slice(&entry.genesis.bytes());
        }
        frame(out, &bytes)?;
    }
    Ok(())
}

pub(super) fn load(
    dir: &Path,
    cut: u64,
    has_manifest: bool,
    feed: &mut AdvanceFeed,
) -> io::Result<HashMap<ShardKey, u64>> {
    let mut covered = HashMap::new();
    let mut cleaned = false;
    for file in fs::read_dir(dir)? {
        let file = file?;
        let filename = file.file_name();
        let filename = filename
            .to_str()
            .ok_or_else(|| corrupt("invalid advance checkpoint name"))?;
        if filename.ends_with(".tmp") {
            continue;
        }
        let path = file.path();
        let mut input = BufReader::new(File::open(&path)?);
        if filename.ends_with(".floor") {
            let (scope, floor) = read_floor(&mut input, filename)?;
            require_manifest(has_manifest)?;
            feed.restore_floor(scope, floor);
            continue;
        }
        let Header {
            generation,
            kind,
            floor,
            last_at,
            key,
        } = read_header(&mut input)?;
        if filename != name(&encode_key(&key), "snap") {
            return Err(corrupt("invalid advance shard identity"));
        }
        require_manifest(has_manifest)?;
        if generation > cut {
            covered.insert(key.clone(), generation);
        }
        if kind == REMOVED {
            require_eof(&mut input)?;
            if generation > cut {
                feed.restore_removed(key, floor);
            } else {
                remove(dir, &key)?;
                cleaned = true;
            }
        } else {
            let index = read_index(&mut input, floor, last_at)?;
            let identity = key.clone();
            let shard = AdvanceShard::restore(floor, last_at, index, move || {
                let mut input = BufReader::new(File::open(&path)?);
                let header = read_header(&mut input)?;
                if header.generation != generation || header.kind != LIVE || header.key != identity
                {
                    return Err(corrupt(
                        "advance checkpoint changed before loading its entries",
                    ));
                }
                let index = read_index(&mut input, header.floor, header.last_at)?;
                read_entries(&mut input, &header.key, &index)
            });
            if !feed.restore_shard(key, shard) {
                return Err(corrupt("duplicate advance checkpoint sequence or shard"));
            }
        }
    }
    if cleaned {
        sync_directory(dir)?;
    }
    Ok(covered)
}

fn require_manifest(has_manifest: bool) -> io::Result<()> {
    if !has_manifest {
        return Err(corrupt("missing keeper checkpoint generation"));
    }
    Ok(())
}

fn read_header(input: &mut impl Read) -> io::Result<Header> {
    read_magic(input, MAGIC, "unsupported advance shard format")?;
    let header = required_frame(input)?;
    let (fixed, identity) = header
        .split_at_checked(25)
        .ok_or_else(|| corrupt("invalid advance shard header"))?;
    let generation = word(&fixed[..8]);
    let kind = fixed[8];
    let floor = word(&fixed[9..17]);
    let last_at = i64::from_be_bytes(fixed[17..25].try_into().expect("fixed width"));
    let key = decode_key(identity).ok_or_else(|| corrupt("invalid advance shard key"))?;
    if generation == 0
        || !matches!(kind, LIVE | REMOVED)
        || (kind == REMOVED && (floor == 0 || last_at != 0))
    {
        return Err(corrupt("invalid advance shard bounds"));
    }
    Ok(Header {
        generation,
        kind,
        floor,
        last_at,
        key,
    })
}

fn read_floor(input: &mut impl Read, filename: &str) -> io::Result<(Scope, u64)> {
    read_magic(input, FLOOR_MAGIC, "unsupported advance floor format")?;
    let bytes = required_frame(input)?;
    let (floor, mut identity) = bytes
        .split_at_checked(8)
        .ok_or_else(|| corrupt("invalid advance floor"))?;
    let scope = decode_scope(&mut identity)
        .filter(|scope| identity.is_empty() && filename == name(&encode_scope(scope), "floor"))
        .ok_or_else(|| corrupt("invalid advance floor identity"))?;
    let floor = word(floor);
    if floor == 0 {
        return Err(corrupt("invalid advance floor sequence"));
    }
    require_eof(input)?;
    Ok((scope, floor))
}

fn read_magic(input: &mut impl Read, magic: &[u8; 8], error: &str) -> io::Result<()> {
    let mut found = [0; 8];
    match input.read_exact(&mut found) {
        Ok(()) if &found == magic => Ok(()),
        Ok(()) => Err(corrupt(error)),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Err(corrupt(error)),
        Err(e) => Err(e),
    }
}

fn read_index(
    input: &mut impl Read,
    floor: u64,
    last_at: i64,
) -> io::Result<VecDeque<AdvanceMeta>> {
    let bytes = required_frame(input)?;
    let (records, rest) = bytes.as_chunks::<INDEX_RECORD_BYTES>();
    if !rest.is_empty() || records.len() > SHARD_BYTES / 512 || (records.is_empty() && floor == 0) {
        return Err(corrupt("invalid advance checkpoint index length"));
    }
    let mut index = VecDeque::with_capacity(records.len());
    let mut previous = floor;
    let mut previous_retention_time: Option<i64> = None;
    let mut charge_total = 0;
    for record in records {
        let sequence = word(&record[..8]);
        let accepted_at_us = i64::from_be_bytes(record[8..16].try_into().expect("fixed width"));
        let retained_at_us = i64::from_be_bytes(record[16..24].try_into().expect("fixed width"));
        let charge = u32::from_be_bytes(record[24..].try_into().expect("fixed width")) as usize;
        if sequence <= previous
            || accepted_at_us > retained_at_us
            || previous_retention_time.is_some_and(|at| retained_at_us != at.max(accepted_at_us))
            || !(512..=SHARD_BYTES - charge_total).contains(&charge)
        {
            return Err(corrupt("invalid advance checkpoint index order or size"));
        }
        index.push_back(AdvanceMeta {
            sequence,
            accepted_at_us,
            retained_at_us,
            charge,
        });
        previous = sequence;
        previous_retention_time = Some(retained_at_us);
        charge_total += charge;
    }
    if previous_retention_time.is_some_and(|at| at != last_at) {
        return Err(corrupt("invalid advance checkpoint last observation"));
    }
    if index.is_empty() {
        require_eof(input)?;
    }
    Ok(index)
}

fn read_entries(
    input: &mut impl Read,
    key: &ShardKey,
    index: &VecDeque<AdvanceMeta>,
) -> io::Result<Vec<SealAdvance>> {
    let mut entries = Vec::with_capacity(index.len());
    let mut segments: HashMap<SegmentId, Arc<SegmentGenesis>> = HashMap::new();
    for meta in index {
        let bytes = required_frame(input)?;
        let (fixed, rest) = bytes
            .split_at_checked(40)
            .ok_or_else(|| corrupt("invalid advance shard entry"))?;
        if word(&fixed[..8]) != meta.sequence
            || fixed[8..16] != meta.accepted_at_us.to_be_bytes()
            || fixed[16..24] != meta.retained_at_us.to_be_bytes()
        {
            return Err(corrupt("advance checkpoint entry does not match its index"));
        }
        let segment = SegmentId(u128::from_be_bytes(
            fixed[24..].try_into().expect("fixed width"),
        ));
        let (seal, genesis) = rest
            .split_at_checked(BATCH_SEAL_BYTES)
            .ok_or_else(|| corrupt("missing advance seal"))?;
        let seal = BatchSeal::decode(seal).ok_or_else(|| corrupt("invalid advance seal"))?;
        let genesis = match segments.entry(segment) {
            Entry::Occupied(entry) if genesis.is_empty() => Arc::clone(entry.get()),
            Entry::Occupied(_) => return Err(corrupt("duplicate advance genesis")),
            Entry::Vacant(entry) => {
                let genesis = SegmentGenesis::decode(genesis)
                    .filter(|genesis| {
                        genesis.id() == segment
                            && genesis.well_formed()
                            && scope_of(genesis) == key.0
                            && genesis.feed_key == key.1
                    })
                    .ok_or_else(|| corrupt("invalid advance genesis"))?;
                Arc::clone(entry.insert(Arc::new(genesis)))
            }
        };
        if !seal_verifies(&genesis, segment, &seal) {
            return Err(corrupt("invalid checkpoint advance signature"));
        }
        let entry = SealAdvance {
            sequence: meta.sequence,
            segment,
            db: genesis.db.clone(),
            feed_key: key.1.clone(),
            seal,
            genesis,
        };
        if AdvanceMeta::new(&entry, meta.accepted_at_us, meta.retained_at_us) != *meta {
            return Err(corrupt("invalid advance checkpoint entry charge"));
        }
        entries.push(entry);
    }
    require_eof(input)?;
    Ok(entries)
}

fn require_eof(input: &mut impl Read) -> io::Result<()> {
    if !matches!(read_frame(input)?, Frame::Eof) {
        return Err(corrupt("trailing advance checkpoint data"));
    }
    Ok(())
}

fn word(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(bytes.try_into().expect("fixed width"))
}

fn put_part(bytes: &mut Vec<u8>, part: &[u8]) {
    bytes.push(part.len() as u8);
    bytes.extend_from_slice(part);
}

fn encode_scope(scope: &Scope) -> Vec<u8> {
    let mut bytes = Vec::new();
    put_part(&mut bytes, scope.cell.as_str().as_bytes());
    put_part(&mut bytes, scope.pool.as_str().as_bytes());
    bytes
}

fn encode_key((scope, key): &ShardKey) -> Vec<u8> {
    let mut bytes = encode_scope(scope);
    put_part(&mut bytes, key.as_bytes());
    bytes
}

fn part<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (&len, rest) = input.split_first()?;
    let (value, tail) = rest.split_at_checked(len as usize)?;
    *input = tail;
    Some(value)
}

fn decode_scope(input: &mut &[u8]) -> Option<Scope> {
    let cell = CellId::new(std::str::from_utf8(part(input)?).ok()?)?;
    let pool = PoolId::new(std::str::from_utf8(part(input)?).ok()?)?;
    (!pool.is_reserved()).then_some(Scope { cell, pool })
}

fn decode_key(mut bytes: &[u8]) -> Option<ShardKey> {
    let scope = decode_scope(&mut bytes)?;
    let key = FeedKey::new(part(&mut bytes)?.to_vec())?;
    bytes.is_empty().then_some((scope, key))
}

fn name(key: &[u8], extension: &str) -> String {
    let digest = root_digest(key);
    format!(
        "{:032x}{:032x}.{extension}",
        u128::from_be_bytes(digest[..16].try_into().expect("fixed width")),
        u128::from_be_bytes(digest[16..].try_into().expect("fixed width"))
    )
}

#[cfg(fuzzing)]
pub(super) fn fuzz_checkpoint(mut bytes: &[u8]) {
    if let Ok(header) = read_header(&mut bytes)
        && header.kind == LIVE
        && let Ok(index) = read_index(&mut bytes, header.floor, header.last_at)
    {
        let _ = read_entries(&mut bytes, &header.key, &index);
    }
}
