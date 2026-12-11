# TERM-v1 and API-v1: implementation specification

> Historical design record. The current specification covers [head transitions and append outcomes](SPEC.md#9-term-v1-and-api-v1-built-unverified).
> The [contract](CONTRACT.md) defines the active API and encodings.


Date: 2026-12-04. Tree: `origin/main` at `d993ef68` (crate-graph wave 5: the contract, client, net and
proto behind root facades). Status: **built, unverified** (c1 `9806eb7c`, c2 `9917aa9c`, c3 `41776a5b`,
c4 `ae696685`, c5 `e60001eb`, c6 `d130fba6`, c7 `24b3f636`; nothing compiled or run, see `VERIFY-DEBT.md`;
proofs and c9 are the Codex lane's, `PROOF-TASKS.md`). [SPEC.md](SPEC.md) §9 states the normative rules as
built, including the design partner's conditions where they differ from this text (`MemoTooLarge { len }`;
`Unreachable` definite only when nothing was sent, so a no-quorum fence is `Unknown(Keepers)` and a sent
append refused by every member for another reason is `Unknown`), and [TRACE.md](TRACE.md) carries the rows.

This document covers two features:
- **TERM-v1**, the terminal seal, as agreed with the design partner;
- **API-v1**, the interface primitives, approved with conditions 1–5.

Everything here was read from the code, not compiled (owner directive: no builds). Where the agreed design
and the code disagree, §9 records the open question, gives the recommendation, and says whether this text
already applies it. The commit plan is §7; each commit is meant to be mechanical given this text.

Notation: `law::` is `logkeeper_law`, `contract::` is `logkeeper_contract`, `logkeeper::` is the client
crate, `proto::` is `logkeeper_proto`, `keeper::` is `logkeeper_keeper`. All are named at their crate roots
(CRATE-GRAPH R7b). Module paths in brackets are the private modules that define an item.

---

### Retiring an unborn database

`Heads::retire_unborn` authorizes the same database scope as `birth` and writes a typed retirement to the same head key with the same absence condition.
The immutable slot carries the child's address, feed key, opaque reservation and decision digests, and head version 1.
It carries no segment or cut.
The winning retirement returns that receipt and permanently refuses birth and later head writes at this key.
Head reads distinguish retirement from a never-used key.
If birth wins first, retirement returns the occupied head so the host can authenticate and dispose of the installed child.
After a possibly successful put, a strongly consistent read settles the same retirement, reports a different retirement as conflict, or reports an occupied head.
An unresolved put remains `Unknown(Register)`.

## 1. What changes, in one page

| Today | API-v1 |
| --- | --- |
| `Head::End { .., successor: Option<(PoolId, DbId)>, lost: bool, .. }` | `Head::End { .., cause: EndCause, .. }`, where `EndCause = Moved { to } \| Lost { successor } \| Terminal { last, memo } \| Split { successors }` |
| `Next::Cold { root, through, chain, leaves, last_masking }` | `Next::Park { root, through, chain, last_masking }` (Hot→Cold) and `Next::Reroot { root, through, chain, leaves, last_masking }` (Cold→Cold) |
| `Next::End { root, successor, lost, evidence, durable }` | `Next::End(Ending)`, where `Ending = Moved { to, checkpoint } \| Lost { evidence, durable, successor } \| Terminal { expected_end, memo } \| Split { successors, expected_end }` |
| `Next::Hot { writer, checkpoint }` | `Next::Hot { checkpoint }`: the writer is always the sealer (§9, OQ-4) |
| `seal`'s decisions are spread over `Log::seal` and `MemoryLog::seal` | One pure `law::transition(head, next, recovered) -> Result<Transition, law::Refusal>`, verified by Verus over the full table; both implementations only carry out its effects |
| `seal(Hot)` installs a writer inside the `Log`; anyone with the `Log` and a `SegmentRef` may call `append` | `seal(Hot)` returns the `Writer` capability (`Box<dyn Writer>`): not `Clone` or `Copy`, zeroizes its keys on `Drop`, and is the only way to append |
| One 20-method `LogApi` with `set_root_fetch` | Role traits `Heads`, `HeadReads`, `SegmentReads`, `Writer`, `Maintenance` and `Clock`. `RootFetch` is a constructor argument |
| The head register carries only lifecycle state | `Versioned<Head>::annex` is host-owned. `Heads::set_annex` CASes it without a lifecycle event. All seals carry it forward. |
| `LogError` (30 variants), `Unavailable` meaning both "nothing happened" and "may have happened" | Reads return `Result<T, Refusal>`. Writes return `Result<T, WriteError>`, where `WriteError = Definite(Refusal) \| Unknown(Unknown)`. Every `Definite` refusal has a "nothing happened" test (§5) |

TERM-v1 in five lines:
1. `seal(db, expected, Next::End(Ending::Terminal { expected_end, memo }))` fences a hot head at a quorum (a
   cold head needs no fence). It refuses `EndMismatch { actual }` unless the recovered end equals
   `expected_end`, then CASes `End { cause: Terminal { last, memo } }`.
2. It is irrevocable. Every `seal` of an `End` head is refused `Ended`, a wake included.
3. Reads, feeds and proofs keep working at the final cut, `end`. They walk down from `last`, the fenced final
   segment, and never return a record above `end`.
4. Nothing is disposed of by the seal. Keys, keeper bytes and roots stay until `Maintenance::drop_segment`,
   which RTDB calls only when it drops the database.
5. Keepers learn nothing new: no wire message, no `Event`, no WAL change (§4.5).

---

## 2. Rust signatures, by crate and module

### 2.1 `logkeeper-law`: `law/src/head.rs` (new, `pub mod head; pub use head::*;` in `law/src/lib.rs`)

The law sees shapes, not values: positions as `u64`, chains as `[u8; 32]`, and booleans for anything it cannot
compute itself (signatures, SHA-256 folds, checkpoint verification). It has no dependencies (R3). Under
`verus_keep_ghost` the types derive only `Clone` and `Copy`, as the existing rules do.

```rust
/// Why a head ended.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum EndKind { Moved, Lost, Terminal, Split }

/// A position and the chain digest there.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct Cut { pub through: u64, pub chain: [u8; 32] }

/// What the head register holds, as the law needs it.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum HeadShape {
    Hot,
    /// `checkpointed`: the basis has a checkpoint a re-root can fold onto
    /// (`Checkpoint`, `Reroot`, or `Lost` whose durable point is a checkpoint),
    /// exactly as `RootBasis::fold` admits today.
    Cold { through: u64, checkpointed: bool },
    End { kind: EndKind, end: u64 },
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum EndingShape {
    /// `checkpoint`: the given checkpoint's cut, already verified by the caller.
    Moved { checkpoint: Option<Cut> },
    /// `evidence_covers`: `LossEvidence::covers` over the hot segment's members.
    Lost { evidence_covers: bool },
    Terminal { expected_end: u64 },
    Split { expected_end: u64 },
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum NextShape {
    /// `handover`: the handover checkpoint's `through`, already verified.
    Hot { handover: Option<u64> },
    Park { cut: Cut },
    /// `fold_matches`: `chain_fold_leaves(prev.chain, leaves) == chain`.
    Reroot { through: u64, leaves: u64, fold_matches: bool },
    End(EndingShape),
    SetAnnex,
}

/// What fencing the hot segment produced.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Recovered {
    /// No fence ran (yet).
    NotRun,
    /// A quorum fenced: `E` and the chain at `E`, re-replicated to a quorum.
    Fenced(Cut),
    /// No quorum answered the fence.
    NoQuorum,
}

/// The one effect a seal carries out. Effects decide nothing.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Transition {
    /// Fence the hot segment, then call `transition` again with what it recovered.
    Fence,
    /// Prepare a segment at `base` (fresh `K_S`, writer key, keeper genesis), then CAS `Hot`.
    Install { base: u64 },
    /// CAS `Cold` at `through` with `RootBasis::Checkpoint(Sealed)` over the fence certificate.
    Park { through: u64 },
    /// CAS `Cold` at `through` with `RootBasis::fold`.
    Reroot { through: u64 },
    /// CAS `End { cause: kind, end }`.
    End { kind: EndKind, end: u64 },
    /// Resolve the durable point (`durable`, else the birth basis), then CAS `End { cause: Lost }`
    /// without a fence quorum.
    DeclareLoss,
    /// CAS the annex and preserve the entire head state.
    KeepHead,
}

/// Why a seal changes nothing.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Refusal {
    Ended { kind: EndKind },
    InvalidBasis,
    TailBeyondRoot { end: u64 },
    RootBeyondTail { end: u64 },
    ChainMismatch,
    StaleRoot { through: u64 },
    UnprovenLoss,
    NotLost,
    EndMismatch { actual: u64 },
    /// The fence reached no quorum and the next is not a declared loss.
    Unreachable,
    /// `base = end + 1` would leave the position space (`base < u64::MAX`).
    Exhausted,
    /// A fence result for a head that is not hot: a caller bug, never a panic.
    Inconsistent,
}

/// The seal table (§3). Total: every input is a transition or a refusal.
pub fn transition(head: HeadShape, next: NextShape, recovered: Recovered) -> Result<Transition, Refusal>;
```

`Refusal` is not a name the law already exports (`segment.rs` and `acceptance.rs` define `Answer`,
`MemberAnswer`, `Break`, `GenesisStep`, `CasOutcome`, `AfterCas`, `TrimOutcome`, `ClockJump`,
`CommittedVerdict`, `FenceEnd` and `WitnessInliers`). The contract names it as `law::Refusal` and never imports
it by glob.

### 2.2 `logkeeper-contract`

The modules stay private behind the root (R7b). The module order, where each module names only modules before
it (R8b), becomes: `sign`, `identity`, `segment`, `checkpoint`, `basis`, `genesis`, `head`, `error`, `verify`,
`api`, `keys`, `roles`. `roles` is new and comes last, because it names the answer types of `api`. `api` keeps
the answer types and `check_drop`. The `roles` module also defines `feed_via`,
`admit_drop`, `Sealed` and `ResealFailed`. Both result types for seals can carry
a `dyn Writer`.

#### `head` (`contract/src/head.rs`)

```rust
pub const HEAD_TAG: &[u8] = b"logkeeper/head/v21\0";
pub const MAX_HEAD_ANNEX: usize = 256;
/// Most bytes a terminal seal's memo may carry.
pub const MAX_TERMINAL_MEMO: usize = 64;
pub const MAX_SPLIT_SUCCESSORS: usize = 16;

pub enum Head {
    Hot { segment: SegmentId, writer: KeyDigest, genesis: SegmentGenesis },
    Cold { root: Bytes, through: Lsn, chain: Digest32, basis: RootBasis, last_masking: Lsn },
    End {
        end: Lsn,
        root: Option<Bytes>,
        chain: Digest32,
        basis: RootBasis,
        cause: EndCause,          // replaces `successor` and `lost`
        last_masking: Lsn,
    },
}

pub enum EndCause {
    /// A pool move: the successor pool adopts `root` at `end`. `last` is the
    /// fenced final segment of an R88 live move (from `Hot` without a
    /// checkpoint; rootless, the basis the fence's sealed checkpoint): the
    /// adopting pool continues it and reads walk down from it.
    Moved { to: (PoolId, DbId), last: Option<Box<SegmentGenesis>> },
    /// A declared loss. `basis` is `RootBasis::Lost`. `successor` names the
    /// database that continues the history, when there is one.
    Lost { successor: Option<(PoolId, DbId)> },
    /// The terminal seal. `last` is the fenced final segment when the head was
    /// `Hot` (reads walk down from it), `None` when it was `Cold`. `memo` is the
    /// caller's, at most `MAX_TERMINAL_MEMO` bytes, never interpreted.
    Terminal { last: Option<Box<SegmentGenesis>>, memo: Bytes },
    Split { successors: Vec<(DbRef, Digest32)> },
}

pub enum Next {
    /// A new segment, `base = E + 1`, written by the sealer. `checkpoint`
    /// (from `Hot` only) is the handover checkpoint, `through <= E`.
    Hot { checkpoint: Option<Checkpoint> },
    /// `Hot -> Cold`: `through == E`, `chain` the chain at `E`.
    Park { root: Bytes, through: Lsn, chain: Digest32, last_masking: Lsn },
    /// `Cold -> Cold`: folds `leaves` (at least one) onto the cold head's checkpoint.
    Reroot { root: Bytes, through: Lsn, chain: Digest32, leaves: Vec<Digest32>, last_masking: Lsn },
    End(Ending),
}

pub enum Ending {
    /// From `Hot` with a `checkpoint`, it must be exact at `E`; the head's
    /// `root` is the bytes its verification fetched. From `Hot` without one it
    /// is the R88 live move (§3.6): only to `(the sealer's own pool, the same
    /// database)`, another pool of the head's storage domain. From `Cold` it
    /// must be `None`, and the cold root and basis carry over.
    Moved { to: (PoolId, DbId), checkpoint: Option<Checkpoint> },
    /// Only from `Hot`, and only when the fence reaches no quorum. `durable` is
    /// the newest checkpoint, or `None` for the birth basis (Ruling 5).
    Lost { evidence: LossEvidence, durable: Option<Checkpoint>, successor: Option<(PoolId, DbId)> },
    /// TERM-v1.
    Terminal { expected_end: Lsn, memo: Bytes },
    Split { successors: Vec<(DbRef, Digest32)>, expected_end: Lsn },
}
```

`HeadRecord` and `Versioned<T>` carry `annex: Bytes`. The annex follows any encoded head state as
`length u32 ‖ annex bytes`, bounded by `MAX_HEAD_ANNEX`. `HeadRecord::bytes`/`decode` encode the
`End` state (tag byte `3`) as `end u64 ‖ root opt ‖ chain 32 ‖ basis ‖ cause ‖ last_masking u64`.
The cause encoding is:
- `1 ‖ pool str ‖ db u128 ‖ opt(u32 len ‖ genesis)` for `Moved` (the final segment of a live
  move: this database's, its base at or below `end + 1`, `to` the same database in another pool,
  and no root; R88, in `LOG_FORMAT = 22`);
- `2 ‖ opt(pool str ‖ db u128)` for `Lost`;
- `3 ‖ opt(u32 len ‖ genesis) ‖ u16 len ‖ memo` for `Terminal`;
- `4 ‖ u8 count ‖ (db_ref ‖ filter_digest 32)[count]` for `Split`. A `db_ref` is the canonical
  cell and pool strings (each `u8 length ‖ UTF-8 bytes`) followed by the `u128` database id.
  The host supplies each `Digest32` and owns its derivation. The codec writes each digest verbatim.

`decode` refuses (returns `None`) for:
- a memo longer than `MAX_TERMINAL_MEMO`;
- a `last` whose `db` differs from the record's;
- a `last` whose `base > end + 1`;
- a split count over `MAX_SPLIT_SUCCESSORS`, a duplicate or parent identity, or a truncated split;
- any other cause byte. Old head tags and log formats are refused as well.

`Head::End`'s `lost: bool` is gone. The invariant it carried becomes `Head::check_basis`:
a `Lost` cause needs `basis.is_lost()`, else `UnprovenLoss`; a `Lost` basis under another cause is admitted iff
its loss evidence verifies, else `UnprovenLoss` (§4.2).

#### `checkpoint` (`contract/src/checkpoint.rs`)

```rust
/// The root digest of a `Sealed` checkpoint built without a root (a rootless
/// `End`): it names no root object, so only `verify_evidence` applies to it.
pub const NO_ROOT: Digest32 = [0; 32];
```

Today `Log::seal` already writes `[0; 32]` there. This only names it (§9, OQ-8).

#### Outcomes (`contract/src/error.rs`)

```rust
/// A definite refusal: the call changed nothing it was asked to change (§5).
pub enum Refusal {
    Fenced,
    NotWriter,
    NotSilent { remaining_ms: u64 },
    NotInScope,
    Gap { accepted: Lsn },
    Full,
    NotFound,
    Exists,
    FormatUnsupported,
    HeadMoved { current: Box<Versioned<Head>> },
    Ended { current: Box<Versioned<Head>> },
    TailBeyondRoot { end: Lsn },
    RootBeyondTail { end: Lsn },
    UnprovenLoss,
    NotLost,
    StaleRoot { through: Lsn },
    ChainMismatch { chain: Digest32 },
    InvalidFence,
    InvalidBasis,
    ForkParent,
    RootUnavailable,
    Trimmed { base: Lsn },
    NotFenced,
    Needed { through: Lsn },
    Expired,
    TooLarge { max: usize },
    Punctured,
    Busy,
    Corrupted,
    // New:
    /// TERM-v1: the recovered (or parked) end is `actual`, not `expected_end`.
    EndMismatch { actual: Lsn },
    /// No quorum, register or key home answered. A write is definite only
    /// when nothing that could change state was sent.
    Unreachable,
    /// `checkpoint`/`committed_seal`: `through` is not committed yet.
    Uncommitted { commit: Lsn },
    /// The position space is exhausted (`base` would reach `u64::MAX`).
    Exhausted,
    /// A terminal memo exceeds `MAX_TERMINAL_MEMO`.
    MemoTooLarge { len: usize },
    /// R88 (contract 0.7.0): an owner-feed request the owner judged malformed;
    /// deterministic, never retried. Only on single-owner feed paths.
    Malformed,
}

/// A write's failure: definite, or unknown.
pub enum WriteError {
    /// Nothing the call was asked to do took effect (§5 names the test for each).
    Definite(Refusal),
    /// The call may or may not have taken effect. §5 gives the replay rule.
    Unknown(Unknown),
}

/// Diagnostics only: the outcome is unknown whatever the cause.
pub struct Unknown { pub cause: UnknownCause }
pub enum UnknownCause {
    /// An append was sent, no quorum acknowledged it, and a member may hold it.
    Append,
    /// The register put timed out or failed ambiguously, and re-reading did not settle it.
    Register,
    /// An idempotent keeper act (fence, trim, keeper drop) reached no quorum.
    Keepers,
}

pub type ReadResult<T> = Result<T, Refusal>;
pub type WriteResult<T> = Result<T, WriteError>;

impl From<CheckpointError> for Refusal { /* maps checkpoint verification failures */ }
impl From<Refusal> for WriteError { fn from(r: Refusal) -> Self { WriteError::Definite(r) } }
```

`Display` has a custom message for `Refusal::NotLost`.

#### `verify` (`contract/src/verify.rs`): shapes and replay

```rust
impl Head {
    /// The law's view of this head.
    pub fn shape(&self) -> law::HeadShape;
    /// `Some(kind)` for an `End` head.
    pub fn end_kind(&self) -> Option<law::EndKind>;
}

impl Next {
    /// The law's view of `next` against `head`. It computes the following:
    /// - `evidence_covers` is `LossEvidence::covers` over a hot head's members
    ///   (`false` for any other head);
    /// - `fold_matches` is `chain_fold_leaves(cold chain, leaves) == chain`
    ///   (`false` for a non-cold head);
    /// - the checkpoint cuts are `(cp.through, cp.chain)`.
    /// It verifies nothing: §4.1 step 4 verifies every checkpoint before this is called.
    pub fn shape(&self, head: &Head) -> law::NextShape;
}

impl Ending {
    /// Whether `head` already records this ending: the replay test after an
    /// `Unknown` seal (§5.3). `Terminal`: `End { cause: Terminal { memo }, end }`
    /// with `end == expected_end` and the same memo. `Moved`: `End { cause:
    /// Moved { to } }` with the same `to`. `Lost`: `End { cause: Lost {
    /// successor } }` with the same successor.
    pub fn settled_by(&self, head: &Head) -> bool;
}

impl Refusal {
    /// The contract refusal for a law refusal:
    /// - `Ended { .. }` becomes `Ended { current }`;
    /// - `ChainMismatch` carries `chain`, the chain the seal compared against
    ///   (the recovered chain at `E` for `Park` and `Moved`, the fold for `Reroot`);
    /// - positions become `Lsn`;
    /// - `Inconsistent` becomes `Corrupted`.
    pub fn from_law(refusal: law::Refusal, current: &Versioned<Head>, chain: Digest32) -> Refusal;
}
```

`Head::check_basis` and `RootBasis::fold` stay. `fold`'s refusals keep their order (§3.3) and are what the law
encodes.

#### `api` (`contract/src/api.rs`)

`Query`, `Answer`, `Page`, `TimeWitness`, `SignedWitness`, `MAX_WITNESS_STEP`, `Witnessed`, `Appended`,
`Fresh`, `Feed` and `BoxFuture` are unchanged, except that `Witnessed::check` returns
`ReadResult<TimeWitness>`. `check_drop` stays here and returns `ReadResult<()>`.

`RecoveryBound { through: Lsn, seal: BatchSeal }` gives the inclusive cut on the quorum-verified held chain
after equivocation. `seal` is the supplied held seal at `through`.

#### `roles` (`contract/src/roles.rs`, new): seal results and log helpers

```rust
/// What a seal installed.
pub enum Sealed {
    /// `Next::Hot`: the head, and the only capability to write its segment.
    Hot { head: Versioned<Head>, writer: Box<dyn Writer> },
    /// Every other `Next`.
    Settled(Versioned<Head>),
}

/// A failed `Writer::reseal`. `writer` is returned only when the refusal was
/// decided before any fence request was sent, so the segment is still writable.
pub struct ResealFailed { pub error: WriteError, pub writer: Option<Box<dyn Writer>> }

pub async fn feed_via(heads: &(impl HeadReads + ?Sized), segments: &(impl SegmentReads + ?Sized),
                      db: &DbRef, from: Lsn, max: usize) -> ReadResult<Feed>;
pub async fn admit_drop(heads: &(impl HeadReads + ?Sized), segments: &(impl SegmentReads + ?Sized),
                        segment: &SegmentRef, coverage: &Checkpoint,
                        verifier: &dyn IdentityVerifier, fetch: &dyn RootFetch) -> ReadResult<()>;
```

`feed_via` gains the terminal case (§4.4).

#### `roles`, continued: the role traits

The role traits are object-safe. RTDB holds `Arc<dyn …>` logs (§9, OQ-6).

```rust
/// Authority acts on the head register. Each is a write.
pub trait Heads: Send + Sync {
    fn birth<'a>(&'a self, db: &'a DbRef, birth: Birth) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;
    fn seal<'a>(&'a self, db: &'a DbRef, expected: HeadVersion, next: Next)
        -> BoxFuture<'a, WriteResult<Sealed>>;
    fn set_annex<'a>(&'a self, db: &'a DbRef, expected: HeadVersion, annex: Bytes)
        -> BoxFuture<'a, WriteResult<Versioned<Head>>>;
}

/// Database reads that begin at the head register.
pub trait HeadReads: Send + Sync {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>>;
    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>>;
    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Feed>>;
    // The default heads(dbs) reads at most HEADS_CONCURRENCY heads at once.
}

pub trait SegmentReads: Send + Sync {
    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>>;
    fn read<'a>(&'a self, segment: &'a SegmentRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Page>>;
    fn predecessor<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>>;
    fn genesis<'a>(&'a self, segment: SegmentId, members: &'a [Member]) -> BoxFuture<'a, ReadResult<SegmentRef>>;
    fn plain_batch<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<PlainBatch>>;
    fn recovery_bound<'a>(&'a self, segment: &'a SegmentRef, held: &'a BatchSeal)
        -> BoxFuture<'a, ReadResult<RecoveryBound>>;
    // Also latest_seal, seals_after and seal_holding (HEADS-v1).
}

