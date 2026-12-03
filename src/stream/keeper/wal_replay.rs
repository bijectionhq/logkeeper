#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub(super) const START: u8 = 1;
pub(super) const END: u8 = 2;
const WHOLE: u8 = 3;
pub(super) const OPERATION_TAG: u8 = 1;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_some() == (bytes@.len() > 1 && bytes@[0] == OPERATION_TAG),
    out matches Some(body) ==> body@ == bytes@.skip(1),
))]
pub(super) fn operation_body(bytes: &[u8]) -> Option<&[u8]> {
    match bytes.split_first() {
        Some((&OPERATION_TAG, body)) if !body.is_empty() => Some(body),
        _ => None,
    }
}

pub(super) const MAINTENANCE_TAG: u8 = 2;
/// The fixed part of a logged context; the caller's scope and journal
/// follow it as a length-prefixed suffix (`CONTEXT_LEN_BYTES`).
pub(super) const CONTEXT_LEN_BYTES: usize = 2;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out@ == seq![OPERATION_TAG] + seq![(context@.len() / 256) as u8, (context@.len() % 256) as u8]
        + context@ + request@,
))]
pub(super) fn encode_logged(context: &[u8], request: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        request
            .len()
            .saturating_add(context.len())
            .saturating_add(CONTEXT_LEN_BYTES + 1),
    );
    out.push(OPERATION_TAG);
    out.push((context.len() / 256) as u8);
    out.push((context.len() % 256) as u8);
    out.extend_from_slice(context);
    out.extend_from_slice(request);
    out
}

/// Split the logged operation body after the entry tag has been consumed:
/// a big-endian u16 context length, the context, then the request.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out is Some ==> body@.len() > CONTEXT_LEN_BYTES,
))]
pub(super) fn split_logged(body: &[u8]) -> Option<(&[u8], &[u8])> {
    if body.len() <= CONTEXT_LEN_BYTES {
        return None;
    }
    let len = (body[0] as usize) * 256 + body[1] as usize;
    let rest = &body[CONTEXT_LEN_BYTES..];
    if rest.len() <= len {
        return None;
    }
    Some(rest.split_at(len))
}

pub(super) enum Fragment {
    Middle,
    First,
    Last,
    Whole,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures match out {
        Some(Fragment::Middle) => flags == 0,
        Some(Fragment::First) => flags == 1,
        Some(Fragment::Last) => flags == 2,
        Some(Fragment::Whole) => flags == 3,
        None => flags > 3,
    },
))]
pub(super) fn data_fragment(flags: u8) -> Option<Fragment> {
    match flags {
        0 => Some(Fragment::Middle),
        START => Some(Fragment::First),
        END => Some(Fragment::Last),
        WHOLE => Some(Fragment::Whole),
        _ => None,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if available <= requested { available } else { requested },
))]
pub(super) fn chunk_size(available: usize, requested: usize) -> usize {
    available.min(requested)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (offset < total && room > 0),
        out matches Some(end) ==> offset < end <= total
            && end - offset == if total - offset <= room { total - offset } else { room as int },
))]
pub(super) fn fragment_end(offset: usize, total: usize, room: usize) -> Option<usize> {
    if offset >= total || room == 0 {
        return None;
    }
    Some(offset + chunk_size(total - offset, room))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out == if chunk@.len() <= limit { chunk@.len() } else { limit as nat },
        final(output)@ == old(output)@ + chunk@.take(out as int),
))]
pub(super) fn copy_chunk_prefix(output: &mut Vec<u8>, chunk: &[u8], limit: usize) -> usize {
    let count = chunk_size(chunk.len(), limit);
    let (prefix, _) = chunk.split_at(count);
    output.extend_from_slice(prefix);
    count
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (frame_stream == request_stream && has_identity == is_seal),
))]
pub(super) fn replay_routes(
    frame_stream: u128, request_stream: u128, has_identity: bool, is_seal: bool,
) -> bool {
    frame_stream == request_stream && has_identity == is_seal
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (tail as int + 1 == at as int && at < 18446744073709551615),
))]
pub(super) fn next_record_at(tail: u64, at: u64) -> bool {
    tail.checked_add(1) == Some(at) && at != u64::MAX
}

