//! The logkeeper: a writer-driven journal.
//!
//! A stream's writer seals a quorum of the stream's keepers at its epoch, recovers the committed history onto them, and only then appends.
//! A keeper accepts an append only from the writer it is synced to at its promised epoch, so a deposed writer cannot commit.
//! An entry is committed once a write quorum holds it durably; readers see committed entries only.

pub mod stream;