/// Pool seal advances routed to the owners of a feed-key shard.
pub trait PoolFeed: Send + Sync {
    fn advances<'a>(&'a self, stream: &'a AdvanceStream, owners: &'a [KeeperId],
                    cursor: Option<&'a OwnerCursor>, interval: &'a FeedKeyRange,
                    limit: usize) -> BoxFuture<'a, ReadResult<OwnerPage>>;
    fn advance_position<'a>(&'a self, stream: &'a AdvanceStream,
                            owners: &'a [KeeperId]) -> BoxFuture<'a, ReadResult<OwnerCursor>>;
    // Held at cursor.owner until its tail passes cursor or the range closes
    // (Advanced { tail }), or Elapsed at bound. SCALE-v1 "Held tail read".
    fn await_advance<'a>(&'a self, view: u64, cursor: &'a OwnerCursor,
                         bound: Duration) -> BoxFuture<'a, ReadResult<HeldAdvance>>;
}

/// The capability to write one segment, returned only by `Heads::seal(Next::Hot)`
/// and `Writer::reseal`. Not `Clone`, not `Copy`. Dropping it zeroizes its
/// signer, its data key `K_S` and the signers of its own sealed predecessors,
/// and stops its beacons. Dropping it does not fence the segment. Holding it
/// never implies liveness: any member may have fenced the segment, and only an
/// `append` or `needs_reseal` tells.
pub trait Writer: Send + Sync {
    fn segment(&self) -> &SegmentRef;
    /// §5.4: claims `[at, at + records.len())` and queues the sealed batch, in one ordered step,
    /// with each record's caller-supplied `plain_commit`. Definite refusals claim nothing.
    fn send(&self, at: Lsn, records: Vec<Record>) -> WriteResult<Pending>;
    /// §5.4: resolves once `send` would not refuse `Busy` (default: always ready).
    fn ready(&self) -> BoxFuture<'_, ()>;
    /// SPEC §3.3, unchanged except that `segment` is this writer's.
    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint>;
    /// SPEC §3.3 "Capturing a cut's evidence", for this writer's segment.
    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal>;
    /// A member fenced, expired or degraded the segment, or `D_seg` or `2^30` was reached.
    fn needs_reseal(&self) -> bool;
    /// Self-seal onto a fresh segment and `K_S`, consuming this writer.
    fn reseal(self: Box<Self>, checkpoint: Option<Checkpoint>)
        -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>>;
}