/// Fragments are applied only after a complete entry has been recovered. A
/// separate sequence start discards an unfinished entry from a previous boot.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (started && last),
))]
pub(super) fn entry_complete(started: bool, last: bool) -> bool {
    started && last
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (already_gone || lose),
))]
pub(super) fn gone_after(already_gone: bool, lose: bool) -> bool {
    already_gone || lose
}

#[cfg(not(verus_keep_ghost))]
pub(super) use keeper06::{Entry06, KEEPER_STREAM, recover};

#[cfg(not(verus_keep_ghost))]
mod keeper06 {
    use std::{
        collections::{HashMap, HashSet, hash_map::Entry},
        io::{self, Read},
    };

    use bytes::Bytes;

    use super::{END, Fragment, data_fragment, entry_complete, gone_after, operation_body};
    use journal_history::StreamId;

    use crate::stream::keeper::{
        wal::SEGMENT_BYTES,
        wal_bytes::{FRAME_HEADER_BYTES, Frame06, classify06, decode_frame_header},
    };

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    pub(in crate::stream::keeper) enum Entry06 {
        Lose,
        Operation(Bytes),
        /// A keeper action outside `step` (`kernel::Maintenance`), logged
        /// under its segment, or under stream 0 for `RaiseCreateFloor`.
        Maintenance(Bytes),
    }

    /// The pseudo-stream of keeper-wide WAL entries.
    pub(in crate::stream::keeper) const KEEPER_STREAM: StreamId = StreamId(0);

    const MAX_FRAME_BODY: usize = SEGMENT_BYTES as usize - FRAME_HEADER_BYTES;

    impl Entry06 {
        pub fn decode(bytes: Bytes) -> io::Result<Self> {
            if bytes.as_ref() == [0] {
                return Ok(Self::Lose);
            }
            if bytes.len() > 1 && bytes[0] == super::MAINTENANCE_TAG {
                return Ok(Self::Maintenance(bytes.slice(1..)));
            }
            let body =
                operation_body(&bytes).ok_or_else(|| invalid("invalid LKKEEP06 WAL entry"))?;
            Ok(Self::Operation(bytes.slice_ref(body)))
        }

        pub fn encode_lose() -> Bytes {
            Bytes::from_static(&[0])
        }

        pub fn encode_maintenance(body: &[u8]) -> Bytes {
            let mut out = Vec::with_capacity(body.len() + 1);
            out.push(super::MAINTENANCE_TAG);
            out.extend_from_slice(body);
            Bytes::from(out)
        }
    }

    /// Fold the checkpoint base through the published prefixes in sequence order.
    pub(in crate::stream::keeper) fn recover<R: Read>(
        segments: impl IntoIterator<Item = io::Result<(R, u64)>>,
        known_gone: HashSet<StreamId>,
        mut apply: impl FnMut(StreamId, Entry06) -> io::Result<()>,
    ) -> io::Result<Vec<StreamId>> {
        let mut replay = Replay06::with_gone(known_gone);
        for segment in segments {
            let (reader, end) = segment?;
            replay.replay_segment(reader, end, &mut apply)?;
        }
        let mut lost = replay.discovered_loss().collect::<Vec<_>>();
        lost.sort_unstable_by_key(|stream| stream.0);
        Ok(lost)
    }

    #[derive(Default)]
    pub(in crate::stream::keeper) struct Replay06 {
        fragments: HashMap<StreamId, Vec<u8>>,
        gone: HashSet<StreamId>,
        undisclosed_loss: HashSet<StreamId>,
    }

    impl Replay06 {
        pub fn with_gone(gone: HashSet<StreamId>) -> Self {
            Self {
                gone,
                ..Self::default()
            }
        }

        pub fn discovered_loss(&self) -> impl Iterator<Item = StreamId> + '_ {
            self.undisclosed_loss.iter().copied()
        }

