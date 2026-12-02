"""Project the guarded, synchronous publication calls from the keeper's WAL."""

import re


WAL = "src/stream/keeper/wal.rs"
CHECKPOINT = "src/stream/keeper/checkpoint.rs"
KEEPER = "src/stream/keeper/mod.rs"


def function(source, declaration):
    indent = re.match(r" *", declaration)[0]
    match = re.search(rf"^{re.escape(declaration)}[^\n]*\n(.*?)^{indent}\}}$", source, re.M | re.S)
    if match is None:
        raise ValueError(f"stream WAL projection: missing {declaration}")
    return match[1]


def calls(body, actions):
    """Preserve the source order of the fallible statements at this call site."""
    found = []
    for call, events in actions:
        positions = list(re.finditer(rf"^ +{re.escape(call)}(?:\?;)?$", body, re.M))
        if len(positions) != 1:
            raise ValueError(f"stream WAL projection: expected one call to {call}")
        found.append((positions[0].start(), events))
    return [event for _, events in sorted(found) for event in events]


def publication_events(read):
    wal = read(WAL)
    checkpoint = read(CHECKPOINT)
    segment = calls(function(wal, "pub(super) fn new_segment("), [
        ("sync_file(&file)?;", ["syncSegmentFile"]),
        ("sync_directory(dir)?;", ["nameSegment"]),
    ])
    calls(function(wal, "    fn open_next_segment("), [
        ("(self.file, self.bytes) = new_segment(&self.segments, next, continuation)?;", []),
    ])
    pack_sync = function(checkpoint, "    fn sync(")
    calls(pack_sync, [("file.flush()?;", [])])
    pack = calls(pack_sync, [
        ("sync_file(file.get_ref())?;", ["syncPackFile"]),
        ("sync_directory(root)?;", ["syncPackDirectory"]),
    ])
    atomic_file = function(wal, "pub(super) fn atomic_file(")
    index = calls(atomic_file, [
        ("write(&mut file)?;", ["writeTemporary"]),
        ("file.flush()?;", ["flushTemporary"]),
        ("sync_file(file.get_ref())?;", ["syncIndexFile"]),
        ("fs::rename(temporary, path)?;", ["renameIndex"]),
        ('sync_directory(path.parent().expect("file has parent"))', ["syncIndexDirectory"]),
    ])
    if index[:2] != ["writeTemporary", "flushTemporary"]:
        raise ValueError("stream WAL projection: marker and index must be written and flushed before sync")
    index = index[2:]
    row_log = function(checkpoint, "    fn write(")
    durable_rows = calls(row_log, [
        ("file.flush()?;", ["flushRows"]),
        ("sync_file(file.get_ref())?;", ["syncRows"]),
        ("sync_directory(root)?;", ["nameRows"]),
    ])
    if durable_rows != ["flushRows", "syncRows", "nameRows"]:
        raise ValueError("stream WAL projection: row log must be flushed and synced before naming")
    write = function(checkpoint, "    pub fn write(")
    checkpoint_write = calls(write, [
        ("pack.sync(root)?;", pack),
        ("let log = log.write(root, &prepared, replace)?;", ["durableRows"]),
        ('atomic_file(&root.join("INDEX"), |file| log.write_manifest(next, file))?;', index),
        ("self.retire_files(root, log, unused)", ["retireFiles"]),
    ])
    if checkpoint_write.index("durableRows") > checkpoint_write.index("syncIndexFile"):
        raise ValueError("stream WAL projection: row log must be durable before publication")
    checkpoint_write.remove("durableRows")
    rotation = calls(function(wal, "async fn persist_checkpoint("), [
        ("index.write(&root, next, snapshots, rewrite)?;", checkpoint_write),
        ("retire_segments(&segment_dir, next)?;", ["retireFiles"]),
    ])
    return calls(function(wal, "    pub fn start_rotation("), [
        ("self.open_next_segment(false)?", segment),
        ("let checkpoint = persist_checkpoint(", rotation),
    ])


def round_publication_events(read):
    wal = read(WAL)
    published = calls(function(wal, "fn write_durable_end("), [
        ("let record = wal_bytes::encode_durable_end(sequence, end);", ["encodeEnd"]),
        ("atomic_file(&durable_end_path(dir, sequence), |file| file.write_all(&record))?;", ["publishEnd"]),
    ])
    if published != ["encodeEnd", "publishEnd"]:
        raise ValueError("stream WAL projection: publish the encoded end using the shared atomic file")
    calls(function(wal, "    async fn publish_end("), [
        ("write_durable_end(&self.segments, self.sequence, end)", []),
    ])
    round_write = calls(function(wal, "    pub async fn write_round("), [
        ("buffer.write_to(&mut self.file)?;", ["writeFrames"]),
        ("sync_file(&self.file)?;", ["syncSegment"]),
        ("self.publish_end(end).await?;", ["publishEnd"]),
    ])
    return calls(function(read(KEEPER), "    async fn round("), [
        ("self.wal.write_round(&buffer).await?;", round_write),
        ("self.sign(&changed, &mut replies)?;", ["sign"]),
        ("self.streams[&id].changed.send_replace(());", ["wakeReaders"]),
        ("let _ = pending.done.send(pending.response);", ["reply"]),
    ])


def generated_publication(read):
    events = ", ".join(f".{event}" for event in publication_events(read))
    round_events = ", ".join(f".{event}" for event in round_publication_events(read))
    return f"""
namespace stream_wal

def publication : List Logkeeper.Legacy.StreamWAL.PublishEvent := [{events}]

def round_publication : List Logkeeper.Legacy.StreamWAL.RoundEvent := [{round_events}]

end stream_wal
"""


def generated_words(read):
    """Extract byte positions and shifts from the verified u32 word specs."""
    source = read("src/stream/keeper/wal_bytes.rs")
    encode = function(source, "pub(super) open spec fn be32(").strip()
    # The low byte has no shift and is spelled (value & 0xff).
    pattern = r"(?:\(\(value >> (\d+)\) & 0xff\)|\(value & 0xff\)) as u8"
    match = re.fullmatch(r"seq!\[\s*" + (pattern + r",\s*") * 4 + r"\]", encode)
    if match is None:
        raise ValueError("stream WAL projection: unsupported BE32 encoder")
    shifts = [int(shift or 0) for shift in match.groups()]
    encode_fields = ", ".join(f"UInt8.ofBitVec (word.extractLsb' {shift} 8)" for shift in shifts)

    decode = function(source, "pub(super) open spec fn read_be32(").strip()
    pattern = r"\(\(bytes\[(\d+)\] as u32\) << (\d+)\)"
    match = re.fullmatch((pattern + r"\s*\|\s*") * 3 + r"\(bytes\[(\d+)\] as u32\)", decode)
    if match is None:
        raise ValueError("stream WAL projection: unsupported BE32 decoder")
    fields = list(map(int, match.groups()))
    read_fields = " ||| ".join(
        f"(byte {at} <<< {shift})" for at, shift in zip(fields[:-1:2], fields[1::2], strict=True)
    )
    return f"""
namespace stream_wal

def encode_word32 (n : Nat) : List UInt8 :=
  let word := BitVec.ofNat 32 n
  [{encode_fields}]

def decode_word32 (bytes : List UInt8) : Nat :=
  let byte := fun (index : Nat) => bytes[index]!.toBitVec.zeroExtend 32
  ({read_fields} ||| byte {fields[-1]}).toNat

end stream_wal
"""