/// Keeper-side hygiene and fencing. Each is idempotent.
pub trait Maintenance: Send + Sync {
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>>;
    fn trim<'a>(&'a self, segment: &'a SegmentRef, coverage: &'a Checkpoint) -> BoxFuture<'a, WriteResult<()>>;
    fn drop_segment<'a>(&'a self, segment: &'a SegmentRef, coverage: &'a Checkpoint) -> BoxFuture<'a, WriteResult<()>>;
}

/// Keeper-witnessed time. Writes nothing.
pub trait Clock: Send + Sync {
    fn witness<'a>(&'a self, scope: &'a Scope, nonce: [u8; 32]) -> BoxFuture<'a, ReadResult<Witnessed>>;
}
```

`Head::Cold(ColdImage { root, cut: Cut { through, chain, last_masking }, basis })` carries
the same image as `Birth { image, feed_key, after }`. Birth publishes the head at `after + 1`
with an empty annex. `Birth::empty(db.db, root)` supplies the database-ID feed key, empty cut
and version zero. For a pool move, carry the original feed key and source version.
A recovered fence carries `FenceRecovery { cut, seal, certificate }`.
`FenceCertificate::{admits, admits_for}` take `Admit::Fenced` for ordinary evidence or
`Admit::Lost` for a declared loss. The canonical head register and certificate encodings
retain their field order.

The role traits group the methods by operation.

| Method | Role |
| --- | --- |
| `head`, `heads`, `fresh`, `feed` | `HeadReads` |
| `query`, `read`, `predecessor`, `genesis`, `latest_seal`, `seals_after`, `seal_holding`, `plain_batch` | `SegmentReads` |
| `advances(stream, owners, cursor, interval, limit)` | `PoolFeed`. Returns verified seal evidence and an exclusive owner cursor for the selected interval, or `CursorExpired { floor }` after owner agreement. See [SCALE-v1](SCALE-v1.md#pool-change-feed-keeper-side). |
| `recovery_bound(segment, held)` | `SegmentReads` (EQUIV-RECOVER). Returns the inclusive cut through the quorum-verified held seal. Invalid or conflicting chains refuse `Corrupted`. See [HEADS-v1](HEADS-v1.md#recovery-bound-after-equivocation). |
| `birth`, `seal` | `Heads` |
| `set_annex(db, expected, annex)` | `Heads`. CASes up to `MAX_HEAD_ANNEX` host-owned bytes on Hot or Cold, preserving the head state. The register version advances. See [Head annex](HEADS-v1.md#head-annex). |
| `append`, `checkpoint`, `committed_seal`, `needs_reseal`, `reseal` | `Writer` (the segment argument is gone) |
| `fence`, `trim`, `drop_segment` | `Maintenance` |
| `witness` | `Clock` |

In `LOG_FORMAT = 22`, `SegmentGenesis` and `SegmentHeader` encode the storage domain (R88) and
then the feed key immediately after the database reference, each as a u8 length followed by the
bytes; `HeadRecord` encodes the feed key there. Older formats are refused. Segment IDs use
`logkeeper/segment/v22\0`, head records use
`logkeeper/head/v21\0`, and inclusion proofs use `logkeeper/proof/v20\0`.

| Boundary | Plaintext commitment contract |
|---|---|
| `Writer::send` | Each `Record` carries a mandatory `plain_commit: Digest32`. Construct it with `Record::plain(bytes, plain_commit)` or `Record::masking(bytes, plain_commit)`. Callers own salts, semantics and the check that decrypted evidence opens the commitment. |
| `BatchSeal` | `plain_root: Digest32` is signed in `logkeeper/batch/v3\0`. The 184-byte encoding places the root after `chain`. A re-signature preserves the root. |
| `SegmentReads::plain_batch` | Required on wrappers. Returns `PlainBatch { seal, commits }` for the committed batch holding the position, including after ciphertext trim. Neither this read nor offline verification fetches `K_S`. |
| Verification | `PlainBatch::path(at) -> Option<PlainCommitmentPath>` and `BatchSeal::verifies_plain_commitment(&SegmentHeader, at, &Digest32, &PlainCommitmentPath) -> bool`. The authorized genesis supplies the writer’s public signing key. |
| Structural refusal | `Refusal::Equivocated { held: None, sent }` when the signed root disagrees with the stored commitments. A seal plus a mismatch is a writer-fault incident. Two verifying seals are required for H7 evidence. |
| Fence-only end | A FenceBacked cut carries no writer-signed plaintext root. |

See [HEADS-v1](HEADS-v1.md#plaintext-commitments) for the hash domains, signed span rules, retention and custody.

`Box<dyn Writer>` cannot be cloned, because `dyn Writer` does not implement `Clone`. A `compile_fail` doctest
on `Writer` pins this:

```rust,compile_fail
fn twice(w: Box<dyn logkeeper_contract::Writer>) -> (Box<dyn logkeeper_contract::Writer>, Box<dyn logkeeper_contract::Writer>) {
    (w.clone(), w)
}
```

### 2.3 `logkeeper` (client): `src/log/` and `src/writer.rs`

```rust
// src/log/mod.rs
impl Log {
    #[allow(clippy::too_many_arguments)]
    pub fn new(port: Arc<dyn KeeperPort>, registers: Arc<dyn RegisterStore>,
               segment_keys: Arc<dyn SegmentKeys>, keepers: KeeperSet, cell: CellId, pool: PoolId,
               config: LogConfig, verifier: Arc<dyn IdentityVerifier>,
               roots: Arc<dyn RootFetch>) -> Result<Self, String>;
}
impl Heads for Log { .. }  impl HeadReads for Log { .. }  impl SegmentReads for Log { .. }  impl Maintenance for Log { .. }  impl Clock for Log { .. }

// src/node.rs (feature `stream`)
enum Discovery {
    Static,
    Hints { zones: Vec<Zone>, buckets: NonZeroUsize },
}
enum ConnectedLog {
    Static(Log),
    Hints { log: Log, directory: KeeperDirectory },
}
impl NodeConfig {
    pub fn connect_with(&self, identity: NodeIdentity, registers: Arc<dyn RegisterStore>,
                        segment_keys: Arc<dyn SegmentKeys>,
                        addresses: Arc<dyn logkeeper_net::Discovery>, roots: Arc<dyn RootFetch>)
        -> io::Result<Log>;
    pub async fn connect(&self, roots: Arc<dyn RootFetch>) -> io::Result<ConnectedLog>;
}

// src/writer.rs (private)
enum Lifecycle {
    Live(Secrets),
    Degraded(Secrets),
    Broken(Refusal, Secrets),
    Released,
}
// WriterCore owns append, beacon, checkpoint and commitment handling.
// WriterHandle implements Writer and uses SegmentIo for node effects.
```

Append requires a live writer. Degradation still permits beacons. A broken writer retains
its keys for checkpoint evidence until its handle is released. Fence evidence continues
to refuse subsequent appends even after the roll deadline. Release drops the keys and
cancels the lanes and beacons.

The client composes `HeadAuthority` for the register and its CAS, `SegmentReader`
for keeper reads and segment-local state, and `WitnessClock` for the reusable interval.
The latter two share the configured keeper transport and directory view. The segment reader
owns one local map of `Writing(Weak<WriterCore>)`, `Fenced(Lsn)`, or `Orphan { db, base }`.
The fence-end cache admits only durably retired epochs and evicts its oldest entry at
4096 ends. Dropping a segment forgets its cached end. Every append checks its segment ID
against the current Hot head before sending. Readers rediscover evicted evidence from
the durable head and its reachable predecessors. Orphan collection uses the database's listed key IDs for local lookups.

The client's public surface gains no concrete writer type: callers hold `Box<dyn Writer>`.

### 2.4 `logkeeper-testkit`

- `MemoryLog` implements `Heads`, `HeadReads`, `SegmentReads`, `Maintenance` and `Clock`. Its `seal` goes through
  `law::transition`, as `Log::seal` does.
- A private `MemoryWriter` implements `Writer`.
- `MemoryLog::handle(..)` gains `roots: Arc<dyn RootFetch>`.
- `MemoryLogWorld::retained_bytes(&self, db: &DbRef) -> u64`: the sealed record bytes of `db`'s segments not yet
  dropped, the open segment's appends included, from per-segment counters (no record reads). A test-world read, not a role-trait method.
- `conformance::LogHarness` becomes:

```rust
pub trait LogHarness {
    type Log: Heads + HeadReads + SegmentReads + Maintenance + Clock + 'static;
    fn node(&self, n: u8) -> Self::Log { self.node_with(n, Arc::new(NoRoots)) }
    fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> Self::Log;
    fn outsider(&self) -> Self::Log;
    fn db(&self, n: u128) -> DbRef;
    fn quiet(&self) -> Duration;
    fn key(&self, n: u8) -> [u8; 32];
    fn verifier(&self) -> Arc<dyn IdentityVerifier>;
}
```

`log_history::VERSION` is 20. Exported next kinds include `"split"`.

### 2.5 `logkeeper-contract::sign`: zeroizing `Signer` (§9, OQ-5)

```rust
/// A private Ed25519 key, zeroized on drop.
pub struct Signer(ed25519_dalek::SigningKey);            // was ring::signature::Ed25519KeyPair
impl Signer {
    pub fn from_seed(seed: &[u8; 32]) -> Self;
    pub fn from_pkcs8(pkcs8: &[u8]) -> Option<Self>;       // via ed25519_dalek::pkcs8 (feature "pkcs8")
    pub fn generate() -> Self;                             // no longer returns the PKCS#8 bytes
    pub fn public_key(&self) -> [u8; 32];
    pub fn sign(&self, kind: SignKind, bytes: &[u8]) -> [u8; 64];
}
```

The dependency is `ed25519-dalek = { version = "2", default-features = false, features = ["std", "zeroize",
"pkcs8", "rand_core"] }`, and `SigningKey` is `ZeroizeOnDrop`. `verify_signature` stays on `ring`: Ed25519
signatures are standard, so this changes no bytes on the wire or at rest. `Signer::generate`'s callers
(`Log::prepare`, testkit) drop the unused `_` PKCS#8 binding.

### 2.6 `logkeeper-history`, `logkeeper-keeper`, `logkeeper-proto`, `logkeeper-server`

- `history`: `InclusionProof` anchoring (`InclusionProof::resolve_anchor`) treats `Head::End { cause: EndCause::Terminal { last:
  Some(g), .. }, end, .. }` as a segment anchor. It walks from `g` (capped at `end`) exactly as from
  `Head::Hot { genesis: g }`. A rootless split anchors from its verified sealed checkpoint header. A proof
  of an earlier segment begins its walk with the full genesis matching that header.
- Inherited proofs follow their authenticated `walk` through successive forks. The verified initial anchor
  can supply the first fork. Each subsequent fork needs a checkpoint-to-genesis walk with matching
  predecessor links. `verify_with` allows `2 + 2 * walk.len() + steps.len()` root fetches, using the
  proof's encoded item counts, and returns `ProofError::RootFetchBudget` before issuing any excess fetch.
  `ProofError::ForkParent` covers a parent checkpoint mismatch.
- Keeper fence and repair requests follow §4.5. Segment wire version `0xDB` and proof tag v20 require
  log format 22. Keeper WAL generations use `LKSEGW27` and event version `0xE6`.
  Checkpoints use `LKCUT017`, `LKSLOT08`, `LKADV003` and `LKAFLO01`.

---

`logkeeper-keeper` composes `Segments` for the slot state machine, `AdvanceFeed`
for the durable advance index and `WitnessSigner` for the independently durable
clock. Construct the store with a `KeeperIdentity`. See the crate-graph RTDB delta
for the constructor and direct dispatch signatures.


## 3. The transition table (`law::transition`)

Inputs are `head × next × recovered`; outputs are a `Transition` or a `law::Refusal`. "—" means any value. Rows
are evaluated top to bottom within a head, and the first matching row wins. See §6 for the Verus
obligations and `HEAD-ANNEX-transition` in [PROOF-TASKS](PROOF-TASKS.md) for the new rows.

### 3.1 `End { kind, end }` head

| next | recovered | result |
| --- | --- | --- |
| — | — | `Err(Ended { kind })`: terminal for every cause. A **wake** (`Hot`) of a `Terminal` end is refused here |

### 3.2 `Hot` head

| next | recovered | result |
| --- | --- | --- |
| `SetAnnex` | `NotRun` | `Ok(KeepHead)` |
| `SetAnnex` | `Fenced(_)` or `NoQuorum` | `Err(Inconsistent)` |
| `Reroot{..}` | — | `Err(InvalidBasis)`: re-root is Cold→Cold |
| `End(Lost{evidence_covers: false})` | — | `Err(UnprovenLoss)` |
| any other | `NotRun` | `Ok(Fence)` |
| `End(Lost{evidence_covers: true})` | `NoQuorum` | `Ok(DeclareLoss)` |
| any other | `NoQuorum` | `Err(Unreachable)` |
| `End(Lost{..})` | `Fenced(_)` | `Err(NotLost)` |
| `Hot{handover: Some(t)}`, `t > E` | `Fenced(E, _)` | `Err(InvalidBasis)` |
| `Hot{..}`, `E >= u64::MAX - 1` | `Fenced(E, _)` | `Err(Exhausted)` |
| `Hot{..}` | `Fenced(E, _)` | `Ok(Install { base: E + 1 })` |
| `Park{cut: (t, c)}`, `t < E` | `Fenced(E, _)` | `Err(TailBeyondRoot { end: E })` |
| `Park{cut: (t, c)}`, `t > E` | `Fenced(E, _)` | `Err(RootBeyondTail { end: E })` |
| `Park{cut: (E, c)}`, `c != chain_E` | `Fenced(E, chain_E)` | `Err(ChainMismatch)` |
| `Park{cut: (E, chain_E)}` | `Fenced(E, chain_E)` | `Ok(Park { through: E })` |
| `End(Moved{checkpoint: Some((t, c))})`, `t < E` | `Fenced(E, _)` | `Err(TailBeyondRoot { end: E })` |
| `End(Moved{checkpoint: Some((t, c))})`, `t > E` | `Fenced(E, _)` | `Err(RootBeyondTail { end: E })` |
| `End(Moved{checkpoint: Some((E, c))})`, `c != chain_E` | `Fenced(E, chain_E)` | `Err(ChainMismatch)` |
| `End(Moved{checkpoint: Some((E, chain_E))})` | `Fenced(E, chain_E)` | `Ok(End { kind: Moved, end: E })` |
| `End(Moved{checkpoint: None})` | `Fenced(E, _)` | `Ok(End { kind: Moved, end: E })`: the R88 live move (§3.6) |
| `End(Terminal{expected_end: x})`, `x != E` | `Fenced(E, _)` | `Err(EndMismatch { actual: E })` |
| `End(Terminal{expected_end: E})` | `Fenced(E, _)` | `Ok(End { kind: Terminal, end: E })` |
| `End(Split{expected_end: x})`, `x != E` | `Fenced(E, _)` | `Err(EndMismatch { actual: E })` |
| `End(Split{expected_end: E})` | `Fenced(E, _)` | `Ok(End { kind: Split, end: E })` |

`Reroot` × `Fenced` is unreachable after the first row, but the function still answers it
(`Err(InvalidBasis)`); totality is proved, not assumed.

### 3.3 `Cold { through: T, checkpointed }` head

| next | recovered | result |
| --- | --- | --- |
| — | `Fenced(_)` or `NoQuorum` | `Err(Inconsistent)`: a cold head has no segment to fence |
| `SetAnnex` | `NotRun` | `Ok(KeepHead)` |
| `Hot{handover: Some(_)}` | `NotRun` | `Err(InvalidBasis)`: a handover checkpoint is from Hot only |
| `Hot{handover: None}`, `T >= u64::MAX - 1` | `NotRun` | `Err(Exhausted)` |
| `Hot{handover: None}` | `NotRun` | `Ok(Install { base: T + 1 })`: **wake** |
| `Park{..}` | `NotRun` | `Err(InvalidBasis)`: park is Hot→Cold |
| `Reroot{through: t}`, `t <= T` | `NotRun` | `Err(StaleRoot { through: T })` |
| `Reroot{through: t, leaves: n}`, `n != t - T` | `NotRun` | `Err(InvalidBasis)` |
| `Reroot{fold_matches: false}` | `NotRun` | `Err(ChainMismatch)` |
| `Reroot{..}`, `!checkpointed` | `NotRun` | `Err(InvalidBasis)` |
| `Reroot{through: t}` | `NotRun` | `Ok(Reroot { through: t })` |
| `End(Moved{checkpoint: Some(_)})` | `NotRun` | `Err(InvalidBasis)`: the cold root carries over |
| `End(Moved{checkpoint: None})` | `NotRun` | `Ok(End { kind: Moved, end: T })` |
| `End(Lost{..})` | `NotRun` | `Err(UnprovenLoss)`: a cold head has nothing to lose |
| `End(Terminal{expected_end: x})`, `x != T` | `NotRun` | `Err(EndMismatch { actual: T })` |
| `End(Terminal{expected_end: T})` | `NotRun` | `Ok(End { kind: Terminal, end: T })` |
| `End(Split{expected_end: x})`, `x != T` | `NotRun` | `Err(EndMismatch { actual: T })` |
| `End(Split{expected_end: T})` | `NotRun` | `Ok(End { kind: Split, end: T })` |

The `Reroot` rows keep `RootBasis::fold`'s order (`StaleRoot`, count, chain, basis).

### 3.4 What changes against today

- **Order.** Refusals that do not depend on `E` are decided before the fence:
  - `Hot` × `Reroot`;
  - `Hot` × `Lost` without covering evidence.

  Today the first fences and then refuses (§9, OQ-12).
- **Moved from Hot** with a checkpoint needs it at `E`. Without one it is the R88 live move
  (§3.6), which fences like any other ending (it was refused before the fence until R88).
- **Terminal** is new: from `Hot` it fences; from `Cold` it is exact on `through`.
- **`Exhausted`** replaces an unchecked `end.0 + 1` (`Log::prepare`: `base: Lsn(end.0 + 1)`).

### 3.5 Lean mapping

The Lean head model (`verification/lean/Logkeeper/Ideal/System.lean`, `Step`) has
`Head = hot | cold | done | moved` and `Next = hot | cold | done | moved`. The model's `done` stands for both
`Lost` and `Terminal`.

| `law::transition` result | Lean `Step` |
| --- | --- |
| `Hot` × `Hot` × `Fenced` → `Install` | `Step.sealTo` with `Next.hot S'` (`NextOk`: `base = E + 1`, chain at `E`) |
| `Hot` × `Park` × `Fenced` → `Park` | `Step.sealTo` with `Next.cold root` |
| `Hot` × `End(Moved)` × `Fenced` → `End{Moved}` | `Step.sealTo` with `Next.moved root`; the successor's `Step.adopt` |
| `Hot` × `End(Terminal)` × `Fenced` → `End{Terminal}` | `Step.sealTo` with `Next.done` |
| `Hot` × `End(Lost)` × `NoQuorum` → `DeclareLoss` | `Step.declareLoss` |
| `Cold` × `Hot` × `NotRun` → `Install` (wake) | `Step.wake` |
| `Cold` × `Reroot` → `Reroot` | no `Step`. `Roots.lean`: `reroot_extends`, `reroot_extends_history` |
| `Cold` × `End(Moved{None})` → `End{Moved}` | `Step.endCold` with `Next.moved` carrying the parked root. The successor uses `Step.adopt`. |
| `Cold` × `End(Terminal{expected_end: T})` → `End{Terminal}` at `T = through` | `Step.endCold` with `Next.done T` and the parked root (`terminal_seal_requires_cold`) |
| every `Err(_)` | no `Step`: the state is unchanged |
| `End` × anything → `Ended` | `done` has no successor head step. `moved` permits only the successor's `adopt` as a head step. |

