# The Logkeeper ↔ RTDB contract after the cutover

2026-12-03, revision 2 (follows `SPEC.md` revision 3, P1). This is the interface the RTDB adapter (`rtdb-journal-logkeeper`) codes against. It is `journal_contract::next` (`contract/src/next/mod.rs`) with the changes below. It is a hard cutover with no backward compatibility: the legacy `journal_contract::Journal` (`contract/src/lib.rs:202`) and its types are deleted.

This file belongs with `SPEC.md`, which governs it. Each change cites the section of `SPEC.md` that forces it.

## 1. What stays exactly as it is

- **Types:** `StreamId`, `Epoch`, `Lsn`, `Page`, `Mode::{Linearizable, Acknowledged}`, `Tenure::{Writer, Custody}`. `Guard` is deleted (§10).
- **Operations:** `Reader::head`, `Reader::read`, `Journal::create`, `append`, `trim`, with the semantics documented in `contract/src/next/mod.rs:120-176`. `seal` becomes `claim`, and `end` gains `dispose` (§10).
- **Refusal classes:** `Fenced{current, tenure}`, `Active{quiet_ms}`, `Conflict{head}`, `Trimmed{floor}`, `TooLarge{max}`, `Full`, `NotFound`, `Ended{size}`, `Unavailable` (maybe took effect), `Corrupted`.

## 2. A stream is a virtual log

- **`StreamId` names the virtual log.** It is the digest of the log's root genesis (the caller's `GenesisSpec` with the journal, before any ensemble is chosen), and it never changes. It is **not** the first segment's own stream id: a segment id includes its ensemble, which the caller cannot know before I/O (IMPLEMENTATION I1). RTDB must treat it as opaque.
- **Positions are virtual.** `Lsn`s run on across segments. RTDB never sees segment boundaries: `head`, `read`, `append`, `trim` and `end` all take virtual positions.
- **Logkeeper moves segments by itself.** Keeper loss, drain, overload, and (for idle streams) custody all extend the log without any RTDB call (SPEC §5.3, §5.6). An extend run by the holder's session is invisible to RTDB, apart from a brief write pause.
- **RTDB calls extend only to change placement** (§4).

## 3. Genesis becomes structured

`Genesis(Bytes)` is replaced by a typed builder. RTDB no longer encodes genesis bytes.

```rust
pub struct Scope { pub cell: CellId, pub pool: PoolId }         // CellId, PoolId: short strings

pub struct GenesisSpec {
    pub nonce: u128,                 // unique per incarnation; makes the StreamId unforgeable
    pub writer_scope: Scope,         // who may seal Writer tenures and append (SPEC §10.3)
    pub reader_scope: Scope,         // who may read
    pub quota_bytes: u64,            // must satisfy K·U + overhead ≤ quota_bytes (SPEC §11.1)
    pub quiet_ms: u64,               // q_W; keepers refuse a genesis with quiet_ms < Q_cell (a cell constant ≥ Λ/(1−ρ))
    pub config: StreamConfig,        // { share, read_fanout }, changeable later by a holder-committed Config record
    pub max_record_bytes: u32,
    pub max_batch_bytes: u32,
    pub durability: Durability,      // §6
    pub fork: Option<ForkBasis>,     // SPEC §5.7; None for a log created empty
}

pub enum Durability { Quorum, Archived }
pub struct StreamConfig { pub share: ShareKey, pub read_fanout: u16 }

/// Where a forked log starts (SPEC §5.7).
pub struct ForkBasis {
    pub parent: StreamId,            // the parent log
    pub at: Lsn,                     // the parent position forked at (its `Announce`)
    pub image: [u8; 32],             // the parent's top-page (catalog root) digest at `at`
    pub cap: Option<i64>,            // system-time cap in microseconds (RTDB's Timestamp); None = uncapped
}
impl ForkBasis { pub fn well_formed(&self) -> bool; }  // parent != 0 && at >= 1; any cap
pub fn fork_well_formed(fork: &Option<ForkBasis>) -> bool;

impl Genesis { pub fn new(journal: JournalId, spec: GenesisSpec) -> Genesis; pub fn stream_id(&self) -> StreamId; }
```

**The fork basis is part of the log id.** `fork` is in the canonical root
bytes (after `durability`: u8 0, or 1 then parent u128, at u64, image 32
bytes and the cap, u8 0 or 1 then the i64 big-endian in two's complement;
tag `logkeeper/log-genesis/v4`), so a child's `StreamId` commits to its
parent, position, image and cap. Logkeeper copies it into the first segment's
genesis, and every `Extend` must carry it unchanged.

