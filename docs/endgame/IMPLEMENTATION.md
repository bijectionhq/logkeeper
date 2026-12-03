# Endgame implementation: shared definitions, lanes and call points (Logkeeper)

2026-12-03. This file is the foundation every Logkeeper lane builds on. It is
governed by `SPEC.md` (owner decisions OD-SP1 to OD-SP4, §16), `CONTRACT.md`
(binding), annex 2 (`2-log-segments-and-keeper-pool.md`, read through SPEC
§16.2) and README §B.4.

**Mode.** Hard cutover, no backward compatibility: replaced mechanisms are
deleted, not wrapped. No build, test, Lean, Verus or TLA run happens until
the end; write code you believe compiles. Do not write new tests. Delete
tests and simulation code that exist only for deleted mechanisms. Leave
`verification/**` alone; keep inline Verus annotations in `src` coherent
where you touch them.

The foundation commit landed the definitions in §1 to §3 in these files:
`contract/src/{lib.rs,next/mod.rs,next/reference.rs,conformance/**}`,
`history/src/kernel/{types.rs,mod.rs}`, `history/src/lib.rs` (re-exports),
the type definitions at the top of `src/stream/keeper/kernel.rs`, and
`src/stream/kwire/{mod.rs,codec.rs,values.rs,README.md}`. Everything that
consumes them is broken on purpose until its lane adopts them.

---

## 0. Decisions taken at the foundation

| Id | Decision | Why |
| --- | --- | --- |
| **I1** | **The log id is the digest of the root genesis; segment ids are digests of segment geneses.** `journal_contract::Genesis::new(journal, spec)` has canonical bytes; `StreamId(log) = SHA-256(root bytes)[..16]`, known before I/O (CONTRACT §3). A segment's id is `SHA-256(kernel genesis bytes)[..16]`, as today (G7). The first segment's fields contain the root (`kernel::Genesis::root()`); later segments carry it in `prev.log`; `Genesis::log_id()` derives it. | The ensemble and `roster_at` are Logkeeper's choice, so they cannot be in the id RTDB computes before I/O, yet a segment id must commit to its ensemble or one id could name two histories. |
| **I2** | **One first segment per log, decided create-only.** `create` places `s₀`, then creates the archive object `archive/<log>/root` holding `s₀`'s genesis with `If-None-Match: *` before any `Join`. On `412` it reads the object and joins that genesis instead. The walker resolves `log → s₀` from the same object when no hint is newer. | Two creators placing under different rosters would otherwise produce two `s₀` for one log. The object is also the "then V" hint source of J5, which needs `s₀`'s genesis anyway. It is on the create path only, never on the commit path. |
| **I3** | **The archive prefix is the log id: `archive/<log:032x>/`.** SPEC's `<home>` is realized by the log id, which already binds the home journal and a nonce. | A session that only has the `StreamId` cannot learn `<home>` after a cross-journal extend; the log id is globally unambiguous. |
| **I4** | **`Prev` also carries the predecessor's `writer_scope`.** A successor's keepers admit `Join` from a node in either scope, and a Writer promise from the predecessor's scope only at `b.epoch == epoch_floor`. | CONTRACT §4: a mover outside the new `writer_scope` extends, releases, then the target claims. The mover must promise on the successor before `Extend` (H2). |
| **I5** | **The caller comes from the transport.** `kernel::Caller{key, role, scope, journal}` is derived from the mTLS peer certificate. A ballot is admitted only if `b.identity == caller.key` and `Genesis::admits_claim` holds. `Accept` and `Trim` are admitted only from `caller.key == promised.identity`. | OD-SP1, SPEC §10.3. No message carries a credential. |
| **I6** | **Roles: `Node`, `Pool`, `Repairer`, `Keeper`.** `Pool` is the journal's pool manager and custodian; it claims `Custody` on its journal's segments, raises keeper floors and requests forgetting. | SPEC §5.6 (one pool manager per journal; custodian), §10.3 (repairer reads). |
| **I7** | **`Expired` never reaches RTDB.** On a majority of `Expired`, `create` and `StartExtend` re-read the roster, re-place and mint a fresh genesis. | CONTRACT §1 keeps the refusal classes unchanged. |
| **I8** | **Forgetting is keeper-local.** The keeper gathers `ForgetFacts` itself (its own archive confirmations, `Observe` of the successor, a `LIST` of hint objects) and applies `Maintenance` WAL entries only when the kernel admits them. The wire `Forget` request only schedules that check. | No trust in callers or archive bytes (EA3′, X1). |
| **I9** | **Not adopted now:** `Params.wire` and wire ranges in `Enroll` (D14), `Backend::Object` and the object loglet (OD-EG7 undecided), the roster `Snapshot` record. Each is additive later. | Keep the cutover to what SPEC §16 decides. |
| **I10** | **Voters: `DATA_VOTERS = 3` (1/1/1), `ANCHOR_VOTERS = 5` (2/2/1).** `place` takes `params.n` and lays out one per zone for 3, 2/2/1 for 5. | OD-SP4. |

---

## 1. Shared types

### 1.1 The contract (`contract/src/next/mod.rs`, re-exported at the crate root)

The legacy `Journal` (with `delete`), `Identity`, opaque/keyed `Genesis`,
`StreamKey`, the legacy reference and file journals and the legacy
conformance suite are deleted. `journal_contract::X` and
`journal_contract::next::X` name the same item.

```rust
pub struct StreamId(pub u128);   // the virtual log id (root genesis digest)
pub struct Epoch(pub u64);
pub struct Lsn(pub u64);         // virtual position; first record is 1
pub const MAX_APPEND_RECORDS: usize = 4096;
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub struct JournalId(pub u128);  // moved here from journal-history
pub type KeyDigest = [u8; 32];   // SHA-256 of the peer certificate's SPKI

pub struct CellId(String);       // 1..=255 bytes; CellId::new(..) -> Option<Self>, as_str()
pub struct PoolId(String);       // same
pub struct Scope { pub cell: CellId, pub pool: PoolId }
pub enum Durability { Quorum /* default */, Archived }

pub struct GenesisSpec {
    pub nonce: u128,
    pub writer_scope: Scope,
    pub reader_scope: Scope,
    pub quota_bytes: u64,
    pub quiet_ms: u64,
    pub max_record_bytes: u32,
    pub max_batch_bytes: u32,
    pub durability: Durability,
}

pub struct Genesis { journal: JournalId, spec: GenesisSpec }
impl Genesis {
    pub fn new(journal: JournalId, spec: GenesisSpec) -> Genesis;
    pub fn journal(&self) -> JournalId;      // the home journal
    pub fn spec(&self) -> &GenesisSpec;
    pub fn bytes(&self) -> Vec<u8>;          // canonical, §2.1
    pub fn decode(bytes: &[u8]) -> Option<Genesis>;
    pub fn stream_id(&self) -> StreamId;     // SHA-256(bytes)[..16]
}

pub struct Placement { pub journal: JournalId, pub writer_scope: Scope, pub reader_scope: Scope }

pub enum Mode { Linearizable, Acknowledged }
pub enum Tenure { Writer, Custody }
pub enum Guard { None, Quiet { ms: u64 } }

pub struct View {
    pub head: Lsn, pub floor: Lsn, pub epoch: Option<Epoch>, pub tenure: Option<Tenure>,
    pub mine: bool, pub ended: bool, pub retained_bytes: Option<u64>,
    pub writer: Option<KeyDigest>,   // the key that sealed the current tenure
    pub archived: Lsn,               // highest position confirmed on object storage; monotone
}
pub struct Page { pub floor: Lsn, pub head: Lsn, pub ended: bool, pub records: Vec<(Lsn, Bytes)> }

pub enum JournalError {
    Fenced { current: Epoch, tenure: Tenure }, Active { quiet_ms: u64 }, Conflict { head: Lsn },
    Trimmed { floor: Lsn }, TooLarge { max: usize }, Full, Unauthorized, NotFound,
    Ended { size: Lsn }, Unavailable, Corrupted,
}

pub trait Reader: Send + Sync {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>>;
    fn read(&self, stream: StreamId, from: Lsn, max: usize, wait: Duration) -> BoxFuture<'_, Result<Page>>;
}
pub trait Journal: Reader {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;
    fn seal(&self, stream: StreamId, epoch: Epoch, guard: Guard) -> BoxFuture<'_, Result<Lsn>>;
    fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>) -> BoxFuture<'_, Result<Lsn>>;
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>>;
    fn extend(&self, stream: StreamId, epoch: Epoch, to: Placement) -> BoxFuture<'_, Result<Lsn>>;
}
```

Reference journals: `MemoryJournal::handle(key: KeyDigest, scope: Scope)`
and `reader(key, scope)`; limits come from each log's root genesis
(`Limits::of(&GenesisSpec)`); `extend` goes through the model's
`Mut::Extend` and returns the boundary head (one segment per log);
`View.writer` is the sealing key, `View.archived = head`. `FileJournal`
format `JKREFN02`. Conformance fixtures: `conformance::next::{fixture_genesis,
fixture_scope, fixture_reader_scope, fixture_key}`; JSONL histories are v2.

### 1.2 Kernel values (`history/src/kernel/types.rs`, re-exported by `history::kernel`)

