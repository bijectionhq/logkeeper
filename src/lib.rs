//! The logkeeper client: database logs over chains of segments (SPEC r4,
//! `IDEAL.md` §0). The contract it implements (the role traits
//! `logkeeper_contract::{Heads, Reads, Writer, Maintenance, Clock}`) and its
//! vocabulary are `logkeeper-contract`'s (`docs/endgame/CONTRACT.md`,
//! API-v1). `Log::seal(Next::Hot)` returns the only `Box<dyn Writer>` of the
//! new segment.
//!
//! A database's authority is one head register in object storage, written
//! by compare-and-set. A hot head names a segment with a fixed writer and
//! three members, one per zone; the writer appends batches it signs with
//! the segment's key, a quorum of two acknowledges them, and a new writer
//! fences a quorum and recovers the end before it seals the head onto a
//! successor segment. Cold heads carry an opaque root and hold no keeper
//! state.
//!
//! The modules are private; this root is the API:
//!
//! - [`Log`]: one node's handle ([`LogConfig`], [`KeeperSet`], [`sign_seal`]);
//! - the head register on an object store, CAS by conditional put
//!   ([`RegisterStore`], [`MemoryRegisters`], `S3Registers`);
//! - how a [`Log`] reaches a keeper ([`KeeperPort`], [`PortError`]), over
//!   `logkeeper-net` ([`TransportPort`]); `logkeeper_testkit::MemoryKeepers`
//!   provides in-process keepers with scripted faults;
//! - keeper hints, the client's side: walking a zone's bucket trie to the
//!   leaves of a node's hash points and choosing members ([`HintStore`], [`MemoryHints`], `S3Hints`,
//!   [`node_hints`], [`keeper_set`]);
//! - recovery pacing after a zone loss ([`ResealQueue`], paced by
//!   [`Pacing`]);
//! - feature `stream`: a node's wiring from configuration ([`NodeConfig`]).
//!
//! The keepers themselves (the segment state machine and its store,
//! ciphertext only, zero keys) are `logkeeper-keeper`'s; this crate never
//! links them.

mod admission;
mod hints;
mod log;
mod net;
#[cfg(feature = "stream")]
mod node;
mod port;
mod recovery;
mod register;
mod writer;

pub use admission::Pacing;
#[cfg(feature = "s3")]
pub use hints::S3Hints;
pub use hints::{
    BucketDepths, HintStore, MemberLookup, MemoryHints, Objects, RankedHint, keeper_set,
    keeper_set_ranked, node_hints, node_target, read_leaf, resolve_member,
};
pub use log::{Candidate, KeeperSet, Log, LogConfig, NODE_BUCKETS};
pub use writer::sign_seal;
pub use net::TransportPort;
#[cfg(feature = "stream")]
pub use node::{ConfiguredKeeper, HintDiscovery, KeeperDirectory, KeyHomeConfig, NodeConfig};
pub use port::{KeeperPort, PortError};
pub use recovery::ResealQueue;
#[cfg(feature = "s3")]
pub use register::S3Registers;
pub use register::{
    Condition, MemoryRegisters, RegisterError, RegisterFaults, RegisterStore, Tag, head_key,
};