        pub fn replay_segment(
            &mut self,
            mut reader: impl Read,
            end: u64,
            mut apply: impl FnMut(StreamId, Entry06) -> io::Result<()>,
        ) -> io::Result<()> {
            if end == 0 {
                self.fragments.clear();
            }
            let mut left = end;
            while left != 0 {
                let at_start = left == end;
                if left < FRAME_HEADER_BYTES as u64 {
                    return Err(invalid("short LKKEEP06 WAL frame header"));
                }
                let mut header = [0; FRAME_HEADER_BYTES];
                reader.read_exact(&mut header)?;
                let (length, crc) = decode_frame_header(&header, left, MAX_FRAME_BODY)
                    .ok_or_else(|| invalid("invalid LKKEEP06 WAL frame length"))?;
                let mut body = vec![0; length as usize];
                reader.read_exact(&mut body)?;
                left -= FRAME_HEADER_BYTES as u64 + u64::from(length);
                let frame = classify06(length, crc, &body);
                if at_start && !matches!(frame, Frame06::Continued) {
                    self.fragments.clear();
                }
                match frame {
                    Frame06::Continued if at_start => (),
                    Frame06::Lost(stream) => {
                        let id = StreamId(stream);
                        self.fragments.remove(&id);
                        if self.gone.insert(id) {
                            self.undisclosed_loss.insert(id);
                            apply(id, Entry06::Lose)?;
                        }
                    }
                    Frame06::Intact {
                        stream,
                        flags,
                        payload,
                    } => {
                        let id = StreamId(stream);
                        if let Some(entry) = self.fragment(id, flags, payload)? {
                            match entry {
                                Entry06::Lose => {
                                    self.undisclosed_loss.remove(&id);
                                    self.gone.insert(id);
                                    apply(id, entry)?;
                                }
                                Entry06::Operation(_) | Entry06::Maintenance(_) => {
                                    apply(id, entry)?
                                }
                            }
                        }
                    }
                    Frame06::Continued | Frame06::Refused => {
                        return Err(invalid("invalid LKKEEP06 WAL frame"));
                    }
                }
            }
            Ok(())
        }

        fn fragment(
            &mut self,
            id: StreamId,
            flags: u8,
            payload: &[u8],
        ) -> io::Result<Option<Entry06>> {
            let kind =
                data_fragment(flags).ok_or_else(|| invalid("invalid LKKEEP06 WAL fragment"))?;
            // Lost streams have no replayable payload. The writer emits Lose
            // as a whole entry, which can settle a prior discovered loss.
            if gone_after(self.gone.contains(&id), false)
                && (!matches!(kind, Fragment::Whole) || payload != [0])
            {
                return Ok(None);
            }
            let bytes = match (self.fragments.entry(id), kind) {
                (Entry::Vacant(_), Fragment::Whole) => Bytes::copy_from_slice(payload),
                (Entry::Vacant(entry), Fragment::First) => {
                    entry.insert(payload.to_vec());
                    return Ok(None);
                }
                (Entry::Occupied(mut entry), Fragment::Middle | Fragment::Last) => {
                    let bytes = entry.get_mut();
                    bytes.try_reserve(payload.len()).map_err(io::Error::other)?;
                    bytes.extend_from_slice(payload);
                    if !entry_complete(true, flags == END) {
                        return Ok(None);
                    }
                    Bytes::from(entry.remove())
                }
                _ => return Err(invalid("invalid LKKEEP06 WAL fragment order")),
            };
            Ok(Some(Entry06::decode(bytes)?))
        }
    }
}

#[cfg(test)]
mod keeper06_tests {
    use std::io;

    use journal_history::StreamId;

    use crate::stream::keeper::wal::{FRAME_OVERHEAD, fragment};

    use super::{Entry06, keeper06::Replay06};

    #[test]
    fn control_nd8() -> io::Result<()> {
        let first = StreamId(1);
        let other = StreamId(2);
        let mut segment = Vec::new();
        fragment(&mut segment, first, true, true, &[1, 21]);
        segment[FRAME_OVERHEAD + 1] ^= 16;
        fragment(&mut segment, first, true, true, &[1, 22]);
        fragment(&mut segment, other, true, true, &[1, 23]);
        let mut applied = Vec::new();
        let mut replay = Replay06::default();
        replay.replay_segment(segment.as_slice(), segment.len() as u64, |stream, op| {
            let byte = match op {
                Entry06::Lose => 0,
                Entry06::Operation(bytes) | Entry06::Maintenance(bytes) => bytes[0],
            };
            applied.push((stream, byte));
            Ok(())
        })?;
        assert_eq!(applied, [(first, 0), (other, 23)]);
        assert_eq!(replay.discovered_loss().collect::<Vec<_>>(), [first]);
        Ok(())
    }
}