---

### 3.6 R88: live cross-pool move and foreign endings

A database's head may move to another pool of the same cell and storage domain without a flush.
The adopter, a node of pool `q`, calls `Log::take_over(source, expected) -> WriteResult<Sealed>`
for `source` in pool `p` at head version `expected = v`:

1. `seal(source, v, End(Moved { to: (q, db), checkpoint: None }))`: fence the hot segment `S` at
   a quorum (a non-writer waits out `q` of silence), repair, CAS `head/p` from `v` to
   `End { end: E, root: None, chain, basis: Checkpoint(Sealed), cause: Moved { to, last: S } }`
   at `v + 1`.
2. Adopt: re-fence `S` (the same `E` and chain), prepare `S'` in `(q, db)` with `base = E + 1`,
   `predecessor = Segment { S, end E, chain, fence }`, the same domain and feed key, and `K_S'`
   under pool `q`'s KEK expecting `v + 1` (KS-ORPHAN-v1); create `head/q` if absent at `v + 2`,
   `Hot { S' }`, carrying `head/p`'s annex.

The epoch rises strictly across pools (`v < v + 1 < v + 2`). The old writer loses three ways:
keepers refuse its appends (`Fenced`), its CAS on `head/p` loses, and `head/q` is create-only.
After a crash between the steps any node of `q` completes step 2 from `head/p`'s `End` alone
(`expected` is then not consulted). Of two racing adopters one creates `head/q`; the other answers
`Exists`, and its `S'` is fenced unused and its `K_S'` recorded as an orphan.

Who may seal what (client and keepers agree; `Own` and `Domain` verb classes, CONTRACT §2):

| Sealer | Seals admitted |
| --- | --- |
| The head's own pool | every `Next` the law admits, except a live move (`InvalidBasis`) |
| Another pool of the head's cell and domain | `End(Moved { to: (own pool, same db), checkpoint: None })` from `Hot`, `End(Terminal)`, `End(Lost)`; any other `Next` is `NotInScope`; a live move elsewhere is `InvalidBasis` |
| Another domain or cell | nothing (`NotInScope`) |

A foreign head must name the sealer's domain (a hot genesis, final segment or checkpoint segment
header); a head naming none is `NotInScope` to another pool (fail closed). Adopting an `End`
whose final segment is of another domain is `InvalidBasis`. `head()` and feeds read another pool's
database within the domain; a head naming another domain is `NotInScope`.

## 4. TERM-v1 protocol

### 4.1 `seal`, in order (client `Log::seal`; `MemoryLog::seal` follows the same order)

1. **Scope.** `db` outside the handle's `{cell, pool}` → `Definite(NotInScope)`.
2. **Read the head**, strongly consistent. This gives:
   - `None` → `Definite(NotFound)`;
   - a decode failure → `Definite(FormatUnsupported)`;
   - another db → `Definite(Corrupted)`;
   - register `Busy` → `Definite(Busy)`;
   - unreachable → `Definite(Unreachable)`.
3. **Version.** An observed split gives `Definite(Ended { current })` even with a stale version.
   Otherwise `current.version != expected` gives `Definite(HeadMoved { current })`.
4. **Validate the inputs** (contract checks, before any fence):
   - A terminal memo longer than `MAX_TERMINAL_MEMO` → `MemoTooLarge { len }`.
   - A split list over `MAX_SPLIT_SUCCESSORS` → `TooLarge { max }`. A repeated or parent
     database identity → `InvalidBasis`.
   - The handover, moved and durable checkpoints must verify: `same_database`, then `Checkpoint::verify`
     (giving `InvalidBasis`, `InvalidFence`, `RootUnavailable` or `ForkParent`). `verify`'s `FetchedRoot.bytes`
     become the `End.root` of `Moved` and of `Lost` with `durable`.
   - A cold head's `check_basis` (the wake path's existing check).
   - Compute `evidence_covers` and `fold_matches`.
   - Build `head.shape()` and `next.shape(..)`.
5. **`law::transition(shape, next_shape, Recovered::NotRun)`.** An `Err(r)` returns
   `Definite(Refusal::from_law(r, &current, chain))`. A result other than `Fence` is final: go to 8.
6. **Fence** (Hot only):
   - If this process holds a writer for the head's segment, mark its core `Fenced`.
   - `fence_recover(segment)`: `Fence` to all members, recover `E` and the chain at `E`, and re-replicate the
     tail to a quorum (K5).
   - `NotSilent`, `NotInScope` and `Corrupted` from the fence return `Definite(..)` at once.
   - A quorum gives `Recovered::Fenced(Cut { E, chain_E })`; no quorum gives `Recovered::NoQuorum`.
7. **`law::transition(shape, next_shape, recovered)`**: map an `Err` as in step 5.
8. **Carry out the transition**, with no further decision:
   - `Install { base }`:
     1. `prepare` (fresh `K_S` and writer key; `Full`, `NotInScope` or `Unreachable` from genesis are
        definite);
     2. `admit` against the old segment;
     3. CAS `Hot`.
   - `Park { through }`: CAS `Cold { basis: Checkpoint(Sealed(fence cert, root_digest(root))) }`, with
     `last_masking = max(given, recovered).min(through)` as today.
   - `Reroot { through }`: CAS `Cold { basis: RootBasis::fold(..)? }`.
   - `End { kind, end }`: build the `End` head (§4.2) and CAS it.
   - `DeclareLoss`: resolve the durable point (`durable`, else `birth_durable_point`), then CAS
     `End { cause: Lost { successor }, basis: Lost { durable, evidence } }`.
9. **CAS** from `expected` (`If-Match`), copying the annex from the observation used for this attempt:
   - `Won`: if `Install`, return `Sealed::Hot { head, writer }`, else `Sealed::Settled(head)`.
   - `Lost`: re-read. If only the annex changed, retry from the newer version with its annex. Otherwise
     return `Definite(Ended { current })` for a settled split or `Definite(HeadMoved { current })`.
   - `Ambiguous`, settled by the nonce re-read: as `Won` or `Lost`.
   - `Ambiguous` and still unsettled: `Unknown(Register)`, with the prepared segment recorded as an orphan, never
     installed.
10. **After a won CAS over a Hot head**, the old segment's recovered end goes into `Inner::ends`. A process that
    held that segment's writer core removes it from `writers`; the core's handle, if alive, now refuses
    `Definite(Fenced)` after an ordinary fence. Append checks for a split before sending and gives
    `Definite(Ended { current })` if it finds one.

### 4.2 The terminal `End` head