- **Keepers check only its shape** (`well_formed`): they never read the
  parent, its position or its image, and admit any cap with any `at`;
  storage enforces what the cap means. Whether the basis is true is the forking
  caller's responsibility (RTDB's fork steps 1 to 3, SPEC §5.7).
- `create` with a malformed basis refuses `Unauthorized` before any I/O.
- **A reader of the child reads its basis from the log:** `View.fork` (§5).

Logkeeper fills in what RTDB must not choose:
- the ensemble: three voters for data journals (SPEC §5.4);
- `roster_at` and `base = 0`.

`create(genesis)` stays idempotent until the stream ends.

## 4. New operation: `extend`, for placement changes only

```rust
pub struct Placement { pub journal: JournalId, pub writer_scope: Scope, pub reader_scope: Scope }

/// Under the caller's Writer seal: seal the tail segment, then continue the
/// virtual log on `to`. Positions, StreamId and history are preserved.
fn extend(&self, stream: StreamId, epoch: Epoch, to: Placement) -> BoxFuture<'_, Result<Lsn>>;
```

**Uses:**
- a cross-cell move (a new journal and a new cell scope, SPEC §13);
- a pool move (a new pool scope, SPEC §5.3).

The call returns the head at the boundary. A caller outside the new `writer_scope` can't seal the extended log, so a mover extends, then releases, then the target claims.

**New refusals:**
- `Unauthorized` if `to` names a journal or scope the caller may not create on;
- `Ended`;
- `Fenced`.

## 5. Identity and authorization (OD-SP1)

**A handle belongs to one node.**
- The caller is the node: a handle opens mutually authenticated TLS connections with the node's certificate, which names `{node, cell, pool, role}`.
- There is no per-database credential and no token.
- Construct the handle with `Keepers::connect(journal, NodeIdentity)`. `NodeIdentity` wraps the certificate chain and the private key.

**Who may do what.**
- `seal(.., Tenure::Writer)` is admitted only for a certificate inside the stream's `writer_scope`. The keepers record the caller's key digest in the tenure (the ballot identity).
- `append`, `trim`, `end` and `extend` are admitted only from that same key, for the sealed epoch.
- `read` and `head` are admitted for `writer_scope` ∪ `reader_scope`.

**`Unauthorized` is definite.** It is returned only when no keeper of the round may have accepted. Otherwise the error is `Unavailable`.

**A certificate error never ends a tenure.** An expired certificate makes keepers refuse new connections. The holder should release before expiry (SPEC §10.2).

**Renewal is in place.** `Keepers::renew(identity: NodeIdentity) -> io::Result<()>` installs a renewed chain over the same key (SPEC P6: `T_cert` 24 h, renewed every 8 h). It refuses a different key digest or different names, so the ballot identity is unchanged. Calls in flight drain on their connections; new connections use the new chain. Tenures and sessions are unaffected, and a holder never releases because of a renewal.

**View gains:**

```rust
pub struct View {
    /* existing fields */
    pub writer: Option<KeyDigest>,   // the key that sealed the current tenure
    pub holder_node: Option<NodeId>, // node id from that claimer's certificate; a hint for redirects, decides nothing
    pub released: bool,              // the current tenure committed a release
    pub released_to: Option<NodeId>, // the addressee of that release, if any
    pub writer_scope: Scope,
    pub archived: Lsn,               // §6
    pub fork: Option<ForkBasis>,     // §3: the root genesis's fork basis
}
```

## 5a. Masking records and `last_masking`

RTDB's fast read path must know whether any record below the head changes answers at older cuts (erases, custody revocations and transfers, key destruction; floor raises such as `HistoryWindow` are not masking). Logkeeper carries one opaque bit per record and nothing else: it never learns which rows. **Leakage:** the cell operator can infer each database's rate of masking events, but not what they concern (`5-security-tenancy-and-elastic-cells.md` §1.2).

```rust
pub struct Record { pub bytes: Bytes, pub masking: bool }   // `masking` is in clear in the frame header
fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Record>) -> BoxFuture<'_, Result<Lsn>>;

pub struct View { /* … */ pub last_masking: Lsn }           // highest position ≤ head whose record has `masking`; Lsn(0) if none
```

