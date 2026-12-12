# Logkeeper Specification (IDEAL §0)

This specification governs Logkeeper's runtime and storage laws. The
[contract](CONTRACT.md) owns the consumer API and formats. The
[implementation map](IMPLEMENTATION.md) points to their source.
The API, heads and scale design records preserve the rationale and original
revisions. RTDB's shard records describe its version grants, global state and
transactions above Logkeeper.

---

## 0. Core Thesis & Guarantees

> **A database is a log. Its files are a memo of its fold. Every stored byte is
> ciphertext whose key has exactly one home. One register decides who writes.
> Correctness never waits for a rewrite.**

Logkeeper provides a totally ordered, durable, fenced log per database
`DbRef = { cell, pool, db }`. A database's identity is `(cell, db)`
(`DbRef::same_database`); `pool` is placement (ids are unique per cell and
never reused, and the head register's location fixes the pool). Every match
of a checkpoint against the database it is a basis for compares only `cell`
and `db`, so a pool move adopts the old pool's checkpoint; a checkpoint's own
evidence (`genesis.db == checkpoint.db`) and trim/drop coverage against a
segment compare the full `DbRef`. Its guarantees:

- **T1 (Single writer & unique history).** One head register per database
  (`head/<pool>/<hh>/<db>`) decides authority via compare-and-set inside `seal`.
  Each hot segment has one writer key (`segment_key`) and three fixed keeper
  members in three distinct availability zones (`MEMBERS = 3`, `QUORUM = 2`).
  No clock takes part in safety.
- **T2 (Linearizable fresh reads — one reader rule).** A fresh read answers only
  from a response, received after the read was invoked, from a quorum of the
  head segment's members that is **all unfenced** and shows `commit >= target`.
- **Cryptographic erasure.** Every segment has its own data
  key `K_S` in `keyhome` (`keys/<domain>/db/<db>/seg/<segment>`). `Log` seals every
  record payload under `K_S` before append; keepers store ciphertext only and
  hold no keys. Dropping a fenced segment requires a verified covering
  `Checkpoint` (`through >= E(S)`) and deletes `K_S` before asking keepers to
  drop bytes.
- **Verifiable history.** Every durable claim ("history of
  `db` through `through` is in `root`") is one `Checkpoint` verified by one
  rule (`Checkpoint::verify`). Inclusion proofs anchor on the newest checkpoint
  reachable from the head. The supplied walk and the proof's root-fetch budget
  bound inherited proof descent through forks.

---

## 1. Per-Segment Data Keys (`K_S`) & Payload Sealing

- **Key hierarchy (`keyhome`):**
  - Per-pool key-encryption key (KEK) at `keys/<domain>/kek/<pool>`, wrapped
    under AWS KMS (multi-Region key with replica fallback on availability errors
    only) and cached in process memory on nodes.
  - Per-segment data key `K_S` (256-bit random `Key32`, zeroized on drop) at
    `keys/<domain>/db/<db>/seg/<segment>` (each 32 lowercase hex digits;
    SCALE-v1 S4), stored create-only in two unversioned buckets and wrapped
    under the pool's cached KEK with AES-256-GCM. Its envelope records
    `expected`, the head version the creating genesis attempt's CAS expects,
    and the AAD binds `(pool, db, segment, expected)`. **Zero KMS calls per
    segment.** `SegmentKeys::{create, get, delete}` take the `DbRef` (the KEK's
    pool is `db.pool`); `SegmentKeys::list(&DbRef)` reports the live keys of
    one database, with their `expected`, by listing its prefix only: its cost
    grows with that database's segments, never with the cell.
- **Genesis:**
  - The writer creates `K_S = Key32::random()` (create-if-absent via
    `SegmentKeys::create`) **before** the Hot CAS (`in parallel` with keeper
    `Genesis` RPCs); the CAS is never attempted unless `K_S` creation succeeded.
  - **Each genesis attempt draws its own data key and writer key.** `K_S` data
    keys are pairwise distinct: an attempt that loses leaves an orphan `K_S`
    wrapping a key that never sealed anything, so an orphan `K_S` decrypts
    nothing and dropping the installed `K_S` erases its segment while orphans
    live (KEYREUSE-v1).
  - After a failed or ambiguous CAS, `K_S` is **never** deleted by the genesis
    path — a key whose segment actually became head would otherwise lose its
    data. (An ambiguous CAS also never fences the segment.)
  - Orphaned `K_S` whose segment never became head are deleted only after a
    winning Hot CAS (KS-ORPHAN-v1, `law::listed_orphan_deletable`): when a
    writer installs segment `n` of `db` by a CAS from version `v`, it lists
    `keys/<domain>/db/<db>/seg/` and may delete a listed `K_S` only if
    - no head, root or checkpoint reached from `n` names its segment (the
      walked predecessor chain and every checkpoint it carries);
    - its envelope records `expected` and `expected < v + 1` (that CAS is
      decided; a key expecting `v + 1` or later belongs to a successor);
    - where the chain walk stopped before the database's first segment (a
      park, a root, an unreachable predecessor), `expected` is at or above
      the lowest `expected` among the walked segments.
    A listing alone never licenses a delete. A key with no recorded `expected`
    is kept. Keys this writer recorded as its own orphans also keep the W3 base
    check (`base <= n.base`, `law::orphan_deletable`). Orphans left by a crashed
    or restarted process are found by the listing, not only from memory.
- **Append & read encryption inside `Log`:**
  - `Writer::send` seals each record payload under `K_S` using AES-256-GCM
    with a fresh random 96-bit nonce. The associated data binds the segment,
    position and masking bit. The [format table](CONTRACT.md#8-format--wire-versions-hard-cutover)
    specifies the ciphertext layout and domain.
  - **Masking bit:** the leaf is `ciphertext_leaf(record.masking, sealed) =
    SHA-256(record.masking as u8 ‖ sealed)`. Every batch seal, checkpoint
    and inclusion proof binds the masking bit without `K_S`. `Record` keeps
    its `masking` field (plaintext records share the type), but on the log
    it must equal `sealed[0]` (`Record::masking_matches_sealed`); the
    segment wire, the WAL and proofs carry only the sealed bytes and derive
    the bit from byte 0 (`Record::sealed`). Keepers refuse a mismatch on
    `Append` and `Repair` (`Malformed`), readers on open (`Corrupted`), and
    `InclusionProof` with `ProofError::Masking`. Law K4 counts this bit.
  - Keepers store ciphertext only, never see plaintext, and hold no key-home or
    KMS credentials.
  - Readers (`read`, `feed`, recovery) fetch `K_S` from `SegmentKeys::get` and
    cache it keyed by `(pool, db, segment)` for at most `L_KEY = 30 s`.
- **Segment rolling (`D_SEG` and `MAX_SEGMENT_RECORDS`):**
  - Every writer self-seals onto a fresh segment and fresh `K_S` when either:
    1. Segment age reaches `D_SEG` (default 24 h), or
    2. Encryptions performed under `K_S` reach `MAX_SEGMENT_RECORDS = 2^30`
       (AES-256-GCM random-nonce safety bound), counting **every** encryption
       under `K_S` including retried and unacknowledged appends — not just
       accepted positions.
  - Once either bound is reached (`roll_due`), `Writer::needs_reseal()` returns
    `true` and `Writer::send` returns `WriteError::Definite(Refusal::Expired)` (including any batch that
    would push total encryptions under `K_S` past `max_segment_records`).
- **Guarded drop:**
  - **Who may drop:** the successor writer, the parker, or the drop timer, each
    holding the covering `Checkpoint`.
  - `drop_segment(segment, coverage: &Checkpoint)` runs `admit_drop`:
    1. Verifies the coverage names the segment's database
       (`law::drop_coverage_admitted`): `coverage.db == *segment.db()`, or,
       only along a `Moved` edge recorded in the segment's ended head
       (`End { cause: Moved { to } }`, `to.1 == db.db`), the same database at
       `(cell, to.0, to.1)` with a segment of the same storage domain (R88).
       Then `coverage.verify(verifier, fetch)`.
    2. Verifies `segment` is not the active head segment and is fenced at a
       quorum. The active chain is the segment's own Hot head, or the Hot head
       its `Moved` edge leads to in another pool of the domain; a recorded end
       found there is `E(S)`.
    3. For a database ended by a split from Hot, every successor head (any
       pool) must release the parent (`law::split_successor_releases`): read,
       naming no checkpoint of the parent's database, and resting on a
       verified checkpoint of its own. Else, or when a successor head is unborn
       or unreadable, refuses `Needed { through: end }` (fail closed).
    4. Verifies `coverage.through >= E(S)` (`drop_admitted`), else refuses
       `WriteError::Definite(Refusal::Needed { through: E(S) })`.
  - A node of any pool of the segment's domain may drop it (`Drop` is a
    domain verb, R88); its `K_S` delete is pool-free.
  - On refusal, `K_S` is untouched.
  - **Fail-closed:** on admission, `drop_segment` **deletes `K_S` first**
    (permanent tombstone in both key-home buckets). If deleting `K_S` fails,
    the segment is not reported dropped, keeper bytes are not dropped, and the
    drop retries. Only once `K_S` is deleted does `drop_segment` ask keepers to
    drop ciphertext bytes to a bounded tombstone. Retirement follows
    [HEADS-v1](HEADS-v1.md#keeper-tombstone-retirement). Even if a minority keeper was offline
    and retained stray ciphertext bytes, subsequent reads refuse
    `Refusal::Punctured` once any cached `K_S` expires after `L_KEY`.

---

## 2. Segments, Keepers, and Keeper Laws

### 2.1 Segment Genesis & Fixed-Size `SegmentHeader`

Each segment is named by `SegmentId` = first 16 bytes of
the hash of the canonical header under the [segment ID context](CONTRACT.md#8-format--wire-versions-hard-cutover), where `SegmentHeader`
carries:

- `format: u16` (`LOG_FORMAT` from [the contract](CONTRACT.md#8-format--wire-versions-hard-cutover); older formats are refused)
- `db: DbRef` (`cell`, `pool`, `db`)
- `domain: DomainId` (the storage domain of `db.pool`, R88; CA-attested by
  the creator's certificate)
- `feed_key: FeedKey`, the immutable birth key bound to the segment id
- `writer: KeyDigest` (writer mTLS SPKI SHA-256)
- `writer_node: NodeId`
- `segment_key: [u8; 32]` (fresh per-segment Ed25519 public key)
- `base: Lsn` (`1 <= base < u64::MAX`; predecessor end is `base - 1`)
- `predecessor_digest: Digest32` (`SHA-256(predecessor.bytes())`)
- `members: Vec<Member>` (three distinct keepers in three distinct non-empty zones)
- `masking_base: Lsn` (`masking_base < base`)
- `nonce: u128`

`SegmentGenesis` replaces `predecessor_digest` with the full `Predecessor`:
- `Empty` (`base == 1`)
- `Checkpoint(Box<Checkpoint>)` (`cp.db.same_database(db)`, `base == cp.through + 1`)
- `Root { digest, through, chain, basis }` (`base == through + 1`; used for
  `Fork`, `Reroot`, and `Lost` roots)
- `Segment { id, base, end, members, chain, seal, fence, checkpoint: Option<Box<Checkpoint>> }`
  (`base == end + 1`, quorum `fence` admits `(end, chain)`, optional handover
  `checkpoint` has `cp.db.same_database(db) && cp.through <= end`)

**Why `Predecessor::Root` is kept alongside `Predecessor::Checkpoint`.** A
`Predecessor::Checkpoint(cp)` requires a `Checkpoint` of the database's own
`db` at `cp.through == base - 1`. Three `RootBasis` cold heads have no such
checkpoint when woken: (1) a `Fork { parent, cap }` child's `parent` is another database,
`cap <= parent.through`, and chain `fork_chain(parent, cap)` with no segment or
checkpoint of `db` yet; (2) a `Reroot { prev, leaves }` advances
`through = prev.through + leaves.len()` cold-to-cold with no segment or
checkpoint at `through`; and (3) a `Lost` successor may carry
`DurablePoint::Empty` or `DurablePoint::Fork` (no checkpoint of `db`) alongside
`LossEvidence`. `Predecessor::Root` carries `(digest, through, chain, basis)`
so waking from any of these cold heads stays self-describing at genesis without
looseness in `Checkpoint::verify`.

Using `SegmentHeader` inside `CheckpointEvidence` guarantees checkpoints stay
O(1) size across arbitrary park/wake cycles and daily `D_seg` rolls.

### 2.2 Keeper State Machine & Laws

Keepers persist events to `<data>/segments/wal-<generation>` (`LKSEGW27`
with event version `0xE6`, CRC-32 framed, synced before reply) and serve
`SegRequest` over mTLS 1.3 (segment wire `0xDB`).

**Identity (IDEAL L7, amended by R88).** A peer's identity is
`{cell, domain, pool, node}`, read from the URI SANs of its certificate; any
role SAN is ignored. A data-pool certificate names exactly one storage domain
(`urn:logkeeper:domain:<d>`, stamped by the cell CA's issuer from the pool's
create-only domain binding); a reserved pool's names none; any other
certificate yields no caller and its handshake fails. `keepers` and
`control` are reserved pools: a keeper is a certificate of pool `keepers`,
and no database lives in either reserved pool (a genesis naming one is
refused). A keeper closes any connection whose certificate names another
cell. Segment requests are then authorized by the writer key (the genesis's
`writer`, the digest of the writer's certificate key) or by scope
(`in_scope`, by verb class): an own-pool verb (`Genesis`, `Append`,
`Beacon`, prefix `Trim`) needs the certificate's cell, domain and pool to be
the segment's; a domain verb (`Query`, `Read`, `Describe`, `PlainBatch`,
`Fence`, `Repair`, `Drop`) needs its cell and domain, in any pool (R88). The
segment's pool is never reserved, and a `Genesis` is admitted only from a
creator whose certificate names its `domain`. Pool-feed reads (owner
`Read`, `Tail` and its held form, `Replay`, `ReplayCursor`, `Routes`) are
domain verbs too: an owner serves a data pool's feed to that pool, or to a
node of another data pool of the cell whose certificate names the domain the
owner has learned for the fed pool, only from an own-pool certificate or an
applied forwarded genesis; an unknown or conflicting binding is refused
`NotInScope` (fail closed), and a client checks that every page entry names
its own domain. The binding is durable and create-only
(`advance-owner/pool-domains`): written before a cross-pool read relies on
it and restored before the owner serves, so `NotInScope` is never an
artifact of a keeper restart; a conflict is recorded and survives restarts
too, and stored records that disagree restore as a conflict. The writer key authorizes only
under a certificate in its own-pool scope: the right key under a certificate
of another cell, domain or pool (a reissue, say) is refused `NotInScope` on
every request, Append, Fence and Repair included. Fence replies verify only under a
`keepers`-pool certificate, and node attestations only under a certificate of
the database's cell and pool. There are no keeper-only or admin RPCs on the
keeper wire today: no pool, `keepers` and `control` included, is granted
anything beyond the writer and in-scope requests below.

- **K1 (Append admission):** Only the genesis `writer` (its key, under a
  certificate of the segment's cell, domain and pool, else `NotInScope`) may append, only while
  unfenced, starting at `accepted + 1` (after verifying any held prefix matches
  exactly, else `Conflict`), with a valid `SignKind::Batch` `BatchSeal` whose
  chain matches the fold over the ciphertext records with `leaf = SHA-256(record.masking as u8 ‖ sealed)`
  (see §1 "Masking bit" for the sealed-record layout). Every record's
  `masking` must be its sealed bytes' byte 0 (`Malformed`).
- **K2 (Monotone fence):** `fenced` transitions only `false -> true`. `Fence`
  is the writer's (key and in-scope certificate, as in K1) at any time; an in-scope caller (same cell and pool as the
  segment) may fence after writer silence `>= q` (`quiet_ms`). Once fenced,
  only `Repair` (authenticated by `BatchSeal`s under `segment_key`, records
  checked as in K1) may extend records. Every `Fenced` reply carries a
  `SignKind::Fenced` `SignedFenced` signature under the keeper's CA identity
  key (a `keepers`-pool certificate).
- **K3 (Immutability):** Once a position is accepted, its stored record never
  changes.
- **K4 (`last_masking`):** The highest masking position `<= accepted`, or
  `masking_base` if none. A position's masking bit is its sealed record's
  byte 0, which the leaf and so the writer's seal bind: a repairer cannot
  flip it at a lagging keeper.
- **K5 (Repair):** Only fenced segments accept `Repair`, and only with a valid
  writer `BatchSeal` chain extending `accepted`.
- **K8 (Seal hash chain, HEADS-v1):** every `BatchSeal` names its batch
  `(previous_last, last]` and the chain digest `previous` at `previous_last`
  (`base - 1` and `chain_base(segment)` for a segment's first batch). An
  Append's seal must have `previous_last + 1 == at` (`Malformed`). On Append,
  Beacon and Repair, a keeper holding its chain at `previous_last` refuses a
  different `previous` with the definite `SegRefusal::Equivocated { held }`
  (`held`, a held seal that itself equivocates with the supplied one, is the
  evidence; nothing stored);
  one that does not hold it never refuses definitely (an Append is `Gap`, a
  Beacon is noted, a Repair seal does not cover). A contiguous append always
  holds `at - 1` (`law::previous_held`). A re-signature of a batch end (a
  beacon, a re-signed `committed_seal`) keeps that end's `previous_last`,
  `previous`, `chain` and `plain_root`: a Beacon or duplicate Append seal at the `last` of a held seal
  with another `previous_last`, `previous`, `chain` or `plain_root` is refused
  `Equivocated { held }` with the original seal (`law::reseal_admission`).
  See [HEADS-v1](HEADS-v1.md).
- **K6 (Trim & empty expiry):** `Trim` reclaims a prefix covered by a verified
  `Checkpoint` (`coverage.db == *segment.db()`, `Checkpoint::verify`), advancing
  the keeper's lowest retained position `base` (initialized to `genesis.base`)
  at most to `min(coverage.through, accepted) + 1` using checked arithmetic
  (no saturation: `through == u64::MAX` is refused as `Malformed` / `InvalidBasis`).
  A read below `base` is a typed refusal (`SegRefusal::Trimmed { base }` /
  `Refusal::Trimmed { base }`). Empty segments untouched for
  `segment_expiry_secs` (at least `60 * q`) expire to a tombstone. The keeper
  retires a tombstone once the original Genesis is barred by its durable
  retirement floor. A quorum fence still fixes the end after retirement.
- **K7 (Monotone commit):** `commit` seen from writer seals/beacons never
  decreases on a live keeper. An accepted re-signature that changes the
  committed state is durable before reply. Reads serve only the published
  durable state. The keeper recovers from slot checkpoints plus the WAL tail.

### 2.3 Liveness Hints

Keepers optionally publish a `KeeperHint` in the registers bucket every
third of its TTL. Member networking is IPv6 only (R128): a hint carries
every IPv6 endpoint the keeper serves at, each a literal `[v6]:port`, and
never an IPv4 or IPv4-mapped address (each member reuses one local IPv4
block for NAT/NAT64 and IPv4-only AWS endpoints, so member IPv4 is never
advertised or admitted). Within one connection deadline, a node tries the
addresses in order, staggering attempts; it never dials an IPv4 address, and
a keeper closes an IPv4 or IPv4-mapped peer before TLS. The first connection
that authenticates as the requested keeper and establishes the wire session
wins. A zone's buckets
form a binary trie over the keeper hash.
A bucket is named by its bit prefix `hint/<cell>/<zone>/b<p>/`. Its
`_members` summary is either a leaf of at most `MAX_BUCKET_MEMBERS` hints
or a split containing the depth. The stable advertisement is stored at
`hint/<cell>/_keepers/<keeper>` before its placement leaf is refreshed.
A keeper keeps its leaf current by compare-and-set, best effort;
one that would overfill its leaf writes both children, then sets the parent to `Split`;
buckets never merge. Summaries are always written, an empty leaf too, and nothing is
listed (S8). Hints are pure liveness metadata (never authority): a node walks to the
leaves of `NODE_BUCKETS` hash points per zone from cached depths (one GET each in steady
state) and picks 3 keepers across 3 distinct zones by rendezvous hash, never a
`Draining` one; stale hints (or a stale summary) fail genesis and retry. A draining
keeper refuses genesis `SegRefusal::Draining` (definite) and serves the segments it holds
(S7). A node resolves a member of a segment another node placed by its hint object or a
walk to its leaf, cached until the hint expires (built, unverified).

---

## 3. One `Checkpoint` and Five `RootBasis` Variants

### 3.1 `Checkpoint`

```text
Checkpoint {
    db: DbRef,
    through: Lsn,
    chain: Digest32,
    root: Digest32,          // SHA-256(root_ref_bytes)
    last_masking: Lsn,       // history's last_masking at through
    evidence: Committed { genesis: SegmentHeader, batch_seal: BatchSeal }
            | Sealed    { genesis: SegmentHeader, fence_certificate: FenceCertificate }
}
```

### 3.2 Single Check: `Checkpoint::verify(verifier, fetch)`

Returns `Result<FetchedRoot, CheckpointError>`:

1. **Header & bounds:** `genesis.well_formed()`, `genesis.db == db` (`WrongDb`;
   full `DbRef`, pool included),
   `genesis.masking_base <= last_masking <= through` (`Malformed`).
2. **Cryptographic evidence (`verify_evidence`):**
   - `Committed`: `through >= genesis.base` (`Malformed`), `batch_seal` verifies
     under `genesis.segment_key` with `SignKind::Batch` (`BadSignature`) — never
     `SignKind::Checkpoint`, so a writer's ordinary `BatchSeal` at `through` is
     valid evidence — `batch_seal.last == through && batch_seal.chain == chain`
     (`SealMismatch`), and `batch_seal.commit >= through` (`Uncommitted`).
   - `Sealed`: quorum `fence_certificate` verifies against `verifier` (cell CA)
     and admits `(through, chain)` on `genesis` **only when its max accepted
     `E == through` exactly** and the chain digest at `E` equals `chain`
     (`BadQuorum` otherwise).
3. **Root object fetch:** `fetch.fetch_root(&db, &root)` succeeds
   (`RootUnavailable` if absent) and `fetched.db == db`,
   `root_digest(&fetched.bytes) == root`, `fetched.through == through`, and
   `fetched.chain == chain` (`RootMismatch` otherwise).

### 3.3 Producing One: `Writer::checkpoint(through, root, last_masking)`

The writer capability names the segment. This call is synchronous and makes
no keeper request.

- **`through >= segment.base`** (own segment): `through` is a batch end of
  `segment` (`NotFound`), `commit >= through` (`Uncommitted { commit }` otherwise); evidence
  `Committed { segment's header, a fresh writer seal (commit = writer's commit) }`.
- **`through < segment.base`** (a sealed predecessor `P` of the writer's own
  chain, reached through `Predecessor::Segment` links from `segment`, at most
  64; remembered at install): `P.base <= through <= E(P)`, else `NotFound`
  (outside the chain; an empty segment, `base = E + 1`, holds no position).
  - `through == E(P)`: `Sealed { P's header, the successor link's quorum
    fence certificate }`, which already proves `(E, chain at E)`; no new
    signature.
  - `through < E(P)`: `Committed { P's header, seal }` with a seal by `P`'s
    own writer key, `last = through`, `chain` at `through`, `commit = E(P)`
    (never above `E`, which `admit` would refuse). Only when this process
    wrote `P` (a self-seal or roll keeps `P`'s writer key and batch ends);
    `through` must be one of `P`'s batch ends (`NotFound`). A predecessor
    this process did not write (failover) refuses `Needed { through: E(P) }`:
    the batch seals `P`'s keepers hold carry `commit < last` (each is signed
    before its own batch is acknowledged), so none is `Committed` evidence
    for a position below `E`, and only `E(P)` is provable.
  - `last_masking` in `[P.masking_base, through]` (`InvalidBasis`); the result
    passes `verify_evidence` (else `Needed { through: E(P) }`).

**Capturing a cut's evidence: `Writer::committed_seal(through)`.** Writer
only, synchronous: the seal `checkpoint` would use for its own batch end
`through` (`last = through`, chain at `through`, `commit >= through`, signed
by `segment`'s writer key; `NotFound` off a batch end, `Uncommitted { commit }` until
committed). A caller that resumes a pending cut across writers (RTDB) keeps
this seal with the cut at cut time. Any later writer, after a roll or a
failover, builds the checkpoint as
`Checkpoint::committed_from(P's header, through, seal.chain, root, last_masking, seal)`
(`P`'s header from the predecessor walk); it verifies unchanged. This closes
the failover case above with no cost on the append path.

Such checkpoints are ordinary `Sealed`/`Committed` checkpoints over `P`'s
header: `Checkpoint::verify` is unchanged, and `drop_segment(P, cp)` admits
one with `through >= E(P)`. One checkpoint through `E` covers every empty
segment sealed after it (repeated self-seals with no appends leave
`base = E + 1` each time).

Keepers have no object-store access and run `verify_evidence(verifier)` at
genesis.

### 3.3 The Five `RootBasis` Variants

Every `Cold` or `End` head carries a non-optional `RootBasis`:

| Variant | Meaning & Invariants |
| --- | --- |
| `Empty` | `create`'s empty database: `through == 0`, `chain == EMPTY_CHAIN`, `last_masking == 0`. |
| `Checkpoint(Box<Checkpoint>)` | Parked or ended root backed by one verified `Checkpoint`. |
| `Fork { parent: Box<Checkpoint>, cap: Lsn }` | Fork child: `cap <= parent.through`, `through == cap`, `chain == fork_chain(parent, cap)`, `last_masking == min(parent.last_masking, cap)`. Fork child starts a fresh chain seeded by `fork_chain(parent, cap) = SHA-256("logkeeper/fork-chain/v1\0" ‖ parent.bytes() ‖ cap)`. Cap is only a read filter; inherited records prove directly through `parent` with `p <= cap`. |
| `Reroot { prev: Box<Checkpoint>, leaves: Vec<Digest32> }` | Cold-to-cold re-root folding `>= 1` leaf digests onto `prev` (`through == prev.through + leaves.len()`, `chain == chain_fold_leaves(prev.chain, leaves)`, `prev.last_masking <= last_masking <= through`). Chained cold re-roots append leaves onto the same `prev` checkpoint without nesting. |
| `Lost { durable: DurablePoint, evidence: LossEvidence }` | Declared loss (`evidence` names `> MEMBERS - QUORUM` distinct members). `durable` is `DurablePoint::Checkpoint(cp)` (newest checkpoint), or birth basis `DurablePoint::Empty` / `DurablePoint::Fork { parent, cap }` if the database never flushed. Declared loss is never refused for being unrooted. |

---

## 4. Head Register & Lifecycle (`seal`)

One register object per database at `head/<pool>/<hh>/<db>` holds a
`HeadRecord` using the [contract format](CONTRACT.md#8-format--wire-versions-hard-cutover). Its lifecycle state is one of:

- `Head::Hot { segment, writer, genesis }`
- `Head::Cold { root, through, chain, basis, last_masking }`
- `Head::End { end, root, chain, basis, cause, last_masking }`, where
  `cause: EndCause = Moved { to, last } | Lost { successor } | Terminal { last, memo } | Split { successors }`
  (§9.2; `Moved.last` is the fenced final segment of an R88 live move)

The state's encoding is followed by a big-endian `u32` length and the opaque
host-owned annex bytes. The annex may carry at most `MAX_HEAD_ANNEX = 256`
bytes. Create and adopt start it empty. See [Head annex](HEADS-v1.md#head-annex)
for the CAS, retry and writer epoch rules.

Transitions (§9 states the rules; API-v1.md §3 the full table):

- **`birth(db, Birth { image, feed_key, after })`:** Create-only `Head::Cold(image)`
  at `HeadVersion(after + 1)` with an empty annex. The empty constructor supplies
  `EMPTY_CHAIN`, an empty basis and version zero. For a pool move or fork, submit the
  root and its authenticated cut and basis. The feed key is assigned at birth and carried
  unchanged across a pool move.
- **`seal(db, expected, next) -> Sealed`:** `logkeeper_law::transition` decides
  (§9.1):
  - `Next::Hot { checkpoint: Option<Checkpoint> }`: fences & recovers the
    current hot segment (if any), prepares a new segment (fresh `K_S` + fresh
    `segment_key`) at `base = E + 1` (`Exhausted` at the top of the position
    space), and CAS-installs `Head::Hot`. Returns `Sealed::Hot { head, writer }`:
    the sealer's only `Writer` of the new segment, installed after its own CAS
    wins.
  - `Next::Park { root, through, chain, last_masking }`: Hot→Cold at exactly
    `E`, installing `RootBasis::Checkpoint(Sealed)`.
  - `Next::Reroot { root, through, chain, leaves, last_masking }`: Cold→Cold,
    `RootBasis::fold` (at least one leaf).
  - `Next::End(Ending::Moved { to, checkpoint })`: a pool move; from Hot with a
    checkpoint exact at `E`, from Cold with none (the cold root carries over).
    From Hot with none it is the R88 live move: only by a node of `to.0`, another
    pool of the head's cell and storage domain, for the same database; the head
    ends rootless at the fenced `E` with `EndCause::Moved { last }`, and
    `Log::take_over` creates the adopter's head `Hot` at the next version, its
    first segment continuing the fenced one (API-v1 §3.6). Another pool of the
    domain may otherwise only end a head (`Terminal`, `Lost`); every other
    foreign seal is `NotInScope`.
  - `Next::End(Ending::Lost { evidence, durable, successor })`: declared loss,
    only from Hot when the fence reaches no quorum; `LossEvidence` must cover
    `> MEMBERS - QUORUM` distinct keepers of the hot segment; `durable` is the
    newest checkpoint or `None` to fall back to the birth basis (`Empty` or
    `Fork`).
  - `Next::End(Ending::Terminal { expected_end, memo })`: TERM-v1 (§9.2).
  - `Next::End(Ending::Split { successors, expected_end })`: [Split ending](HEADS-v1.md#split-ending).
- **`Writer::reseal(checkpoint: Option<Checkpoint>)`:** Writer self-seal onto
  fresh members and a fresh `K_S` (for `D_seg` / `2^30` rolls or member
  degradation), consuming the writer. Hygiene only — never a second reader rule.
- **`set_annex(db, expected, annex)`:** Versioned CAS of the annex on Hot or
  Cold. It preserves the entire lifecycle state and produces no lifecycle event.

---

A non-writer may fence after the keeper observes the configured silence
bound. A holder with no ongoing write or unresolved commit publication
sends no heartbeat. The writer sends signed commit evidence after an
acknowledged append and retries while that evidence still lacks a durable
quorum. Once a quorum has it, every later query quorum can observe the
commit. A future append must still check the head and be admitted by a
keeper quorum.

## 5. One Reader Rule

`Log::query` queries all three members of the head segment in parallel and
returns as soon as `QUORUM` (2) members answer:
- If **any** responder in that quorum is fenced (including one fenced reply
  plus one unfenced reply), `query` returns `fenced: true` **at once** without
  waiting for the third member.
- Only when the answering quorum is all unfenced does `query` return
  `Query { fenced: false, target, commit, last_masking }`.

`Query::answerable(applied)`:
- `fenced == true` -> `Answer::Reread` (re-read head register; never answer from
  a fenced or mixed quorum).
- `commit < target` -> `Answer::Requery` (never answer an uncommitted target).
- `applied < target` -> `Answer::Apply { target }`.
- `applied >= target` -> `Answer::Serve { cut: target }`.

`Log::fresh(db)` reads the head register (never a cached `Cold`), returns
`Fresh::Settled(head)` for `Cold`/`End`, or loops on `query` until one
post-invocation all-unfenced quorum shows `commit >= target` (`Fresh::Hot`),
backing off exponentially on unchanged fenced heads up to `fresh_deadline`.

---

## 7. Identity, `SignKind`, and Hot Reload

### 7.1 Single Signing Operation (`SignKind`)

Every signature passes through `sign(kind: SignKind, bytes: &[u8])`, signing
`kind.context() ‖ bytes`:

| Kind | Signing key | Evidence |
| --- | --- | --- |
| `Batch` | Segment writer key | Batch and committed-checkpoint seals |
| `Checkpoint` | Segment writer key | Reserved checkpoint context |
| `Fenced` | Keeper CA identity key | Quorum fence replies |
| `Attestation` | Node CA identity key | Node attestations |
| `Witness` | Keeper CA identity key | Nonce-bound keeper time |
| `View` | Keeper CA identity key | Signed directory transitions and leases |

No two `SignKind` values ever cross-verify.

### 7.2 Hot Reload

`ReloadingIdentity` polls `certificate`, `private_key`, and `ca` PEM files on
disk by content SHA-256 fingerprint (`identity_reload_ms`, default 1000 ms):
- When bytes change, parses the new PEM bundle, verifies identity invariants
  unchanged, builds the new `TlsAcceptor` / `TlsConnector` **before** swapping,
  and atomically installs the new snapshot.
- On read errors, corrupt/partial PEMs, or mismatched identity claims, keeps the
  last valid identity active without interruption.
- Keepers serve renewed certificates on new mTLS handshakes and sign subsequent
  `SignKind::Fenced` replies with the new chain while prior `FenceCertificate`s
  remain valid under the cell CA.
- A TLS configuration presents its certificate through a resolver that a
  reload swaps in place. The next handshake presents the renewal, and
  established connections carry on: a certificate is only presented in a
  handshake. They last until the end of the certificate their handshake
  presented (§7.4), so every connection moves to the renewal before the old
  certificate expires. The acceptor is rebuilt only when the trust anchors
  change.
- A reload is refused, and the current identity kept, if it changes the
  node, cell, pool or key, ends before the current certificate, or is not
  valid now.

### 7.3 Short-lived certificates: renewal and expiry

The cell's CA issues certificates valid for at most 7 days
(`pki.validity_days` ≤ 7), so a process renews while it runs. A restart is
never the renewal path.

**Who renews.** Issuance stays outside the serving process. On a keeper
host, the `logkeeper-renew` service calls the CA with the instance role
(`acm-pca:IssueCertificate` and `GetCertificate` on the cell's CA) and
replaces the certificate files atomically (write, then rename). It updates
the copy on the instance store, which a restart reads, and the copy the
keeper reads. The keeper picks the renewal up by §7.2's hot reload. The
process's contract is the files and nothing else: it holds no CA client and
needs no CA permission, and any renewer that writes the files (an ECS
sidecar, a node's own agent, a test) satisfies it.

**Key continuity.** A renewal re-issues the certificate for the same key.
The key never leaves the instance store, and its life is the keeper's: a
new key is a new identity, and on a keeper a new UUID (a lost disk). The
reasons:
- A genesis names its writer by key digest (`Caller.key`, K1), so a node
  that changed keys would lose writer standing over its segments.
- A transport renews in place only over the same key (`Transport::renew`).
- `ReloadingIdentity` refuses a key change.

Fence replies do not depend on it either way. `SignedFenced` carries its
signer's chain, and a verifier accepts it by the keeper it names (the
`urn:logkeeper:node` SAN in the `keepers` pool), the chain reaching the cell
CA at the reply's own `at_ms`, and the signature under that chain's leaf.
It never compares against a key it remembers. So replies signed before and
after a renewal both verify, and a `FenceCertificate` keeps verifying after
the certificates that signed it expire.

**Schedule.** Each certificate is renewed at a point drawn between 2/3 and
3/4 of its lifetime (`RENEW_AT` plus up to `RENEW_JITTER`). The draw is
seeded by the certificate itself, so it is stable across renewer restarts
and spread across keepers. A failed attempt is retried after 1 minute,
doubling up to 30 minutes, with up to half of each delay added at random.
For a 7-day certificate, renewal starts between 112 h and 126 h, leaving 42
to 56 h of retries before expiry.

**Expiry.** The serving process observes its certificate and never acts on
the CA. Its standing (`logkeeper_net::Standing`) is:
- `Valid` until 2/3 of the lifetime;
- `RenewalDue` from 2/3;
- `Expiring` from 5/6 (`EXPIRING_AT`): renewal has failed for at least a
  twelfth of the lifetime past the latest scheduled point, which is 14 h
  of a 7-day certificate, with 28 h left;
- `Invalid` outside the validity window.

While `Expiring`, the keeper serves as usual. EG2 holds: a credential or
issuer error keeps the tenure, and the CA is a data-plane dependency only up
to the certificate's remaining lifetime. While `Invalid`, it presents the
certificate in no handshake (the handshake is aborted), signs nothing (fence
replies go unsigned, witnesses are refused), and keeps running, so the next
installed renewal restores it without a restart. It never serves an expired
certificate silently. It exports `logkeeper_certificate_remaining_seconds`,
`_lifetime_seconds`, `_expiring` and `_invalid`, and logs each change of
standing and each refused reload.

### 7.4 Peer certificate expiry on established connections

A handshake authenticates the peer at that moment; the connection does not
outlive it. Both sides enforce the peer's certificate on every connection,
the keeper on the nodes and keepers it accepts, and a node (or a keeper's
forwarding transport) on the keepers it dials.

**The end.** After the handshake, each side derives the verified path of the
peer's chain: the same chain, trust anchors, key usage and verification as
the handshake's verifier (client auth on the keeper, server auth on the
node), at the same moment. The connection's end is the earliest `notAfter`
on that path, the leaf and every intermediate it uses. Certificates the peer
presented off the path do not count, and a trust anchor has no validity of
its own. The end is judged as §7.3 judges the process's own certificate: by
the wall clock, both ends included, with no skew allowance either way. A
peer whose clock runs late is cut off before its own clock says its
certificate expired, by at most the skew, and its next handshake is refused
until its renewal.

**Event-driven.** Each connection arms one timer for the remaining time. When
it fires, it checks the wall clock again and re-arms if the clock was
stepped back. Nothing polls.

**At the end, on the keeper** (`serve_connection`):
- it sends GOAWAY, so the peer opens no new stream on the connection;
- it decides nothing more: a stream it has not decided, including one that
  arrives before the peer reads the GOAWAY, is answered with the busy
  refusal `SegRefusal::Unavailable`. A held read is answered the same way at
  once, and its waiter is dropped. The refusal is definite: nothing was done,
  and the call may be retried on a new connection;
- a decision already running completes and its reply is delivered. It was
  taken while the peer was authenticated, and dropping it would leave the
  outcome unknown;
- it closes once those replies are out, and at the latest after one stream
  timeout plus the close grace. `serve_connection` returns `PermissionDenied`
  ("the peer certificate expired").

**At the end, on the node** (`connect`): the connection takes no new call.
Calls in flight get their replies, within the call timeout. The connection
closes when they are done, and the next call dials again. A renewal of the
node's own certificate retires its connections the same way.

**Renewal.** A renewal keeps the key (§7.3), so a peer that reconnects with
its renewed certificate has the same `Caller` (key digest, node, cell,
pool). Connections cycle at least once per certificate lifetime:
- a renewing node moves its connections to the renewal when it installs it
  (`Transport::renew`);
- a node leaves a keeper's connection at the end of the keeper's old
  certificate and reaches the renewal on its next dial.
Neither surfaces an error to the caller. A peer that has not renewed is
refused at its next handshake. Its calls fail as unreachable until a
renewal is installed.

**EG2.** Only certificate validity time is involved. There is no revocation
check, no CA call and no control-plane read at the end. A change of trust
anchors applies to new handshakes.

---

## 8. Canonical formats

[CONTRACT §8](CONTRACT.md#8-format--wire-versions-hard-cutover) lists the
wire identifiers and storage versions. Every decoder checks the current
format before admitting evidence.

## 9. TERM-v1 and API-v1 (built, unverified)

The transition law decides the head operation. The client and the reference
implementation perform the resulting effects and use the refusal and replay
rules below. The [verification inventory](../../verification/README.md)
tracks the remaining checks.

### 9.1 One seal table

- **S1 (One decision).** Every `seal` decides through `logkeeper_law::transition(head, next, recovered)`.
  This is a pure, total function: each input gives a `Transition` or a typed refusal, never a panic or an
  overflow. Its verification obligation covers that decision table. `Log::seal` and `MemoryLog::seal` only carry out the
  transition it returns (fence, prepare, build the basis, CAS), and decide nothing of their own.
- **S2 (Fence once, when needed).** A refusal that does not depend on the recovered end is returned before
  any fence. Only a hot head is fenced.
- **S3 (`Next`).** `Next = Hot { checkpoint } | Park {..} | Reroot {..} | End(Ending)`:
  - `Park` is Hot→Cold, at exactly `E` with the chain at `E`.
  - `Reroot` is Cold→Cold, folding at least one leaf.
  - `Ending = Moved { to, checkpoint } | Lost { evidence, durable, successor } | Terminal { expected_end,
    memo }`.
  - The writer of `Hot` is always the sealer.

### 9.2 Terminal seal (TERM-v1)

- **TM1 (Cause).** `Head::End` carries `cause: EndCause = Moved { to } | Lost { successor } | Terminal {
  last, memo }` in place of `successor` and `lost`. A `Lost` cause needs a `RootBasis::Lost` basis
  (else `UnprovenLoss`). A `Lost` basis under another cause (a cold head born after a declared loss, then
  ended) is admitted iff its carried loss evidence verifies (else `UnprovenLoss`).
- **TM2 (Exact end).** `seal(Next::End(Ending::Terminal { expected_end, memo }))` fences a hot head at a
  quorum and recovers `E`, or reads a cold head's `through`. It installs `End { end, cause: Terminal }` only
  if that end equals `expected_end`. Otherwise it is refused `EndMismatch { actual }` and the head is unchanged.
  A hot head with no fence quorum fails `Unknown(Keepers)`: the fence was sent, so the outcome is not
  definite, though the head is unchanged.
- **TM3 (Irrevocable).** No transition leaves an `End` head. Every `seal` of an `End` head, a wake included,
  is refused `Ended { current }`, and so is `Writer::reseal`.
- **TM4 (Final cut).** A terminal end sealed from `Hot` names its fenced final segment (`last`):
  - `fresh` settles at `end`;
  - `read` of `last` answers `committed = end`, `sealed = true`;
  - `feed` walks down from `last`;
  - proofs anchor on `last`.

  No read returns a position above `end`, even one a minority keeper accepted.
- **TM5 (No disposal).** A terminal seal deletes no `K_S`, drops no keeper bytes and sweeps no orphan.
  Disposal is only `drop_segment` under a verified covering checkpoint (§1, guarded drop), which the owner of
  the database calls when it drops it.
- **TM6 (Keepers).** Keepers see only the ordinary `Fence` and `Repair`. The wire, `Event` and the WAL are
  unchanged.
- **TM7 (Memo).** `memo` holds at most 64 bytes (`MAX_TERMINAL_MEMO`, else `MemoTooLarge { len }`, before any
  fence). It is stored in the head and never interpreted. It may hold identifiers, cuts and digests only,
  never names, labels or payloads (the head outlives the data); its first byte, when present, is a memo
  version owned by the caller.

### 9.3 Interface primitives (API-v1)

- **A1 (Writer capability).** Only `seal(Next::Hot)` and `Writer::reseal` produce a writer. The writer is a
  `Box<dyn Writer>`:
  - it is neither `Clone` nor `Copy`;
  - its methods are `send`, `ready`, `checkpoint`,
    `committed_seal`, `committed_seal_holding` (HEADS-v1), `needs_reseal` and `reseal(self)`, and `reseal`
    consumes it;
  - dropping it zeroizes its signer and `K_S` and stops its beacons;
  - once the segment is known fenced, `send` refuses a definite `Fenced` without sending anything;
  - holding it never implies liveness.
- **A2 (Roles).** [CONTRACT §5](CONTRACT.md#5-operations-role-traits-api-v1)
  defines the consumer roles. `RootFetch` is a constructor argument.
- **A3 (Outcome).**
  - Reads return `Result<T, Refusal>`.
  - Writes return `Result<T, WriteError>`, where `WriteError = Definite(Refusal) | Unknown(Unknown)`.
  - `Definite` means nothing the call was asked to change changed: no keeper holds the batch, or the head is
    unchanged and no writer was installed.
  - Every `Definite` refusal has a named test that shows this.
  - An append is `Definite` only if it sent nothing, or every member refused it and some refusal is `Fenced`
    or `Expired`. A post-send `Fenced` while a member may hold the batch is `Unknown`. An `Unknown` append
    is resolved by `reseal`: it landed iff the recovered `E >= last`.
  - `Unreachable` is `Definite` only when nothing was sent to any member; any send, even unacknowledged, is
    `Unknown`.
- **A4 (Pipelined appends, [Writer contract](CONTRACT.md#5-operations-role-traits-api-v1)).**
  - `Writer::send` claims a batch's positions and queues it in one step, so sends claim in call order. Its
    `Pending` resolves to the outcome.
  - At most `LogConfig::pipeline_depth` appends are undelivered. At the bound, `send` refuses `Busy` and
    `ready` waits for room.
  - A batch leaves only after a head read, begun after its claim, names its segment. One read serves a whole
    dispatch round.
  - Keepers accept only at `accepted + 1`, so no member and no quorum holds a gap.
  - Outcomes complete in position order, and the committed ones form a prefix of the sends.
  - After a failure, every later sent append fails as `WriteError::for_later_append` says: definite after
    definite, `Unknown(Append)` after unknown. Every unsent one fails definitely.

### 9.4 Resolve an unknown outcome

After an unknown append, reseal and recover the certified segment end.
A batch landed exactly when the recovered end includes its last position.
The committed batches form a prefix of the ordered sends. Append the
remaining records starting at the recovered end plus one. For an ended
head, use its certified cut or the retained segment evidence for an earlier
segment.

After an unknown register operation, re-read the head. Retry at the original
expected version if it still stands. A seal may also retry on a newer
observation when only the annex changed. If an ending won, compare it with
the requested ending. If another hot head won and this node has no writer,
seal from the observed version to acquire a new writer. An annex write is
settled only by an observation of its requested bytes at an advanced
version.

## 10. HEADS-v1 (built, unverified)

A segment's writer seals form a hash chain. Two verified seals can establish equivocation.

- **H1.** The seal uses the [contract format](CONTRACT.md#8-format--wire-versions-hard-cutover).
  A re-signature keeps `previous_last`, `previous`, `chain` and `plain_root`.
- **H2.** Keeper admission of `previous`: K8 in §2.2.
- **H3 to H5, H8, H9.** Seal reads:
  - `SegmentReads::latest_seal`: one query round;
  - `SegmentReads::seals_after`: one keeper read, verified and linked;
  - `SegmentReads::seal_holding`: the stored seal of the batch holding a position;
  - `Writer::committed_seal_holding`: a fresh seal of the batch holding a position;
- **H6.** Custody consequences carry the exact batch's seal.
- **H7.** `law::seals_equivocate` detects incompatible seals of the same end,
  adjacent seals whose chains disagree, and overlapping spans. A keeper
  refuses with evidence it actually holds. An observed equivocation on a
  send is definite only when every member refused. A partial or unknown
  acceptance requires reseal with the evidence retained.
- A recovery bound verifies a contiguous chain through the held seal at a
  quorum. The bound ends at that seal's exact digest and position.
- An annex CAS preserves the head's cut, writer identity and lifecycle.
  A split ends the source at a certified exact cut and records ordered
  successor anchors. [The head operation contract](CONTRACT.md#5-operations-role-traits-api-v1)
  describes admission for both.
- **SEALREC-v1.** After a drop, an auditor can anchor only at `E(S)`, through the fence certificate, and at a
  `Committed` checkpoint's `through`, through the writer seal. It can never anchor at an arbitrary cut, so
  receipts carry the exact seal, captured before the reply.

## 11. Pool change feed

The feed exports authenticated observations of writer-signed seals to the
consumer in the same pool. RTDB orders those observations with lifecycle
entries and owns the transaction version line. Each RTDB shard uses a
distinct Logkeeper database. A Logkeeper LSN is local to that database.

### 11.1 Feed key and evidence

Birth fixes the database's `FeedKey`. The head register and every segment
genesis carry it through succession. A fork has its own key and a pool
move carries the source database's key. The genesis id binds the key and
the writer's seals bind the genesis id. An owner page reports write
advances inside a lexicographic interval `[start, end)`. Scope comes from
the caller's certificate. A feed read uses retained seal evidence and
reads no record bodies or segment keys.

### 11.2 Directory and ownership

A pool directory holds an authenticated chain of conditional view
transitions. A transition names its previous epoch and digest. A follower
validates each transition before installing it and resolves an ambiguous
CAS from the winner read back at that position. Each range has a birth
epoch and interval. The current view ranks its owners by rendezvous
hash over the scope, range and birth identity and the admitted keeper
membership. Retained directory state authorizes closed-range service
through its retention and grace rules.

A keeper signs one cell advertisement for its placement addresses (every
IPv6 endpoint it serves at) and liveness; forwarding dials the
addresses it signed and nothing else.
An admission in a pool binds its source incarnation to that keeper session and
durable store generation. Numbering requires the admission in the current
view and a confirmed advertisement within its drift-adjusted deadline.
Renewal and expiry fencing compare and swap the same advertisement. A
completed drain closes only its pool admission. Before a new session can take
over the stable address, the expired session's fence is retained for view
replay. A follower revokes a departed incarnation before installing new
routing. Its previously numbered observations remain replayable.

A keeper opens a pool follower for retained local source work, a recovered
assignment, or an authenticated routing request. Installed routes stay live
while they owe source or owner service. The keeper shares its confirmed
advertisement across independently scheduled followers. When requests and
source work go idle, the follower can leave after owners acknowledge its
source cut and the keeper confirms the decided scope tail still equals that
cut as it revokes local numbering. Observations decided after revocation
stay in the durable outbox. After departure, the follower keeps the handoff
window and releases the routes once no local work needs them.

### 11.3 Durable sources and owner cursors

The segment WAL records advancing observations alongside the durable
segment change. The source outbox assigns a monotone scope position and
retains a bounded, seekable index of evidence. A sampled source cut
includes the decided prefix, and a watermark covering it waits for those
decisions to become durable. Each numbered source stream records its
lease and order in its source WAL. A redeployment with the same store
continues the same durable generation.

Owners append accepted mutations and checkpoint links to their own WAL
before acknowledging. An owner certifies a cut only from the required
source frontiers. Retained checkpoints record replay vectors and floors.
Requests can resume from owner cursors or from the source vector carried
by a compatible checkpoint. When stated floors prove that necessary
evidence has expired, the consumer reconciles through its head feed
before resuming. An owner whose journal is cold first catches up. Held
position reads await a passing cursor, a relevant view or journal change,
or the bounded deadline.

### 11.4 Range transitions

When a directory transition splits or merges ranges, each predecessor
provides a persisted source boundary. Predecessor completion waits for
the successor origins and carries their cursors. The consumer may finish
reading a predecessor and follow those cursors without jumping to an
unrelated coverage position. For RTDB shard retirement, a split source
head remains at its certified final cut with its successor anchors.

### 11.5 Deployment

[The operator guide](../operator-guide.md#build-and-configure) describes
the keeper launch and directory configuration. A deployed directory
uses explicit application pool names and a common cell drift bound.

## 12. Bounded work

Existing segment operations address the members named in genesis.
Placement and address resolution walk the bounded hint buckets in §2.3.
A placement considers the two highest-ranked eligible keepers in a zone
and prefers the lower load relative to capacity. The node only explores
its bounded ranked buckets in each configured zone.
Orphan collection lists a single database's key prefix and is subject to
the head-version and predecessor checks in §1.

A fresh witness samples up to `QUORUM + 1` zones and up to two keepers per
zone. Verified median inliers must span a quorum of distinct zones.
The caller's nonce binds that evidence to its request. `bounded_time`
may widen a still-valid witnessed interval on demand, using local elapsed
time and the drift bound. It obtains a new witness when the reuse bound
or the maximum width would be exceeded.

Keeper segment mutations share the WAL group commit. Replies dependent
on those mutations wait for the durable group, and recovery uses the
generation checkpoint and WAL tail. Owner journals have their own
durability and acknowledgement boundary as described in §11.3.

Nodes connect to a keeper on demand. A second connection is opened when
concurrent bytes fill the first connection's window. HTTP/2 streams carry
independent calls under the connection's authenticated caller.
The keeper charges each admitted body and queued reply to separate
process-wide byte budgets. The charge follows the work until its buffer
is released. An exhausted budget resets that stream. Idle connections
close and are retired from the client's pool. Renewed identities are
presented on new connections while in-flight calls drain.