**From `Hot`**, at the recovered `Cut { E, chain_E }` and recovered masking `m`:

```text
End {
    end: E,
    root: None,
    chain: chain_E,
    basis: RootBasis::Checkpoint(Checkpoint::sealed(last, E, chain_E, NO_ROOT, m, fence_certificate)),
    cause: EndCause::Terminal { last: Some(Box::new(last.genesis)), memo },
    last_masking: m,
}
```

**From `Cold { root, through, chain, basis, last_masking }`**:

```text
End { end: through, root: Some(root), chain, basis, cause: Terminal { last: None, memo }, last_masking }
```

`check_basis` accepts both. The cause is not `Lost`; a cold head's `Lost` basis carries over with its evidence
(below). A `None` root checks the
basis checkpoint's evidence only (`verify_evidence`), as it does today for rootless ends.

The other ends, for completeness (behaviour as today unless marked):
- **`Moved` from `Hot`** (new):
  - `root: Some(fetched.bytes)`, where `fetched` comes from verifying the given checkpoint `cp`;
  - `basis: Checkpoint(Checkpoint::sealed(last, E, chain_E, cp.root, max(cp.last_masking, m).min(E), cert))`.
- **`Moved` from `Cold`:** the root, basis, chain and `last_masking` carry over, with `end = through`.
- **A `Lost` basis under `Terminal`, `Moved` or `Split`:** the basis is a fact about the database's origin, and
  ending it does not change that, so an `End` of a cold head born after a declared loss carries forward the same
  `RootBasis::Lost` with the same verified loss evidence (no re-base, no wake), and `check_basis` admits it iff
  that evidence verifies, as it did for the cold head (else `UnprovenLoss`).
- **`Lost`:**
  - `basis: Lost { durable, evidence }`;
  - `root` is the `fetched.bytes` of `durable` when there is one, else `None`;
  - `end`, `chain` and `last_masking` come from the durable point, as `birth_durable_point` resolves it today.
  - A checkpoint the walk discovers (`durable: None`) is verified and its root fetched before the CAS, as a
    given one is; only if none is discoverable, or it fails definitely, is the basis `Empty` or the walk's `Fork`.
    Both seals run `check_planned` (`Head::check_basis`) on the planned head before the CAS.

### 4.3 Irrevocability and wake refusal

- `law::transition` refuses every `next` on an `End` head, so `seal` returns `Definite(Ended { current })`.
  Covered by `a_wake_of_a_terminal_head_is_refused_ended`.
- `Writer::reseal` reads the head first. An `End` head gives `Definite(Ended { current })`, with
  `ResealFailed.writer = None`.
- `adopt` is create-only on another register and does not read the source head. Only RTDB adopts, and only
  from `End { cause: Moved { to } }` naming its own pool. That is the existing `adopt_moved` check, now matched
  on `cause`.
- Nothing un-fences a keeper (K2), and nothing rewrites an `End` (the register CAS only moves forward from
  `expected`, and the law gives no transition out of `End`).

### 4.4 Reads, feeds and proofs at the final cut

- `HeadReads::fresh(db)` returns `Fresh::Settled(End head)`. Its cut is `end`.
- `recorded_end(segment)` (client, private) gains a branch for `Head::End { cause: Terminal { last: Some(g) },
  end, .. }`:
  - it inserts `ends[g.id()] = end`;
  - it walks `g`'s `Predecessor::Segment` links exactly as from a `Hot` genesis (at most 64).
- `read(last, from, max)` therefore answers `committed = end`, `sealed = true`. It never returns a record above
  `end`, even one that a minority keeper accepted above `E` without a quorum: the existing
  `take_while(at <= committed)` caps it.
- `feed_via` (contract) adds one arm:
  - `Head::End { cause: Terminal { last: Some(g) }, end, .. }` → the segment is `g`, capped at `end`:
    - `from > end` gives `Feed::Records { records: [], committed: end }`;
    - otherwise it walks down from `g` as for `Hot`, and `read` caps at `end`.
  - Every other `End`, `Terminal { last: None }` included, keeps today's arm (`History { through: end }` for
    `from <= end`).
- `predecessor` and `genesis` are unchanged. `genesis` of the final segment never needs keepers, because `last`
  is in the head.
- History proofs: §2.6.
- **Key cache.** Reads fetch `K_S` as for any sealed segment (cached `<= L_KEY`). A terminal seal deletes no
  `K_S`, so reads keep decrypting until `drop_segment`.

### 4.5 Keeper side: the terminal fence and seal, the wire, `Event` and the WAL

- **Fence.** The terminal fence is the ordinary `SegRequest::Fence { segment }`, with the writer's key or an
  in-scope caller after quiet `q` (K2). Each keeper persists `Event::Fenced { segment }` to the WAL before it
  replies `SegReply::State` with `Fencing::Fenced(Some(SignedFenced))`. The quorum's signed replies are the
  `FenceCertificate` in the `End` basis.
- **Re-replication.** This is the ordinary `SegRequest::Repair` (K5), which persists `Event::Accepted`.
- **Seal.** There is no keeper-side seal. Terminality is a fact of the head register, the only authority
  (IDEAL §2.2). Keepers keep serving the fenced segment:
  - `Query` → `Fenced(state)`;
  - `Read` and `Describe` as today.
- **Disposal.** Keepers keep the fenced segment's bytes until `SegRequest::Drop`, which `drop_segment` sends
  only after deleting `K_S`. Empty-segment expiry (K6) can tombstone a terminal segment only if it holds no
  record (`accepted == base - 1`), which loses nothing a reader could ask for. A stray minority record above
  `E` stays on its keeper until the drop and is never served (§4.4).
- **Wire and WAL impact: none.**
  - `proto`: `SegRequest`, `SegReply`, `SegRefusal`, `SegState` and `Event` are unchanged; `wire::VERSION`
    stays `0xEF`.
  - `keeper`: the WAL `MAGIC` stays `LKSEGW17`, and `Segments::decide`/`step` are unchanged.
