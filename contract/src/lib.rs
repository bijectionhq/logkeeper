//! The log contract: the whole interface a consumer of Logkeeper sees
//! (`IDEAL.md` §0, `docs/endgame/CONTRACT.md`, API-v1). Everything is named
//! at the crate root: `logkeeper_contract::Checkpoint`,
//! `logkeeper_contract::Heads`.
//!
//! A database is a log: a chain of segments. Each segment has one writer key,
//! one per-segment data key `K_S` in the key home (`keys/<domain>/db/<db>/seg/<segment>`),
//! and three fixed members, one per zone. One register per database,
//! `head/<pool>/<hh>/<db>`, decides who writes; its compare-and-set inside
//! [`Heads::seal`] decides lifecycle state, and no clock takes part in it.
//! The role traits split the interface (API-v1 conditions 3 and 4):
//!
//! - [`Heads::seal`]: `logkeeper_law::transition` decides; fence and recover,
//!   prepare `next`, CAS the head. `Next::Hot` returns the only [`Writer`].
//! - [`Heads::set_annex`]: replace the host-owned bytes without changing lifecycle state.
//! - [`Writer::append`]: seals record payloads under `K_S` (random nonce) and
//!   appends ciphertext in one keeper round trip. Returns [`Appended`] with the
//!   ciphertext chain digest at `end`. Each record supplies its opaque plaintext commitment.
//! - [`SegmentReads::plain_batch`]: fetches a batch seal and its commitments without the data key.
//! - [`SegmentReads::query`]: one fresh-read keeper round trip. One reader rule: a
//!   fresh read answers only from a response, received after it was invoked,
//!   from a quorum that is all unfenced and shows `commit >= target`
//!   ([`Query::answerable`]).
//! - [`Maintenance::fence`]: stop appends at a quorum and recover the end `E`,
//!   re-replicated to a quorum. A minority refuses.
//! - [`Checkpoint`]: the single proof that history of `db` up to `through`
//!   (with `chain`, `last_masking`) is durable in `root`, verified by one check
//!   [`Checkpoint::verify`].
//! - [`Maintenance::drop_segment`]: requires a verified [`Checkpoint`] covering
//!   `through >= E(S)` on a fenced segment, deletes `K_S`, then asks keepers
//!   to drop their bytes.
//! - [`Clock::witness`]: keeper-witnessed time, with no write.
//!
//! Reads return [`ReadResult`]; writes return [`WriteResult`], whose
//! [`WriteError`] is `Definite` or `Unknown`.
//!
//! The modules are private; the root re-exports the API. Each module names
//! only the modules listed before it, so the module graph has no cycle
//! (`docs/CRATE-GRAPH.md` R8b):
//!
//! - `sign`: one signing operation over a closed [`SignKind`];
//! - `identity`: nodes, keepers, cells, pools, scopes, the [`Caller`], a
//!   database's address, and CA-bound identity signing;
//! - `segment`: positions, records, the segment header, the ciphertext chain,
//!   batch seals and fence replies;
//! - `plain`: plaintext commitments and keyless Merkle inclusion verification;
//! - `checkpoint`: the [`Checkpoint`] and its evidence;
//! - `basis`: what a segment or a cold head starts from;
//! - `genesis`: a segment's signed genesis and [`SegmentRef`];
//! - `head`: the head register's value and record;
//! - `error`: [`Refusal`], [`WriteError`] and the read and write results;
//! - `verify`: the checks that answer with a [`Refusal`];
//! - `api`: what the roles answer, time witnesses and the drop check;
//! - `keys`: per-segment data keys (`K_S`): the sealed record format, key-home
//!   paths and the [`SegmentKeys`] seam, implemented by `keyhome::SegmentKeys`
//!   and `logkeeper_testkit::MemorySegmentKeys`;
//! - `roles`: the role traits [`Heads`], [`HeadReads`], [`SegmentReads`], [`Writer`],
//!   [`Maintenance`] and [`Clock`], what a seal installed ([`Sealed`],
//!   [`ResealFailed`]), and [`feed_via`] and [`admit_drop`].
//!
//! The reference `MemoryLog`, the conformance suite and the test fixtures
//! live in the dev-only `logkeeper-testkit` crate.