```rust
pub use journal_contract::next::{CellId, Durability, Guard, JournalId, KeyDigest, PoolId, Scope, Tenure};
pub type IdentityId = KeyDigest;
pub const QUIET_MIN_MS: u64 = 10_000;
pub const DATA_VOTERS: u8 = 3;     // 1/1/1
pub const ANCHOR_VOTERS: u8 = 5;   // 2/2/1

pub struct Ballot { pub epoch: u64, pub identity: IdentityId /* tenure key */, pub proposal: u128, pub tenure: Tenure }

pub enum Role { Node, Pool, Repairer, Keeper }
pub struct Caller { pub key: KeyDigest, pub role: Role, pub scope: Scope, pub journal: Option<JournalId> }

pub struct Params { pub n: u8, pub quiet_ms: u64, pub quota_bytes: u64, pub max_record_bytes: u32, pub max_batch_bytes: u32 }
pub struct Member { pub keeper: KeeperId, pub key: [u8; 32] }
pub type Zone = String;
pub type Ensemble = Vec<(Member, Zone)>;

pub struct Prev {
    pub log: StreamId,          // the root digest
    pub stream: StreamId,       // predecessor segment
    pub base: Lsn,              // predecessor's virtual end = this base
    pub epoch_floor: u64,       // epoch of the predecessor's Extend
    pub ensemble: Ensemble,     // predecessor members with zones
    pub writer_scope: Scope,    // predecessor writer scope (I4)
}

pub struct Genesis {
    pub journal: JournalId,     // roster binding members
    pub nonce: u128,            // fresh per segment; s₀'s is the log's
    pub roster_at: Lsn,
    pub params: Params,
    pub members: Ensemble,
    pub base: Lsn,              // first record is base + 1
    pub prev: Option<Prev>,     // None for s₀
    pub writer_scope: Scope,
    pub reader_scope: Scope,
    pub durability: Durability,
}
impl Genesis {   // non-Verus helpers
    pub fn root(&self) -> Option<journal_contract::Genesis>;  // s₀ only
    pub fn log_id(&self) -> StreamId;
    pub fn epoch_floor(&self) -> u64;
    pub fn in_scope(caller: &Caller, scope: &Scope) -> bool;
    pub fn admits_claim(&self, caller: &Caller, b: &Ballot) -> bool;   // Promise
    pub fn admits_create(&self, caller: &Caller) -> bool;              // Join
    pub fn admits_read(&self, caller: &Caller) -> bool;                // Fetch/Observe/Read/Chain/Leaves/Path
}

pub struct Link { pub epoch: u64, pub at: Lsn /* virtual */, pub kind: LinkKind }
pub enum LinkKind { Seal { proposal: u128, tenure: Tenure }, Extend { next: Box<Genesis> }, End }
pub enum Entry<Payload> { Record(Payload), Link(Link) }

pub enum Maintenance {                       // keeper WAL entries outside step
    ForgetLeaves { stream: StreamId, through: Lsn },
    ForgetSegment { stream: StreamId },
    RaiseCreateFloor { to: Lsn },
}
pub struct ForgetFacts {
    pub archived: Lsn,             // confirmed by byte comparison (EA3′)
    pub archived_terminal: bool,   // links, leaves and terminal archived
    pub successor_on_chain: bool,
    pub hint_above: bool,          // witnessed hint with base > base + size
    pub orphaned: bool,
}
```

`LinkKind::Reconfigure`, `Genesis.creator`, and every roster or move type
used only by live reconfiguration are gone.

Admission summary (I4, I5):

| Request | Admitted when |
| --- | --- |
| `Join{g}` | `g.admits_create(caller)`: `Node` in `g.writer_scope` or `g.prev.writer_scope`; `Pool` of `g.journal` |
| `Promise{b}` | `g.admits_claim(caller, b)`: `b.identity == caller.key`; Writer: `Node` in `writer_scope`, or in `prev.writer_scope` with `b.epoch == epoch_floor`, or `Pool` of `g.journal` inside `g.writer_scope` (the pool writes its own journal log, whose writer scope is the anchor's: the pool's scope); Custody: `Pool` of `g.journal`. Then `b.epoch >= g.epoch_floor()` (`FloorAdmits`) |
| `Accept`, `Trim` | `caller.key == σ.promised.identity` and the ballot equals `σ.promised` |
| `Fetch`, `Observe`, `Read`, `Chain`, `Leaves`, `Path` | `g.admits_read(caller)`, or a ballot from the promised key |
| `RaiseCreateFloor` | `Pool` of this keeper's journal |
| `Forget` | `Pool` of this keeper's journal, or `Keeper` |

### 1.3 Keeper kernel definitions (`src/stream/keeper/kernel.rs`, top of file)

```rust
pub struct Ctx {
    pub caller: Caller,          // from the transport, never from the message
    pub keeper: KeeperId,
    pub key: [u8; 32],
    pub idle_ms: u64,
    pub below_reserve: bool,
    pub create_floor: Lsn,       // keeper-wide, monotone
}
pub struct Sigma { pub genesis: Genesis, pub promised: Option<Ballot>, pub synced: Option<Ballot>, pub cut: u64, pub floor: Lsn }
pub enum Life { Absent, Live(Sigma), Gone }                  // Departed deleted
pub enum Record<P> { Payload(P), Leaf([u8; 32]) }

pub enum KRequest<P> {
    Join { genesis: Genesis },                               // JoinRole deleted
    Promise { b: Ballot, guard: Guard },
    Accept { b: Ballot, start: u64, entries: Vec<Entry<Record<P>>>, cut: u64, floor: Lsn },
    Fetch { b: Ballot, from: u64, max: u64 },
    Trim { b: Ballot, through: Lsn },
    Observe { b: Option<Ballot>, after_link: LinkIndex },
}                                                            // Discard deleted

pub enum KReply<P> {
    Joined,
    Promised { synced: Option<Ballot>, len: u64, cut: u64, floor: Lsn },
    Accepted { len: u64 },
    Entries { from: u64, entries: Vec<Entry<Record<P>>> },
    Trimmed { floor: Lsn },
    Observed { len: u64, cut: u64, floor: Lsn, promised: Option<Ballot>, synced: Option<Ballot>,
               ended: bool, retained_bytes: u64, idle_ms: u64,
               links: Vec<Link>, committed_links: u64 /* how many of links lie in log[..cut] */ },
    Fenced { promised: Option<Ballot> },
    Active { quiet_ms: u64 },
    Unauthorized,
    NotMember,
    Expired,                                                 // replaces Departed
    Gone,
    Conflict { cut: u64 },
    InvalidLink,
    Ended { size: Lsn },
    Busy,
}
```

`IdentityClass`, `JoinRole`, `DepartedChain`, `Life::Departed`,
`KRequest::Discard` and `KReply::Departed` are deleted. `Ended` is the
reply to `Join` on an `End`ed copy; an `Extend`ed copy answers `Joined`
and the caller follows `Observe`'s links.

---

## 2. Canonical encodings

### 2.1 Root genesis (`journal_contract::Genesis::bytes`, implemented)

