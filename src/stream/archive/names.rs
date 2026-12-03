//! Archive object names (`docs/endgame/IMPLEMENTATION.md` §2.6, I3).
//!
//! All under `archive/<log:032x>/`. Every name is injective in its fields
//! (Verus `stream_archive` `slice_name_injective`): fixed-width decimal
//! positions, fixed-width hex ids and digests, and distinct literal tags.
//! No literal tag (`root`, `hint`, `records`, `snapshot`) is 32 hex digits, so no tag
//! collides with a segment directory.
//!
//! | Object   | Name |
//! | -------- | ---- |
//! | Root     | `root/<attempt:010>` |
//! | Hint     | `hint/<base:020>-<seg:032x>` |
//! | Leaves   | `<seg:032x>/leaves/<from:020>-<to:020>-<h:032x>` |
//! | Records  | `records/<from:020>-<to:020>-<seg:032x>-<h:032x>` |
//! | Terminal | `<seg:032x>/terminal-<h:032x>` |
//! | Snapshot | `snapshot/<at:020>` (journal logs only, empty) |
//!
//! `h` is the first 16 bytes of the SHA-256 of the object's content section,
//! so a squatter can only add objects, never occupy a name an honest
//! uploader needs (CS-F4).
//!
//! - **Root** attempts are keyed by a dense sequence: attempt `a + 1` exists
//!   only after `a` (I2 with I7, `root.rs`).
//! - **Hint** versions are named by their value: the base and the segment id,
//!   which is the digest of the genesis bytes the object holds. Names sort by
//!   base, so the register's value is the greatest valid name
//!   (`register.rs`).
//! - **Records** slices are log-wide, sorted by position across segments, so
//!   the collector finds every trimmed slice of a log with one listing that
//!   stops at the floor, whichever segment uploaded it and whether or not
//!   that segment is still hosted.
//! - **Snapshot** pointers name a position of a journal log that holds a
//!   roster `Snapshot` record (SPEC §5.11). The name is the whole claim and
//!   a hint only: a reader reads the record back (`snapshot.rs`).

use journal_history::{Digest, Lsn, StreamId};

/// The kind of a slice object.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SliceKind {
    /// Leaves and links over `(from, to]` with a `Committed` certificate.
    Leaves,
    /// Records above the floor at upload, RT-sealed frames only.
    Records,
}

/// The 16-byte content tag of a name.
pub fn content_tag(content: &Digest) -> u128 {
    u128::from_be_bytes(content[..16].try_into().expect("a digest has 32 bytes"))
}

/// `archive/<log:032x>/`.
pub fn log_prefix(log: StreamId) -> String {
    format!("archive/{:032x}/", log.0)
}

// ------------------------------------------------------------------ root

/// `archive/<log>/root/`.
pub fn root_prefix(log: StreamId) -> String {
    format!("{}root/", log_prefix(log))
}

/// Root attempt `attempt` of `log` (I2, I7).
pub fn root_name(log: StreamId, attempt: u32) -> String {
    format!("{}{:010}", root_prefix(log), attempt)
}

/// Parses a full root key: its attempt.
pub fn parse_root(log: StreamId, key: &str) -> Option<u32> {
    let text = key.strip_prefix(&root_prefix(log))?;
    u32::try_from(parse_dec(text, 10)?).ok()
}

// ------------------------------------------------------------------ hint

/// `archive/<log>/hint/`: the versions of the log's hint register.
pub fn hint_prefix(log: StreamId) -> String {
    format!("{}hint/", log_prefix(log))
}

/// The hint register version naming `segment`, which starts at `base`.
pub fn hint_name(log: StreamId, base: Lsn, segment: StreamId) -> String {
    format!("{}{:020}-{:032x}", hint_prefix(log), base.0, segment.0)
}

/// Parses a full hint key: `(base, segment)`.
pub fn parse_hint(log: StreamId, key: &str) -> Option<(Lsn, StreamId)> {
    let rest = key.strip_prefix(&hint_prefix(log))?;
    let (base, segment) = rest.split_once('-')?;
    Some((Lsn(parse_dec(base, 20)?), StreamId(parse_hex(segment)?)))
}

// -------------------------------------------------------------- snapshot

/// `archive/<log>/snapshot/`: roster snapshot pointers of a journal log.
pub fn snapshot_prefix(log: StreamId) -> String {
    format!("{}snapshot/", log_prefix(log))
}

/// The pointer claiming a roster `Snapshot` at `at` of `log`.
pub fn snapshot_name(log: StreamId, at: Lsn) -> String {
    format!("{}{:020}", snapshot_prefix(log), at.0)
}

