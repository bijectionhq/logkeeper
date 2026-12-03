//! Archive object names (`docs/endgame/IMPLEMENTATION.md` §2.6, I3).
//!
//! All under `archive/<log:032x>/`. Every name is injective in its fields
//! (Verus `stream_archive` `slice_name_injective`): fixed-width decimal
//! positions, fixed-width hex ids and digests, and distinct literal tags.
//!
//! | Object  | Name |
//! | ------- | ---- |
//! | Root    | `root` |
//! | Leaves  | `<seg:032x>/leaves/<from:020>-<to:020>-<h:032x>` |
//! | Records | `<seg:032x>/records/<from:020>-<to:020>-<h:032x>` |
//! | Terminal| `<seg:032x>/terminal-<h:032x>` |
//! | Hint    | `hints/<base:020>-<seg:032x>` |
//!
//! `h` is the first 16 bytes of the SHA-256 of the object's content section,
//! so a squatter can only add objects, never occupy a name an honest
//! uploader needs (CS-F4).

use journal_history::{Digest, Lsn, StreamId};

/// The kind of a slice object.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SliceKind {
    /// Leaves and links over `(from, to]` with a `Committed` certificate.
    Leaves,
    /// Records above the floor at upload, RT-sealed frames only.
    Records,
}

impl SliceKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Leaves => "leaves",
            Self::Records => "records",
        }
    }
}

/// The 16-byte content tag of a name.
pub fn content_tag(content: &Digest) -> u128 {
    u128::from_be_bytes(content[..16].try_into().expect("a digest has 32 bytes"))
}

/// `archive/<log:032x>/`.
pub fn log_prefix(log: StreamId) -> String {
    format!("archive/{:032x}/", log.0)
}

pub fn root_name(log: StreamId) -> String {
    format!("{}root", log_prefix(log))
}

/// `archive/<log>/hints/`.
pub fn hints_prefix(log: StreamId) -> String {
    format!("{}hints/", log_prefix(log))
}

pub fn hint_name(log: StreamId, base: Lsn, segment: StreamId) -> String {
    format!("{}{:020}-{:032x}", hints_prefix(log), base.0, segment.0)
}

/// `archive/<log>/<seg>/`.
pub fn segment_prefix(log: StreamId, segment: StreamId) -> String {
    format!("{}{:032x}/", log_prefix(log), segment.0)
}

/// `archive/<log>/<seg>/<kind>/`.
pub fn slice_prefix(log: StreamId, segment: StreamId, kind: SliceKind) -> String {
    format!("{}{}/", segment_prefix(log, segment), kind.tag())
}

pub fn slice_name(
    log: StreamId,
    segment: StreamId,
    kind: SliceKind,
    from: Lsn,
    to: Lsn,
    content: &Digest,
) -> String {
    format!(
        "{}{:020}-{:020}-{:032x}",
        slice_prefix(log, segment, kind),
        from.0,
        to.0,
        content_tag(content)
    )
}

/// The `start-after` key that lists slices of `kind` with `from >= at`.
pub fn slice_cursor(log: StreamId, segment: StreamId, kind: SliceKind, at: Lsn) -> String {
    match at.0.checked_sub(1) {
        Some(before) => format!("{}{:020}~", slice_prefix(log, segment, kind), before),
        None => slice_prefix(log, segment, kind),
    }
}

/// `archive/<log>/<seg>/terminal-`.
pub fn terminal_prefix(log: StreamId, segment: StreamId) -> String {
    format!("{}terminal-", segment_prefix(log, segment))
}

pub fn terminal_name(log: StreamId, segment: StreamId, content: &Digest) -> String {
    format!("{}{:032x}", terminal_prefix(log, segment), content_tag(content))
}

/// A parsed slice name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SliceName {
    pub from: Lsn,
    pub to: Lsn,
    pub tag: u128,
}

/// Parses a full slice key listed under `slice_prefix(log, segment, kind)`.
pub fn parse_slice(prefix: &str, key: &str) -> Option<SliceName> {
    let rest = key.strip_prefix(prefix)?;
    let mut parts = rest.split('-');
    let from = parse_dec(parts.next()?, 20)?;
    let to = parse_dec(parts.next()?, 20)?;
    let tag = parse_hex(parts.next()?)?;
    (parts.next().is_none() && from < to).then_some(SliceName {
        from: Lsn(from),
        to: Lsn(to),
        tag,
    })
}

/// Parses a full hint key: `(base, segment)`.
pub fn parse_hint(log: StreamId, key: &str) -> Option<(Lsn, StreamId)> {
    let rest = key.strip_prefix(&hints_prefix(log))?;
    let (base, segment) = rest.split_once('-')?;
    Some((Lsn(parse_dec(base, 20)?), StreamId(parse_hex(segment)?)))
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