- **Atomic with the head.** `last_masking` comes from the same probe as `head`, in both modes, so it is never stale relative to the head it is reported with, including across a writer change. A watermark published separately would not be sound.
- **Computed over committed records.** A quorum probe reports the maximum over the responding keepers, capped at the reported head. Every committed masking record is on at least one member of any quorum, so none is missed. Over-reporting (from an uncommitted tail record later truncated) is conservative: it only disables the fast path.
- **Survives segments and trim.** Each keeper keeps the value as a scalar per segment, not by scanning records, so trimming never lowers it. A successor segment's genesis carries the predecessor's `last_masking` at the boundary (`masking_base`), and the virtual value is the max of the base and the segment's own.
- **Mode.** In `Acknowledged` mode it is as fresh as the head it accompanies.
- **Bound into the leaf.** The class is bound into each record's leaf digest (`SHA-256("logkeeper/record/v1\0" | masking u8 | bytes)`), so certificates, history proofs and archive slices commit to it, and a retried record conflicts unless both its bytes and its class match.

## 6. Archive cut and `ack_after_archive`

- **`View.archived`** is the highest virtual position whose slice is confirmed on object storage. It is monotone.
- **Streams created with `Durability::Archived`:**
  - `append` returns only once `archived ≥` the batch's last position;
  - a timeout returns `Unavailable` (maybe committed), as today.
- **`Durability::Quorum`** (the default) acknowledges at a keeper quorum.
- **`read(range)` below the keeper floor falls through to the archive** (SPEC P1: keepers, then archive) for positions within the archive's retention. It serves repair, change feeds and `Durability::Archived`. **RTDB restore does not depend on it:** point-in-time restore is an as-of fork over the current root (SPEC §5.9). **After an erase, archived records under a destroyed `(inc, gen)` are unreadable.** A read-through for repair or change feeds over that range must fall back to RTDB's files, which hold the rewritten history. `Durability::Archived` loses those records too. That is acceptable only because the files are authoritative below the root.
- **`Trimmed{floor}` is returned only below the archive's floor.** Archive retention is `H_arch`, which is not tied to the history window.

## 7. Trim, end and drop

- **`trim(through)`:** RTDB passes its own trim bound, which is the older of its two newest `Announce` positions (SPEC §5.5). Logkeeper trims and forgets whole segments behind it by itself.
- **`end(size)` is how an incarnation dies.** After `End`, every `seal`, `append` and `extend` refuses `Ended{size}`, and `head` reports `ended: true`.
  - Drop and restore fence the old incarnation this way (SPEC §10.4).
  - To end a stream whose holder is gone, `claim` it first, then `end`.

## 8. Fresh reads

`head(stream, Mode::Linearizable)` is `head_lin` (SPEC §6.6). Called after admission, it gives the cut for a fresh read. Because it reflects `End`, a reader never serves a dropped incarnation as current.

## 10. Claim, release and end (OD-SP5, OD-SP11, OD-SP15)

```rust
/// One claim kind. A keeper grants the promise iff, atomically:
///   fence (epoch > every promise it holds)
///   ∧ scope (Writer: certificate in writer_scope; Custody: role steward in the genesis cell)
///   ∧ (the current tenure committed a release, addressed to this caller or to nobody
///      ∨ that tenure has been quiet for the genesis q_W at this keeper).
/// Otherwise `Active{quiet_ms}`. Returns the head, including adopted records.
fn claim(&self, stream: StreamId, epoch: Epoch, kind: Tenure) -> BoxFuture<'_, Result<Lsn>>;

/// The tenure's own end, committed at a quorum and recorded by keepers. Irrevocable:
/// the caller must close its Λ view and stop appending before sending it, and must
/// never serve again under this tenure, even on an ambiguous outcome.
fn release(&self, stream: StreamId, epoch: Epoch, to: Option<NodeId>) -> BoxFuture<'_, Result<()>>;

/// Terminal. `dispose: true` is the final deletion grant for the incarnation (SPEC 5.8).
fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn, dispose: bool) -> BoxFuture<'_, Result<()>>;

/// Signed time: f + 1 members of a verified anchor-set ensemble sign a fresh challenge (L1-T).
fn stamp(&self, challenge: [u8; 32]) -> BoxFuture<'_, Result<Stamp>>;
```

**What a `Custody` tenure may do.** It never appends data. An `Extend` it commits must keep `writer_scope`, `reader_scope`, `params` and `durability`, and may change only the members.

**What a `Writer` tenure may do.** An `Extend` it commits may change scopes (a pool move) or the journal (a cell move).

## 9. Removed from the contract

- `Guard`, `Guard::None`, `expect`, and the separate guarded and unguarded seals.

- the legacy `journal_contract::Journal`, `Identity`, `Genesis(Bytes)` construction by callers;
- the `Reconfigure`, `StartMove` and `Operator::reconfigure` family;
- every roster or move operation;
- any operation that names a database or a route.