/// Parses a full snapshot pointer key: its position.
pub fn parse_snapshot(log: StreamId, key: &str) -> Option<Lsn> {
    Some(Lsn(parse_dec(key.strip_prefix(&snapshot_prefix(log))?, 20)?))
}

// ---------------------------------------------------------------- slices

/// `archive/<log>/<seg>/`.
pub fn segment_prefix(log: StreamId, segment: StreamId) -> String {
    format!("{}{:032x}/", log_prefix(log), segment.0)
}

/// `archive/<log>/<seg>/leaves/`.
pub fn leaves_prefix(log: StreamId, segment: StreamId) -> String {
    format!("{}leaves/", segment_prefix(log, segment))
}

/// `archive/<log>/records/`: every records slice of the log.
pub fn records_prefix(log: StreamId) -> String {
    format!("{}records/", log_prefix(log))
}

/// The listing prefix that holds `segment`'s slices of `kind`. Records are
/// log-wide: callers filter on [`SliceName::segment`].
pub fn slice_prefix(log: StreamId, segment: StreamId, kind: SliceKind) -> String {
    match kind {
        SliceKind::Leaves => leaves_prefix(log, segment),
        SliceKind::Records => records_prefix(log),
    }
}

pub fn slice_name(
    log: StreamId,
    segment: StreamId,
    kind: SliceKind,
    from: Lsn,
    to: Lsn,
    content: &Digest,
) -> String {
    match kind {
        SliceKind::Leaves => format!(
            "{}{:020}-{:020}-{:032x}",
            leaves_prefix(log, segment),
            from.0,
            to.0,
            content_tag(content)
        ),
        SliceKind::Records => format!(
            "{}{:020}-{:020}-{:032x}-{:032x}",
            records_prefix(log),
            from.0,
            to.0,
            segment.0,
            content_tag(content)
        ),
    }
}

/// The `start-after` key that lists slices of `kind` with `from >= at`
/// under [`slice_prefix`].
pub fn slice_cursor(log: StreamId, segment: StreamId, kind: SliceKind, at: Lsn) -> String {
    let prefix = slice_prefix(log, segment, kind);
    match at.0.checked_sub(1) {
        Some(before) => format!("{prefix}{before:020}~"),
        None => prefix,
    }
}

/// A parsed slice name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SliceName {
    pub from: Lsn,
    pub to: Lsn,
    /// The segment the slice belongs to.
    pub segment: StreamId,
    pub tag: u128,
}

/// Parses a full slice key of `kind` listed under
/// `slice_prefix(log, segment, kind)`. For leaves the segment is the
/// prefix's; for records it is the name's, whichever segment that is.
pub fn parse_slice(log: StreamId, segment: StreamId, kind: SliceKind, key: &str) -> Option<SliceName> {
    match kind {
        SliceKind::Leaves => {
            let rest = key.strip_prefix(&leaves_prefix(log, segment))?;
            let mut parts = rest.split('-');
            let from = parse_dec(parts.next()?, 20)?;
            let to = parse_dec(parts.next()?, 20)?;
            let tag = parse_hex(parts.next()?)?;
            (parts.next().is_none() && from < to).then_some(SliceName {
                from: Lsn(from),
                to: Lsn(to),
                segment,
                tag,
            })
        }
        SliceKind::Records => parse_records(log, key),
    }
}

/// Parses a full records key of any segment of `log`.
pub fn parse_records(log: StreamId, key: &str) -> Option<SliceName> {
    let rest = key.strip_prefix(&records_prefix(log))?;
    let mut parts = rest.split('-');
    let from = parse_dec(parts.next()?, 20)?;
    let to = parse_dec(parts.next()?, 20)?;
    let segment = parse_hex(parts.next()?)?;
    let tag = parse_hex(parts.next()?)?;
    (parts.next().is_none() && from < to).then_some(SliceName {
        from: Lsn(from),
        to: Lsn(to),
        segment: StreamId(segment),
        tag,
    })
}

// -------------------------------------------------------------- terminal

/// `archive/<log>/<seg>/terminal-`.
pub fn terminal_prefix(log: StreamId, segment: StreamId) -> String {
    format!("{}terminal-", segment_prefix(log, segment))
}

pub fn terminal_name(log: StreamId, segment: StreamId, content: &Digest) -> String {
    format!("{}{:032x}", terminal_prefix(log, segment), content_tag(content))
}

/// Parses a full terminal key: its content tag.
pub fn parse_terminal(log: StreamId, segment: StreamId, key: &str) -> Option<u128> {
    parse_hex(key.strip_prefix(&terminal_prefix(log, segment))?)
}

fn parse_dec(text: &str, width: usize) -> Option<u64> {
    (text.len() == width && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn parse_hex(text: &str) -> Option<u128> {
    (text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| u128::from_str_radix(text, 16).ok())
        .flatten()
}