`"logkeeper/log-genesis/v4\0"`, journal u128, nonce u128, writer scope,
reader scope (each as cell then pool, each a u8 length plus UTF-8), quota
u64, quiet u64, share u128, read fanout u16, max record u32, max batch u32,
durability u8 (0 Quorum, 1 Archived), fork (u8 0, or 1 then parent u128,
at u64, image 32 bytes, cap: u8 0, or 1 then i64 two's complement). Big-endian. `decode` accepts exactly these bytes.
See §8.4 for the fork basis.

### 2.2 Segment genesis (`history/src/attest/{encoding,fields}.rs`, lane E)

`Genesis::bytes/decode/digest/stream_id` keep their signatures
(`Result<_, ProofError>`). Bump the `GENESIS` framing tag (no old
version). Body, in order:

```text
journal u128 | nonce u128 | roster_at u64 | params (n u8, quiet u64, quota u64, max_record u32, max_batch u32)
| base u64 | members (u8 count = n; member, zone) | prev: u8 0 | 1 then
  (log u128, stream u128, base u64, epoch_floor u64, masking_base u64, ensemble (u8 count; member, zone), writer_scope)
| writer_scope | reader_scope | durability u8
scope = cell (u8 len, UTF-8) , pool (u8 len, UTF-8)
```

`creator` is gone. `bytes()` fails if `members.len() != n`, a zone or
scope name is empty or longer than 255 bytes, or `base != prev.base`.

### 2.3 History link (`history/src/attest/{encoding,fields}.rs`, lane E)

Link kind 2 becomes `Extend`: the successor's segment-genesis bytes as a
u32-length-prefixed blob. Kinds 1 `Seal` and 3 `End` are unchanged.

### 2.4 Kernel wire (`src/stream/kwire`, implemented; ALPN `logkeeper/kernel/2`)

| Request tags | Reply tags |
| --- | --- |
| 1 Join (genesis blob only), 2 Promise, 3 Accept | 0x80 Joined, 0x81 Promised, 0x82 Accepted |
| 4 Fetch, 5 Trim, 6 Observe (7 unused) | 0x83 Entries, 0x84 Trimmed, 0x85 Observed (+ committed_links u64) |
| 8 Stamp, 9 List, 10 Enrollment | 0x86 Fenced, 0x87 Active, 0x88 Unauthorized, 0x89 NotMember |
| 11 Read, 12 Chain, 13 Leaves, 14 Path | 0x8a **Expired**, 0x8b Gone, 0x8c Conflict, 0x8d InvalidLink, 0x8e Ended, 0x8f Busy |
| **15 RaiseCreateFloor{to u64}**, **16 Forget{stream u128}** | 0xa0 Stamp … 0xa7 Refused, **0xa8 Floor{create_floor u64}**, **0xa9 Forgot{leaves_through u64, segment bool}** |

Accept entries: link kind 2 is `Extend` with the successor genesis blob
(`values::write_genesis`). `CopyStatus` is `Live | Gone`.

```rust
pub enum Request {
    Kernel { stream: StreamId, kernel: KRequest<Bytes>, certified: Option<Certified> },
    Stamp { challenge: Digest },
    List { cursor: Option<StreamId>, member: KeeperId, max: u32 },
    Enrollment,
    Read { stream: StreamId, from: Lsn, max: u32, wait_ms: u32 },
    Chain { stream: StreamId, from: LinkIndex },
    Leaves { stream: StreamId, from: Lsn, max: u32 },
    Path { stream: StreamId, at: Lsn, size: Lsn },
    RaiseCreateFloor { to: Lsn },
    Forget { stream: StreamId },
}
pub enum Reply {
    Kernel { kernel: KReply<Bytes>, shares: Vec<Certificate> },
    Stamp(Stamp), Listed(Vec<ListedStream>), Enrollment { entry: RosterEntry, possession: [u8; 64] },
    Records { floor: Lsn, records: Vec<(Lsn, Bytes)>, head: Lsn, ended: bool },
    Chain { genesis: Genesis, links: Vec<CertifiedLink>, certified: Option<Certificate> },
    Leaves { leaves: Vec<Leaf> }, Path { leaf: Leaf, path: Vec<Digest> },
    Floor { create_floor: Lsn },
    Forgot { leaves_through: Lsn, segment: bool },
    Refused(Refusal),
}
pub trait Transport: Send + Sync {
    fn identity_id(&self) -> IdentityId;   // this node's key digest = every ballot's identity
    fn call(&self, keeper: KeeperId, request: Request) -> BoxFuture<'_, Result<Reply, TransportError>>;
}
```

The `Kernel` request's `Record` payloads carry virtual positions
implicitly: entry index `i` of a segment holds position `base + records
before i + 1`.

### 2.5 Certificates (lane A transport, lane D deploy)

Node certificates carry URI SANs: `urn:logkeeper:node:<uuid>`,
`urn:logkeeper:cell:<cell>`, `urn:logkeeper:pool:<pool>`,
`urn:logkeeper:role:<node|pool|repairer|keeper>`, and for `pool` also
`urn:logkeeper:journal:<032x>`. `Caller.key = SHA-256(SPKI DER)`.

### 2.6 Archive object names (lane C; bucket `logkeeper-archive-<region>`)

All under `archive/<log:032x>/` (I3). Every object is create-only
(`If-None-Match: *`); none is overwritten.

| Object | Name | Content |
| --- | --- | --- |
| Root | `root` | `s₀`'s segment-genesis bytes (I2) |
| Leaves slice | `<seg:032x>/leaves/<from:020>-<to:020>-<h:032x>` | the segment's leaves and links over `(from, to]` and a `Committed` certificate; `h = SHA-256(content section)[..16]` |
| Records slice | `<seg:032x>/records/<from:020>-<to:020>-<h:032x>` | records above the floor at upload, RT-sealed frames only |
| Terminal | `<seg:032x>/terminal-<h:032x>` | the terminal link with its certificate |
| Hint | `hints/<base:020>-<seg:032x>` | the witnessed segment's genesis bytes |
| Snapshot pointer | `snapshot/<at:020>` (journal logs only) | empty; claims a roster `Snapshot` record at `at` (§8.6) |

Content naming means a squatter can only add objects; confirmation accepts
any object for a range whose content matches the keeper's own committed
bytes (I8, CS-F4). Records slices are collected once wholly below the
log floor; hints, leaves and terminals with the log (G10).

### 2.7 Record leaf and archive formats (CONTRACT §5a)

A record's leaf digest binds its masking class. Each row's current tag
replaces the one before it; no old version is read.

| Encoding | Where | Tag | Was |
| --- | --- | --- | --- |
| Record digest | `attest::record_digest`, `Leaf::new(bytes, masking)` | `"logkeeper/record/v1\0"`, then masking u8 (0 or 1), then bytes, under SHA-256 | `SHA-256(bytes)` |
| Leaf message | `attest::Leaf::bytes` (framing `LEAF`) | `"logkeeper/leaf/v2\0"`, then the 32-byte record digest | `"logkeeper/leaf\0"` |
| Archive leaves slice | `archive/object.rs` | `LKALEAF2` (same layout; digests are record digests) | `LKALEAF1` |
| Archive records slice | `archive/object.rs` | `LKARECD2`: records u32 × (at u64, masking u8, u32 len, bytes) | `LKARECD1`: no masking byte |
| Segment genesis (r4) | `next::log::SegmentGenesis::bytes`, id tag | `"logkeeper/segment/v6\0"`, `LOG_FORMAT = 2`: adds the 32-byte `segment_key` after the writer node, and `Predecessor::Segment` carries `chain` (32 bytes) and `seal` (u8 0 \| 1 and a batch seal) | `v5`, format 1 |
| Head record (r4) | `next::log::HeadRecord::bytes` | `"logkeeper/head/v2\0"`, format u16 = 2 (the genesis inside changed); `End` ends with `last_masking` u64 | `v1`, format 1 |
| Chain digest (r4) | `next::log::{chain_base, chain_step}` | base `SHA-256("logkeeper/chain/v1\0" ‖ segment u128)`; step `SHA-256(chain(p−1) ‖ record digest(p))` | new |
| Batch seal (r4) | `next::log::BatchSeal` | Ed25519 under the genesis `segment_key` over `"logkeeper/batch/v1\0" ‖ segment u128 ‖ last u64 ‖ chain 32 ‖ commit u64`; bytes: last u64, chain 32, commit u64, signature 64 | new |
| Segment wire body (r4) | `stream::log::wire` | first byte `0xF2`; `Append`/`Beacon` carry a seal, `Repair` its seals, `Records` the chain below the page and the page's seals, `SegState` `tip` and `signed` seals, refusal 14 `Forged`; `Accepted` (0x82) carries the keeper's wall clock `witnessed_us` i64 after `accepted` | no version byte |
| Segment WAL (r4) | `stream::log::store` | file magic `LKSEGW02`; `Accepted` events carry their seals, then `witnessed_us` i64 (audit) | no magic |

---

## 3. Lane file ownership

| Lane | Owns | Scope |
| --- | --- | --- |
| **A keeper** | `src/stream/keeper/**` (including `simulation/**`), `src/stream/transport*`, `src/stream/wire.rs`, `src/stream/codec*` (beyond the §2.4 definitions) | Keeper `step` restated (Join, Promise with `FloorAdmits` and scope admission, Accept with Extend via `valid_next`, no Discard/Departed), `Ctx` from the transport `Caller`, create floor and `Maintenance` WAL entries, forget execution, the in-keeper archive uploader driver (calls lane C), `RaiseCreateFloor`/`Forget` handlers, mTLS `Caller` extraction and `NodeIdentity`. Delete the legacy stream protocol (`src/stream/{wire,codec}.rs`, `codec/**`) if nothing in the next path uses it |
| **B proposer/writer** | `src/stream/proposer/**`, `src/stream/writer/**`, `src/stream/journal.rs`, `src/stream/mod.rs`, `src/commands/**`, `src/lib.rs`, `src/main.rs` | Virtual session: `ChainSeal`/`ChainObserve` (`proposer/chain.rs`), `Holder` `StartExtend` (replaces `StartMove`, move sub-state, barrier, `reconfigure.rs`), `create` with I2, hint cache, backward navigation, virtual positions, `Keepers::connect(journal, NodeIdentity)` implementing `journal_contract::Journal` incl. `extend` and `Durability::Archived` waits; trim mapped per segment. Delete the legacy writer path and CLI verbs for moves, salvage and `keeper forget` |
| **C archive** | `src/stream/archive/**` (new) | Object store client (create-only PUT, GET, LIST, DELETE on records), slice naming, `may_upload` and uploader plan, byte confirmation, hint creation, root object, collector, `recover_point`, verified terminal fetch (AR5) |
| **D placement/repair** | `src/stream/placement.rs`, `src/stream/repair.rs`, `src/stream/repair/**`, `deploy/**` | `place` (n = 3 one per zone, n = 5 as 2/2/1), `due`, `drained`; custodian and pool manager (`repair/pool.rs`) driving extends through lane B's API, `Retire` then `RaiseCreateFloor`; delete `spare`, `rebalance`, Reconfigure-based repair; deploy: `n = 3` data journals, a 5-voter anchor journal, certificate SANs (§2.5), archive bucket policy |
| **E history/contract impls** | `history/**` (beyond `kernel/types.rs`), `contract/**` (beyond §1.1) | Segment genesis and link encodings (§2.2, §2.3), `authority.rs` restated (§4.1), verifier `chain_link_ok` and per-segment trees, frontier, deletion of legacy chain/opening/keyed/grant code that served `Reconfigure` or the legacy contract; contract reference journals, conformance and `contract/replay` kept in step |

Shared definitions (§1, §2.4) change only by agreement: a lane that needs a
change edits the definition in its own commit and records it in this file.

---

## 4. Cross-lane call points

Each lane provides these signatures. Paths are where the item lives.

### 4.1 E → A, B, C, D (`journal_history::kernel::authority`)

```rust
pub fn majority(n: u8, count: usize) -> bool;                       // unchanged
pub fn params_ok(params: Params) -> bool;                           // n odd ≥ 3
pub fn domain_ok<Z: Eq>(zones: &[Z], f: u8) -> bool;                // unchanged
pub fn genesis_ok(g: &Genesis) -> bool;   // params_ok ∧ members.len() == n ∧ domain_ok(zones, n/2)
                                          // ∧ base == prev.map_or(0, |p| p.base) ∧ scopes valid
pub fn voters(g: &Genesis) -> &Ensemble;                            // g.members
pub fn extend_ok(g: &Genesis, self_id: StreamId, link: &Link, next: &Genesis) -> bool;
    // next.prev == Some(Prev{ log: g.log_id(), stream: self_id, base: link.at,
    //   epoch_floor: link.epoch, ensemble: g.members, writer_scope: g.writer_scope })
    // ∧ next.base == link.at ∧ next.params == g.params ∧ next.durability == g.durability
    // ∧ genesis_ok(next). Scopes and journal may change (pool or cell move).

pub struct Prefix { pub head: Lsn, pub epoch: Option<u64>, pub terminal: Option<Lsn>, /* genesis, self_id, f */ }
impl Prefix {
    pub fn from_genesis(g: &Genesis, self_id: StreamId) -> Prefix;   // head = g.base
    pub fn push_record(&mut self) -> bool;
    pub fn push_link(&mut self, link: &Link) -> bool;
}
pub fn valid_next(prefix: &Prefix, link: &Link) -> bool;
    // Seal raises the epoch; Extend/End keep it, sit at head, need no prior terminal;
    // after a terminal only Seal at the same at; Extend also needs extend_ok.

pub struct Named { pub next: Genesis, pub committed: bool }
pub fn named_segments(replies: &[(&[Link], u64 /* committed_links */)]) -> Vec<Named>;
pub fn on_chain(g: &Genesis, accepted_lens: &[u64]) -> bool;        // prev = None ∨ some len > 0
pub fn orphaned(pred_committed: &[Link], s: &Genesis, s_id: StreamId) -> bool;
```

`journal_history::attest`:

```rust
impl Genesis { pub fn bytes(&self) -> Result<Vec<u8>, ProofError>; pub fn decode(b: &[u8]) -> Result<Genesis, ProofError>;
               pub fn digest(&self) -> Result<Digest, ProofError>; pub fn stream_id(&self) -> Result<StreamId, ProofError>; }
pub fn chain_link_ok(pred: &VerifiedChain, next: &Genesis, anchors: &AnchorSet) -> Result<(), ProofError>;
pub fn frontier_root(frontier: &[Digest], leaves: &[Leaf], size: u64) -> Digest;   // AR3
pub fn page_matches(...) / verify_archive(...)                         // AR1, for lane C
```

### 4.2 A → B, C, D (`crate::stream::keeper`, `crate::stream::transport`)

```rust
// transport
pub struct NodeIdentity { /* certificate chain + private key */ }
impl NodeIdentity { pub fn load(cert: &Path, key: &Path) -> io::Result<Self>; pub fn key_digest(&self) -> KeyDigest; }
pub fn caller(peer: &CertificateDer<'_>) -> Result<Caller, CallerError>;          // §2.5
pub fn connect(identity: NodeIdentity, discovery: Arc<dyn Discovery>) -> Arc<dyn kwire::Transport>;
pub trait Discovery: Send + Sync { fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>>; }
pub struct DnsDiscovery;      // new(domain): <uuid>.<domain>:5448
pub struct StaticDiscovery;   // parse("uuid@host:port,...")
pub fn environment_discovery() -> io::Result<Arc<dyn Discovery>>;   // $LOGKEEPER_KEEPERS, else $LOGKEEPER_DISCOVERY
pub struct Config { keeper, listen, metrics_listen, identity, data, zone, journal, certificate,
                    private_key, ca, history_keys, reserve_bytes, sync_mode,
                    archive: Option<ArchiveSection { bucket, period_secs, follower_delay_ms,
                                                   horizon_secs }> }

// keeper kernel (pure)
pub fn step(...);                                              // signature unchanged, Ctx per §1.3
pub fn floor_admits(g: &Genesis, b: &Ballot) -> bool;          // b.epoch >= g.epoch_floor()
pub fn create_admits(g: &Genesis, ctx: &Ctx) -> bool;          // g.roster_at >= ctx.create_floor ∧ member ∧ genesis_ok
pub fn forget_leaves_admits(s: &Sigma, facts: &ForgetFacts, through: Lsn) -> bool;
pub fn forget_segment_admits(s: &Sigma, log: &impl LogView, create_floor: Lsn, facts: &ForgetFacts) -> bool;
    // roster_at < create_floor ∧ ((terminal committed ∧ floor > base + size ∧ archived_terminal
    //   ∧ archived ≥ base + size ∧ (End ∨ successor_on_chain) ∧ hint_above) ∨ orphaned)

// keeper shell, called by the in-keeper archive driver (lane C)
pub trait SegmentSource: Send + Sync {   // read-only view of committed state for uploads and confirmation
    fn committed(&self, stream: StreamId) -> Option<CommittedView>;   // archive::CommittedView (lane C's type)
    fn leaves(&self, stream: StreamId, from: Lsn, to: Lsn) -> io::Result<Vec<Leaf>>;
    fn records(&self, stream: StreamId, from: Lsn, to: Lsn) -> io::Result<Vec<(Lsn, Bytes)>>;
    fn certificate(&self, stream: StreamId, through: Lsn) -> Option<Certificate>;
    fn streams(&self) -> Vec<StreamId>;
}
impl KernelKeeper {
    pub async fn source(&self) -> Result<Snapshot, TransportError>;          // impl SegmentSource
    pub async fn apply_maintenance(&self, action: Maintenance, facts: ForgetFacts)
        -> Result<kwire::Reply, TransportError>;                            // kernel admits, WAL, then σ
    pub async fn next_scheduled_forget(&self) -> Option<StreamId>;
}
pub struct ArchiveDriver { pub period: Duration, pub peer_timeout: Duration }
impl ArchiveDriver { pub async fn run(self, KernelKeeper, Arc<Archive>, peers: Arc<dyn Transport>, CancellationToken) -> io::Result<()>; }
// Ctx also carries `stream` (extend_ok needs the segment's own id).
```

### 4.3 B → C, D, commands (`crate::stream::writer`, `crate::stream::proposer`)

```rust
pub struct Keepers { /* one node's handle */ }
impl Keepers { pub async fn connect(journal: JournalId, identity: NodeIdentity) -> io::Result<Keepers>; }
impl journal_contract::Journal for Keepers { /* all verbs incl. extend */ }

// for the custodian and pool manager (lane D)
pub struct Sealed { pub tail: Genesis, pub tail_id: StreamId, pub base: Lsn, pub head: Lsn, pub floor: Lsn, pub ended: bool }
impl Keepers {
    pub async fn chain_seal(&self, log: StreamId, b: Ballot, guard: Guard) -> journal_contract::Result<Sealed>;
    pub async fn extend_to(&self, log: StreamId, b: Ballot, next: Genesis) -> journal_contract::Result<Lsn>;
        // StartExtend under b (Writer or Custody); next built with successor_genesis
    pub async fn release(&self, log: StreamId) -> journal_contract::Result<()>;
}
pub fn successor_genesis(tail: &Genesis, tail_id: StreamId, at: Lsn, epoch: u64, members: Ensemble,
                         roster_at: Lsn, journal: JournalId, writer_scope: Scope, reader_scope: Scope,
                         nonce: u128) -> Genesis;   // satisfies extend_ok by construction
impl Keepers {
    pub fn open(journal: JournalId, network: Network) -> Keepers;      // Network { transport, store, anchors }
    pub async fn roster(&self) -> io::Result<(Lsn, Vec<RosterEntry>)>;
    pub async fn change_roster(&self, record: RosterRecord) -> io::Result<Lsn>;   // idempotent, on its journal log
}
impl Network {
    pub async fn from_environment(identity: NodeIdentity) -> io::Result<Network>;
    pub async fn over(transport: Arc<dyn Transport>) -> io::Result<Network>;      // + $LOGKEEPER_ARCHIVE_BUCKET, $LOGKEEPER_ANCHORS
}
```

### 4.4 C → A, B (`crate::stream::archive`)

```rust
pub trait ObjectStore: Send + Sync {
    fn put_create_only(&self, key: &str, bytes: Bytes) -> BoxFuture<'_, io::Result<Put>>;   // Put::{Created, Exists}
    fn get(&self, key: &str) -> BoxFuture<'_, io::Result<Option<Bytes>>>;
    fn list(&self, prefix: &str) -> BoxFuture<'_, io::Result<Vec<String>>>;
    fn delete(&self, key: &str) -> BoxFuture<'_, io::Result<()>>;   // records slices only
}
pub fn root_name(log: StreamId) -> String;
pub fn hint_name(log: StreamId, base: Lsn, segment: StreamId) -> String;
pub fn slice_name(log: StreamId, segment: StreamId, kind: SliceKind, from: Lsn, to: Lsn, content: &Digest) -> String;
pub fn may_upload(view: &CommittedView, archived: Lsn, rank: usize) -> Option<(Lsn, Lsn)>;   // pure
pub fn recover_point(archive_cut: Lsn, survivors: &[Lsn]) -> Lsn;                          // AR4: max

pub struct Archive { /* store + keeper id */ }
impl Archive {
    pub async fn create_root(&self, log: StreamId, s0: &Genesis) -> io::Result<Genesis>;   // I2: winner's genesis
    pub async fn root(&self, log: StreamId) -> io::Result<Option<Genesis>>;
    pub async fn hints(&self, log: StreamId) -> io::Result<Vec<(Lsn, Genesis)>>;          // descending base
    pub async fn create_hint(&self, log: StreamId, segment: &Genesis) -> io::Result<()>;
    pub async fn run_uploads(&self, source: &(dyn SegmentSource + Sync), segments: &[StreamId])
        -> io::Result<Vec<(StreamId, Lsn)>>;                                // confirmed cuts
    pub async fn confirmed(&self, segment: StreamId) -> Lsn;
    pub fn archived_terminal(&self, segment: StreamId) -> bool;
    pub async fn hint_above(&self, log: StreamId, end: Lsn) -> io::Result<Option<(Lsn, StreamId)>>;
    pub async fn terminal(&self, log: StreamId, segment: &Genesis) -> io::Result<Option<VerifiedTerminal>>; // AR5
    pub async fn archived_through(&self, log: StreamId, ascending: &[Genesis]) -> io::Result<Lsn>;
    pub async fn collect(&self, log: StreamId, floor: Lsn) -> io::Result<()>;
    pub async fn collect_segment(&self, log: StreamId, segment: StreamId, floor: Lsn) -> io::Result<()>;
}
pub const ARCHIVE_BUCKET_ENV: &str = "LOGKEEPER_ARCHIVE_BUCKET";
pub async fn bucket_store(bucket: &str) -> io::Result<Arc<dyn ObjectStore>>;           // S3Store (feature s3)
pub async fn environment_store() -> io::Result<Option<Arc<dyn ObjectStore>>>;
// The writer's hint cache (`writer/hints.rs`) is an adapter over `Archive::reader`.
```

### 4.5 D → A, B (`crate::stream::placement`, `crate::stream::repair`)

```rust
// crate::stream::placement (pure). Roster entries are attest::RosterEntry
// (what VerifiedChain::roster_at yields); the legacy Enrolled is not used.
pub const fn zone_cap(n: u8) -> u8;                         // n / 2: 1 for DATA_VOTERS, 2 for ANCHOR_VOTERS
pub fn place<'a>(roster: impl IntoIterator<Item = &'a RosterEntry>, log: StreamId, n: u8, exclude: &[KeeperId]) -> Option<Ensemble>;
    // rendezvous on H(log‖zone), H(log‖keeper); spread first, then stack, ≤ zone_cap(n) per zone; domain_ok checked
pub fn next_ensemble<'a>(roster: impl IntoIterator<Item = &'a RosterEntry>, log: StreamId, tail: &Genesis,
                         status: &SegmentStatus, exclude: &[KeeperId]) -> Option<Ensemble>;
    // keeps every non-due member, refreshes a rekeyed key in place, replaces all due members at once
pub enum MemberStatus { Healthy, Silent { for_ms: u64 }, NotFound, Retired, Rekeyed, Overloaded }
pub struct SegmentStatus { pub members: Vec<MemberStatus> /* tail.members order */, pub silent_after_ms: u64 }
impl SegmentStatus { pub fn assess<'a>(tail, roster, observed: Fn(KeeperId) -> Option<bool>, silent_for_ms: Fn(KeeperId) -> u64,
                                        overloaded: &BTreeSet<KeeperId>, silent_after_ms: u64) -> SegmentStatus; }
pub enum Due { NotFound(KeeperId), Silent(KeeperId), Retired(KeeperId), Rekeyed(KeeperId), Overloaded(KeeperId) }
pub fn due(tail: &Genesis, status: &SegmentStatus) -> Option<Due>;           // most severe first
pub fn dues(tail: &Genesis, status: &SegmentStatus) -> Vec<Due>;
pub fn can_extend(n: u8, status: &SegmentStatus) -> bool;                   // a majority still usable
pub enum HostedState { Absent, Gone, Live { forgettable: bool } }
pub fn drained(hosted: impl IntoIterator<Item = HostedState>) -> bool;

// crate::stream::repair (pure decisions in repair::plan; shells custodian, pool, fleet)
pub use daemon::{Config, USAGE /* "logkeeper pool --config FILE" */, command, run_pool_manager};
pub async fn run_pool_manager(config: &Config, stop: CancellationToken) -> io::Result<()>;   // pool manager + custodian
```

Lane D relies on, beyond §4.2 and §4.3: `Keepers::roster(&self) -> io::Result<(Lsn, Vec<RosterEntry>)>`
(the verified current roster and its end position), `Keepers::change_roster(&self, RosterRecord) -> io::Result<Lsn>`
(idempotent `Enroll`/`Retire` append, returning the record's position), `journal::kernel::enrolled(&dyn Transport,
KeeperId) -> io::Result<RosterEntry>` (possession check; `InvalidData`/`PermissionDenied` are definite) from lane B;
`transport::DnsDiscovery::new(domain: String)` implementing `Discovery` (`<uuid>.<domain>:5448`) from lane A; and
the CLI verbs `logkeeper pool --config FILE` and `logkeeper journal init --journal HEX --voters N --keepers
UUID@HOST:PORT,... --certificate PEM --private-key PEM --ca PEM --out FILE` in `src/main.rs` (lane B).

---

## 5. Deletions by lane

- **A:** `JoinRole`, `IdentityClass`, `Discard`, `discard_admits`, `Departed`, `DepartedChain` and their WAL/checkpoint/ledger cases; `membership.rs`' fixed `[KeeperId; 3]`; `simulation/reconfigure.rs` and every simulation or test that exercises `Reconfigure`, `Learn`, `Discard` or `Departed`; kwire tests for those messages; `offline::forget` stays only as an operator wipe.
- **B:** `proposer/reconfigure.rs`, `writer/reconfigure.rs`, `StartMove`, the move sub-state and barrier, the legacy writer path that implements the deleted `journal_contract::Journal`, `writer/tests/reconfigure.rs`, salvage and forget CLI verbs.
- **C:** nothing (new).
- **D:** `spare`, `rebalance`, `Reconfigure`-driven repair passes and their tests; per-slot deploy records and the nine-keeper cap.
- **E:** `history/src/chain.rs` legacy `LinkKind`/`Reconfigure`; keyed and namespace geneses (`opening.rs`, `opening/transfer.rs`, `genesis.rs` legacy parts) built on `StreamKey`; `replace_slot`, `apply_move`, `gov`, `named_ensembles`; tests for them.

---

## 6. Milestones (land on `main` at each)

1. **Foundation** (this commit): §1–§2.4 definitions.
2. **E1** encodings and `authority.rs`; **A1** keeper `step`, `Ctx`, floors; **C1** archive naming and store; **D1** `place`/`due`/`drained` — in parallel.
3. **B1** chain seal, `StartExtend`, virtual session, `create` with I2; **A2** forget execution and uploader driver over C.
4. **D2** custodian and pool manager over B's API; deploy.
5. **All:** delete what §5 lists, then the final verification pass (build, tests, Lean, Verus, TLA).

---

## 7. Status (2026-12-03, integration of lanes A to E)

Nothing below has been built, tested or proved: the owner deferred every
build, test, Lean, Verus and TLA run to the final verification pass.

### 7.1 Landed

- **E** history and contract: segment genesis and link v2 encodings
  (`Extend` carries the successor genesis), `authority.rs` restated (virtual
  prefix, terminal links, `extend_ok`, `named_segments`, `on_chain`,
  `orphaned`), per-segment verifier with `AnchorSet`, `chain_link_ok`,
  `frontier_root`, `verify_stamps_any`; contract model with `Extend`,
  scope-based sessions, limits from the root genesis, JSONL v2. Legacy
  chain, opening, grant and proof modules deleted.
- **A** keeper: `step` over segments (Join/Promise/Accept with
  `create_floor`, scope admission, `FloorAdmits`, `Extend` via `valid_next`),
  `Maintenance` WAL entries (`ForgetLeaves`, `ForgetSegment`,
  `RaiseCreateFloor`), forgotten prefix in image, checkpoint (`LKIDX007`) and
  ledger (leaves-v7), in-keeper `ArchiveDriver`, mTLS `Caller` extraction,
  `NodeIdentity`, discovery and the keeper server. Legacy keeper, wire,
  codec, mux, timed originals, simulations and their tests deleted.
- **B** proposer and writer: `Holder` `StartExtend` (H1, H2), single-segment
  seal and observe machines, `chain_seal`/`chain_observe` from witnessed
  hints, `Keepers` virtual session implementing `journal_contract::Journal`
  (create with I2 and I7, extend, trim per segment, `Durability::Archived`
  waits, backward navigation), the journal operator. Legacy writer,
  reconfigure, move and proof CLI deleted.
- **C** archive: `ObjectStore` (memory, S3 create-only), content-named slices,
  uploader with byte confirmation, root and hints, verifying reader
  (`archived_through`, `terminal`, `locate_from_archive`), collector.
- **D** placement, pool and deploy: `place`/`next_ensemble`/`due`/`drained`
  under the zone cap, pure pool and custody plans, event-driven custodian,
  pool manager shell, `CommandFleet`; deploy moved to per-zone Auto Scaling
  pools, Cloud Map discovery, archive bucket, pool service.
- **Integration** (this commit):
  - `archive::{environment_store, bucket_store, ARCHIVE_BUCKET_ENV}` added
    (async); `Network::from_environment` is async and `Network::over(transport)`
    shares one transport between the pool manager and its session.
  - `writer/hints.rs` is an adapter over `Archive::reader` (one naming and
    verification path; the session's archive cut is `archived_through`).
  - `Keepers::change_roster(RosterRecord)` (and `change_roster_of`) added for
    the pool manager; the operator delegates to it.
  - Writer admission on a journal's own log: a `Pool` caller of `g.journal`
    inside `g.writer_scope` may claim a Writer tenure (keeper `claim_admits`,
    its Verus spec, and `Genesis::admits_claim`), so the pool manager can
    append roster records. The anchor's scope is the bootstrap certificate's.
  - The writer's placement watch uses `placement::{due, next_ensemble}` (keep
    healthy members, replace every due one at once); the proposer-local `due`
    is gone.
  - The keeper archive driver uses `Archive::hint_above` and runs
    `collect_segment` (records retention) each pass.
  - CLI: `logkeeper keeper --config`, `logkeeper pool --config`,
    `logkeeper journal init --journal --voters --keepers --certificate
    --private-key --ca --out`, `journal kernel enroll|rotate|retire|end`.
    `keeper inspect|verify`, `repair`, `dev` and the legacy TLS client
    (`ClientTransport`) are deleted.
  - Deleted: `src/stream/{clock,timed}.rs`, the legacy test harness
    (`testing/{cluster,clock,faults,pki,selftest}.rs`, `testing/next/**`),
    `tests/{cli,testing_harness,keeper_wal_corruption}.rs`; `testing` keeps
    `dst` and a `FaultJournal` that also faults `extend`. Kwire round-trip
    fixtures, `tests/journal_cli.rs` bootstrap tests and the history
    differential fixture are restated for the new types.
  - Deploy: `keeper.sh` writes the keeper's `transport::Config` exactly
    (identity and data under the instance store, archive bucket, discovery
    env), the timed-original clock profile is gone; the pool task gets its
    anchor, a CA path, the archive bucket and the IAM to read them.
  - `writer` and the journal operator are gated on feature `stream`.

### 7.2 Remaining

1. **Pool manager and custodian merge** into one reconciler under the
   unified primitive design (SPEC revision 3). `repair::plan` keeps every
   decision pure so the merge composes the two plans.
2. **Test harness** over `Keepers`, the pool manager and an in-memory
   archive: the successor of `testing::Cluster` (loopback TLS, faults,
   `logkeeper dev`), contract conformance against Logkeeper (c7 now extends
   in place), keeper simulations, and the `stream-measure` example
   (unregistered in `Cargo.toml`; `verification/measure/{main,cluster,workload}.rs`
   still use the legacy transport).
3. **Verification restatement**: Verus `stream_checkpoint` (`life_row_tag`
   now accepts 0, 2, 3), `stream_repair` (over `place`, `next_ensemble`,
   `drained`; it still includes the deleted `repair/decide.rs` and
   `placement::kernel`), the kernel specs (`spec_in_scope`,
   `spec_journal_pool`, the new pool Writer arm), the Lean JSON oracle behind
   `history/tests/differential.rs` (still v1: genesis creator, `Reconfigure`),
   and TLA.
4. **Operator wipe and inspection** for the next-path store (the legacy
   `offline` module was deleted with the legacy WAL).
5. **Stamp clock mount** in the production keeper (`NodeOutputs::stamp`
   returns `None`; the timed-original mount was legacy-only).
6. **I2 with I7**: an `s₀` pinned by the root object whose members answer
   `Expired` cannot be re-placed; the root object needs a successor rule.
7. **AR5 in the session**: walks trust witnessed hints and self-certifying
   ids; the verified-terminal walk and anchor binding of archived terminals
   (`verify_successor`/`chain_link_ok`) are not wired into `chain.rs`.
8. **Roster snapshot**: `journal_roster` folds the journal log from its
   start (cached 1 s).
9. **Writer-side overload**: the custodian cannot move hot segments
   (`Active`); a writer-visible `Due::Overloaded` is not implemented.
10. **Docs**: `docs/operator-guide.md`, `docs/endgame/README.md` and
    `verification/wave/{gates.py,CENSUS.md,evidence/*}` still describe deleted
    deploy files, CLI verbs and tests.
11. **Cargo.lock** lacks `aws-config` and `aws-sdk-s3` (a `--locked` build
    fails until it is regenerated).

### 7.3 Known compile risks

- `Cargo.lock` must be regenerated; `s3.rs` assumes a recent `aws-sdk-s3`
  v1 (`if_none_match`, `start_after`, `config::http::HttpResponse`).
- `contract/src/spec.rs` (`model`) was rewritten in full mid-session.
- `Snapshot` must be `Sync` for `run_uploads(&source, ..)`; its `Image`
  contents were not checked for interior `!Sync` types.
- Keeper `engine.rs` test modules (`tests`, `crash_tests`) and other
  in-file `#[cfg(test)]` modules were not reviewed against the new
  `KernelKeeperConfig`, `load_images` and image shapes.
- Verus-only code paths (`cfg(verus_keep_ghost)`) in `authority.rs`,
  `kernel.rs` and `plan.rs` were not type-checked.
- Signatures were reconciled by name and arity from the lane reports and a
  repository-wide import scan; argument types inside lane-internal call
  sites (proposer driver, holder, uploader, kernel shell) are unverified.


---

## 8. Revision 3 pass (2026-12-03, SPEC rev 3, CONTRACT rev 2)

Hard cutover to SPEC revision 3 (P1 Log interface, R1 to R9, §5.x,
OD-SP5 to OD-SP22) and CONTRACT revision 2 (§10 claim, release, end and
stamp). Nothing was built, tested or proved. Where this section and §0 to
§7 disagree, this section wins; in particular it supersedes I6 (roles), I9
(the roster `Snapshot` record is now adopted), §2.5 (certificates) and
§2.6 (archive names).

### 8.1 Landed

**Shared values (lane E, `history/src/kernel/types.rs`; contract §1.1).**

- `Ballot{epoch, identity, node: NodeId, proposal, tenure}` and
  `Caller{key, node, role, scope, journal}`; `node` is the certificate's
  node UUID (`holder_node`, a redirect hint that decides nothing).
- `Role{Node, Steward, Repairer, Keeper}`; `Pool` is gone. A steward claims
  `Custody` on any segment whose genesis lies in its cell, and `Writer` only
  on its own journal's log.
- `Genesis.config: StreamConfig{share: ShareKey, read_fanout: u16}`; the
  config in force folds the genesis's with `Config` links and every
  `Extend` carries it.
- `LinkKind::{Seal, Extend{next}, End{dispose}, Release{to: Option<NodeId>},
  Config{config}}`. After a `Release` only a `Seal` follows. A Custody
  tenure appends no record, `Config` or `End`, and its `Extend` keeps the
  journal, both scopes, params, durability and config.
- `Q_CELL_MS = 10_000` replaces `QUIET_MIN_MS`; a genesis with
  `quiet_ms < q_cell_ms` is refused at `Join` (`QuietFloor{q_cell_ms}`).
- Genesis and link encodings are tag v3 (link kinds 1 Seal, 2 Extend,
  3 End + dispose byte, 4 Release + optional node, 5 Config).
- `ForgetFacts.disposed` (integration): the archive collector deleted the
  log after a matured `End{dispose: true}`, so the keeper may forget an
  ended segment without archive confirmation.
- `RosterRecord::Snapshot(Vec<RosterEntry>)` (integration, record tag 4):
  restates the active roster in keeper order. The attest fold accepts it
  only if it equals the roster in force, so it confers nothing.
- `attest::Gatherer` and `envelopes` certify links by the smallest
  certificate whose cut names them.

**Contract (lane B, `contract/**`).** `Journal` is `create`, `claim(stream,
epoch, kind)`, `append`, `release(stream, epoch, to)`, `trim`, `end(stream,
epoch, size, dispose)`, `extend`, `stamp(challenge)`. `Guard`, `seal`,
`guard_refusal`, `Mut::Seal` and JSONL v2 are deleted. `View` gains
`holder_node`, `released`, `released_to` and `writer_scope`. Reference
journals (`JKREFN03`), conformance (C3 claim after release, C4 re-claim
after `Unavailable`, C6 `Ended` after `End`), the history checker and
`contract/replay` (v3) follow.

**Keeper (lane A).** One claim rule (OD-SP5): fence, epoch floor,
`claim_admits` (scope, `identity` and `node` match the caller) and
`quiet_admits` (no promise, same ballot, `released_for` the caller or
nobody, or idle for the genesis `q_W`). Refusal `Active{quiet_ms,
holder_node}`. `Observed` gains `holder_node`, `released`, `released_to`
and `overloaded`. `Request::Shed{stream, for_ms}` (tag 17,
`Reply::Shedding`) sets a volatile shed mark, admitted for the keeper's
journal's steward and stewards of its cell. Accept header 118 bytes (ballot
node). Checkpoint `LKIDX008`, WAL context logs caller node, `q_cell_ms` and
the shed flag. Transport parses `role:steward` (journal SAN only on
stewards), sets `Caller.node`, and signs stamps from a `StampClock`
(`ntp_adjtime` maxerror plus margin, refused when unsynced or above
`[stamp].max_error_ms`).

**Client (lane B).** `Keepers` implements claim, release, end(dispose) and
stamp; ballots carry `Transport::node_id()`. `chain_claim` replaces
`chain_seal`. The holder issues `Release{to}` (refused while appends or an
`End` are pending; it stops writing at issue). AR5 is wired:
`writer/verify.rs` verifies each journal's own-log `JournalProof`, every
hop over a committed `Extend` goes through `chain_link_ok` and the anchor
binding, and a fully forgotten log is located by the verified-terminal walk
from the latest root attempt. Stamps fan out to anchor members and verify
with `verify_stamps_any`. The writer's placement watch maps
`Observed.overloaded` to `Due::Overloaded` (integration).

**Archive (lane C).** Root attempts `archive/<log>/root/<attempt:010>`
(dense, create-only; `successor_attempt` after a majority `Expired`,
`chosen_root` for walkers). Hint register `archive/<log>/hint/<base:020>-
<seg:032x>`, a max register written only by keepers (`advance_hint`).
Records slices are log-wide `archive/<log>/records/<from>-<to>-<seg>-<h>`.
`Archive::collect(&CommittedView) -> Collection` deletes trimmed slices
past `H_arch` (`ArchiveConfig.horizon`, default 7 days), dominated hint
versions, and on a matured `End{dispose: true}` the whole log (terminal
last). `Archive::disposed(log)` feeds `ForgetFacts.disposed`.

**Reconciler (lane D).** `logkeeper reconcile --config FILE` (one binary,
at least two replicas, a steward certificate) with four classes, each with
its own token bucket: roster (ASG hooks, discovery, `Enroll`, `Retire`,
`RaiseCreateFloor`, `Forget`, capacity, roster snapshots), custody (steward
`claim(Custody)`, scope-preserving `extend`, `release(None)`; for a hot
segment held by a writer it sends `Shed` to the overloaded keeper), deploy
(SSM pin, one keeper at a time) and drill. `repair/pool.rs`,
`repair/custodian.rs`, `deploy/pool/**` and `pool.tf` are deleted;
`deploy/reconcile/**` and `reconcile.tf` replace them.

**Integration (this commit).**

- `kwire::Transport::node_id()` added; `transport::Client` and the test
  transports implement it.
- `src/main.rs` dispatches `reconcile` (the `pool` verb is gone).
- `FaultJournal` restated over the rev 3 `Journal` (`Call::{Claim,
  Release, Stamp}`, `Fault::Active`).
- Keeper archive driver calls `Archive::collect(&view)` and gathers
  `disposed`; `forget_segment_admits` admits a disposed ended segment.
- Keeper `Chain::new` accepts a link at the head after a terminal, a
  release or under Custody (`Prefix::record_open`), leaving kind rules to
  `push_link`.
- Roster snapshots are appended in place on the journal's own log (no
  `Extend`): AR5 proves rosters from the anchor segment's certified log,
  which an `Extend` would end. `writer::Roster.snapshot_at` tracks the
  newest one; `plan::snapshot_due(since, head, every)`.
- Deleted-name sweep: `Guard`/`expect` shims in `verification/verus/*`
  (replaced by `NodeId`/`ShareKey`/`StreamConfig` stand-ins; the keeper
  guard laws restated over `quiet_admits`), `QUIET_MIN_MS` in
  `tests/journal_cli.rs`, `Journal::seal` in `FaultJournal` and the
  (unbuilt) measure workload, `LinkKind::End` without fields in
  `repair/keepers.rs`, pool-manager/custodian wording in code and READMEs.

### 8.2 Remaining

1. **Build and verify.** No `cargo build`, test, Verus, Lean or TLA run
   has happened. The Verus harnesses in `verification/verus/**` load
   production files with representation-only shims; `kernel_authority/
   laws.rs` still uses `Reconfigure`, `kernel_keeper/laws.rs` still uses
   `IdentityClass::Repairer` and `role_allows`. Lean (`Takeover/Guard.lean`,
   `Kernel/*`, `Contract/*`), TLA (`119-stream-journal`) and the
   differential oracle (genesis/link v3, `Snapshot`) are not restated.
2. **Release wording.** The keeper honours a `Release` *accepted* in its
   own log at the promised epoch (lane A), where SPEC says *committed*.
   Safe under the release-order rule as argued by lane A; needs a proof or
   a SPEC note.
3. **Release after a custody extend.** `Keepers::release` looks up the open
   holder by epoch; if the successor holder is not yet installed when
   `extend_to` returns, the steward's `release(None)` fails and the next
   claimer waits `q_W` (liveness only).
4. **Drill effects.** Lane D's drill class claims, extends onto the same
   members and releases released-to-nobody logs. SPEC §5.11 says the drill
   has no effects. Resolved in 4646018: `Act::Drill` is deleted and the drill
   only verifies the archive.
5. **Roster reads.** Resolved for `journal_roster` by §8.6 (snapshot
   pointers). Still open: the AR5 `JournalProof` (`writer/verify.rs`,
   `attest`) folds the anchor segment's roster records from position 1 and
   covers only that segment, so a journal log extended by custody leaves
   `Verifier::bound` unable to prove a `roster_at` beyond the anchor
   segment's end.
6. **Root choice.** `writer/hints.rs` starts walks at `latest_root`, not at
   `chosen_root` over majority-witnessed attempts.
7. **Docs.** §0 to §7 above, `docs/operator-guide.md`,
   `docs/endgame/README.md` and `verification/wave/**` still describe
   `pool`, the guard, single `root`/`hints/` objects and the custodian.
8. **Config surface.** Resolved in §8.8: `[archive] horizon_secs` sets
   `H_arch` (default 7 days), refused below a one-hour sanity floor.
9. **Cargo.lock** still lacks `aws-config`/`aws-sdk-s3` (§7.2 item 11).

### 8.3 Compile risks

- Exhaustive `match`es on `KReply` outside lane A (new `QuietFloor`,
  `Shedding`, `Observed` fields) and on `RosterRecord` (new `Snapshot`)
  were checked by search, not by the compiler.
- `Transport::node_id` is a new required trait method; any out-of-tree or
  `cfg(test)` transport not found by search breaks.
- `ForgetFacts` gained `disposed`; in-file `#[cfg(test)]` literals in
  keeper `engine.rs`/`plan.rs` tests were not reviewed.
- `verification/measure/workload.rs` is outside the build and still
  targets the legacy transport API.
- Lane assumptions on external crates: aws-sdk-s3 `HeadObjectOutput::
  last_modified`, `SystemTime: TryFrom<DateTime>`; `libc::ntp_adjtime` and
  `timex.maxerror` on Linux.
- Verus-only (`cfg(verus_keep_ghost)`) paths in `authority.rs`,
  `fields.rs` (new `roster_entries_bytes`), `kernel.rs` and `layout.rs`
  were edited without a type check.

### 8.4 Fork basis in genesis (SPEC §5.7, CONTRACT §3)

- `journal_contract::ForkBasis{parent: StreamId, at: Lsn, image: [u8; 32], cap: Option<i64>}`
  (`image` is the parent's top-page, catalog-root, digest at `at`; `cap`
  a system-time cap in microseconds, `None` uncapped, any value admitted)
  and `GenesisSpec.fork: Option<ForkBasis>`. Root bytes are tag
  `log-genesis/v4` with the fork field last (§2.1), so the basis is part
  of the log id.
- Kernel `Genesis.fork: Option<ForkBasis>`: the root's on `s₀`
  (`first_segment`, `Genesis::root` round-trips it), copied unchanged by
  `successor_genesis` and `placed`. Segment genesis tag `genesis/v6`: the
  fork field (same layout as the root's) follows `config` (§2.2), and
  `prev` carries `masking_base` (CONTRACT §5a; v5 added it, v6 the cap).
- `authority::fork_ok` (shape only: `parent != 0 ∧ at ≥ 1`) is part of
  `genesis_ok`, so keepers refuse a malformed basis at `Join` and never
  read the parent. `extend_ok_in` adds `next.fork == g.fork` for every
  extend, Writer or Custody, so the keeper (`valid_next`), the verifier
  (`chain_link_ok`) and the archive walker all hold the basis fixed.
- `View.fork` is the root's basis: the reference model reads
  `live.root().spec().fork`, `Keepers` reads the tail genesis's. The
  client and the reference model refuse `create` with a malformed basis
  as `Unauthorized`. Conformance JSONL is version 4 (`"fork"` in views).
- Not restated: the Verus shims for `ForkBasis` (`verification/verus/**`)
  and `spec_fork_ok` in the kernel harnesses; the differential oracle's
  genesis encoders.

### 8.5 Certificate renewal in place (SPEC P6, O1)

- **I11. A node renews its certificate in place, over the same key.**
  `Keepers::renew(&self, identity: NodeIdentity) -> io::Result<()>`
  delegates to `kwire::Transport::renew` (default: `Unsupported`), which
  `transport::connect`'s client implements. It refuses an identity whose
  key digest differs, and one that names another node, cell, pool, role or
  journal, so `identity_id()` and `node_id()` (every ballot's `identity`
  and `node`) never change. The new chain is built before the swap; a bad
  one leaves the old one in use. Connections carry the chain generation
  they were opened under: calls in flight finish on them, they are then
  closed instead of pooled, and idle ones close at the swap. Keepers derive
  the caller per connection, so new connections give the same `Caller`.
  Live tenures, holders and sessions see nothing, and no holder releases
  because of a renewal (T_cert 24 h, renewed every 8 h). The keeper's own
  server certificate is not swapped in place by this change.

### 8.6 Roster snapshot pointer (SPEC §5.11)

`journal_roster` no longer folds a journal's roster from position 1 when
the process starts. Chosen locator: **a create-only pointer object written
by the reconciler**, not keeper state. Keepers never decode payloads, so a
keeper-side "latest snapshot" would need a roster parser in the keeper;
the pointer needs none, and it is checked by reading the record it names.

- **Name.** `archive/<journal log>/snapshot/<at:020>`, empty, create-only
  (`archive::names::snapshot_name`, `archive/snapshot.rs`:
  `Archive::point_snapshot(log, at)`, `Archive::snapshot_pointers(log,
  after) -> Vec<Lsn>` newest first, one LIST).
- **Writer.** `Steward::snapshot` (roster class), after it releases the
  journal tenure, points at the newest snapshot: the one it just appended,
  or the newest one its fold already saw. Best effort and idempotent (R9):
  a crash between append and pointer is repaired by the next check.
- **Reader.** `Session::roster_of`, when the cached roster is cold
  (`at == 0`), calls `Keepers::roster_snapshot(log, first)`: for at most
  `SNAPSHOT_TRIES = 4` pointers, newest first, read the record at `at`
  through the virtual log (`read_log`), require it to decode as
  `RosterRecord::Snapshot`, and require `chain_verified(log, first, at)`.
  The first that passes becomes `Roster{at, entries, snapshot_at: at}`
  and the fold continues from `at + 1`; otherwise the fold starts at 1.
  Warm caches keep folding incrementally and never LIST.
- **Lying hint.** A pointer only selects where to start. A pointer past the
  head, at a non-`Snapshot` record, or on an unverified chain is skipped.
  A true but older pointer is still correct, because every `Snapshot`
  restates the roster in force at its position. The worst a squatter can
  do is cost `SNAPSHOT_TRIES` reads before the fold from 1.
- **Across segments.** `chain_verified` walks back from the tail to the
  segment holding `at`, then to the log's first segment, which must be the
  journal's anchored `first` (each backward step is bound by
  `prev.stream`, the predecessor's genesis digest). It then checks every
  hop from `first` forward with `Verifier::hop` (AR5): `Invalid` refuses
  the snapshot, while `Uncertified` is taken, as chain walks take it.
  Without anchors the digest binding is the whole check, as for every
  other walk.
- **Not changed.** `RosterRecord::Snapshot`, its encoding and the attest
  fold. The AR5 `JournalProof` still folds from position 1 (§8.2 item 5).
  The collector deletes pointers only with the log's archive; there is one
  per `snapshot_every` roster records.

### 8.7 Keepers write the archive root (supersedes the writer in I2)

- **I12. The root is written by keepers, never by callers.** Before, the
  creating session wrote `archive/<log>/root/<attempt>` create-only with
  the caller's credentials before any `Join`. Now the creator sends
  `Request::Create{stream, genesis, supersedes}` (kwire tag 18) to each
  member of `s₀`, and each member that runs an archive store decides the
  root through its own store (`Archive::decide_root`) before it joins:
  attempt `0` if there is none; nothing if the latest attempt already
  holds `s₀`; attempt `a + 1` if the latest attempt's segment id is
  `supersedes`; otherwise it answers `Reply::Rooted{genesis}` (tag `0xab`,
  definite) with the latest attempt's genesis and joins nothing. The
  creator joins a `Rooted` genesis, and names a segment in `supersedes` only
  after a majority of its members answered `Expired` (I7). Members of one
  `s₀` all write the same bytes, so losing that race is harmless: the
  write is create-only and content-checked. Walkers find the first segment
  exactly as before (`root/<attempt>`, `chosen_root`).
- **Why the creator still says `supersedes`.** A keeper cannot see another
  segment's create floors, so it cannot tell a creator that re-places after
  `Expired` from a rival that placed concurrently on a newer roster. The
  rival must join the existing root (one `s₀` per log), the re-placer must
  get the next attempt; `supersedes` is the creator's claim, trusted as the
  successor rule always was, and admitted only from a caller that
  `Genesis::admits_create` admits. Before writing, a keeper also checks
  that the genesis is a first segment of the stream named, and that it is
  a member.
- **Admission and failure.** A store error answers `Busy` (not definite;
  nothing joined). A keeper without an archive store treats `Create` as
  `Join`, as does `KernelKeeper::call` for in-process callers. Plain
  `KRequest::Join` of a first segment is still admitted (journal anchors
  use it) and writes no root.
- **Callers need no permission on the archive bucket for create.** The
  session's `ArchiveHints::{root_attempt, create_root}` are deleted; the
  session reads roots only when walking, and only if it has a store.
  The bucket's writers are now keepers alone, which also ends root
  squatting by nodes (`deploy/README.md`, "Archive bucket access").

### 8.8 Archive reads below the keeper floor, and retention (CONTRACT §6)

Point-in-time restore does not depend on this. RTDB's storage keeps row
versions for the history window in its current files, and a restore is an
as-of fork there. The archive read-through serves repair, change feeds and
`Durability::Archived`, and `H_arch` is not tied to any history window.

- **Read falls through to the archive.** `Keepers::read_log` (the
  `Reader::read` path) first reads the keepers (`read_keepers`, the former
  body). On `Trimmed{floor}` with `from < floor` it calls `read_archive`,
  which asks `ArchiveHints::read(log, known, from, max)`:
  - the segment holding `from` is found from the newest cached segment
    based below `from`, else from the log's root object (self-certifying:
    `log_id() == log`, no `prev`), by following archived terminals verified
    as AR5 (`Archive::terminal`, `extend_ok`), with the verified-terminal
    walk's anchored-and-bound check on each successor when the region has
    anchors;
  - that segment's leaves verify exactly as the archive cut does
    (`Archive::verify_snapshot`: content tag, link chain, Merkle root, a
    `Committed` certificate under its members), and `Archive::read_records`
    keeps only records whose leaf hash matches the verified leaf. The last
    verified snapshot is cached so a replay paging through one segment
    verifies its leaves once;
  - the page stops below the keeper floor and at the segment's verified
    end; its `floor` is `from`, `ended` is false. The next read continues
    at the keepers or in the next archived segment.
  `Trimmed{floor}` (the keeper floor) is returned only when the archive
  holds nothing at `from` (below its own floor) or the node has no archive
  store; a store error is `Unavailable`. The roster fold, which reads
  through `read_log`, gets the fall-through too. The `Reader::read` doc in
  `contract/src/next/mod.rs` no longer says "not a read path"; the
  reference model (`contract/src/spec.rs`, `read_start`) has no archive
  tier, so its floor stands for the archive's.
- **Retention.** `H_arch` is `ArchiveConfig.horizon`, default
  `DEFAULT_HORIZON` (7 days); `Archive::keeper` takes it as given. The
  keeper config's `[archive] horizon_secs` sets it and refuses values below
  one hour, a sanity floor only. An ended log's archive goes once its
  `End{dispose: true}` grant is older than `H_arch`.
- **Live logs.** The collector never forgot a live log's segments at trim:
  leaves, terminals and roots stay while the log lives, and a trimmed
  `records` slice goes only after a floor above it has been observed for
  `H_arch` by this process. The collector also requires the slice object's
  own creation time (store clock, plus `CLOCK_MARGIN`) to be older than
  `H_arch`. The object is uploaded after its records commit, so this is a
  lower bound on the records' age that holds across restarts. A slice
  still too young holds the collected mark at its start, so a later pass
  revisits it.
- **Not done.** No build or test ran. The archive read starts from
  `latest_root`, not `chosen_root` (as §8.2 item 6). A page never spans
  two archived segments.

### 8.9 The masking class is bound into the leaf (CONTRACT §5a)

`beebf19` carried the bit in frame headers and `last_masking`, but the leaf
covered the bytes only, and retries compared bytes only. A faulty keeper
could clear the bit undetected, and RTDB's exact-cut cache, which trusts
`last_masking`, could then serve an answer an erase or restore had hidden.

- **Leaf.** A record's leaf digest is
  `SHA-256("logkeeper/record/v1\0" | masking u8 | bytes)`
  (`attest::record_digest`; `Leaf::new(bytes, masking)`), framed under
  `"logkeeper/leaf/v2\0"` (§2.7). Keepers (`record_leaf`, trim to a leaf),
  the proposer (`chain::leaf_of`) and the uploader all compute it from the
  body's bit, so certificates and keeper-signed roots commit to the class.
  Roster records are plain journal records (`masking = false`), and
  `verify_journal` hashes them so.
- **Proofs.** `verify_inclusion`, `verify_archive` and the AR3 frontier
  check the class with the bytes. `VerifiedLeaf::record_digest` (was
  `payload_sha256()`) and `VerifiedLeaf::commits(bytes, masking)` replace
  comparing against `SHA-256(bytes)`. `page_matches` takes bytes only
  (`Page` has no bit): each leaf must commit to them under one class, and
  `VerifiedPage::masking()` reports which.
- **Archive.** `SegmentSource::records` returns bodies with their bit;
  records slices (`LKARECD2`) store it, `records_match` compares it, and
  `Archive::read_records` checks each record against its verified leaf with
  its stored bit. A slice that flips a bit stops the read at that record.
- **Retries.** The keeper kernel's overlap check compares a payload on its
  bytes and its class (`LogView::same_payload(index, bytes, masking)`;
  `RecordClass` gives a payload its bit, `false` for raw bytes). The
  holder's `submit` overlap and `same_entry` (seal adoption, witnessed
  cuts, release fencing) compare the class too. A flipped bit is
  `Conflict`, as the spec model's `same_record` decides.
- **Tests.** `attest::tests::flipped_masking_bit_fails_verification`;
  `archive::reader::tests::masking_bits_round_trip_through_a_records_slice`;
  `writer::tests::masking::a_retry_with_the_other_masking_bit_conflicts`.
- **Not done.** RTDB's `journal-logkeeper/src/proof.rs::verify_inclusion`
  compares `payload_sha256()` with `SHA-256(bytes)`; when its pin moves
  past this change it must call `VerifiedLeaf::commits(bytes, masking)`.
  Keeper stores and archives written before this change hold leaves under
  the old digest; like the genesis tag bumps, there is no migration.
  Verus: the `verus_keep_ghost` side of `LogView::same_payload` and
  `ViewPayload::masking_bit` was edited without a type check. Lean:
  `Attest/Exec.lean`'s leaf tag and roster leaf follow the new encoding
  (`lake build Logkeeper.Attest.Exec` passes); its genesis encoding was
  already behind, so the `--mutants` differential was not run.