mod advances;
mod api;
mod basis;
mod checkpoint;
mod codec;
mod error;
mod feed_key;
mod genesis;
mod head;
mod identity;
mod keys;
mod plain;
mod range_transition;
mod roles;
mod segment;
mod sign;
mod seal_plan;
mod verify;

pub use advances::{
    AdvanceReplayChange, AdvanceReplayPage, AdvanceReplayPoint, AdvanceVector, AdvanceRouting, AdvanceStream, FeedKeyRange, HeldAdvance, MAX_ADVANCE_HOLD_MS, MAX_ADVANCES, OwnerAdvance, OwnerCheckpoint, OwnerCursor, OwnerPage,
    OwnerReadError, OwnerRoute, RangeTraffic, SealAdvance, SourceAdvance, SourceIncarnation, SourceMarker,
};
pub use api::{
    Answer, Appended, BoxFuture, Feed, Fresh, MAX_WITNESS_STEP, Page, Pending, Query, RecoveryBound, SignedWitness,
    TimeWitness, WITNESS_DRIFT_PPM, WITNESS_REUSE, Witnessed, check_drop,
};
pub use basis::{
    DurablePoint, FetchedRoot, ForkBasis, LossEvidence, NoRoots, Predecessor, RootBasis, RootFetch,
};
pub use checkpoint::{
    Checkpoint, CheckpointError, CheckpointEvidence, NO_ROOT, drop_admitted, fork_chain,
    root_digest,
};
pub use error::{ReadResult, Refusal, Unknown, UnknownCause, WriteError, WriteResult};
pub use feed_key::{FeedKey, MAX_FEED_KEY_BYTES};
pub use genesis::{SegmentGenesis, SegmentRef};
pub use head::{
    Birth, ColdImage, Cut,
    EndCause, Ending, HEAD_TAG, Head, HeadRecord, HeadVersion, MAX_HEAD_ANNEX, MAX_SPLIT_SUCCESSORS,
    HeadSlot, MAX_TERMINAL_MEMO, Next, RetireUnborn, RetireUnbornOutcome, UnbornFenceReceipt, Versioned,
};
pub use identity::{
    Caller, CellId, DbId, DbRef, ED25519, IdentityId, IdentitySignature, IdentitySigner,
    IdentityVerifier, KeeperId, KeyDigest, MAX_SCOPE_NAME, Member, NodeId, PoolId, Scope, Zone,
    signed_message,
};
pub use keys::{
    D_SEG, Key32, L_KEY, ListedSegmentKey, MASKING_LEN, MAX_SEGMENT_RECORDS, PAYLOAD_TAG,
    SegmentKey, SegmentKeyError, SegmentKeys, kek_path, open_record_payload, payload_aad,
    roll_due, seal_record_payload, seal_record_payload_with_nonce, segment_key_path,
    segment_key_prefix,
};
pub use plain::{EMPTY_PLAIN_ROOT, PlainBatch, PlainCommitmentPath, plain_root};
pub use segment::{
    Admit,
    BATCH_SEAL_BYTES, BatchSeal, Digest32, EMPTY_CHAIN, FenceCertificate, LOG_FORMAT, Lsn,
    MAX_APPEND_RECORDS, MEMBERS, QUORUM, Record, SegmentHeader, SegmentId, SignedFenced,
    chain_base, chain_fold, chain_fold_leaves, chain_link, chain_step, ciphertext_leaf,
    leaf_digest, sealed_masking,
};
pub use roles::{
    Clock, HEADS_CONCURRENCY, Heads, Maintenance, PoolFeed, HeadReads, SegmentReads, ResealFailed, Sealed, Writer, admit_drop,
    feed_via, join_bounded,
};
pub use sign::{SignKind, Signature, Signer, signed_bytes, verify_signature};

pub use seal_plan::{
    BirthLoss, BirthStep, FenceOutcome, FenceRecovery, Planned, Recovered, check_planned,
    check_seal_inputs, successor,
};

pub use range_transition::RangeTransition;
