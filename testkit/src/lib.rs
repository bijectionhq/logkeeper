//! The Logkeeper test kit, a dev-only crate: no production crate depends on it
//! except as a `[dev-dependencies]` entry (`docs/CRATE-GRAPH.md`, rule R5).
//!
//! - [`MemoryLog`]: the reference implementation of the log contract
//!   (`logkeeper_contract`'s role traits `Heads`, `HeadReads`, `SegmentReads`, `Maintenance`,
//!   `Clock`, and its `Writer`), one in-memory world.
//! - [`conformance`]: the suite any implementation of the roles runs, and the
//!   history recorder and checker behind its export.
//! - [`MemoryKeepers`]: in-process Logkeeper keepers (real `Segments` state
//!   machines) behind a [`MemoryPort`], with scripted faults.
//! - counting decorators for cost tests ([`CountingPort`],
//!   [`CountingRegisters`], [`CountingSegmentKeys`]), SCALE-v1 S5;
//! - [`FaultLog`]: a decorator over any log that fails chosen calls once
//!   each ([`LogCall`]), writers it hands out included.
//! - [`fuzzing`]: the keeper request-path harness of the cargo-fuzz target.
//! - Fixtures: [`TestIdentities`] (stand-ins for CA-bound keeper and node
//!   keys), [`MemorySegmentKeys`] (an in-memory key home) and
//!   [`sealed_fixture`].

use logkeeper_contract::Record;

mod advance_feeds;
pub mod conformance;
mod counting;
mod fault;
mod fault_registers;
pub mod fuzzing;
mod identity;
mod memory;
mod memory_hints;
mod reference;
mod segment_keys;
#[cfg(test)]
mod test_support;

pub use counting::{CountingPort, CountingRegisters, CountingSegmentKeys, Counts, request_kind};
pub use fault::{FaultLog, LogCall};
pub use identity::{TestIdentities, TestIdentity};
pub use memory::{MemoryKeepers, MemoryPort};
pub use reference::{MemoryLog, MemoryLogWorld};
pub use segment_keys::MemorySegmentKeys;

/// The storage domain every fixture's data pools share unless a test names
/// another (R88).
pub const TEST_DOMAIN: &str = "domain";

/// [`TEST_DOMAIN`] as a [`logkeeper_contract::DomainId`].
pub fn test_domain() -> logkeeper_contract::DomainId {
    logkeeper_contract::DomainId::new(TEST_DOMAIN).expect("a valid domain name")
}

/// A stand-in sealed record for keeper-level tests: `masking u8 ‖ body`, where
/// `body` stands for `nonce ‖ ct ‖ tag` (keepers never open it).
pub fn sealed_fixture(masking: bool, body: &[u8]) -> Record {
    let mut bytes = Vec::with_capacity(1 + body.len());
    bytes.push(u8::from(masking));
    bytes.extend_from_slice(body);
    Record::sealed(bytes, [0; 32]).expect("a 0 or 1 leading byte")
}

/// Plain root for a fixture batch whose opaque commitments are all zero.
pub fn fixture_plain_root(
    last: logkeeper_contract::Lsn,
    previous_last: logkeeper_contract::Lsn,
) -> logkeeper_contract::Digest32 {
    logkeeper_contract::plain_root(
        logkeeper_contract::Lsn(previous_last.0.saturating_add(1)),
        std::iter::repeat_n([0; 32], last.0.saturating_sub(previous_last.0) as usize),
    )
    .expect("bounded fixture batch")
}

pub use fault_registers::{FaultRegisters, RegisterFaults};
pub use memory_hints::MemoryHints;