- TERM-v1 originally changed only the head register, from v13 to v14. The split cutover is described in
  [Split ending](HEADS-v1.md#split-ending). Unsupported head records are refused `FormatUnsupported`.

### 4.6 Disposal happens only on Drop

- **The seal disposes of nothing.** A terminal seal deletes no `K_S` and drops no keeper bytes. Its CAS is not
  an `Install`, so `law::after_cas` runs no orphan sweep. Nothing else (no root, no hint) is disposed of either.
- **The database's disposal is `Maintenance::drop_segment(segment, coverage)`**, under the IDEAL §0.1 law:
  `coverage.through >= E(S)`, verified. RTDB calls it when it drops the database, through its existing
  disposal marker.
- **Covering the final segment of a rootless terminal end.** Its basis checkpoint names `NO_ROOT`, so its own
  checkpoint cannot cover it. The dropper flushes a root at `E` and builds
  `Checkpoint { root: root_digest(root), ..basis_checkpoint.clone() }`. The `Sealed` evidence binds `(E, chain)`,
  not the root, so this verifies (§9, OQ-8).
- **The writer's keys are disposed of only when its `Box<dyn Writer>` drops** (`WriterHandle::drop`).

---

## 5. Refusal and outcome classification

The table maps the 30 pre-cutover variants to API-v1 outcomes in `contract/src/error.rs`. The classes describe what a caller can infer.

- **D** (Definite): nothing the call was asked to change changed. For an append, no keeper holds the batch.
  For a seal, create or adopt, the head is unchanged and no writer was installed.
- **U** (Unknown): the call may have taken effect.
- **C** (Caller-bug): definite, delivered as `Definite(..)`, but a correct caller never sees it. RTDB maps it to
  a fault.
- **R** (Not-a-write): returned by a read only.

A seal that fenced and then refused (`NotLost`, `EndMismatch`, `TailBeyondRoot`, …) is still **D**: the head is
unchanged. The fence is a liveness side effect, so the segment's writer must reseal. Each "nothing happened"
test asserts both the refusal and the unchanged head version (or that no keeper holds the batch). Names in
*italics* are new tests that the commit in brackets adds. The rest exist today.

### 5.1 The table

| `LogError` variant → API-v1 | APIs that return it | Class | "Nothing happened" test | Unknown replay safety |
| --- | --- | --- | --- | --- |
| `Fenced` → `Fenced` | `Writer::send`: the writer is already broken by a fence, or every member definitely refused and a member or the database's head chain established the fence | D | *`tests/log/append_and_outcome.rs::a_fenced_writer_refuses_definitely_before_sending`* (c5): no keeper's `accepted` moves | — |
| | `Writer::send`: a member answered `Fenced` while another may hold the batch | **U** (was `Fenced`) | *`tests/log/append_and_outcome.rs::a_fenced_reply_with_a_minority_accept_is_unknown`* (c5) | Resolve by `reseal`: the batch landed iff the recovered `E >= last`. Re-append at `E + 1` only if `E < at` (§5.3) |
| | `SegmentReads::read` (fenced, no recorded end) | R | — | — |
| `NotWriter` → `NotWriter` | `Maintenance::trim` (not this node's segment); a keeper's append refusal (internal: degrades) | C | `testkit/src/conformance/log/heads.rs::outsiders_are_refused` | — |
| `NotSilent{remaining_ms}` → same | `Heads::seal` (fence before quiet `q`); `Maintenance::fence` | D | `testkit/src/conformance/log/writer.rs::non_writer_fence_waits_for_silence` (c5 extends it: head version unchanged) | — |
| `NotInScope` → same | every call (`scoped`, before any I/O); a keeper's genesis refusal in `seal` (before the CAS); `Clock::witness` | C | `testkit/src/conformance/log/heads.rs::outsiders_are_refused`; `tests/log/witness.rs::a_witness_needs_a_quorum_of_zones_refuses_other_cells_and_writes_nothing` | — |
| `Gap{accepted}` → same | `Writer::send` (`at != next`, before sending) | C | *`tests/log/append_and_outcome.rs::append_out_of_turn_is_a_gap_and_sends_nothing`* (c5) | — |
| `Full` → same | `Heads::seal` (every genesis candidate refused `Full`; the CAS is never attempted) | D | *`tests/log/genesis.rs::genesis_refused_full_leaves_the_head_unchanged`* (c5) | — |
| `NotFound` → same | `Heads::seal` and `Writer::reseal` (no head) | D | *`testkit/src/conformance/log/heads.rs::seal_of_an_absent_head_writes_nothing`* (c5) | — |
| | `Writer::checkpoint`, `Writer::committed_seal` (not a batch end, outside the chain) | C | `tests/log/checkpoint.rs::checkpoint_covers_a_cut_at_the_end_of_a_sealed_predecessor` | — |
| | `HeadReads::{head, fresh, feed}`, `SegmentReads::{query, genesis}`, key home `NotFound` on read | R | — | — |
| `Exists` → same | `Heads::birth` (create-only put lost) | D | `testkit/src/conformance/log/heads.rs::create_is_create_only` | — |
| `FormatUnsupported` → same | `Heads::seal`, `Writer::reseal` (head decode, before any fence); genesis refusal | D | *`tests/log/seal_and_terminal.rs::a_head_of_another_format_is_refused_before_any_fence`* (c2) | — |
| | `HeadReads::head` | R | `contract/tests/log.rs::head_records_and_five_root_bases_round_trip` | — |
| `Moved{current}` → `HeadMoved{current}` | `Heads::seal` (version check, or CAS lost); `Writer::reseal` | D | `testkit/src/conformance/log/heads.rs::seal_from_a_stale_version_conflicts`; `tests/log/seal_and_terminal.rs::t1_exactly_one_of_two_concurrent_seals_wins_and_the_loser_is_empty` | — |
| `Ended` → `Ended{current}` | `Heads::seal`, `Writer::reseal` (head is `End`) | D | `testkit/src/conformance/log/terminal.rs::end_is_terminal`; *`…::a_wake_of_a_terminal_head_is_refused_ended`* (c2) | — |
| `Ended { current }` (split) | `Heads::seal`, `Writer::{append, reseal}`, `Maintenance::fence` | D | `testkit/src/conformance/log/split.rs::a_hot_split_settles_and_closes_the_source` | Check `Ending::settled_by` for an earlier split attempt. |
| `TailBeyondRoot{end}` → same | `Heads::seal` (`Park` or `Moved` below `E`) | D | `tests/log/seal_and_terminal.rs::park_refuses_a_root_below_the_adopted_tail` | — |
| `RootBeyondTail{end}` → same | `Heads::seal` (`Park` or `Moved` above `E`) | D | `testkit/src/conformance/log/checkpoint.rs::park_requires_through_equal_end` | — |
| `UnprovenLoss` → same | `Heads::seal` (`Lost` without covering evidence, or from a non-Hot head); `Heads::birth` (`check_basis`) | C | `testkit/src/conformance/log/heads.rs::a_declared_loss_needs_evidence` | — |
| `NotLost` → same | `Heads::seal` (`Lost`, and the fence reached a quorum) | D | `testkit/src/conformance/log/heads.rs::a_declared_loss_needs_evidence` (c2 extends it: head version unchanged) | — |
| `StaleRoot{through}` → same | `Heads::seal` (`Reroot`) | D | `testkit/src/conformance/log/checkpoint.rs::cold_reroots_move_strictly_forward_and_collapse` | — |
| `ChainMismatch{chain}` → same | `Heads::seal` (`Park`, `Moved` or `Reroot`) | D | *`testkit/src/conformance/log/checkpoint.rs::park_with_another_chain_is_a_chain_mismatch`* (c2) | — |
| `InvalidFence` → same | `Heads::{seal, adopt}`, `Maintenance::{trim, drop_segment}` (a checkpoint's `BadQuorum`) | C | `contract/tests/log.rs::checkpoint_verify_checks_signature_db_and_fetched_root`; `testkit/src/conformance/log/writer.rs::handover_checkpoints_verify_before_fencing` | — |
| `InvalidBasis` → same | `Heads::{seal, adopt}`, `Maintenance::{trim, drop_segment}`, `Writer::checkpoint` | C | `testkit/src/conformance/log/writer.rs::handover_checkpoints_verify_before_fencing`; `testkit/src/conformance/log/drop.rs::drop_segment_requires_verified_covering_checkpoint` | — |
| `ForkParent` → same | `Heads::{seal (wake), adopt}` (a fork basis's root mismatch) | D | `testkit/src/conformance/log/checkpoint.rs::a_pool_move_and_fork_use_one_checkpoint` | — |
| `RootUnavailable` → same | `Heads::{seal, adopt}`, `Maintenance::{trim, drop_segment}` (root fetch failed; retryable) | D | *`testkit/src/conformance/log/writer.rs::a_handover_whose_root_does_not_fetch_is_refused_before_fencing`* (c2) | — |
| `Trimmed{base}` → same | `SegmentReads::read` (`HeadReads::feed` turns it into `History`) | R | `tests/log/checkpoint.rs::a_trim_below_a_pending_cut_keeps_its_seal_readable` | — |
| `NotFenced` → same | `Maintenance::drop_segment` | D | `testkit/src/conformance/log/drop.rs::drop_segment_requires_verified_covering_checkpoint` | — |
| `Needed{through}` → same | `Maintenance::drop_segment` | D | `tests/log/drop_and_keys.rs::drop_requires_covering_checkpoint_and_deletes_segment_key` | — |
| | `Writer::checkpoint` (a failover predecessor below `E`) | C | `tests/log/checkpoint.rs::after_failover_a_predecessor_cut_below_its_end_is_needed_at_the_end` | — |
| `Expired` → same | `Writer::send` (roll due before sending, or every member definitely refused with an expiry among them) | D | `tests/log/append_and_outcome.rs::a_pre_send_roll_is_expired_and_no_keeper_holds_the_batch`; `tests/log/append_and_outcome.rs::every_member_expiring_is_expired` | — |
| `TooLarge{max}` → same | `Writer::send` (more than `MAX_APPEND_RECORDS`, before sending) | C | *`tests/log/append_and_outcome.rs::an_oversized_batch_is_too_large_and_sends_nothing`* (c5) | — |
| `TooLarge { max }` (split) | `Heads::seal` (list over `MAX_SPLIT_SUCCESSORS`) | D | `testkit/src/conformance/log/split.rs::invalid_split_successors_are_refused_before_any_fence` | — |
| `TooLarge { max: MAX_HEAD_ANNEX }` | `Heads::set_annex` (annex over its bound) | D | `testkit/src/conformance/log/annex.rs::annex_survives_seals_and_keeps_the_writer` | — |
| `HeadMoved { current }`, `Ended { current }` | `Heads::set_annex` (stale version or observed End) | D | `testkit/src/conformance/log/annex.rs::an_annex_write_retries_after_a_seal` and the bound case above | Use the returned open head to reconsider the write. |
| `Unknown(Register)` (annex) | `Heads::set_annex` (an ambiguous CAS whose re-read did not settle it) | U | `tests/log/annex.rs::ambiguous_annex_writes_settle_only_when_the_requested_bytes_are_observed` | Re-read and compare the annex bytes. |
| `InvalidBasis` (split) | `Heads::seal` (duplicate or parent identity) | D | Same split conformance case | — |
| `CursorExpired { floor }` | `PoolFeed::advances` | R | `owner_feed::tests` | Reread the head feed for the queried interval and resume from the returned owner floor. |
| `Punctured` → same | `SegmentReads::read` (`HeadReads::feed` turns it into `History`) | R | `tests/log/drop_and_keys.rs::reading_dropped_segment_after_successor_drop_returns_punctured` | — |
| `Busy` → same | `Heads::*` (register put `409`/`429`/`503`: "nothing happened", `register.rs`; key-home `Busy` at genesis, before the CAS) | D | `tests/log/register.rs::register_throttling_is_busy_and_ambiguity_is_settled` | — |
| | `Writer::send` (§5.4): `pipeline_depth` appends already claimed and undelivered; nothing claimed or sent | D | `tests/log/pipeline.rs::send_refuses_busy_at_the_depth_bound_and_ready_waits_for_room` | `Writer::ready`, then send again |
| | `HeadReads::head` | R | — | — |
| `Unavailable` → **split** | `Writer::send` after sending, no quorum ack, and a member accepted or never answered | **U** | `tests/log/append_and_outcome.rs::a_minority_accept_among_expiries_is_unknown` (renamed from `a_minority_accept_among_expiries_is_unavailable` in c5) | Same as `Fenced`/U: the position `at` is the idempotency key, and `reseal`'s recovered `E` decides exactly |
| | `Writer::send` before sending (the writer is degraded, or payload sealing failed) → `Unreachable` | D | *`tests/log/append_and_outcome.rs::a_degraded_writer_refuses_definitely_before_sending`* (c5) | — |
| | `Heads::seal` (fence or genesis was sent and did not reach quorum) → `Unknown(Keepers)` | **U** | *`tests/log/fence_and_recovery.rs::a_seal_whose_fence_reaches_no_quorum_is_unknown_and_writes_nothing`* (c5) | — |
| | `Heads::{seal, birth}` (CAS `Ambiguous` and the nonce re-read did not settle it) | **U** | *`tests/log/register.rs::an_ambiguous_cas_that_never_settles_is_unknown`* (c5) | `HeadReads::head`: a version still at `expected` makes a retry safe (the CAS admits one winner); a moved head is settled by `Ending::settled_by` or by comparing the head. An unknown `seal(Hot)` never yields a writer, so re-seal `Hot` from the observed version (§5.3) |
| | `Maintenance::{fence, trim, drop_segment}` (no keeper quorum) | **U** | `tests/log/drop_and_keys.rs::drop_segment_fails_closed_when_key_delete_fails_and_retries` | Idempotent: retry. `K_S` tombstones are permanent, fence is monotone (K2), trim is monotone (K6) |
| | `Writer::{checkpoint, committed_seal}` (not yet committed) → `Uncommitted{commit}` | C | `tests/log/checkpoint.rs::a_trim_below_a_pending_cut_keeps_its_seal_readable` (c5 asserts the new variant) | — |
| | `HeadReads`, `SegmentReads`, `Clock::witness` → `Unreachable` | R | `tests/log/witness.rs::a_witness_refuses_when_no_quorum_survives_the_drop` | — |
| `Corrupted` → same | `Heads::seal` (a fence answer inconsistent; `admit`: a successor below a signed commit) | D | `tests/log/genesis.rs::a_successor_below_a_signed_commit_is_refused_by_the_new_writer` | — |
| | `HeadReads::head`, `SegmentReads::read`, `Clock::witness` (a forged answer, a key home corrupt) | R | `tests/log/fence_and_recovery.rs::a_malicious_repairer_cannot_inject_records` | — |
| *(new)* `EndMismatch{actual}` | `Heads::seal` (`Terminal` or `Split`) | D | *`testkit/src/conformance/log/terminal.rs::a_terminal_seal_with_another_end_is_refused_end_mismatch`* (c2) | — |
| *(new)* `MemoTooLarge { len }` | `Heads::seal` (memo over `MAX_TERMINAL_MEMO`, before fencing) | D | `testkit/src/conformance/log/terminal.rs::a_terminal_memo_over_the_limit_is_too_large` | — |
| *(new)* `Exhausted` | `Heads::seal` (`Install` at `u64::MAX`) | D | *`law/src/head.rs::tests::position_space_exhaustion_is_refused_not_overflowed`* (c1) | — |
| *(new, HEADS-v1)* `Equivocated { held, sent }` | `Writer::send`: no quorum acknowledged, every member refused the sent batch, and some refused `Equivocated` (`law::append_equivocation` is `Definite`). Later appends on that writer refuse `Fenced` | D | Every member refused, so no member stored anything of this call: *`testkit/src/conformance/log/writer.rs::a_forged_resign_is_a_definite_equivocation`* (each member refuses, `held.equivocates(&sent)`, then `Fenced`); *`tests/log/append_and_outcome.rs::every_member_equivocating_is_definite_and_later_appends_refuse`* (no member's WAL gains an event from the call). The positions may hold the other key holder's records (HEADS-v1, "Equivocation reaches the writer") | — |
| *(new, HEADS-v1)* `Unknown(Equivocated { held, sent })` | `Writer::send`: no quorum acknowledged, some member refused `Equivocated`, and another accepted or never answered | **U** | None, because the outcome is unknown: the member that accepted may hold the batch. *`tests/log/append_and_outcome.rs::one_member_equivocating_and_one_accepting_is_unknown_equivocated`* asserts that the accepting member holds it | Raise the key-compromise incident from `held`/`sent`, then resolve as `Unknown(Append)`: `reseal`, and the batch landed iff the recovered `E >= last` (§5.3). The old writer only refuses `Fenced` from then on |

The named tests record the basis for each definite refusal. The outcome of a sent
fence or genesis without quorum is unknown even when the head is unchanged.

### 5.2 Append outcome rule (normative, replaces CONTRACT §3 "`Expired`")

An append outcome is **Definite** in exactly two cases:
- it sent nothing (`Ended` for a split, `Gap`, `TooLarge`, a roll due, the writer already broken or degraded,
  a head read failure, or payload sealing failed);
- every member answered a refusal, so none can hold the batch, AND that refusal is `Fenced` or `Expired`: the
  outcome is `Fenced` if any member answered `Fenced`, else `Expired` if any answered `NotFound` or `Expired`.
  A sent batch that every member refused for any other reason is `Unknown` (conservative; design partner,
  2026-12-04). `Unreachable` is definite only when nothing was sent.

Before either case, an `Equivocated` answer is reported: `Definite(Equivocated { held, sent })` if no member
can hold the batch, else `Unknown(Equivocated { held, sent })`. An `Equivocated` member stored nothing, so it is
not one that may hold the batch (`law::append_equivocation`, HEADS-v1 "Equivocation reaches the writer").

In every other failure it is `Unknown(Append)`. The decision is the existing `maybe_held` flag, moved into the
writer laws (`law/src/segment.rs`, beside `break_on`) and Verus-verified in c5:

```rust
pub enum AppendOutcome { Definite(Break), DefiniteUnreachable, Unknown }

/// `sent`: a request went to the members. `any_held`: some member accepted (even
/// short) or never answered. `any_fenced`/`any_expired`: the refusals seen.
/// Called only when no quorum acknowledged.
pub fn append_outcome(sent: bool, any_held: bool, any_fenced: bool, any_expired: bool) -> AppendOutcome;
```

The function returns:
- `!sent` → `DefiniteUnreachable` (the caller substitutes its own pre-send refusal);
- `sent && any_held` → `Unknown`;
- otherwise `Definite(Break::Fenced)` if `any_fenced`, else `Definite(Break::Expired)` if `any_expired`, else
  `Unknown`.

A keeper's `NotFound` after tombstone retirement says that its slot is absent.
On the no-quorum path, the client resolves that response through the database's
head chain as described in [HEADS-v1](HEADS-v1.md#keeper-tombstone-retirement).

### 5.3 Replay after `Unknown`

Several appends of one writer may be `Unknown` at once (§5.4). One reseal settles them all: each batch landed
iff `E >= last`, and by §5.4 the batches that landed are a prefix of the sends.

- **Append.**
  1. Call `Writer::reseal`, which fences and recovers `E`. An ended head returns `Ended` without a writer;
     for a split, use its recorded cut or the retained segment evidence when the append was to a predecessor.
  2. The batch `[at, last]` landed iff `E >= last`. It landed nowhere iff `E < at`. A keeper accepts a batch
     whole and repair moves whole sealed batches, so `at <= E < last` cannot happen.
  3. Append at `E + 1` on the new writer only what did not land.
- **Seal, create and adopt.**
  1. Call `HeadReads::head(db)`. If the version is still `expected`, nothing landed: retry the same call.
     For a seal, also retry at the newer version if `Versioned<Head>::differs_only_by_annex` is true
     against the original same-register observation.
  2. If the head moved and `next` was an `Ending`, `ending.settled_by(&head)` tells whether it was ours.
  3. If `next` was `Hot` and the head is `Hot` with a segment this process did not install, seal `Hot` again
     from the observed version. That fences the orphan, and `K_S` is swept later (W3).
  4. RTDB's `retry_key` maps onto this: a `REPLAY_ONLY` lookup is step 1, then step 2.
- **Annex.** Re-read with `HeadReads::head`. The requested value is settled when the observed head
  carries the requested annex bytes. If the bytes differ, reconsider the write from the new
  observation before retrying. An observed End refuses further annex writes.

### 5.4 Pipelined appends (normative; Bijection S6, RTDB group commit)

One writer may keep several appends in flight. The writer contract:

- **One way to append.** `Writer::send(at, records) -> WriteResult<Pending>` claims `[at, at + n)`, seals the
  payloads and queues the batch, in one step, before it returns. Sends therefore claim positions in call order.
  `Pending` is a `Future<Output = WriteResult<Appended>>` that carries `at()` and `last()` (`at - 1` for an empty
  batch). Dropping a `Pending` does not withdraw its append.
- **Pre-send refusals.** Every refusal from `send` is definite and claims nothing. They are §5.2's pre-send
  refusals:
  - `Gap { accepted }` when `at` is not the next unclaimed position;
  - `TooLarge`, a roll due (`Expired`), a broken or degraded writer, or payload sealing failed;
  - `Busy` at the depth bound.
- **Bounded depth (EG5.1).** At most `LogConfig::pipeline_depth` appends are claimed and undelivered. The default
  is 16, and the bound runs from 1 to 1024 (node config `pipeline_depth`). At the bound, `send` refuses
  `Definite(Busy)` and claims nothing. `Writer::ready()` waits until one is delivered. Nothing queues beyond the
  bound. A caller that wants backpressure runs `ready().await` and then `send`.
- **The head read.** A batch is sent only after a fresh head read names its segment
  (`HeadAuthority::check_writer_epoch`), and that read must have begun after the batch was claimed. One read covers
  every batch claimed before it began. The reads run back to back, one per dispatch round, so they no longer
  serialize appends. If the read refuses (`Fenced` breaks the writer, as before), or the writer is broken or
  released before the round is sent, then every batch of the round and every batch claimed after it fails
  `Definite` with that refusal. Nothing of them left the process. The claim position rewinds to the first of
  them, so a still-live writer accepts a send from there, and a send from the old position is `Gap`.
- **No gap.** Batches go to each member's lane in position order. A lane carries one request at a time, and
  a keeper accepts a batch only at `accepted + 1`, chained onto what it holds (K1, K8). So a member holds batch
  `N + 1` only if it holds `N`, and a quorum holding `N + 1` holds `N`.
- **Prefix-closed commit.** Outcomes are decided front to back and delivered in position order: a `Pending`
  completes only after every earlier one. A batch is committed once a quorum holds it, which an answer to the
  batch or to a later batch shows (accepted `>= last`). The writer's commit advances only over committed
  batches, in order. Committed outcomes therefore form a prefix of the sends.
- **Failure propagation.** A sent batch that no quorum acknowledged is classified by §5.2 once every member has
  answered it. Every such failure breaks the writer. Each later append still in the pipeline then fails without
  waiting for its own answers, as `WriteError::for_later_append` gives:
  - **after a definite failure:** the same `Definite` refusal (`Equivocated` becomes `Fenced`). No member can
    ever hold the earlier batch, so by K1 and K8 none can hold a later one.
  - **after an unknown failure:** `Unknown(Append)` for every later batch that was sent. The earlier batch may
    be held, so a later one may be too. It is never reported definite and never committed, even if a quorum
    later acknowledges it. A later batch that was never sent fails `Definite` with the writer's refusal.
  - **after either:** the writer refuses new sends (`needs_reseal`). The §5.3 reseal settles every one of them
    at the recovered `E`.
- **Fences mid-pipeline.** Batches claimed after the head moved fail `Definite(Fenced)` at their head read,
  before any member sees them. A sent batch that every member refuses `Fenced` is `Definite(Fenced)`, and so is
  every later sent batch. A sent batch that some member may hold is `Unknown` (§5.2), and so is every later sent
  batch.
- **Wire.** Unchanged. Keepers see the same `Append` requests, in position order on each lane.

---

## 6. Verus obligations (`verification/verus/log_rules`)

- **Area.** `area.json` gains `--verify-module head`. The harness `#[path]`-includes `law/src/head.rs` as it
  ships.
- **Laws** (`laws.rs`):
  - `transition_total_and_tabled`: the result for every `(head, next, recovered)` equals §3, written as
    `ensures` clauses on `transition` (one per row).
  - `ended_is_absorbing`: every `End` head gives `Err(Ended)`.
  - `terminal_end_is_exact`: an `Ok(End { kind: Terminal, end })` implies `end == expected_end`, and from
    `Hot` also `recovered == Fenced(Cut { through: end, .. })`.
  - `fence_only_from_hot`: `Ok(Fence)` implies a hot head and `recovered == NotRun`.
  - `loss_only_without_quorum`: `Ok(DeclareLoss)` iff the head is hot, `Lost` covers, and the fence reached
    `NoQuorum`.
  - `install_base_is_end_plus_one`: no overflow; `Install { base }` implies `base < u64::MAX`.
  - `append_outcome_definite_only_if_nothing_held`.
- **Controls.** Each mutation must fail at its declared function:
  - `terminal-wakes`: the `End` arm returns `Install` for `Hot`;
  - `terminal-any-end`: drops the `x != E` test;
  - `loss-after-quorum`: `Fenced` gives `DeclareLoss`;
  - `park-off-the-end`: drops `t > E`;
  - `reroot-stale`: `t <= T` becomes `t < T`;
  - `fence-a-cold-head`: `Cold` with `NotRun` returns `Fence`;
  - `install-overflows`: drops the `Exhausted` row;
  - `append-unknown-as-definite`: ignores `any_held`.
- **Counts.** `min_verified_functions` rises by the new functions and laws (counted at commit time).
- **TRACE.** The rows in TRACE.md map `transition` to the Lean `Step` relation (§3.5).

---

## 7. Commit plan

The commits are atomic and land in this order. Each compiles on its own in principle: every commit changes a
type together with all of its users. The `Verify:` trailers name what each commit runs when it is implemented.
This specification commit itself runs nothing.

**c1. `law: the seal table as one pure function (API-v1 condition 2)`**
- Adds `law/src/head.rs` (§2.1) and `pub mod head; pub use head::*;`. No caller yet.
- Tests (`law/src/head.rs::tests`):
  - `transition_matches_the_api_v1_table` (every row of §3);
  - `every_end_head_refuses_every_next`;
  - `a_terminal_head_refuses_a_wake`;
  - `a_terminal_seal_needs_the_exact_end`;
  - `refusals_that_need_no_end_come_before_the_fence`;
  - `position_space_exhaustion_is_refused_not_overflowed`;
  - `a_fence_result_for_a_cold_head_is_inconsistent`.
- Verus: the laws and controls of §6 for `transition`.
- `Verify: cargo test -p logkeeper-law; python3 verification/verus/run.py log_rules (with controls); python3 verification/verus/check_bindings.py; python3 -I tools/crate-graph/crate-graph endgame --enforce`

**c2. `contract+client+testkit: TERM-v1 head shape; seal through law::transition`**
- `contract`: `EndCause`, `Ending`, `Next::{Park, Reroot, End(Ending)}`, `Next::Hot { checkpoint }`,
  `HEAD_TAG` v14, `MAX_TERMINAL_MEMO`, `NO_ROOT`, `Head::shape`, `Next::shape`, `Ending::settled_by`, and
  `check_basis` on `cause`. `LogError` gains `EndMismatch{actual}` and `Exhausted`; `Moved` becomes
  `HeadMoved`, and `Ended` gains `current`.
- `Log::seal` and `MemoryLog::seal` follow §4.1 and §4.2 (`Unavailable` stays a single variant until c5).
- Every `Next::Cold` and `Head::End { successor, lost }` site in client, testkit, history, tests and
  `src/net.rs` is renamed mechanically. `log_history::VERSION` becomes 15.
- Tests:
  - contract: `head_records_round_trip_every_end_cause`, `an_end_cause_disagreeing_with_its_basis_is_refused`;
  - conformance (both implementations): `a_terminal_seal_from_hot_records_the_final_cut`,
    `a_terminal_seal_from_cold_records_the_parked_cut`, `a_terminal_seal_with_another_end_is_refused_end_mismatch`,
    `a_wake_of_a_terminal_head_is_refused_ended`, `a_terminal_seal_disposes_of_nothing`,
    `a_terminal_memo_over_the_limit_is_too_large`, `a_move_from_hot_needs_a_checkpoint_at_the_end`,
    `park_with_another_chain_is_a_chain_mismatch`, `a_handover_whose_root_does_not_fetch_is_refused_before_fencing`;
  - client: `a_head_of_another_format_is_refused_before_any_fence`;
  - extended: `a_declared_loss_needs_evidence` asserts the head version is unchanged after `NotLost`.
- `Verify: cargo check --workspace --all-targets --all-features; cargo test -p logkeeper-contract -p logkeeper-testkit -p logkeeper-history; cargo test -p logkeeper --all-features --test log --test chaos_log`

**c3. `client+contract+history: reads, feeds and proofs at the final cut`**
- §4.4: `recorded_end`'s terminal branch, `feed_via`'s terminal arm, and `resolve_anchor`'s terminal segment anchor.
- Tests:
  - conformance: `reads_and_feeds_answer_at_the_final_cut`;
  - client: `a_terminal_seal_ignores_a_minority_record_above_the_end`, `a_terminal_log_stays_readable_until_dropped`;
  - history: `a_record_of_a_terminal_log_proves_through_its_last_segment`.
- `Verify: cargo test -p logkeeper-contract -p logkeeper-history -p logkeeper-testkit; cargo test -p logkeeper --all-features --test log`

**c4. `client: RootFetch is a constructor argument; set_root_fetch is gone (API-v1 condition 4)`**
- `Log::new(.., roots)`, `NodeConfig::{log, connect}(.., roots)`, `MemoryLog::handle(.., roots)`,
  `LogHarness::node_with`. Deletes `set_root_fetch` from `LogApi`, `Log` and `MemoryLog`. `Inner::roots`
  becomes `Arc<dyn RootFetch>`.
- Tests: `tests/log/genesis.rs::the_root_fetch_is_fixed_at_construction`; every `set_root_fetch` call site moves into
  its constructor.
- `Verify: cargo check --workspace --all-targets --all-features; cargo test -p logkeeper --all-features; cargo test -p logkeeper-testkit`

**c5. `contract: outcome at the type level, Definite(Refusal) | Unknown (API-v1 condition 5)`**
- `LogError` becomes `Refusal`; `Unavailable` splits into `Refusal::{Unreachable, Uncommitted}` and
  `WriteError::Unknown`.
- Adds `WriteError`, `Unknown`, `UnknownCause`, `ReadResult` and `WriteResult`, and `law::append_outcome` with
  Verus.
- Every `LogApi` method gets the result type of its role (§2.2). The trait itself stays until c7.
- The client maps every site per §5.1. In particular, `append`'s post-send `Fenced` with `maybe_held` becomes
  `Unknown`.
- Tests:
  - the nine new tests §5.1 marks (c5);
  - the two extensions it marks (c5): `non_writer_fence_waits_for_silence` and
    `a_trim_below_a_pending_cut_keeps_its_seal_readable`;
  - the rename `a_minority_accept_among_expiries_is_unknown`;
  - `law/src/segment.rs::tests::append_outcome_is_definite_only_if_nothing_is_held`.
- `Verify: cargo check --workspace --all-targets --all-features; cargo test --workspace --all-features; python3 verification/verus/run.py log_rules`

**c6. `contract: a zeroizing Signer (ed25519-dalek; verification stays on ring)`**
- §2.5. `Signer::generate` returns `Self`.
- Tests:
  - `contract/src/sign.rs::tests::a_dalek_signature_verifies_under_ring_for_every_kind`;
  - `…::a_signer_is_zeroize_on_drop`: a compile-time bound, `fn zod<T: zeroize::ZeroizeOnDrop>() {}` called as
    `zod::<ed25519_dalek::SigningKey>()`;
  - the existing `sign_kinds_have_distinct_contexts_and_never_cross_verify`.
- `Verify: cargo test -p logkeeper-contract; cargo test -p logkeeper --all-features --test log; cargo deny check (new dependency)`

**c7. `contract+client+testkit: role traits and the Writer capability (API-v1 conditions 3 and 4)`**
- Deletes `LogApi` and adds `roles` (§2.2): the five traits, `Sealed` and `ResealFailed`. `feed_via` and
  `admit_drop` move from `api` to `roles`, now over the read roles.
- Client: moves the writer internals into `src/writer.rs` (`WriterCore`, `Secrets`, `WriterHandle`), and makes
  `Inner::writers` a map of `Weak`s.
- Testkit: `MemoryLog` and `MemoryWriter`; `LogHarness::Log: Heads + HeadReads + SegmentReads + Maintenance + Clock`.
- Tests:
  - client: `seal_hot_returns_the_only_writer`, `a_seal_over_a_held_writer_makes_its_appends_definitely_fenced`,
    `a_dropped_writer_zeroizes_its_keys_and_stops_beaconing`, `a_refused_reseal_before_the_fence_returns_the_writer`,
    `a_reseal_of_a_terminal_head_is_ended_and_returns_no_writer`;
  - the contract's `compile_fail` doctest (§2.2);
  - conformance: `fresh_genesis_and_reseal_through_the_api`, rewritten over `Writer::reseal`.
- `Verify: cargo check --workspace --all-targets --all-features; cargo test --workspace --all-features; cargo test --doc -p logkeeper-contract; python3 -I tools/crate-graph/crate-graph endgame --enforce`

**c8. `docs: TERM-v1 and API-v1 are built`**
- Updates CONTRACT.md §1, §5 and §8; SPEC.md §4, §8 and §9 (planned → current); and IMPLEMENTATION.md.
- Flips the TRACE rows from "planned" to their commits.
- `Verify: docs only; nothing to run.`

**c9. `lean: a cold head ends (Step.endCold); done and Terminal are absorbing`**
- Adds `Step.endCold` (`Cold` → `done` or `moved`, at `through`) and the theorem
  `done_has_no_successor_step`. Extends the invariant proofs.
- `Verify: lake build in verification/lean; python3 verification/lean/audit_axioms.py`

c6 depends on nothing and can land any time before c7. c9 depends only on §3.5.

---

## 8. RTDB delta

RTDB mirrors the contract in `rust/crates/logkeeper/src/log.rs` (`rtdb-logkeeper`), adapts it in
`log/logkeeper.rs`, implements it in `log/memory.rs`, and maps errors in `db_log.rs`.

### 8.1 Removed

- `Head::End.successor`, `Head::End.lost`.
- `Next::Cold`.
- `Next::End { root, successor, lost, evidence, durable }`.
- `Next::Hot.writer`.
- `LogError::Unavailable`.
- `LogResult`.
- From the RTDB `Log` trait:
  - `set_root_fetch`;
  - `append(segment, ..)`, `checkpoint(segment, ..)`, `committed_seal(segment, ..)`, `needs_reseal(segment)` and
    `reseal(db, ..)` (all moved to `Writer`).

### 8.2 Renamed

- `LogError` → `Refusal`.
- `LogError::Moved` → `Refusal::HeadMoved`.
- `LogError::Ended` → `Refusal::Ended { current }`.
- `LogResult<T>` → `ReadResult<T>` or `WriteResult<T>`, by the role.

### 8.3 New

- `EndCause`, `Ending`, `Next::{Park, Reroot, End}`.
- `Sealed`, `ResealFailed`, `WriteError`, `Unknown`, `UnknownCause`.
- `Refusal::{EndMismatch, Unreachable, Uncommitted, Exhausted}`.
- `logkeeper_history::ProofError::RootFetchBudget` for exhaustive proof-error matches.
- `MAX_TERMINAL_MEMO`, `NO_ROOT`.
- The traits `Heads`, `HeadReads`, `SegmentReads`, `Writer`, `Maintenance` and `Clock`.

### 8.4 Call sites

| Site | Change |
| --- | --- |
| `multi/src/cell/lifecycle.rs` `end` (drop), `end_unbound` | From `Cold`, use `Next::End(Ending::Terminal { expected_end: through, memo: Bytes::new() })`. Match on `Head::End { cause: EndCause::Terminal { .. }, .. }` and keep the disposal marker. |
| `move_db_out`, `adopt_moved` | `Ending::Moved { to, checkpoint: None }` from the parked head; match on `End { cause: Moved { to }, root: Some(root), .. }` |
| `prepare_loss`, `seal_loss` | `Ending::Lost { evidence, durable: None, successor }`; match on `End { cause: Lost { successor: Some((_, named)) } }` |
| `db/src/multi/log_cell.rs`, `fresh.rs`, `parent_roots.rs` | Pass `storage.parent_roots()` to the constructor. `seal(.., Next::Hot { writer: key, checkpoint })` becomes `Next::Hot { checkpoint }`, and the `Sealed::Hot { writer, .. }` it returns is kept in the seat in place of `(log, segment)`. Appends go through `writer.append(at, records)` |
| `db/src/multi/flush.rs:367` | `seat.log.committed_seal(&seat.segment, head)` becomes `seat.writer.committed_seal(head)` |
| roll logic (`needs_reseal`, `reseal`) | `writer.needs_reseal()`, `writer.reseal(checkpoint)` (consumes; on `ResealFailed { writer: Some(w) }` keep `w`) |
| `logkeeper/src/db_log.rs` `log_error` | Map `Refusal` and `WriteError`: `Definite(Fenced)` → `DbLogError::Fenced`; `Unknown(_)` → `DbLogError::Unavailable` (an outcome-unknown class); `Definite(Unreachable)` → `DbLogError::Unavailable` with "nothing applied"; `HeadMoved` → `DbLogError::Unavailable` as `Moved` is today; `EndMismatch`, `Exhausted`, `Uncommitted` → `DbLogError::Unavailable` |

The RTDB split filter digest integration is listed under [Split ending](HEADS-v1.md#split-ending) and
[the crate graph delta](../CRATE-GRAPH.md#split-ending-delta).

**Pipelined appends (§5.4, contract 0.6.0).** This change breaks every `impl Writer`. An implementation
provides `send(at, records) -> WriteResult<Pending>` and keeps `ready` unless its `send`
can refuse `Busy`. A forwarding writer forwards `send` and
`ready`. A fake that resolves an append at once returns `Pending::new(at, last, Box::pin(async { .. }))`. The
group commit holds each batch's `Pending` and keeps up to `pipeline_depth` in flight: `ready().await`, then
`send(at, records)?`. It handles these refusals:
- `Busy`: nothing was claimed. Wait on `ready` and send again.
- `Gap { accepted }`: nothing was claimed. After a failure nothing of which was sent, it means the position
  rewound to the failed batch's `at`.
- a failed `Pending`: every later one fails too. Each later sent one is `Definite` after a definite failure and
  `Unknown(Append)` after an unknown one. Resolve them all with one reseal (§5.3).

The wire, the formats and `LOG_FORMAT` are unchanged.

### 8.5 What `rtdb.adapter.v1.seal_terminal` maps to

| RTDB (`66a664fca3`) | Logkeeper |
| --- | --- |
| `SealTerminalRequest.database_id` | `db` (`db_ref(cell, pool, DbId(uuid))`) |
| `expected_head: Cut { position, time_micros }` | `Ending::Terminal { expected_end: Lsn(position) }`. RTDB checks `time_micros` against its own recorded time before calling. The seal's `expected` version is the one RTDB read with the head it compared |
| `successor_database_id` (any cell), `capture_digest` | `memo = successor_database_id (16) ‖ capture_digest (32)` (48 bytes ≤ `MAX_TERMINAL_MEMO`). Logkeeper never reads it. RTDB checks the fork itself (`NotForkedAt`) before sealing |
| `retry_key`, `mode = ORDER` | `seal`. On `Unknown`, RTDB's replay is §5.3: re-read the head, then `Ending::settled_by` |
| `mode = REPLAY_ONLY` | `HeadReads::head` only: `End { cause: Terminal { memo } }` with RTDB's memo → `TerminalSealed`; no decision → `no_decision` |
| `TerminalSealed { final }` | `End.end` as `Cut.position` (the time is RTDB's at that position) |
| `Refusal.HeadMoved { head }` | `Definite(EndMismatch { actual })` → `head = Cut { position: actual }`. `Definite(HeadMoved { current })` with `current` not `End` → re-read and re-decide, or `HeadMoved` at `current.recorded()` |
| `Refusal.Terminal { successor_database_id, final }` | `Definite(Ended { current })` or `HeadMoved { current }` with `current = End { cause: Terminal { memo }, end }` and another memo: decode the successor from `memo`, `final = end` |
| `Refusal.NotForkedAt` | RTDB-only (fork edges); Logkeeper is not consulted |
| append, erase, floor change, pin or restore after the seal | Logkeeper: every `seal` is `Ended`, and the old writer's appends are `Definite(Fenced)`. RTDB answers `Refusal.Terminal` |
| "history stays readable" | §4.4 at `end`; disposal only through RTDB's `drop` (§4.6) |

---

## 9. Open questions and recommendations

Each item is either applied in this text or left to the design partner, as marked. This follows the standing
method: recommend, and apply.

- **OQ-1. Variant count.** §5.1 maps the 30 pre-cutover variants to API-v1 outcomes.
- **OQ-2. `Terminal` carries a `memo` (≤ 64 bytes).**
  - *Conflict:* the agreed variant is `Terminal { expected_end }`. But RTDB's proto keeps `successor_database_id`
    (any cell) and `capture_digest` in the decision, and its `Terminal` refusal must name "the decision that
    stands" after the retry key expires. Logkeeper's `(PoolId, DbId)` cannot name another cell.
  - *Recommendation, applied:* an opaque memo, stored in the head and never interpreted.
  - *Alternative:* RTDB keeps the decision in its own storage.
- **OQ-3. `Lost` keeps a successor.**
  - *Conflict:* the agreed variant is `Lost { evidence, durable }`. RTDB's declared-loss flow
    (`lifecycle.rs` `prepare_loss`/`seal_loss`) needs the identity of the loss successor.
  - *Recommendation, applied:* `Lost { evidence, durable, successor }`, and `EndCause::Lost { successor }`.
- **OQ-4. `Next::Hot.writer` is removed.**
  - *Reason:* `seal(Hot)` now returns the capability to the sealer alone, so the field could only ever be the
    sealer's key (`NotWriter` otherwise).
  - *Applied.* The law's `Hot` shape carries no key.
- **OQ-5. "Zeroizes its signer" contradicts `ring`.**
  - *Conflict:* `Signer` wraps `ring::signature::Ed25519KeyPair`, which has no zeroization and keeps its
    expanded secret inside `ring`. `Signer::generate` also returns the PKCS#8 bytes, which `Log::prepare`
    drops unzeroized.
  - *Recommendation, applied in c6:* sign with `ed25519-dalek` (`SigningKey: ZeroizeOnDrop`) and keep `ring`
    for verification. Bytes are unchanged.
  - *Alternative:* keep `ring` and document that only `K_S` is zeroized.
- **OQ-6. The capability is `Box<dyn Writer>`, not an associated type.**
  - *Reason:* RTDB holds `Arc<dyn Log>` over two implementations (`Log` and `MemoryLog`). An associated
    `Heads::Writer` type would make every RTDB holder generic.
  - *Recommendation, applied:* object-safe traits, `reseal(self: Box<Self>)`.
- **OQ-7. A post-send `Fenced` becomes `Unknown` when a member may hold the batch.**
  - *Today:* `append` returns `Fenced` even when another member accepted the batch. A fencer's repair can then
    carry that batch into `E`, so "Fenced" is not definite.
  - *Applied:* the §5.2 rule. RTDB must read `Unknown` as "resolve by reseal", not "not applied".
- **OQ-8. A rootless terminal end.**
  - *Today:* `End` from `Hot` without a root writes a `Sealed` checkpoint whose root digest is `[0; 32]`. It
    cannot be fetch-verified, and so it cannot cover a drop.
  - *Recommendation, applied:* keep it, name it `NO_ROOT`, and let the dropper re-wrap the evidence with a real
    root at `E` (§4.6).
  - *Alternative, not applied:* `Terminal { checkpoint: Option<Checkpoint> }`.
- **OQ-9. Meaning of "Disposal happens only on Drop".**
  - *Read as:*
    1. the terminal seal disposes of nothing; the database's disposal is RTDB's drop, through `drop_segment`;
    2. a writer's keys are disposed of when its handle drops.
  - *Both applied* (§4.6, §2.3).
- **OQ-10. No keeper-side terminal mark.**
  - *Rejected alternative:* `SegRequest::Seal { segment, end }` and `Event::Sealed`. Keepers would refuse
    `Repair` above `E` and report `committed = E` without the head.
  - *Why rejected:* it is a second authority, beside the register, and it needs a WAL bump. Readers already
    cap at the head's `end`.
  - *Recommendation, applied:* none (§4.5).
- **OQ-11. Lean gaps.**
  - The Lean model has no `Cold` → `End` step and no re-root step (re-roots are theorems in `Roots.lean`).
  - *Recommendation:* c9 adds `Step.endCold`. Re-roots stay theorem-level. TRACE records the gap until c9.
- **OQ-12. Refusals that need no `E` now come before the fence.**
  - *Change:* `Hot` × `Reroot`, `Hot` × `Moved` without a checkpoint, and `Hot` × `Lost` without covering
    evidence refuse before fencing. Today the first two fence first, which needlessly breaks the writer.
  - *Applied.*
- **OQ-13. RTDB's database drop maps to `Terminal`, with an empty memo.**
  - *Reason:* RTDB ends a parked database on drop. This is a terminal seal. The disposal state stays RTDB's (its disposal marker).
  - *Applied.*
- **OQ-14. New refusals.**
  - `checkpoint` and `committed_seal` return `Uncommitted { commit }` for a cut beyond the writer's commit.
  - `Exhausted` replaces an unchecked `end + 1`.
  - Both are needed for "no panics" and "every Definite has a test". *Applied.*
