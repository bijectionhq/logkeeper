//! The logkeeper: database logs over chains of segments (SPEC r4).
//!
//! A database's authority is one head register in object storage, written
//! by compare-and-set. A hot head names a segment with a fixed writer and
//! three members, one per zone; the writer appends batches it signs with
//! the segment's key, a quorum of two acknowledges them, and a new writer
//! fences a quorum and recovers the end before it seals the head onto a
//! successor segment. Cold heads carry an opaque root and hold no keeper
//! state. See [`stream::log`].

pub mod stream;
